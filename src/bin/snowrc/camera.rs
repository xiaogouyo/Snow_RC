//! Windows Media Foundation capture. COM objects never leave the capture thread.
//! Device enumeration never activates a camera; capture starts only after local consent.
use super::*;
use ::windows::{
    Win32::{Media::MediaFoundation::*, System::Com::*},
    core::{HRESULT, Interface, Ref, implement},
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

// Checked conversion also handles row padding and bottom-up RGB-32 buffers.
fn rgb_rows(bytes: &[u8], stride: i32, mode: Mode) -> Result<Vec<u8>> {
    ensure!(mode.valid(), "摄像头分辨率超出当前最高 8K 范围");
    let row = mode.width as usize * 4;
    let pitch = stride.unsigned_abs() as usize;
    ensure!(
        pitch >= row
            && pitch
                .checked_mul(mode.height as usize)
                .is_some_and(|size| size <= bytes.len()),
        "摄像头帧缓冲区异常"
    );
    let mut rgb = Vec::with_capacity(mode.width as usize * mode.height as usize * 3);
    for y in 0..mode.height as usize {
        let offset = if stride < 0 {
            (mode.height as usize - 1 - y) * pitch
        } else {
            y * pitch
        };
        for pixel in bytes[offset..offset + row].as_chunks::<4>().0 {
            rgb.extend_from_slice(&[pixel[2], pixel[1], pixel[0]]);
        }
    }
    Ok(rgb)
}

fn sample_rgb(sample: &IMFSample, format: Mode, stride: i32) -> Result<Raw> {
    let buffer = unsafe { sample.ConvertToContiguousBuffer()? };
    // Prefer Lock2DSize: it provides both the true stride and allocation bounds.
    let rgb = if let Ok(two) = buffer.cast::<IMF2DBuffer2>() {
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
            ensure!(
                format.valid() && !scan.is_null() && !start.is_null(),
                "摄像头缓冲区异常"
            );
            let pitch_abs = pitch.unsigned_abs() as usize;
            let row = format.width as usize * 4;
            ensure!(pitch_abs >= row, "摄像头行宽异常");
            let offset = pitch_abs
                .checked_mul(format.height as usize - 1)
                .context("摄像头行宽异常")?;
            let lowest = if pitch < 0 {
                (scan as usize)
                    .checked_sub(offset)
                    .context("摄像头行宽异常")?
            } else {
                scan as usize
            };
            let end = lowest
                .checked_add(offset)
                .and_then(|x| x.checked_add(row))
                .context("摄像头帧越界")?;
            ensure!(
                lowest >= start as usize
                    && end
                        <= (start as usize)
                            .checked_add(len as usize)
                            .context("摄像头帧越界")?,
                "摄像头帧越界"
            );
            let mut rgb = Vec::with_capacity(format.width as usize * format.height as usize * 3);
            for y in 0..format.height as isize {
                let line =
                    unsafe { std::slice::from_raw_parts(scan.offset(y * pitch as isize), row) };
                for pixel in line.as_chunks::<4>().0 {
                    rgb.extend_from_slice(&[pixel[2], pixel[1], pixel[0]]);
                }
            }
            Ok(rgb)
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
            rgb_rows(
                unsafe { std::slice::from_raw_parts(pointer, len as usize) },
                stride,
                format,
            )
        };
        unsafe {
            let _ = buffer.Unlock();
        }
        converted?
    };
    Ok(Raw { rgb, mode: format })
}

enum CameraSample {
    Frame(Raw),
    Empty,
    FormatChanged,
}

fn rgb_format(media: &IMFMediaType) -> Result<(Mode, i32)> {
    let mode = mode(media)?;
    ensure!(mode.valid(), "摄像头输出分辨率无效");
    unsafe {
        ensure!(
            media.GetGUID(&MF_MT_SUBTYPE)? == MFVideoFormat_RGB32,
            "摄像头输出格式已改变，需要 RGB32"
        );
        let stride = media
            .GetUINT32(&MF_MT_DEFAULT_STRIDE)
            .map(|n| n as i32)
            .or_else(|_| MFGetStrideForBitmapInfoHeader(MFVideoFormat_RGB32.data1, mode.width))?;
        Ok((mode, stride))
    }
}

#[implement(IMFSourceReaderCallback)]
struct Callback {
    tx: sync::SyncSender<Result<CameraSample, String>>,
    format: Arc<std::sync::Mutex<Option<(Mode, i32)>>>,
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
            let (format, stride) = self
                .format
                .lock()
                .map_err(|_| anyhow!("摄像头状态异常"))?
                .context("摄像头格式未就绪")?;
            sample_rgb(sample, format, stride).map(CameraSample::Frame)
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
    format: Arc<std::sync::Mutex<Option<(Mode, i32)>>>,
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
        let source: IMFMediaSource = unsafe { activation.ActivateObject() }
            .context("无法打开摄像头，请检查 Windows 摄像头权限或其他应用占用")?;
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
                attributes.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1)?;
                let reader = MFCreateSourceReaderFromMediaSource(&source, &attributes)?;
                reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
                reader.SetStreamSelection(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, true)?;
                let stream = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
                let mut types = Vec::new();
                for index in 0..512 {
                    let Ok(native) = reader.GetNativeMediaType(stream, index) else {
                        break;
                    };
                    if let Ok(mode) = mode(&native)
                        && mode.valid()
                    {
                        let subtype = native.GetGUID(&MF_MT_SUBTYPE)?;
                        let uncompressed = [
                            MFVideoFormat_RGB32,
                            MFVideoFormat_ARGB32,
                            MFVideoFormat_RGB24,
                            MFVideoFormat_YUY2,
                            MFVideoFormat_UYVY,
                            MFVideoFormat_NV12,
                        ]
                        .contains(&subtype);
                        types.push((mode, uncompressed, native));
                    }
                }
                types.sort_by_key(|(mode, raw, _)| {
                    let (area, fps) = mode.rank();
                    std::cmp::Reverse((area, fps, *raw))
                });
                let highest_area = types.first().map(|(mode, _, _)| mode.rank().0);
                for (candidate, _, native) in types {
                    if Some(candidate.rank().0) != highest_area {
                        break;
                    }
                    if reader.SetCurrentMediaType(stream, None, &native).is_err() {
                        continue;
                    }
                    let output = MFCreateMediaType()?;
                    output.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
                    output.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)?;
                    output.SetUINT64(
                        &MF_MT_FRAME_SIZE,
                        u64::from(candidate.width) << 32 | u64::from(candidate.height),
                    )?;
                    if candidate.frame_rate().is_some() {
                        output.SetUINT64(
                            &MF_MT_FRAME_RATE,
                            u64::from(candidate.fps_num) << 32 | u64::from(candidate.fps_den),
                        )?;
                    }
                    if reader.SetCurrentMediaType(stream, None, &output).is_err() {
                        continue;
                    }
                    let current = reader.GetCurrentMediaType(stream)?;
                    let Ok((actual, stride)) = rgb_format(&current) else {
                        continue;
                    };
                    if (actual.width, actual.height) != (candidate.width, candidate.height) {
                        continue;
                    }
                    *format.lock().map_err(|_| anyhow!("摄像头状态异常"))? = Some((actual, stride));
                    return Ok(Self {
                        reader,
                        source: source.clone(),
                        rx,
                        format,
                        name,
                    });
                }
            }
            bail!("摄像头最高分辨率没有可用的 RGB 输出模式，请检查设备驱动（当前最高支持 8K）")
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
                        let updated = rgb_format(&current)?;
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
                    let mut hardware_available = true;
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
                            && hardware_available
                            && req.mode.size == [raw.mode.width, raw.mode.height]
                        {
                            match encoder.frame(req, source_us, Some(&raw.rgb)) {
                                Ok(unit) => result = Some(unit),
                                Err(_) => {
                                    hardware_available = false;
                                    encoder = Default::default();
                                }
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
    #[test]
    fn rgb_conversion_checks_bounds_and_bottom_up_padding() -> Result<()> {
        let mode = Mode {
            width: 1,
            height: 2,
            fps_num: 30,
            fps_den: 1,
        };
        let bytes = [1, 2, 3, 0, 0, 0, 0, 0, 4, 5, 6, 0, 0, 0, 0, 0];
        assert_eq!(rgb_rows(&bytes, 8, mode)?, [3, 2, 1, 6, 5, 4]);
        assert_eq!(rgb_rows(&bytes, -8, mode)?, [6, 5, 4, 3, 2, 1]);
        assert!(rgb_rows(&bytes[..9], 8, mode).is_err());
        assert!(rgb_rows(&bytes, 2, mode).is_err());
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
