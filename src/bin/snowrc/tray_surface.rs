use super::*;

/// A top-down BGRA bitmap. The DC always owns its selection on the tray thread.
pub(super) struct Surface {
    pub(super) dc: HDC,
    bitmap: HBITMAP,
    previous: HGDIOBJ,
    bits: *mut u32,
    pub(super) width: i32,
    pub(super) height: i32,
}

impl Surface {
    pub(super) fn new(width: i32, height: i32) -> Option<Self> {
        if width <= 0 || height <= 0 {
            return None;
        }
        unsafe {
            let dc = CreateCompatibleDC(null_mut());
            if dc.is_null() {
                return None;
            }
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width,
                    biHeight: -height,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = null_mut();
            let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            if bitmap.is_null() {
                DeleteDC(dc);
                return None;
            }
            let previous = SelectObject(dc, bitmap);
            if previous.is_null() {
                DeleteObject(bitmap);
                DeleteDC(dc);
                return None;
            }
            Some(Self {
                dc,
                bitmap,
                previous,
                bits: bits.cast(),
                width,
                height,
            })
        }
    }

    pub(super) fn pixels(&mut self) -> &mut [u32] {
        unsafe {
            GdiFlush();
            std::slice::from_raw_parts_mut(self.bits, self.width as usize * self.height as usize)
        }
    }

    // Average the four samples directly. GDI halftone scaling can leave bright
    // fringes around blue labels on a pale hover background.
    pub(super) fn downsample(&mut self, canvas: &mut Surface) {
        let width = self.width as usize;
        debug_assert_eq!(
            (canvas.width, canvas.height),
            (2 * self.width, 2 * self.height)
        );
        let rows = canvas.pixels().chunks_exact(4 * width);
        for (output, rows) in self.pixels().chunks_exact_mut(width).zip(rows) {
            let (top, bottom) = rows.split_at(2 * width);
            for ((out, a), b) in output
                .iter_mut()
                .zip(top.chunks_exact(2))
                .zip(bottom.chunks_exact(2))
            {
                let average = |shift: u32| {
                    let c = |p: u32| (p >> shift) & 255;
                    (c(a[0]) + c(a[1]) + c(b[0]) + c(b[1]) + 2) / 4
                };
                *out = average(16) << 16 | average(8) << 8 | average(0);
            }
        }
    }

    // GDI draws text on opaque white. The outer ring instead needs premultiplied
    // alpha so the desktop compositor can blend it over any background.
    pub(super) fn finish_card(&mut self, inset: i32, scale: f32) {
        let (w, h) = (self.width, self.height);
        let radius = 13.0 * scale;
        let half_width = w as f32 / 2.0;
        let half_height = h as f32 / 2.0;
        let flat_x = half_width - inset as f32 - radius;
        let flat_y = half_height - inset as f32 - radius;
        let distance =
            |dx: f32, dy: f32| dx.max(0.0).hypot(dy.max(0.0)) + dx.max(dy).min(0.0) - radius;
        for (y, row) in self.pixels().chunks_exact_mut(w as usize).enumerate() {
            let cy = y as f32 + 0.5 - half_height;
            let dy = cy.abs() - flat_y;
            for (x, pixel) in row.iter_mut().enumerate() {
                let dx = (x as f32 + 0.5 - half_width).abs() - flat_x;
                if dx.max(dy) <= 0.0 {
                    *pixel |= 0xff00_0000;
                    continue;
                }
                let d = distance(dx, dy);
                let fill = (0.5 - d - scale).clamp(0.0, 1.0);
                if fill == 1.0 {
                    *pixel |= 0xff00_0000;
                    continue;
                }
                let edge = (0.5 - d).clamp(0.0, 1.0);
                let shadow_d = distance(dx, (cy - 3.0 * scale).abs() - flat_y);
                let t = (0.5 - shadow_d / (18.0 * scale)).clamp(0.0, 1.0);
                let shadow = t * t * (3.0 - 2.0 * t) * (33.0 / 255.0) * (1.0 - edge);
                let border = edge - fill;
                let channel =
                    |rim, shade| (fill * 255.0 + border * rim + shadow * shade + 0.5) as u32;
                let alpha = ((edge + shadow) * 255.0 + 0.5) as u32;
                *pixel = alpha << 24
                    | channel(225.0, 34.0) << 16
                    | channel(234.0, 58.0) << 8
                    | channel(246.0, 89.0);
            }
        }
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.previous);
            DeleteObject(self.bitmap);
            DeleteDC(self.dc);
        }
    }
}
