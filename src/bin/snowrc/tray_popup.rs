use super::*;
#[path = "tray_surface.rs"]
mod surface;
use surface::Surface;
use windows_sys::Win32::{
    Foundation::{ERROR_CLASS_ALREADY_EXISTS, GetLastError, SIZE},
    System::LibraryLoader::GetModuleHandleW,
    UI::Input::KeyboardAndMouse::*,
};

pub(super) const CLASS: *const u16 = w!("SnowRC.TrayPopup");
const INSET: i32 = 10;
const WIDTH: i32 = 244 + 2 * INSET;
const ROWS_TOP: i32 = INSET + 60;
const ROW_HEIGHT: i32 = 36;
const ROW_STEP: i32 = 39;
const FOOTER_TOP: i32 = ROWS_TOP + ROW_STEP * ITEMS.len() as i32 + 17;
const HEIGHT: i32 = FOOTER_TOP + 34 + INSET;

pub(super) fn register_class() -> bool {
    unsafe {
        let class = WNDCLASSW {
            lpfnWndProc: Some(DefWindowProcW),
            hInstance: GetModuleHandleW(null()),
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassW(&class) != 0 || GetLastError() == ERROR_CLASS_ALREADY_EXISTS
    }
}

fn position(
    point: POINT,
    work: RECT,
    width: i32,
    height: i32,
    gap: i32,
    overflow: Option<RECT>,
) -> POINT {
    let clamp = |x: i32, y: i32| POINT {
        x: x.clamp(work.left, (work.right - width).max(work.left)),
        y: y.clamp(work.top, (work.bottom - height).max(work.top)),
    };
    let preferred = clamp(point.x - width + gap, point.y - height - gap);
    if let Some(r) = overflow {
        for place in [
            preferred,
            clamp(r.left - width - gap, preferred.y),
            clamp(preferred.x, r.top - height - gap),
            clamp(r.right + gap, preferred.y),
            clamp(preferred.x, r.bottom + gap),
        ] {
            if place.x + width <= r.left - gap
                || place.x >= r.right + gap
                || place.y + height <= r.top - gap
                || place.y >= r.bottom + gap
            {
                return place;
            }
        }
    }
    preferred
}

fn overflow_at(point: POINT) -> Option<RECT> {
    for class in [
        w!("NotifyIconOverflowWindow"),
        w!("TopLevelWindowForOverflowXamlIsland"),
    ] {
        let mut hwnd = null_mut();
        loop {
            unsafe {
                hwnd = FindWindowExW(null_mut(), hwnd, class, null());
                if hwnd.is_null() {
                    break;
                }
                let mut bounds = RECT::default();
                if IsWindowVisible(hwnd) != 0
                    && GetWindowRect(hwnd, &mut bounds) != 0
                    && PtInRect(&bounds, point) != 0
                {
                    return Some(bounds);
                }
            }
        }
    }
    None
}

impl Owner {
    pub(super) fn create_buttons(&self, hwnd: HWND) -> bool {
        for (i, (_, label)) in ITEMS.iter().enumerate() {
            let id = HEADER + 1 + i as u32;
            let name: Vec<_> = label.encode_utf16().chain(Some(0)).collect();
            unsafe {
                let button = CreateWindowExW(
                    0,
                    w!("BUTTON"),
                    name.as_ptr(),
                    WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_OWNERDRAW as u32,
                    0,
                    0,
                    0,
                    0,
                    hwnd,
                    id as usize as HMENU,
                    GetModuleHandleW(null()),
                    null(),
                );
                if button.is_null()
                    || SetWindowSubclass(
                        button,
                        Some(row_proc),
                        id as usize,
                        self as *const Self as usize,
                    ) == 0
                {
                    return false;
                }
            }
        }
        true
    }

    pub(super) fn menu(&self, hwnd: HWND, point: POINT) {
        unsafe {
            let monitor = MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST);
            let mut info = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetMonitorInfoW(monitor, &mut info) == 0 {
                return;
            }
            let work = info.rcWork;
            let (mut dpi, mut dy) = (96, 96);
            GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut dy);
            let fit =
                ((work.right - work.left) * 96 / WIDTH).min((work.bottom - work.top) * 96 / HEIGHT);
            self.dpi.set(dpi.max(96).min(fit.max(1) as u32));
            let (width, height) = (self.px(WIDTH), self.px(HEIGHT));
            let pos = position(point, work, width, height, self.px(7), overflow_at(point));
            for i in 0..ITEMS.len() {
                let btn = GetDlgItem(hwnd, HEADER as i32 + 1 + i as i32);
                let r = self.row_rect(width, i);
                MoveWindow(btn, r.left, r.top, r.right - r.left, r.bottom - r.top, 0);
            }
            self.hover.set(None);
            SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                pos.x,
                pos.y,
                width,
                height,
                SWP_NOACTIVATE,
            );
            if !self.present(hwnd) {
                self.dispatch(Action::Open);
                return;
            }
            ShowWindow(hwnd, SW_SHOW);
            SetForegroundWindow(hwnd);
            SetFocus(GetDlgItem(hwnd, HEADER as i32 + 1));
        }
    }

    fn row_rect(&self, width: i32, index: usize) -> RECT {
        let top = self.px(ROWS_TOP + ROW_STEP * index as i32);
        RECT {
            left: self.px(INSET + 10),
            right: width - self.px(INSET + 10),
            top,
            bottom: top + self.px(ROW_HEIGHT),
        }
    }

    fn render(&self, hwnd: HWND) -> Option<Surface> {
        unsafe {
            let mut r = RECT::default();
            GetClientRect(hwnd, &mut r);
            let mut output = Surface::new(r.right, r.bottom)?;
            // Rasterize at 2x so small CJK labels, outlines and rounded highlights
            // have consistent coverage on fractional-DPI monitors as well.
            let mut canvas = Surface::new(r.right * 2, r.bottom * 2)?;
            let dc = canvas.dc;
            SetMapMode(dc, MM_ANISOTROPIC);
            SetWindowExtEx(dc, 1, 1, null_mut());
            SetViewportExtEx(dc, 2, 2, null_mut());
            FillRect(dc, &r, GetStockObject(WHITE_BRUSH));
            let header = RECT {
                left: self.px(INSET + 10),
                top: self.px(INSET + 7),
                right: r.right - self.px(INSET + 10),
                bottom: self.px(INSET + 56),
            };
            self.draw_part(dc, header, HEADER, false);
            let focused = GetDlgCtrlID(GetFocus()) as u32;
            let active = self.hover.get().unwrap_or(if entry(focused).is_some() {
                focused
            } else {
                HEADER + 1
            });
            for i in 0..ITEMS.len() {
                let id = HEADER + 1 + i as u32;
                self.draw_part(dc, self.row_rect(r.right, i), id, id == active);
            }
            let footer = RECT {
                top: self.px(FOOTER_TOP),
                bottom: r.bottom - self.px(INSET + 2),
                ..header
            };
            self.draw_part(dc, footer, FOOTER, false);
            output.downsample(&mut canvas);
            output.finish_card(self.px(INSET), self.dpi.get() as f32 / 96.0);
            Some(output)
        }
    }

    fn present(&self, hwnd: HWND) -> bool {
        let Some(frame) = self.render(hwnd) else {
            return false;
        };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
            BlendFlags: 0,
        };
        let size = SIZE {
            cx: frame.width,
            cy: frame.height,
        };
        unsafe {
            UpdateLayeredWindow(
                hwnd,
                null_mut(),
                null(),
                &size,
                frame.dc,
                &POINT::default(),
                0,
                &blend,
                ULW_ALPHA,
            ) != 0
        }
    }

    pub(super) fn paint(&self, hwnd: HWND) {
        unsafe {
            let mut ps = PAINTSTRUCT::default();
            BeginPaint(hwnd, &mut ps);
            EndPaint(hwnd, &ps);
            if IsWindowVisible(hwnd) != 0 {
                self.present(hwnd);
            }
        }
    }

    pub(super) fn print_client(&self, hwnd: HWND, dc: HDC) {
        if let Some(frame) = self.render(hwnd) {
            unsafe {
                BitBlt(dc, 0, 0, frame.width, frame.height, frame.dc, 0, 0, SRCCOPY);
            }
        }
    }

    fn hover_row(&self, parent: HWND, row: Option<u32>) {
        let old = self.hover.replace(row);
        if old != row {
            unsafe {
                InvalidateRect(parent, null(), 0);
            }
        }
    }
}

unsafe extern "system" fn row_proc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    id: usize,
    data: usize,
) -> LRESULT {
    let owner = unsafe { &*(data as *const Owner) };
    unsafe {
        let parent = GetParent(hwnd);
        match msg {
            WM_MOUSEMOVE if owner.hover.get() != Some(id as u32) => {
                owner.hover_row(parent, Some(id as u32));
                let mut track = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                TrackMouseEvent(&mut track);
            }
            WM_MOUSELEAVE if owner.hover.get() == Some(id as u32) => owner.hover_row(parent, None),
            WM_SETFOCUS | WM_KILLFOCUS => {
                InvalidateRect(parent, null(), 0);
            }
            WM_KEYDOWN => {
                let key = wp as u16;
                let first = HEADER as i32 + 1;
                let len = ITEMS.len() as i32;
                let index = id as i32 - first;
                let next = match key {
                    VK_HOME => 0,
                    VK_END => len - 1,
                    VK_UP => (index - 1).rem_euclid(len),
                    VK_DOWN => (index + 1) % len,
                    VK_TAB => (index
                        + if GetKeyState(VK_SHIFT as i32) < 0 {
                            -1
                        } else {
                            1
                        })
                    .rem_euclid(len),
                    VK_RETURN => {
                        SendMessageW(hwnd, BM_CLICK, 0, 0);
                        return 0;
                    }
                    VK_ESCAPE => {
                        ShowWindow(parent, SW_HIDE);
                        Shell_NotifyIconW(NIM_SETFOCUS, &owner.data(parent));
                        return 0;
                    }
                    _ => return DefSubclassProc(hwnd, msg, wp, lp),
                };
                owner.hover_row(parent, None);
                SetFocus(GetDlgItem(parent, first + next));
                return 0;
            }
            WM_NCDESTROY => {
                RemoveWindowSubclass(hwnd, Some(row_proc), id);
            }
            _ => {}
        }
        DefSubclassProc(hwnd, msg, wp, lp)
    }
}

impl Owner {
    pub(super) fn draw_part(&self, dc: HDC, r: RECT, id: u32, active: bool) {
        let px = |v| self.px(v);
        let rect = |x, y, right, bottom| RECT {
            left: r.left + px(x),
            top: r.top + px(y),
            right: r.right - px(right),
            bottom: r.bottom - px(bottom),
        };
        let ink = 0x004d3829;
        let muted = 0x00a98d78;
        let secondary = 0x00af9982;
        let accent = 0x00ed7733;
        unsafe {
            let saved = SaveDC(dc);
            FillRect(dc, &r, GetStockObject(WHITE_BRUSH));
            SetBkMode(dc, TRANSPARENT as i32);
            SelectObject(dc, GetStockObject(DC_BRUSH));
            SelectObject(dc, GetStockObject(NULL_PEN));
            let label =
                |value: &str, bounds: RECT, font: *const u16, size, weight, color, align| {
                    let hfont = CreateFontW(
                        -px(size),
                        0,
                        0,
                        0,
                        weight,
                        0,
                        0,
                        0,
                        DEFAULT_CHARSET as u32,
                        0,
                        0,
                        ANTIALIASED_QUALITY as u32,
                        0,
                        font,
                    );
                    let old = SelectObject(dc, hfont);
                    SetTextColor(dc, color);
                    let wide: Vec<_> = value.encode_utf16().collect();
                    let mut bounds = bounds;
                    DrawTextW(
                        dc,
                        wide.as_ptr(),
                        wide.len() as i32,
                        &mut bounds,
                        align | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                    );
                    SelectObject(dc, old);
                    DeleteObject(hfont);
                };
            let font = w!("Microsoft YaHei UI");
            match id {
                HEADER => {
                    DrawIconEx(
                        dc,
                        r.left + px(4),
                        r.top + px(6),
                        self.icon,
                        px(30),
                        px(30),
                        0,
                        null_mut(),
                        DI_NORMAL,
                    );
                    label(
                        "SnowRC",
                        rect(43, 2, 46, 22),
                        w!("Segoe UI"),
                        14,
                        700,
                        ink,
                        DT_LEFT,
                    );
                    label(
                        "远程协助",
                        rect(43, 25, 8, 4),
                        font,
                        10,
                        400,
                        secondary,
                        DT_LEFT,
                    );
                    label(
                        concat!("v", env!("CARGO_PKG_VERSION")),
                        rect(0, 2, 4, 22),
                        w!("Segoe UI"),
                        10,
                        400,
                        secondary,
                        DT_RIGHT,
                    );
                }
                FOOTER => {
                    let status = *self.status.lock().unwrap_or_else(|e| e.into_inner());
                    SetDCBrushColor(dc, 0x00f7f1ed);
                    FillRect(
                        dc,
                        &RECT {
                            left: r.left,
                            right: r.right,
                            top: r.top + px(2),
                            bottom: r.top + px(3),
                        },
                        GetStockObject(DC_BRUSH),
                    );
                    SetDCBrushColor(
                        dc,
                        match status.service {
                            State::Connected | State::Reachable => 0x009cb67a,
                            State::Failed => 0x006d73d4,
                            State::Checking => muted,
                        },
                    );
                    Ellipse(
                        dc,
                        r.left + px(4),
                        r.top + px(17),
                        r.left + px(9),
                        r.top + px(22),
                    );
                    label(
                        &status.footer(),
                        rect(15, 4, 4, 0),
                        font,
                        10,
                        400,
                        secondary,
                        DT_LEFT,
                    );
                }
                id => {
                    if let Some(&(action, title)) = entry(id) {
                        let exit = action == Action::Exit;
                        let color = if active && exit {
                            0x00787bbc
                        } else if active {
                            accent
                        } else {
                            muted
                        };
                        if active {
                            SetDCBrushColor(dc, if exit { 0x00f3f4ff } else { 0x00fff4ed });
                            let row = r;
                            RoundRect(dc, row.left, row.top, row.right, row.bottom, px(14), px(14));
                        }
                        draw_icon(
                            dc,
                            action,
                            r.left + px(11),
                            (r.top + r.bottom - px(17)) / 2,
                            px(17),
                            color,
                        );
                        label(title, rect(39, 0, 10, 0), font, 12, 400, color, DT_LEFT);
                    }
                }
            }
            RestoreDC(dc, saved);
        }
    }
}

// Draw each action on the same 24-unit grid, with a rounded two-unit stroke.
fn draw_icon(dc: HDC, action: Action, x: i32, y: i32, size: i32, color: u32) {
    unsafe {
        let mut corners = [
            POINT { x, y },
            POINT {
                x: x + size,
                y: y + size,
            },
        ];
        LPtoDP(dc, corners.as_mut_ptr(), 2);
        let saved = SaveDC(dc);
        SetMapMode(dc, MM_TEXT);
        let unit = (corners[1].x - corners[0].x) as f32 / 24.0;
        let point = |x: f32, y: f32| POINT {
            x: corners[0].x + (x * unit).round() as i32,
            y: corners[0].y + (y * unit).round() as i32,
        };
        let brush = LOGBRUSH {
            lbStyle: BS_SOLID,
            lbColor: color,
            lbHatch: 0,
        };
        let pen = ExtCreatePen(
            PS_GEOMETRIC as u32,
            (2.0 * unit).round().max(1.0) as u32,
            &brush,
            0,
            null(),
        );
        SelectObject(dc, pen);
        SelectObject(dc, GetStockObject(NULL_BRUSH));
        let line = |pts: &[(f32, f32)]| {
            let path: Vec<_> = pts.iter().map(|&(x, y)| point(x, y)).collect();
            Polyline(dc, path.as_ptr(), path.len() as i32);
        };
        match action {
            Action::Open => {
                line(&[(6., 18.), (18., 6.)]);
                line(&[(7., 6.), (18., 6.), (18., 17.)]);
            }
            Action::Settings => {
                let gear: Vec<_> = (0..=32)
                    .map(|i| {
                        let angle = (i as f32 - 0.5) * std::f32::consts::TAU / 32.0;
                        let radius = if i % 4 < 2 { 10.0 } else { 7.6 };
                        (12. + angle.cos() * radius, 12. + angle.sin() * radius)
                    })
                    .collect();
                line(&gear);
                let (a, b) = (point(8.7, 8.7), point(15.3, 15.3));
                Ellipse(dc, a.x, a.y, b.x, b.y);
            }
            Action::Logs => {
                line(&[
                    (5., 21.),
                    (5., 3.),
                    (14., 3.),
                    (19., 8.),
                    (19., 21.),
                    (5., 21.),
                ]);
                line(&[(14., 3.), (14., 8.), (19., 8.)]);
                line(&[(8., 12.), (16., 12.)]);
                line(&[(8., 16.), (14., 16.)]);
            }
            Action::Lock => {
                let (a, b) = (point(3.5, 10.), point(20.5, 21.));
                RoundRect(
                    dc,
                    a.x,
                    a.y,
                    b.x,
                    b.y,
                    (4. * unit) as i32,
                    (4. * unit) as i32,
                );
                line(&[
                    (7., 10.),
                    (7., 7.),
                    (7.5, 5.),
                    (9., 3.),
                    (12., 2.),
                    (15., 3.),
                    (16.5, 5.),
                    (17., 7.),
                    (17., 10.),
                ]);
            }
            Action::Exit => {
                line(&[
                    (10., 3.),
                    (4., 3.),
                    (3., 4.),
                    (3., 20.),
                    (4., 21.),
                    (10., 21.),
                ]);
                line(&[(9., 12.), (21., 12.), (16., 7.)]);
                line(&[(21., 12.), (16., 17.)]);
            }
        }
        RestoreDC(dc, saved);
        DeleteObject(pen);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn placement_respects_scaled_work_areas_and_overflow_panels() {
        for (left, top, scale) in [(0, 0, 1), (-2560, -400, 2), (1920, 120, 3)] {
            let work = RECT {
                left,
                top,
                right: left + 1280 * scale,
                bottom: top + 900 * scale,
            };
            for x in [work.left, work.right - 180 * scale] {
                for y in [work.top, work.bottom - 160 * scale] {
                    let overflow = RECT {
                        left: x,
                        top: y,
                        right: x + 180 * scale,
                        bottom: y + 160 * scale,
                    };
                    let pos = position(
                        POINT {
                            x: x + 20 * scale,
                            y: y + 20 * scale,
                        },
                        work,
                        WIDTH * scale,
                        HEIGHT * scale,
                        7 * scale,
                        Some(overflow),
                    );
                    assert!(pos.x >= work.left && pos.x + WIDTH * scale <= work.right);
                    assert!(pos.y >= work.top && pos.y + HEIGHT * scale <= work.bottom);
                    assert!(
                        pos.x + WIDTH * scale <= overflow.left
                            || pos.x >= overflow.right
                            || pos.y + HEIGHT * scale <= overflow.top
                            || pos.y >= overflow.bottom
                    );
                }
            }
        }
    }

    #[test]
    #[ignore = "temporarily opens the Windows 10 Explorer notification overflow"]
    fn popup_opened_from_explorer_overflow_is_reachable_on_every_row() {
        unsafe {
            SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let taskbar = FindWindowW(w!("Shell_TrayWnd"), null());
            let notify = FindWindowExW(taskbar, null_mut(), w!("TrayNotifyWnd"), null());
            assert!(!taskbar.is_null() && !notify.is_null());
            let chevron = GetDlgItem(notify, 1502);
            assert!(!chevron.is_null(), "hidden-icons button unavailable");
            let root = CreateWindowExW(
                WS_EX_TOOLWINDOW,
                w!("STATIC"),
                w!("SnowRC QA"),
                WS_POPUP,
                0,
                0,
                1,
                1,
                null_mut(),
                null_mut(),
                null_mut(),
                null(),
            );
            assert!(!root.is_null());
            let tray = Tray::start(root as usize).unwrap();
            tray.update(false, State::Connected);
            let hwnd = tray.owner as HWND;
            let flyout = || FindWindowW(w!("NotifyIconOverflowWindow"), null());
            let initially_open = IsWindowVisible(flyout()) != 0;
            if !initially_open {
                PostMessageW(chevron, BM_CLICK, 0, 0);
            }
            let deadline = Instant::now() + Duration::from_secs(3);
            let bounds = loop {
                let mut r = RECT::default();
                if IsWindowVisible(flyout()) != 0
                    && GetWindowRect(flyout(), &mut r) != 0
                    && r.right > r.left
                {
                    break r;
                }
                assert!(Instant::now() < deadline, "Explorer overflow did not open");
                std::thread::sleep(Duration::from_millis(20));
            };
            let x = (bounds.left + bounds.right) / 2;
            let y = (bounds.top + bounds.bottom) / 2;
            let coords = (x as u16 as usize) | ((y as u16 as usize) << 16);
            SendMessageW(hwnd, NOTIFY, coords, (1 << 16) | WM_CONTEXTMENU as isize);
            assert_ne!(IsWindowVisible(hwnd), 0);
            let mut menu = RECT::default();
            GetWindowRect(hwnd, &mut menu);
            assert!(
                menu.right <= bounds.left
                    || menu.left >= bounds.right
                    || menu.bottom <= bounds.top
                    || menu.top >= bounds.bottom
            );
            for i in 0..ITEMS.len() {
                let button = GetDlgItem(hwnd, HEADER as i32 + 1 + i as i32);
                let mut row = RECT::default();
                assert_ne!(GetWindowRect(button, &mut row), 0);
                let middle = POINT {
                    x: (row.left + row.right) / 2,
                    y: (row.top + row.bottom) / 2,
                };
                assert_eq!(WindowFromPoint(middle), button, "row {i} is obscured");
            }
            let (w, h) = (menu.right - menu.left, menu.bottom - menu.top);
            let mut snapshot = Surface::new(w, h).unwrap();
            SendMessageW(
                hwnd,
                WM_PRINTCLIENT,
                snapshot.dc as usize,
                PRF_CLIENT as isize,
            );
            let pixels = snapshot.pixels();
            assert_eq!(pixels[0], 0, "window corner must be transparent");
            let center = (w / 2) as usize;
            assert!(pixels[center + (h as usize / 2) * w as usize] >> 24 == 255);
            assert!(
                pixels
                    .chunks_exact(w as usize)
                    .rev()
                    .take((h / 30) as usize)
                    .any(|row| (1..255).contains(&(row[center] >> 24))),
                "missing soft shadow"
            );
            if let Some(path) = std::env::var_os("SNOWRC_TRAY_PREVIEW") {
                // Export the actual composed popup without capturing any desktop pixels.
                let image = image::RgbaImage::from_fn(w as u32, h as u32, |x, y| {
                    let color = pixels[y as usize * w as usize + x as usize];
                    let alpha = color >> 24;
                    let channel = |shift: u32| {
                        ((((color >> shift) & 255) * 255) / alpha.max(1)).min(255) as u8
                    };
                    image::Rgba([channel(16), channel(8), channel(0), alpha as u8])
                });
                image.save(path).unwrap();
            }
            SendMessageW(GetDlgItem(hwnd, HEADER as i32 + 2), BM_CLICK, 0, 0);
            assert!(matches!(tray.action(), Some(Action::Settings)));
            assert_eq!(IsWindowVisible(hwnd), 0);
            SendMessageW(hwnd, NOTIFY, coords, (1 << 16) | WM_CONTEXTMENU as isize);
            ShowWindow(root, SW_SHOW);
            SetForegroundWindow(root);
            let until = Instant::now() + Duration::from_secs(2);
            while IsWindowVisible(hwnd) != 0 && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(10));
            }
            assert_eq!(
                IsWindowVisible(hwnd),
                0,
                "menu stayed open after losing focus"
            );
            drop(tray);
            DestroyWindow(root);
            if (IsWindowVisible(flyout()) != 0) != initially_open {
                PostMessageW(chevron, BM_CLICK, 0, 0);
            }
        }
    }
}
