//! Windows Media Foundation capture. COM objects never leave the capture thread.
//! Device enumeration never activates a camera; capture starts only after local consent.
use super::*;
use ::windows::{
    Win32::{
        Media::{
            KernelStreaming::{
                IKsControl, KSIDENTIFIER, KSIDENTIFIER_0, KSIDENTIFIER_0_0,
                KSPROPERTY_CAMERACONTROL_EXTENDED_BACKGROUNDSEGMENTATION,
                KSPROPERTY_CAMERACONTROL_EXTENDED_DIGITALWINDOW,
                KSPROPERTY_CAMERACONTROL_EXTENDED_EYEGAZECORRECTION, KSPROPERTY_TYPE_GET,
                KSPROPERTY_TYPE_SET,
            },
            MediaFoundation::*,
        },
        System::Com::*,
    },
    core::{GUID, HRESULT, Interface, Ref, implement},
};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc as sync,
};

pub const MAX_PIXELS: u64 = 7680 * 4320;
pub const MAX_FRAME: usize = 32 * 1024 * 1024;
pub const MAX_SIDE: u32 = 8192;

#[derive(Clone, Debug)]
pub struct DeviceInfo {
    pub name: String,
    pub id: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mode {
    pub width: u32,
    pub height: u32,
    pub fps_num: u32,
    pub fps_den: u32,
}

impl Mode {
    pub fn frame_rate(self) -> Option<f64> {
        (self.fps_num > 0 && self.fps_den > 0)
            .then(|| f64::from(self.fps_num) / f64::from(self.fps_den))
    }
    pub fn valid(self) -> bool {
        self.width > 0
            && self.height > 0
            && self.width <= MAX_SIDE
            && self.height <= MAX_SIDE
            && u64::from(self.width) * u64::from(self.height) <= MAX_PIXELS
    }
    fn rank(self) -> (u64, u64) {
        (
            u64::from(self.width) * u64::from(self.height),
            u64::from(self.fps_num) * 1000 / u64::from(self.fps_den.max(1)),
        )
    }
}

/// Pixel formats passed through from the camera without the Media Foundation
/// video-processing chain. YUV formats are converted here so the source reader
/// never has to insert its converter MFT.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PixelKind {
    Rgb24,
    Rgb32,
    Nv12,
    Yuy2,
    Uyvy,
    Mjpeg,
}

impl PixelKind {
    fn from_subtype(subtype: GUID) -> Option<Self> {
        if subtype == MFVideoFormat_RGB24 {
            Some(Self::Rgb24)
        } else if subtype == MFVideoFormat_RGB32 || subtype == MFVideoFormat_ARGB32 {
            Some(Self::Rgb32)
        } else if subtype == MFVideoFormat_NV12 {
            Some(Self::Nv12)
        } else if subtype == MFVideoFormat_YUY2 {
            Some(Self::Yuy2)
        } else if subtype == MFVideoFormat_UYVY {
            Some(Self::Uyvy)
        } else if subtype == MFVideoFormat_MJPG {
            Some(Self::Mjpeg)
        } else {
            None
        }
    }
    fn rank(self) -> u8 {
        match self {
            Self::Rgb24 => 0,
            Self::Rgb32 => 1,
            Self::Nv12 => 2,
            Self::Yuy2 => 3,
            Self::Uyvy => 4,
            Self::Mjpeg => 5,
        }
    }
    fn is_yuv(self) -> bool {
        matches!(self, Self::Nv12 | Self::Yuy2 | Self::Uyvy)
    }
    /// Packed/planar YUV formats work on 2x2 or 2x1 sample groups. RGB and
    /// MJPEG are byte-addressable per pixel.
    fn needs_even(self) -> bool {
        matches!(self, Self::Nv12 | Self::Yuy2 | Self::Uyvy)
    }
    fn row_bytes(self, width: u32) -> usize {
        match self {
            Self::Rgb24 => width as usize * 3,
            Self::Rgb32 => width as usize * 4,
            Self::Nv12 => width as usize,
            Self::Yuy2 | Self::Uyvy => width as usize * 2,
            Self::Mjpeg => 0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum YuvMatrix {
    Bt601,
    Bt709,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Layout {
    mode: Mode,
    kind: PixelKind,
    stride: i32,
    matrix: YuvMatrix,
    full_range: bool,
}

fn default_stride(kind: PixelKind, width: u32) -> Result<i32> {
    let stride = match kind {
        PixelKind::Rgb24 => width as usize * 3,
        PixelKind::Rgb32 => width as usize * 4,
        PixelKind::Nv12 => width as usize,
        PixelKind::Yuy2 | PixelKind::Uyvy => width as usize * 2,
        PixelKind::Mjpeg => 0,
    };
    i32::try_from(stride).context("摄像头行宽异常")
}

fn layout(media: &IMFMediaType) -> Result<Layout> {
    let mode = mode(media)?;
    ensure!(mode.valid(), "摄像头输出分辨率无效");
    unsafe {
        let subtype = media.GetGUID(&MF_MT_SUBTYPE)?;
        let kind = PixelKind::from_subtype(subtype).context("摄像头输出格式不受支持")?;
        ensure!(
            !kind.needs_even()
                || (mode.width.is_multiple_of(2) && mode.height.is_multiple_of(2)),
            "摄像头输出尺寸与像素格式不匹配"
        );
        let stride = match media.GetUINT32(&MF_MT_DEFAULT_STRIDE) {
            Ok(value) => value as i32,
            Err(_) => default_stride(kind, mode.width)?,
        };
        let row = kind.row_bytes(mode.width);
        ensure!(
            kind == PixelKind::Mjpeg || stride.unsigned_abs() as usize >= row,
            "摄像头行宽异常"
        );
        ensure!(
            !kind.is_yuv() || stride > 0,
            "摄像头 YUV 步幅异常"
        );
        let matrix = if kind.is_yuv()
            && media
                .GetUINT32(&MF_MT_YUV_MATRIX)
                .is_ok_and(|value| value == MFVideoTransferMatrix_BT709.0 as u32)
        {
            YuvMatrix::Bt709
        } else {
            YuvMatrix::Bt601
        };
        let full_range = kind.is_yuv()
            && media
                .GetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE)
                .is_ok_and(|value| value == MFNominalRange_0_255.0 as u32);
        Ok(Layout {
            mode,
            kind,
            stride,
            matrix,
            full_range,
        })
    }
}

/// Disable Windows camera effects before the stream starts. Windows applies
/// the user's Camera Settings defaults when streaming begins unless the app
/// has already written the corresponding KS properties.
fn leave_camera_effects_off(source: &IMFMediaSource) {
    if let Ok(service) = source.cast::<IMFGetService>()
        && let Ok(controller) =
            unsafe { service.GetService::<IMFExtendedCameraController>(&GUID::zeroed()) }
    {
        for id in [
            KSPROPERTY_CAMERACONTROL_EXTENDED_BACKGROUNDSEGMENTATION.0,
            KSPROPERTY_CAMERACONTROL_EXTENDED_EYEGAZECORRECTION.0,
            KSPROPERTY_CAMERACONTROL_EXTENDED_DIGITALWINDOW.0,
        ] {
            if let Ok(control) = unsafe {
                controller.GetExtendedCameraControl(MF_CAPTURE_ENGINE_MEDIASOURCE.0, id as u32)
            } {
                // OFF for background blur / eye contact; MANUAL for the
                // digital-window automatic framing control (both flags are 0).
                unsafe {
                    let _ = control.SetFlags(0);
                    let _ = control.CommitSettings();
                }
            }
        }
    }
    // Windows Studio Effects v2/v3 custom controls: portrait light (stage
    // light) and creative filters. These are not part of the extended
    // camera-control property set.
    const WSE_PROPERTY_SET: GUID = GUID::from_u128(0x1666d655_21a6_4982_9728_52c39e869f90);
    const WSE_STAGE_LIGHT: u32 = 1;
    const WSE_CREATIVE_FILTER: u32 = 2;
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct ExtendedHeader {
        version: u32,
        pin_id: u32,
        size: u32,
        result: u32,
        flags: u64,
        capability: u64,
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct ExtendedValue {
        header: ExtendedHeader,
        value: u64,
    }
    fn identifier(control: u32, flags: u32) -> KSIDENTIFIER {
        KSIDENTIFIER {
            Anonymous: KSIDENTIFIER_0 {
                Anonymous: KSIDENTIFIER_0_0 {
                    Set: WSE_PROPERTY_SET,
                    Id: control,
                    Flags: flags,
                },
            },
        }
    }
    let Ok(control) = source.cast::<IKsControl>() else {
        return;
    };
    for id in [WSE_STAGE_LIGHT, WSE_CREATIVE_FILTER] {
        let mut payload = ExtendedValue {
            header: ExtendedHeader {
                version: 1,
                pin_id: u32::MAX,
                size: std::mem::size_of::<ExtendedValue>() as u32,
                result: 0,
                flags: 0,
                capability: 0,
            },
            value: 0,
        };
        let mut returned = 0u32;
        let get = identifier(id, KSPROPERTY_TYPE_GET);
        let queried = unsafe {
            control.KsProperty(
                &get,
                std::mem::size_of::<KSIDENTIFIER>() as u32,
                (&mut payload as *mut ExtendedValue).cast(),
                std::mem::size_of::<ExtendedValue>() as u32,
                &mut returned,
            )
        };
        if queried.is_err() || payload.header.capability == 0 {
            continue;
        }
        payload.header.flags = 0;
        payload.header.result = 0;
        payload.header.capability = 0;
        let set = identifier(id, KSPROPERTY_TYPE_SET);
        unsafe {
            let _ = control.KsProperty(
                &set,
                std::mem::size_of::<KSIDENTIFIER>() as u32,
                (&mut payload as *mut ExtendedValue).cast(),
                std::mem::size_of::<ExtendedValue>() as u32,
                &mut returned,
            );
        }
    }
}

struct YuvTables {
    luma: [i32; 256],
    cr_r: [i32; 256],
    cb_g: [i32; 256],
    cr_g: [i32; 256],
    cb_b: [i32; 256],
}

impl YuvTables {
    fn new(matrix: YuvMatrix, full_range: bool) -> Self {
        let (y_scale, y_offset) = if full_range {
            (65536i64, 0i64)
        } else {
            (76309i64, 16i64)
        };
        let (r_cr, g_cb, g_cr, b_cb): (i64, i64, i64, i64) = match (matrix, full_range) {
            (YuvMatrix::Bt601, false) => (104595, 25625, 53281, 132252),
            (YuvMatrix::Bt709, false) => (117489, 13959, 34931, 138412),
            (YuvMatrix::Bt601, true) => (91882, 22554, 46802, 116130),
            (YuvMatrix::Bt709, true) => (103206, 12275, 30677, 121607),
        };
        let mut tables = Self {
            luma: [0; 256],
            cr_r: [0; 256],
            cb_g: [0; 256],
            cr_g: [0; 256],
            cb_b: [0; 256],
        };
        for value in 0..256usize {
            let luma = value as i64;
            let chroma = value as i64 - 128;
            tables.luma[value] = (((luma - y_offset) * y_scale + 32768) >> 16) as i32;
            tables.cr_r[value] = ((chroma * r_cr + 32768) >> 16) as i32;
            tables.cb_g[value] = ((chroma * g_cb + 32768) >> 16) as i32;
            tables.cr_g[value] = ((chroma * g_cr + 32768) >> 16) as i32;
            tables.cb_b[value] = ((chroma * b_cb + 32768) >> 16) as i32;
        }
        tables
    }
    #[inline]
    fn pixel(&self, luma: u8, cb: u8, cr: u8) -> [u8; 3] {
        let y = self.luma[luma as usize];
        [
            (y + self.cr_r[cr as usize]).clamp(0, 255) as u8,
            (y - self.cb_g[cb as usize] - self.cr_g[cr as usize]).clamp(0, 255) as u8,
            (y + self.cb_b[cb as usize]).clamp(0, 255) as u8,
        ]
    }
}

fn memory_row(
    bytes: &[u8],
    pitch: usize,
    bottom_up: bool,
    height: usize,
    y: usize,
    row: usize,
) -> Result<&[u8]> {
    let index = if bottom_up { height - 1 - y } else { y };
    let start = index.checked_mul(pitch).context("摄像头帧越界")?;
    let end = start.checked_add(row).context("摄像头帧越界")?;
    bytes.get(start..end).context("摄像头帧越界")
}

fn convert_rgb(bytes: &[u8], pitch: usize, bottom_up: bool, layout: Layout) -> Result<Vec<u8>> {
    let width = layout.mode.width as usize;
    let height = layout.mode.height as usize;
    let bpp = if layout.kind == PixelKind::Rgb24 { 3 } else { 4 };
    let row = layout.kind.row_bytes(layout.mode.width);
    ensure!(pitch >= row, "摄像头行宽异常");
    let mut rgb = Vec::with_capacity(width * height * 3);
    for y in 0..height {
        let line = memory_row(bytes, pitch, bottom_up, height, y, row)?;
        for pixel in line.chunks_exact(bpp) {
            // RGB32/RGB24 are BGR(X) in memory.
            rgb.extend_from_slice(&[pixel[2], pixel[1], pixel[0]]);
        }
    }
    Ok(rgb)
}

fn convert_yuv422(
    bytes: &[u8],
    pitch: usize,
    bottom_up: bool,
    layout: Layout,
    uyvy: bool,
) -> Result<Vec<u8>> {
    let width = layout.mode.width as usize;
    let height = layout.mode.height as usize;
    let row = layout.kind.row_bytes(layout.mode.width);
    ensure!(
        width >= 2 && width.is_multiple_of(2),
        "摄像头输出尺寸与像素格式不匹配"
    );
    ensure!(pitch >= row, "摄像头行宽异常");
    let tables = YuvTables::new(layout.matrix, layout.full_range);
    let mut rgb = vec![0u8; width * height * 3];
    for y in 0..height {
        let line = memory_row(bytes, pitch, bottom_up, height, y, row)?;
        let output = &mut rgb[y * width * 3..(y + 1) * width * 3];
        for x in (0..width).step_by(2) {
            let macropixel = &line[x * 2..x * 2 + 4];
            let (luma0, cb, luma1, cr) = if uyvy {
                (macropixel[1], macropixel[0], macropixel[3], macropixel[2])
            } else {
                (macropixel[0], macropixel[1], macropixel[2], macropixel[3])
            };
            let first = tables.pixel(luma0, cb, cr);
            let second = tables.pixel(luma1, cb, cr);
            output[x * 3..x * 3 + 3].copy_from_slice(&first);
            output[x * 3 + 3..x * 3 + 6].copy_from_slice(&second);
        }
    }
    Ok(rgb)
}

fn convert_nv12(bytes: &[u8], pitch: usize, layout: Layout) -> Result<Vec<u8>> {
    let width = layout.mode.width as usize;
    let height = layout.mode.height as usize;
    ensure!(
        width >= 2 && width.is_multiple_of(2) && height.is_multiple_of(2),
        "摄像头输出尺寸与像素格式不匹配"
    );
    ensure!(pitch >= width, "摄像头行宽异常");
    let tables = YuvTables::new(layout.matrix, layout.full_range);
    let mut rgb = vec![0u8; width * height * 3];
    let chroma_base = pitch.checked_mul(height).context("摄像头帧越界")?;
    for y in 0..height {
        let luma_start = y * pitch;
        let luma_row = bytes
            .get(luma_start..luma_start + width)
            .context("摄像头帧越界")?;
        let chroma_start = chroma_base + (y / 2) * pitch;
        let chroma_row = bytes
            .get(chroma_start..chroma_start + width)
            .context("摄像头帧越界")?;
        let output = &mut rgb[y * width * 3..(y + 1) * width * 3];
        for x in (0..width).step_by(2) {
            let cb = chroma_row[x];
            let cr = chroma_row[x + 1];
            let first = tables.pixel(luma_row[x], cb, cr);
            let second = tables.pixel(luma_row[x + 1], cb, cr);
            output[x * 3..x * 3 + 3].copy_from_slice(&first);
            output[x * 3 + 3..x * 3 + 6].copy_from_slice(&second);
        }
    }
    Ok(rgb)
}

fn decode_mjpeg(bytes: &[u8], mode: Mode) -> Result<Vec<u8>> {
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    let mut reader = image::ImageReader::with_format(
        std::io::Cursor::new(bytes),
        image::ImageFormat::Jpeg,
    );
    reader.limits(limits);
    let image = reader.decode().context("摄像头 MJPEG 帧解码失败")?;
    ensure!(
        image.width() == mode.width && image.height() == mode.height,
        "摄像头 MJPEG 帧尺寸异常"
    );
    Ok(image.into_rgb8().into_raw())
}

fn convert_rows(bytes: &[u8], pitch: usize, bottom_up: bool, layout: Layout) -> Result<Vec<u8>> {
    match layout.kind {
        PixelKind::Rgb24 | PixelKind::Rgb32 => convert_rgb(bytes, pitch, bottom_up, layout),
        PixelKind::Yuy2 => convert_yuv422(bytes, pitch, bottom_up, layout, false),
        PixelKind::Uyvy => convert_yuv422(bytes, pitch, bottom_up, layout, true),
        PixelKind::Nv12 => {
            ensure!(!bottom_up, "摄像头 YUV 步幅异常");
            convert_nv12(bytes, pitch, layout)
        }
        PixelKind::Mjpeg => bail!("摄像头 MJPEG 帧需要单独解码"),
    }
}

fn convert_with_stride(bytes: &[u8], layout: Layout) -> Result<Vec<u8>> {
    let pitch = layout.stride.unsigned_abs() as usize;
    let height = layout.mode.height as usize;
    let rows = if layout.kind == PixelKind::Nv12 {
        height + height / 2
    } else {
        height
    };
    let row = layout.kind.row_bytes(layout.mode.width);
    ensure!(pitch >= row, "摄像头行宽异常");
    let span = pitch
        .checked_mul(rows - 1)
        .and_then(|value| value.checked_add(row))
        .context("摄像头帧缓冲区异常")?;
    ensure!(span <= bytes.len(), "摄像头帧缓冲区异常");
    convert_rows(bytes, pitch, layout.stride < 0, layout)
}

pub struct Encoded {
    pub h264: bool,
    pub source_us: u64,
    pub jpeg: Vec<u8>,
    pub mode: Mode,
    pub name: String,
}
struct Raw {
    rgb: Vec<u8>,
    mode: Mode,
}

fn encode_raw(raw: &Raw) -> Result<Vec<u8>> {
    ensure!(raw.mode.valid(), "摄像头分辨率异常");
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 100).encode(
        &raw.rgb,
        raw.mode.width,
        raw.mode.height,
        image::ExtendedColorType::Rgb8,
    )?;
    ensure!(
        jpeg.len() <= MAX_FRAME,
        "摄像头原生帧超过 32 MB 上限，当前无法传输该最高画质"
    );
    Ok(jpeg)
}

pub(super) struct Platform;
impl Platform {
    pub(super) fn new() -> Result<Self> {
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        }
        if let Err(error) = unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL) } {
            unsafe { CoUninitialize() };
            return Err(error.into());
        }
        Ok(Self)
    }
}
impl Drop for Platform {
    fn drop(&mut self) {
        unsafe {
            let _ = MFShutdown();
            CoUninitialize();
        }
    }
}

struct Activations {
    ptr: *mut Option<IMFActivate>,
    len: u32,
}
impl Activations {
    fn new() -> Result<Self> {
        let mut attributes = None;
        unsafe {
            MFCreateAttributes(&mut attributes, 1)?;
            let attributes = attributes.context("无法创建摄像头枚举器")?;
            attributes.SetGUID(
                &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE,
                &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID,
            )?;
            let mut list = Self {
                ptr: std::ptr::null_mut(),
                len: 0,
            };
            MFEnumDeviceSources(&attributes, &mut list.ptr, &mut list.len)?;
            ensure!(
                list.len <= 128 && (list.len == 0 || !list.ptr.is_null()),
                "摄像头列表异常"
            );
            Ok(list)
        }
    }
    fn items(&self) -> &[Option<IMFActivate>] {
        if self.len == 0 {
            &[]
        } else {
            unsafe { std::slice::from_raw_parts(self.ptr, self.len as usize) }
        }
    }
}
impl Drop for Activations {
    fn drop(&mut self) {
        unsafe {
            if !self.ptr.is_null() {
                for i in 0..self.len {
                    std::ptr::drop_in_place(self.ptr.add(i as usize));
                }
                CoTaskMemFree(Some(self.ptr.cast()));
            }
        }
    }
}

fn attribute_string(attributes: &IMFActivate, key: &::windows::core::GUID) -> Result<String> {
    let mut value = ::windows::core::PWSTR::null();
    let mut len = 0;
    unsafe {
        attributes.GetAllocatedString(key, &mut value, &mut len)?;
    }
    let result = if len <= 4096 && !value.is_null() {
        Ok(String::from_utf16_lossy(unsafe {
            std::slice::from_raw_parts(value.0, len as usize)
        }))
    } else {
        Err(anyhow!("摄像头名称异常"))
    };
    unsafe {
        CoTaskMemFree(Some(value.0.cast()));
    }
    result
}

pub fn devices() -> Result<Vec<DeviceInfo>> {
    let _platform = Platform::new()?;
    let list = Activations::new()?;
    list.items()
        .iter()
        .flatten()
        .map(|device| {
            Ok(DeviceInfo {
                name: attribute_string(device, &MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME)?,
                id: attribute_string(
                    device,
                    &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK,
                )?,
            })
        })
        .collect()
}

fn mode(media: &IMFMediaType) -> Result<Mode> {
    let size = unsafe { media.GetUINT64(&MF_MT_FRAME_SIZE)? };
    let rate = unsafe {
        media
            .GetUINT64(&MF_MT_FRAME_RATE)
            .unwrap_or(30u64 << 32 | 1)
    };
    Ok(Mode {
        width: (size >> 32) as u32,
        height: size as u32,
        fps_num: (rate >> 32) as u32,
        fps_den: rate as u32,
    })
}

fn sample_rgb(sample: &IMFSample, layout: Layout) -> Result<Raw> {
    let buffer = unsafe { sample.ConvertToContiguousBuffer()? };
    let rgb = if layout.kind == PixelKind::Mjpeg {
        let (mut pointer, mut len) = (std::ptr::null_mut(), 0);
        unsafe {
            buffer.Lock(&mut pointer, None, Some(&mut len))?;
        }
        let decoded = if pointer.is_null() || len == 0 {
            Err(anyhow!("摄像头缓冲区为空"))
        } else {
            decode_mjpeg(
                unsafe { std::slice::from_raw_parts(pointer, len as usize) },
                layout.mode,
            )
        };
        unsafe {
            let _ = buffer.Unlock();
        }
        decoded?
    } else if let Ok(two) = buffer.cast::<IMF2DBuffer2>() {
        let (mut scan, mut pitch, mut start, mut len) =
            (std::ptr::null_mut(), 0, std::ptr::null_mut(), 0);
        unsafe {
            two.Lock2DSize(
                MF2DBuffer_LockFlags_Read,
                &mut scan,
                &mut pitch,
                &mut start,
                &mut len,
            )?;
        }
        let converted = (|| -> Result<Vec<u8>> {
            let mode = layout.mode;
            ensure!(
                mode.valid() && !scan.is_null() && !start.is_null(),
                "摄像头缓冲区异常"
            );
            let pitch_abs = pitch.unsigned_abs() as usize;
            let height = mode.height as usize;
            let row = layout.kind.row_bytes(mode.width);
            ensure!(pitch_abs >= row, "摄像头行宽异常");
            ensure!(
                pitch >= 0 || !layout.kind.is_yuv(),
                "摄像头 YUV 步幅异常"
            );
            let rows = if layout.kind == PixelKind::Nv12 {
                height + height / 2
            } else {
                height
            };
            let offset = pitch_abs
                .checked_mul(rows - 1)
                .context("摄像头行宽异常")?;
            let lowest = if pitch < 0 {
                (scan as usize)
                    .checked_sub(offset)
                    .context("摄像头行宽异常")?
            } else {
                scan as usize
            };
            let span = offset.checked_add(row).context("摄像头帧越界")?;
            let end = lowest.checked_add(span).context("摄像头帧越界")?;
            ensure!(
                lowest >= start as usize
                    && end
                        <= (start as usize)
                            .checked_add(len as usize)
                            .context("摄像头帧越界")?,
                "摄像头帧越界"
            );
            let memory = unsafe { std::slice::from_raw_parts(lowest as *const u8, span) };
            convert_rows(memory, pitch_abs, pitch < 0, layout)
        })();
        unsafe {
            let _ = two.Unlock2D();
        }
        converted?
    } else {
        let (mut pointer, mut len) = (std::ptr::null_mut(), 0);
        unsafe {
            buffer.Lock(&mut pointer, None, Some(&mut len))?;
        }
        let converted = if pointer.is_null() {
            Err(anyhow!("摄像头缓冲区为空"))
        } else {
            convert_with_stride(
                unsafe { std::slice::from_raw_parts(pointer, len as usize) },
                layout,
            )
        };
        unsafe {
            let _ = buffer.Unlock();
        }
        converted?
    };
    Ok(Raw {
        rgb,
        mode: layout.mode,
    })
}

enum CameraSample {
    Frame(Raw),
    Empty,
    FormatChanged,
}

#[implement(IMFSourceReaderCallback)]
struct Callback {
    tx: sync::SyncSender<Result<CameraSample, String>>,
    format: Arc<std::sync::Mutex<Option<Layout>>>,
}
impl IMFSourceReaderCallback_Impl for Callback_Impl {
    fn OnReadSample(
        &self,
        status: HRESULT,
        _stream: u32,
        flags: u32,
        _timestamp: i64,
        sample: Ref<IMFSample>,
    ) -> ::windows::core::Result<()> {
        let result = (|| -> Result<CameraSample> {
            status
                .ok()
                .context("摄像头读取失败，设备可能被占用或权限已关闭")?;
            ensure!(
                flags & (MF_SOURCE_READERF_ENDOFSTREAM.0 | MF_SOURCE_READERF_ERROR.0) as u32 == 0,
                "摄像头已断开或设备停止采集"
            );
            if flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32 != 0 {
                return Ok(CameraSample::FormatChanged);
            }
            let Some(sample) = sample.as_ref() else {
                return Ok(CameraSample::Empty);
            };
            let layout = self
                .format
                .lock()
                .map_err(|_| anyhow!("摄像头状态异常"))?
                .context("摄像头格式未就绪")?;
            sample_rgb(sample, layout).map(CameraSample::Frame)
        })()
        .map_err(|error| format!("{error:#}"));
        let _ = self.tx.try_send(result);
        Ok(())
    }
    fn OnFlush(&self, _stream: u32) -> ::windows::core::Result<()> {
        Ok(())
    }
    fn OnEvent(&self, _stream: u32, _event: Ref<IMFMediaEvent>) -> ::windows::core::Result<()> {
        Ok(())
    }
}

struct Source {
    reader: IMFSourceReader,
    source: IMFMediaSource,
    rx: sync::Receiver<Result<CameraSample, String>>,
    format: Arc<std::sync::Mutex<Option<Layout>>>,
    name: String,
}
impl Drop for Source {
    fn drop(&mut self) {
        unsafe {
            let _ = self
                .reader
                .Flush(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32);
            let _ = self.source.Shutdown();
        }
    }
}
impl Source {
    fn open(id: &str) -> Result<Self> {
        let devices = Activations::new()?;
        let mut selected = None;
        for item in devices.items().iter().flatten() {
            if attribute_string(
                item,
                &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK,
            )? == id
            {
                selected = Some(item.clone());
                break;
            }
        }
        let activation = selected.context("未检测到所选摄像头，请重新选择")?;
        let name = attribute_string(&activation, &MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME)?;
        unsafe {
            let _ = activation.SetUINT32(&MF_DEVSOURCE_ATTRIBUTE_ENABLE_MS_CAMERA_EFFECTS, 0);
        }
        let source: IMFMediaSource = unsafe { activation.ActivateObject() }
            .context("无法打开摄像头，请检查 Windows 摄像头权限或其他应用占用")?;
        // Must run before the first ReadSample: Windows then leaves the
        // properties we turned off instead of applying the user's defaults.
        leave_camera_effects_off(&source);
        let opened = (|| -> Result<Self> {
            let (tx, rx) = sync::sync_channel(1);
            let format = Arc::new(std::sync::Mutex::new(None));
            let callback: IMFSourceReaderCallback = Callback {
                tx,
                format: format.clone(),
            }
            .into();
            let mut attributes = None;
            unsafe {
                MFCreateAttributes(&mut attributes, 3)?;
                let attributes = attributes.context("摄像头读取器异常")?;
                attributes.SetUnknown(&MF_SOURCE_READER_ASYNC_CALLBACK, &callback)?;
                // Keep the native pixel stream: no Source Reader video
                // processing (converter MFT) and no camera post-processing
                // plug-ins. Conversion to RGB happens in sample_rgb.
                attributes.SetUINT32(&MF_SOURCE_READER_DISABLE_CAMERA_PLUGINS, 1)?;
                attributes.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 0)?;
                let reader = MFCreateSourceReaderFromMediaSource(&source, &attributes)?;
                reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
                reader.SetStreamSelection(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, true)?;
                let stream = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
                let mut types = Vec::new();
                for index in 0..512 {
                    let Ok(native) = reader.GetNativeMediaType(stream, index) else {
                        break;
                    };
                    let Ok(candidate) = mode(&native) else {
                        continue;
                    };
                    let Ok(subtype) = native.GetGUID(&MF_MT_SUBTYPE) else {
                        continue;
                    };
                    let Some(kind) = PixelKind::from_subtype(subtype) else {
                        continue;
                    };
                    if candidate.valid()
                        && (!kind.needs_even()
                            || (candidate.width.is_multiple_of(2)
                                && candidate.height.is_multiple_of(2)))
                    {
                        types.push((candidate, kind, native));
                    }
                }
                types.sort_by_key(|(mode, kind, _)| {
                    let (area, fps) = mode.rank();
                    std::cmp::Reverse((area, fps, kind.rank()))
                });
                let highest_area = types.first().map(|(mode, _, _)| mode.rank().0);
                for (candidate, _, native) in types {
                    if Some(candidate.rank().0) != highest_area {
                        break;
                    }
                    if reader.SetCurrentMediaType(stream, None, &native).is_err() {
                        continue;
                    }
                    let Ok(current) = reader.GetCurrentMediaType(stream) else {
                        continue;
                    };
                    let Ok(actual) = layout(&current) else {
                        continue;
                    };
                    if (actual.mode.width, actual.mode.height) != (candidate.width, candidate.height)
                    {
                        continue;
                    }
                    *format.lock().map_err(|_| anyhow!("摄像头状态异常"))? = Some(actual);
                    return Ok(Self {
                        reader,
                        source: source.clone(),
                        rx,
                        format,
                        name,
                    });
                }
            }
            bail!("摄像头最高分辨率没有可用的原生输出模式，请检查设备驱动（当前最高支持 8K）")
        })();
        if opened.is_err() {
            unsafe {
                let _ = source.Shutdown();
            }
        }
        opened
    }
    fn frame(&self, stop: &AtomicBool) -> Result<Option<Raw>> {
        let began = Instant::now();
        loop {
            if stop.load(Ordering::Acquire) {
                return Ok(None);
            }
            ensure!(began.elapsed() < Duration::from_secs(10), "摄像头读取超时");
            unsafe {
                self.reader.ReadSample(
                    MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32,
                    0,
                    None,
                    None,
                    None,
                    None,
                )?;
            }
            loop {
                if stop.load(Ordering::Acquire) {
                    return Ok(None);
                }
                match self.rx.recv_timeout(Duration::from_millis(100)) {
                    Ok(Ok(CameraSample::Frame(raw))) => return Ok(Some(raw)),
                    Ok(Ok(CameraSample::Empty)) => break,
                    Ok(Ok(CameraSample::FormatChanged)) => {
                        let current = unsafe {
                            self.reader
                                .GetCurrentMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32)?
                        };
                        let updated = layout(&current)?;
                        *self.format.lock().map_err(|_| anyhow!("摄像头状态异常"))? = Some(updated);
                        break;
                    }
                    Ok(Err(error)) => bail!("{error}"),
                    Err(sync::RecvTimeoutError::Disconnected) => bail!("摄像头读取器已关闭"),
                    Err(sync::RecvTimeoutError::Timeout) => ensure!(
                        began.elapsed() < Duration::from_secs(10),
                        "摄像头读取超时，请检查设备或权限"
                    ),
                }
            }
        }
    }
}

pub struct Capture {
    request: sync::SyncSender<Option<crate::remote::video_rtp::EncodeRequest>>,
    pub frames: mpsc::Receiver<Result<Encoded, String>>,
    stop: Arc<AtomicBool>,
}
impl Capture {
    pub fn start(id: String) -> Result<Self> {
        let (request, rx) =
            sync::sync_channel::<Option<crate::remote::video_rtp::EncodeRequest>>(1);
        let (frames, received) = mpsc::channel(1);
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        std::thread::Builder::new()
            .name("snowrc-camera".into())
            .spawn(move || {
                let result = (|| -> Result<()> {
                    let _platform = Platform::new()?;
                    let source = Source::open(&id)?;
                    let mut encoder = crate::remote::video_rtp::EncodeState::default();

                    loop {
                        if stopped.load(Ordering::Acquire) {
                            break;
                        }
                        let request = match rx.recv_timeout(Duration::from_millis(100)) {
                            Ok(value) => value,
                            Err(sync::RecvTimeoutError::Timeout) => continue,
                            Err(sync::RecvTimeoutError::Disconnected) => break,
                        };
                        let Some(raw) = source.frame(&stopped)? else {
                            break;
                        };
                        if stopped.load(Ordering::Acquire) {
                            break;
                        }
                        let source_us = crate::media_clock::source_us();
                        let mut result = None;
                        if let Some(req) = request
                            && req.mode.size == [raw.mode.width, raw.mode.height]
                        {
                            match encoder.frame(req, source_us, Some(&raw.rgb)) {
                                Ok(unit) => result = Some(unit),
                                Err(error) => return Err(error.context("摄像头 H.264 编码失败")),
                            }
                        }
                        let h264 = result.is_some();
                        let (jpeg, source_us) = match result {
                            Some(Some(unit)) => (unit.data, unit.pts),
                            Some(None) => (Vec::new(), source_us),
                            None => (encode_raw(&raw)?, source_us),
                        };
                        let encoded = Encoded {
                            h264,
                            source_us,
                            jpeg,
                            mode: raw.mode,
                            name: source.name.clone(),
                        };
                        if frames.try_send(Ok(encoded)).is_err() {
                            break;
                        }
                    }
                    Ok(())
                })();
                if let Err(error) = result {
                    let _ = frames.try_send(Err(format!("{error:#}")));
                }
            })?;
        Ok(Self {
            request,
            frames: received,
            stop,
        })
    }
    pub fn request(&self) -> Result<()> {
        self.request_video(None)
    }
    pub fn request_video(
        &self,
        req: Option<crate::remote::video_rtp::EncodeRequest>,
    ) -> Result<()> {
        self.request
            .try_send(req)
            .map_err(|_| anyhow!("摄像头采集线程不可用"))
    }
}
impl Drop for Capture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn camera_encoding_uses_quality_100_and_full_chroma() -> Result<()> {
        let mode = Mode {
            width: 16,
            height: 16,
            fps_num: 30,
            fps_den: 1,
        };
        let jpeg = encode_raw(&Raw {
            rgb: vec![110; 16 * 16 * 3],
            mode,
        })?;
        let (mut position, mut quant_tables, mut full_chroma) = (2, 0, false);
        while position + 4 <= jpeg.len() {
            ensure!(jpeg[position] == 0xff, "invalid JPEG marker");
            let marker = jpeg[position + 1];
            if marker == 0xda {
                break;
            }
            let length = u16::from_be_bytes([jpeg[position + 2], jpeg[position + 3]]) as usize;
            let payload = &jpeg[position + 4..position + 2 + length];
            if marker == 0xdb {
                assert_eq!(payload.len(), 65);
                assert!(
                    payload[1..].iter().all(|q| *q == 1),
                    "Quantization must match quality 100"
                );
                quant_tables += 1;
            }
            if marker == 0xc0 {
                assert_eq!(payload[5], 3);
                full_chroma = (0..3).all(|c| payload[7 + c * 3] == 0x11);
            }
            position += length + 2;
        }
        assert_eq!(quant_tables, 2);
        assert!(full_chroma, "Camera JPEG must retain 4:4:4 chroma");
        Ok(())
    }
    #[test]
    fn highest_mode_uses_area_then_native_frame_rate() {
        let a = Mode {
            width: 1920,
            height: 1080,
            fps_num: 60,
            fps_den: 1,
        };
        let b = Mode {
            width: 3840,
            height: 2160,
            fps_num: 30,
            fps_den: 1,
        };
        assert!(b.rank() > a.rank());
        assert!(b.valid());
        assert!(
            !Mode {
                width: 8192,
                height: 8192,
                ..a
            }
            .valid()
        );
        assert!(!Mode { width: 0, ..a }.valid());
    }
    fn test_layout(kind: PixelKind, width: u32, height: u32, stride: i32) -> Layout {
        Layout {
            mode: Mode {
                width,
                height,
                fps_num: 30,
                fps_den: 1,
            },
            kind,
            stride,
            matrix: YuvMatrix::Bt601,
            full_range: false,
        }
    }

    #[test]
    fn rgb_conversion_checks_bounds_and_bottom_up_padding() -> Result<()> {
        let layout = test_layout(PixelKind::Rgb32, 1, 2, 8);
        let bytes = [1, 2, 3, 0, 0, 0, 0, 0, 4, 5, 6, 0, 0, 0, 0, 0];
        assert_eq!(convert_with_stride(&bytes, layout)?, [3, 2, 1, 6, 5, 4]);
        assert_eq!(
            convert_with_stride(&bytes, Layout { stride: -8, ..layout })?,
            [6, 5, 4, 3, 2, 1]
        );
        assert!(convert_with_stride(&bytes[..9], layout).is_err());
        assert!(convert_with_stride(&bytes, Layout { stride: 2, ..layout }).is_err());
        Ok(())
    }

    #[test]
    fn rgb24_memory_order_is_bgr() -> Result<()> {
        let layout = test_layout(PixelKind::Rgb24, 1, 1, 3);
        assert_eq!(convert_with_stride(&[1, 2, 3], layout)?, [3, 2, 1]);
        Ok(())
    }

    #[test]
    fn yuv_limited_range_converts_to_rgb() {
        let tables = YuvTables::new(YuvMatrix::Bt601, false);
        assert_eq!(tables.pixel(16, 128, 128), [0, 0, 0]);
        assert_eq!(tables.pixel(235, 128, 128), [255, 255, 255]);
        let red = tables.pixel(81, 90, 240);
        assert!(
            red[0] >= 250 && red[1] <= 5 && red[2] <= 5,
            "unexpected red {red:?}"
        );
    }

    #[test]
    fn packed_yuv422_orders() -> Result<()> {
        let yuy2 = test_layout(PixelKind::Yuy2, 2, 1, 4);
        assert_eq!(
            convert_with_stride(&[16, 128, 235, 128], yuy2)?,
            [0, 0, 0, 255, 255, 255]
        );
        let uyvy = test_layout(PixelKind::Uyvy, 2, 1, 4);
        assert_eq!(
            convert_with_stride(&[128, 16, 128, 235], uyvy)?,
            [0, 0, 0, 255, 255, 255]
        );
        Ok(())
    }

    #[test]
    fn nv12_converts_interleaved_chroma() -> Result<()> {
        let layout = test_layout(PixelKind::Nv12, 2, 2, 2);
        // Two luma rows at 235, followed by one interleaved UV row at 128.
        let bytes = [235, 235, 235, 235, 128, 128];
        assert_eq!(convert_with_stride(&bytes, layout)?, vec![255; 12]);
        Ok(())
    }

    #[test]
    fn mjpeg_frame_decodes_to_rgb() -> Result<()> {
        let mode = Mode {
            width: 8,
            height: 8,
            fps_num: 30,
            fps_den: 1,
        };
        let source = Raw {
            rgb: vec![90; 8 * 8 * 3],
            mode,
        };
        let jpeg = encode_raw(&source)?;
        let rgb = decode_mjpeg(&jpeg, mode)?;
        assert_eq!(rgb.len(), 8 * 8 * 3);
        assert!(rgb.iter().all(|value| *value > 60));
        Ok(())
    }
    #[test]
    #[ignore = "requires a camera and explicit local camera-test consent"]
    fn captures_real_camera_at_highest_mode() -> Result<()> {
        let devices = devices()?;
        let device = devices.first().context("未检测到摄像头")?;
        let runtime = tokio::runtime::Runtime::new()?;
        runtime.block_on(async {
            let mut capture = Capture::start(device.id.clone())?;
            capture.request()?;
            let frame = timeout(Duration::from_secs(20), capture.frames.recv())
                .await?
                .context("摄像头未返回画面")?
                .map_err(anyhow::Error::msg)?;
            ensure!(
                frame.mode.valid() && frame.jpeg.starts_with(&[0xff, 0xd8]),
                "摄像头帧异常"
            );
            println!(
                "Camera mode: {}x{} (JPEG quality 100, {} bytes)",
                frame.mode.width,
                frame.mode.height,
                frame.jpeg.len()
            );
            Ok(())
        })
    }
}
