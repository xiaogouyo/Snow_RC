// H.264 is offered only after the sharing endpoint advertises support in its
// approval. The original authenticated data channels also provide JPEG fallback.
use super::*;
use std::ffi::c_void;
use std::ptr::NonNull;
use webrtc::{
    api::interceptor_registry::register_default_interceptors,
    api::media_engine::MediaEngine,
    interceptor::registry::Registry,
    rtcp::payload_feedbacks::picture_loss_indication::PictureLossIndication,
    rtcp::receiver_report::ReceiverReport,
    rtp::{codecs::h264::H264Payloader, header::Header, packet::Packet, packetizer::Payloader},
    rtp_transceiver::{
        RTCRtpTransceiverInit,
        rtp_codec::{RTCRtpCodecCapability, RTCRtpCodecParameters, RTPCodecType},
        rtp_transceiver_direction::RTCRtpTransceiverDirection,
    },
    track::{
        track_local::{TrackLocalWriter, track_local_static_rtp::TrackLocalStaticRTP},
        track_remote::TrackRemote,
    },
};
unsafe extern "C" {
    fn snow_encoder_new(
        w: u32,
        h: u32,
        fps: u32,
        bps: u32,
        sw: *mut u32,
        sh: *mut u32,
        camera: i32,
    ) -> *mut c_void;
    fn snow_encoder_tick(
        p: *mut c_void,
        time: i64,
        idr: i32,
        bps: u32,
        pts: *mut i64,
        data: *mut *const u8,
        len: *mut u32,
        rgb: *const u8,
    ) -> i32;
    fn snow_encoder_close(p: *mut c_void);
    fn snow_surface_close(p: *mut c_void);
    fn snow_surface_download(p: *mut c_void, rgba: i32, data: *mut u8, size: u32) -> i32;
    fn snow_surface_gl(p: *mut c_void, texture: u32) -> i32;
    fn snow_codec_error_line() -> i32;
    fn snow_codec_error_hresult() -> i32;
    fn snow_codec_error_operation() -> *const std::ffi::c_char;
    fn snow_codec_encoder_adapter() -> *const std::ffi::c_char;
    fn snow_codec_capture_backend() -> *const std::ffi::c_char;
    fn snow_decoder_new() -> *mut c_void;
    fn snow_decoder_read(
        p: *mut c_void,
        data: *const u8,
        len: u32,
        pts: i64,
        w: *mut u32,
        h: *mut u32,
        nv12: *mut *const u8,
        output_pts: *mut i64,
        surface: *mut *mut c_void,
    ) -> i32;
    fn snow_decoder_close(p: *mut c_void);
}
const MAX_UNIT: usize = 12 * 1024 * 1024;
fn native_error() -> String {
    // All getters return the calling thread's last native codec operation.
    unsafe {
        let operation = snow_codec_error_operation();
        let operation = if operation.is_null() {
            String::new()
        } else {
            std::ffi::CStr::from_ptr(operation)
                .to_string_lossy()
                .into_owned()
        };
        let adapter = std::ffi::CStr::from_ptr(snow_codec_encoder_adapter()).to_string_lossy();
        format!(
            "HRESULT=0x{:08X}, video_mf.cpp:{}, operation={operation}, capture_backend={}, encoder_adapter={adapter}",
            snow_codec_error_hresult() as u32,
            snow_codec_error_line(),
            std::ffi::CStr::from_ptr(snow_codec_capture_backend()).to_string_lossy()
        )
    }
}
pub(crate) struct Encoder {
    ptr: NonNull<c_void>,
    pub source: [u32; 2],
    size: [u32; 2],
    camera: bool,
}
impl Encoder {
    pub fn new(size: [u32; 2], fps: u32, bps: u32, camera: bool) -> Result<Self> {
        Self::new_input(size, fps, bps, camera.into())
    }
    fn new_input(size: [u32; 2], fps: u32, bps: u32, input: i32) -> Result<Self> {
        let camera = input == 1;
        ensure!(
            size.iter().all(|&v| v >= 2 && v <= 8192) && (1..=120).contains(&fps),
            "无效的硬编码模式"
        );
        if camera {
            ensure!(size.iter().all(|v| v % 2 == 0), "摄像头尺寸不支持 NV12");
        }
        let mut sw = 0;
        let mut sh = 0;
        let ptr = NonNull::new(unsafe {
            snow_encoder_new(size[0], size[1], fps, bps, &mut sw, &mut sh, input)
        })
        .with_context(|| format!("H.264 硬编码初始化失败：{}; requested={}x{}, fps={fps}, bitrate={bps}, camera={camera}",
            native_error(), size[0], size[1]))?;
        crate::diagnostics::event(
            "INFO",
            "encoder",
            None,
            "initialized",
            &format!(
                "source={sw}x{sh} output={}x{} fps={fps} bitrate={bps} camera={camera}; {}",
                size[0], size[1], native_error()
            ),
        );
        Ok(Self {
            ptr,
            source: [sw, sh],
            size,
            camera,
        })
    }
    pub fn tick(
        &mut self,
        pts: u64,
        idr: bool,
        bps: u32,
        rgb: Option<&[u8]>,
    ) -> Result<Option<(Vec<u8>, u64)>> {
        ensure!(self.camera == rgb.is_some(), "硬编码输入类型不匹配");
        if let Some(rgb) = rgb {
            ensure!(
                rgb.len() == self.size[0] as usize * self.size[1] as usize * 3,
                "摄像头尺寸已改变"
            );
        }
        let mut out = std::ptr::null();
        let mut len = 0;
        let mut time = 0;
        let hr = unsafe {
            snow_encoder_tick(
                self.ptr.as_ptr(),
                (pts * 10) as i64,
                idr.into(),
                bps,
                &mut time,
                &mut out,
                &mut len,
                rgb.map_or(std::ptr::null(), <[u8]>::as_ptr),
            )
        };
        ensure!(
            hr >= 0,
            "H.264 硬编码不可用 (HRESULT=0x{:08X}; {})",
            hr as u32,
            native_error()
        );
        if hr != 0 {
            return Ok(None);
        }
        ensure!(
            !out.is_null() && (1..=MAX_UNIT).contains(&(len as usize)) && time >= 0,
            "无效的硬编码输出"
        );
        let data = unsafe { std::slice::from_raw_parts(out, len as usize) }.to_vec();
        ensure!(
            data.starts_with(&[0, 0, 0, 1]) || data.starts_with(&[0, 0, 1]),
            "编码驱动未提供 Annex B 视频"
        );
        Ok(Some((data, time as u64 / 10)))
    }
}
impl Drop for Encoder {
    fn drop(&mut self) {
        unsafe { snow_encoder_close(self.ptr.as_ptr()) }
    }
}

pub(crate) struct Surface {
    ptr: NonNull<c_void>,
    pub size: [usize; 2],
}
// Pixels are immutable after decoding. D3D11 multithread protection is enabled
// on the producing device; only the viewport painter touches WGL.
unsafe impl Send for Surface {}
unsafe impl Sync for Surface {}
impl Drop for Surface {
    fn drop(&mut self) {
        unsafe { snow_surface_close(self.ptr.as_ptr()) }
    }
}
impl Surface {
    pub fn download(&self, rgba: bool) -> Result<Vec<u8>> {
        let count = self.size[0] * self.size[1];
        let mut data = vec![0; if rgba { count * 4 } else { count * 3 / 2 }];
        let hr = unsafe {
            snow_surface_download(
                self.ptr.as_ptr(),
                rgba.into(),
                data.as_mut_ptr(),
                data.len().try_into()?,
            )
        };
        ensure!(hr >= 0, "读取 GPU 视频纹理失败 ({hr:#x})");
        Ok(data)
    }
    pub fn paint(&self, texture: u32) -> bool {
        unsafe { snow_surface_gl(self.ptr.as_ptr(), texture) != 0 }
    }
}
struct Decoder(NonNull<c_void>);
impl Decoder {
    fn new() -> Option<Self> {
        let decoder = NonNull::new(unsafe { snow_decoder_new() }).map(Self);
        if decoder.is_none() {
            crate::diagnostics::event(
                "ERROR",
                "decoder",
                None,
                "initialization_failed",
                &native_error(),
            );
        }
        decoder
    }
    fn picture(
        &mut self,
        bytes: &[u8],
        pts: u64,
        control: bool,
        camera: bool,
    ) -> Result<Option<Picture>> {
        let mut surface = std::ptr::null_mut();
        let mut output_pts = 0;
        let mut w = 0;
        let mut h = 0;
        let mut p = std::ptr::null();
        let hr = unsafe {
            snow_decoder_read(
                self.0.as_ptr(),
                bytes.as_ptr(),
                bytes.len().try_into()?,
                (pts * 10) as i64,
                &mut w,
                &mut h,
                &mut p,
                &mut output_pts,
                &mut surface,
            )
        };
        ensure!(
            hr >= 0,
            "H.264 解码失败 (HRESULT=0x{:08X}; {})",
            hr as u32,
            native_error()
        );
        if hr != 0 {
            return Ok(None);
        }
        let size = [w as usize, h as usize];
        let surface = NonNull::new(surface).map(|ptr| Surface { ptr, size });
        ensure!(
            (!p.is_null() || surface.is_some())
                && w > 0
                && h > 0
                && (w | h) & 1 == 0
                && w <= 8192
                && h <= 8192
                && u64::from(w) * u64::from(h)
                    <= if camera {
                        crate::camera::MAX_PIXELS
                    } else {
                        4096 * 2160
                    },
            "H.264 画面尺寸异常"
        );
        if let Some(surface) = surface {
            let frame = crate::recording::Frame::surface(
                Arc::new(surface),
                w,
                h,
                output_pts.max(0) as u64 / 10,
            );
            return Ok(Some(Picture {
                image: Arc::new(egui::ColorImage {
                    size,
                    pixels: Vec::new(),
                }),
                control: control && !camera,
                recording: Some(frame),
            }));
        }
        let n = w as usize * h as usize;
        let nv = Arc::new(unsafe { std::slice::from_raw_parts(p, n + n / 2) }.to_vec());
        let mut pixels = Vec::with_capacity(n);
        for (y, row) in nv[..n].chunks_exact(w as usize).enumerate() {
            let uv = &nv[n + (y / 2) * w as usize..];
            for (x, &luma) in row.iter().enumerate() {
                let l = 298 * (i32::from(luma) - 16);
                let u = i32::from(uv[x & !1]) - 128;
                let v = i32::from(uv[(x & !1) + 1]) - 128;
                let clamp = |a: i32| ((a + 128) >> 8).clamp(0, 255) as u8;
                pixels.push(egui::Color32::from_rgb(
                    clamp(l + 409 * v),
                    clamp(l - 100 * u - 208 * v),
                    clamp(l + 516 * u),
                ));
            }
        }
        Ok(Some(Picture {
            image: Arc::new(egui::ColorImage {
                size: [w as usize, h as usize],
                pixels,
            }),
            control: control && !camera,
            recording: Some(crate::recording::Frame::nv12(
                nv,
                w,
                h,
                output_pts.max(0) as u64 / 10,
            )),
        }))
    }
}
impl Drop for Decoder {
    fn drop(&mut self) {
        unsafe { snow_decoder_close(self.0.as_ptr()) }
    }
}

fn codec() -> RTCRtpCodecCapability {
    RTCRtpCodecCapability {
        mime_type: "video/H264".into(),
        clock_rate: 90_000,
        sdp_fmtp_line: "level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e034"
            .into(),
        ..Default::default()
    }
}
pub(crate) fn media_api(builder: APIBuilder) -> Result<APIBuilder> {
    let mut media = MediaEngine::default();
    media.register_codec(
        RTCRtpCodecParameters {
            capability: codec(),
            payload_type: 102,
            ..Default::default()
        },
        RTPCodecType::Video,
    )?;
    let registry = register_default_interceptors(Registry::new(), &mut media)?;
    Ok(builder
        .with_media_engine(media)
        .with_interceptor_registry(registry))
}

#[derive(Default)]
pub(super) struct Feedback {
    pub stop: AtomicBool,
    pub keyframe: AtomicBool,
    loss: std::sync::atomic::AtomicU8,
    pub confirmed: AtomicBool,
}
pub(super) struct Sender {
    track: Arc<TrackLocalStaticRTP>,
    pub feedback: Arc<Feedback>,
    reader: tokio::task::JoinHandle<()>,
    payloader: H264Payloader,
    seq: u16,
    anchor: Option<Instant>,
    last_adjust: Instant,
    percentage: u32,
    late_sends: u16,
    frame_period: Duration,
}
impl Drop for Sender {
    fn drop(&mut self) {
        self.reader.abort();
    }
}
impl Sender {
    pub async fn accept_offer(peer: &RTCPeerConnection, offer: String) -> Result<Option<Self>> {
        if !offer.lines().any(|line| line.starts_with("m=video ")) {
            bail!("对端未提供 H.264 视频轨，请升级两端客户端");
        }
        let track = Arc::new(TrackLocalStaticRTP::new(
            codec(),
            "screen".into(),
            "snowrc".into(),
        ));
        // webrtc-rs assigns the offer's MID when the remote description is set.
        // Installing the sending track afterwards creates an unnegotiated second MID.
        let transceiver = peer
            .add_transceiver_from_track(
                track.clone(),
                Some(RTCRtpTransceiverInit {
                    direction: RTCRtpTransceiverDirection::Sendonly,
                    send_encodings: vec![],
                }),
            )
            .await?;
        peer.set_remote_description(RTCSessionDescription::offer(offer)?)
            .await?;
        let sender = transceiver.sender().await;
        let feedback = Arc::new(Feedback::default());
        let reader_feedback = feedback.clone();
        let reader = tokio::spawn(async move {
            while let Ok((packets, _)) = sender.read_rtcp().await {
                for p in packets {
                    if p.as_any().is::<PictureLossIndication>() {
                        reader_feedback.keyframe.store(true, Ordering::Release);
                    }
                    if let Some(report) = p.as_any().downcast_ref::<ReceiverReport>() {
                        if let Some(r) = report.reports.first() {
                            reader_feedback
                                .loss
                                .store(r.fraction_lost, Ordering::Release);
                        }
                    }
                }
            }
        });
        Ok(Some(Self {
            track,
            feedback,
            reader,
            payloader: Default::default(),
            seq: uuid::Uuid::new_v4().as_u128() as u16,
            anchor: None,
            last_adjust: Instant::now(),
            percentage: 100,
            late_sends: 0,
            frame_period: Duration::from_millis(33),
        }))
    }
    pub fn bitrate(&mut self, budget: u32) -> u32 {
        if self.last_adjust.elapsed() >= Duration::from_secs(1) {
            let loss = self.feedback.loss.swap(0, Ordering::AcqRel);
            let late = std::mem::take(&mut self.late_sends);
            self.percentage = if loss > 6 || late >= 3 {
                (self.percentage * 80 / 100).max(20)
            } else if loss < 3 {
                (self.percentage + 4).min(100)
            } else {
                self.percentage
            };
            self.last_adjust = Instant::now();
        }
        (u64::from(budget) * u64::from(self.percentage) / 100).clamp(64_000, 100_000_000) as u32
    }
    pub async fn send(
        &mut self,
        bytes: Vec<u8>,
        pts: u64,
        control: bool,
        channel: &RTCDataChannel,
        network: &crate::network::Scheduler,
        camera: bool,
    ) -> Result<()> {
        if self
            .anchor
            .is_none_or(|t| t.elapsed() >= Duration::from_secs(5))
        {
            channel
                .send_text(format!("snowrc-h264:{}:{pts}", u8::from(control)))
                .await?;
            self.anchor = Some(Instant::now());
        }
        let ts = (u128::from(pts) * 90 / 1000) as u32;
        let parts = self.payloader.payload(1160, &bytes.into())?;
        let count = parts.len();
        let started = Instant::now();
        let mut emitted = 0;
        for group in parts.chunks(4) {
            // Charge this stream's share before sending a small UDP burst.
            let wire_bytes = group.iter().map(|payload| payload.len() + 64).sum();
            network.pace(camera, wire_bytes, channel).await?;
            for payload in group {
                emitted += 1;
                let packet = Packet {
                    header: Header {
                        version: 2,
                        marker: emitted == count,
                        sequence_number: self.seq,
                        timestamp: ts,
                        ..Default::default()
                    },
                    payload: payload.clone(),
                };
                self.seq = self.seq.wrapping_add(1);
                self.track.write_rtp(&packet).await?;
            }
        }
        if started.elapsed() > self.frame_period * 2 {
            self.late_sends = self.late_sends.saturating_add(1);
        }
        Ok(())
    }
}

#[derive(Default)]
struct PacketOrder {
    expected: Option<u16>,
    pending: Vec<Packet>,
    deadline: Option<tokio::time::Instant>,
}
impl PacketOrder {
    fn take(&mut self, skip_gap: bool) -> Option<Packet> {
        let expected = self.expected?;
        let index = self
            .pending
            .iter()
            .enumerate()
            .min_by_key(|(_, p)| p.header.sequence_number.wrapping_sub(expected))?
            .0;
        let seq = self.pending[index].header.sequence_number;
        if seq != expected && !skip_gap {
            return None;
        }
        let p = self.pending.swap_remove(index);
        self.expected = Some(seq.wrapping_add(1));
        if self.pending.is_empty() {
            self.deadline = None;
        }
        Some(p)
    }
    async fn read(&mut self, track: &TrackRemote) -> Result<Packet> {
        loop {
            let expired = self
                .deadline
                .is_some_and(|t| tokio::time::Instant::now() >= t);
            if let Some(p) = self.take(expired || self.pending.len() >= 64) {
                return Ok(p);
            }
            let (p, _) = if let Some(deadline) = self.deadline {
                match tokio::time::timeout_at(deadline, track.read_rtp()).await {
                    Ok(result) => result?,
                    Err(_) => continue,
                }
            } else {
                track.read_rtp().await?
            };
            let seq = p.header.sequence_number;
            let expected = *self.expected.get_or_insert(seq);
            if seq == expected {
                self.expected = Some(seq.wrapping_add(1));
                return Ok(p);
            }
            if (seq.wrapping_sub(expected) as i16) > 0
                && !self.pending.iter().any(|p| p.header.sequence_number == seq)
            {
                self.pending.push(p);
                self.deadline
                    .get_or_insert_with(|| tokio::time::Instant::now() + Duration::from_millis(5));
            }
        }
    }
}
#[derive(Default)]
struct AssemblyRtp {
    data: Vec<u8>,
    timestamp: Option<u32>,
    next: Option<u16>,
    damaged: bool,
    fragment: bool,
    need_idr: bool,
}
impl AssemblyRtp {
    fn push(&mut self, p: &Packet) -> Result<Option<Vec<u8>>> {
        let ts = p.header.timestamp;
        let gap = self.next.is_some_and(|n| n != p.header.sequence_number);
        if self.timestamp != Some(ts) {
            if self.timestamp.is_some() {
                self.need_idr = true;
            }
            self.data.clear();
            self.damaged = false;
            self.fragment = false;
            self.timestamp = Some(ts);
        }
        self.next = Some(p.header.sequence_number.wrapping_add(1));
        if gap {
            self.damaged = true;
            self.need_idr = true;
        }
        if !self.damaged {
            let b = &p.payload[..];
            ensure!(
                !b.is_empty() && self.data.len() + b.len() * 2 + 4 <= MAX_UNIT,
                "视频帧超出上限"
            );
            let mut nal = |b: &[u8]| {
                self.data.extend_from_slice(&[0, 0, 0, 1]);
                self.data.extend_from_slice(b);
            };
            match b[0] & 31 {
                1..=23 if !self.fragment => nal(b),
                24 if !self.fragment => {
                    let mut slice = &b[1..];
                    while !slice.is_empty() {
                        ensure!(slice.len() >= 3, "无效 H.264 聚合包");
                        let n = u16::from_be_bytes([slice[0], slice[1]]) as usize;
                        ensure!(n > 0 && n <= slice.len() - 2, "无效 H.264 单元长度");
                        nal(&slice[2..2 + n]);
                        slice = &slice[2 + n..];
                    }
                }
                28 if b.len() > 2 => {
                    let start = b[1] & 128 != 0;
                    let end = b[1] & 64 != 0;
                    if start == self.fragment || (start && end) {
                        self.damaged = true;
                        self.need_idr = true;
                    } else {
                        if start {
                            nal(&[(b[0] & 0xe0) | (b[1] & 31)]);
                        }
                        self.data.extend_from_slice(&b[2..]);
                        self.fragment = !end;
                    }
                }
                _ => {
                    self.damaged = true;
                    self.need_idr = true;
                }
            }
        }
        if !p.header.marker {
            return Ok(None);
        }
        self.timestamp = None;
        if self.damaged || self.fragment {
            self.need_idr = true;
            return Ok(None);
        }
        let valid = !self.need_idr
            || self
                .data
                .windows(5)
                .any(|n| n[..4] == [0, 0, 0, 1] && n[4] & 31 == 5);
        if valid {
            self.need_idr = false;
            Ok(Some(std::mem::take(&mut self.data)))
        } else {
            Ok(None)
        }
    }
}

#[derive(Default)]
pub(super) struct StreamInfo {
    pub origin: std::sync::atomic::AtomicU64,
    pub control: AtomicBool,
    pub enabled: AtomicBool,
}
impl StreamInfo {
    pub fn announce(&self, msg: &[u8]) -> bool {
        let Some((mode, pts)) = std::str::from_utf8(msg)
            .ok()
            .and_then(|s| s.strip_prefix("snowrc-h264:"))
            .and_then(|s| s.split_once(':'))
        else {
            return false;
        };
        if let Ok(pts) = pts.parse::<u64>()
            && pts > 0
            && pts < i64::MAX as u64 / 10
            && matches!(mode, "0" | "1")
        {
            self.origin.store(pts, Ordering::Release);
            self.control.store(mode == "1", Ordering::Release);
        }
        true
    }
    fn time(&self, ts: u32) -> Option<u64> {
        let origin = self.origin.load(Ordering::Acquire);
        if origin == 0 {
            return None;
        }
        let base = (u128::from(origin) * 90 / 1000) as u32;
        let delta = i64::from(ts.wrapping_sub(base) as i32) * 1000 / 90;
        origin.checked_add_signed(delta)
    }
}
pub(super) async fn subscribe(
    peer: &RTCPeerConnection,
    enabled: bool,
) -> Result<mpsc::Receiver<Arc<TrackRemote>>> {
    let (tx, rx) = mpsc::channel(1);
    ensure!(
        enabled,
        "被控端未启用 H.264 视频，请升级客户端并检查后台服务版本"
    );
    ensure!(
        tokio::task::spawn_blocking(|| Decoder::new().is_some()).await?,
        "本机 H.264 解码器不可用，请检查显卡驱动"
    );
    {
        peer.add_transceiver_from_kind(
            RTPCodecType::Video,
            Some(RTCRtpTransceiverInit {
                direction: RTCRtpTransceiverDirection::Recvonly,
                send_encodings: vec![],
            }),
        )
        .await?;
        peer.on_track(Box::new(move |track, _, _| {
            let tx = tx.clone();
            Box::pin(async move {
                if track.kind() == RTPCodecType::Video {
                    let _ = tx.try_send(track);
                }
            })
        }));
    }
    Ok(rx)
}

pub(super) async fn receive(
    peer: &RTCPeerConnection,
    mut tracks: mpsc::Receiver<Arc<TrackRemote>>,
    info: Arc<StreamInfo>,
    video: Arc<RTCDataChannel>,
    frames: watch::Sender<Option<Picture>>,
    status: watch::Sender<ConnectionStatus>,
    stats: Arc<crate::network::Frames>,
    camera: bool,
    clock: Arc<std::sync::Mutex<Instant>>,
) {
    struct EnableGuard(Arc<StreamInfo>);
    impl Drop for EnableGuard {
        fn drop(&mut self) {
            self.0.enabled.store(false, Ordering::Release);
        }
    }
    let _enabled_guard = EnableGuard(info.clone());
    let track = match timeout(Duration::from_secs(8), tracks.recv()).await {
        Ok(Some(track)) => track,
        _ => {
            let stage = status.borrow().stage;
            if stage != ConnectionStage::Failed {
                status.send_replace(ConnectionStatus::failure(
                    &anyhow!("H.264 首帧超时：未收到视频轨数据"),
                    stage,
                ));
            }
            return;
        }
    };
    let (tx, mut rx) = mpsc::channel::<(Vec<u8>, u64, bool)>(2);
    let counts = stats.clone();
    let flags = info.clone();
    let failed_status = status.clone();
    let last_output = clock.clone();
    let (painted, mut decoded) = watch::channel(false);
    let worker = tokio::task::spawn_blocking(move || -> Result<()> {
        let mut dec = Decoder::new().context("无法启动 H.264 解码器")?;
        while let Some((bytes, pts, control)) = rx.blocking_recv() {
            if let Some(picture) = dec.picture(&bytes, pts, control, camera)? {
                if !flags.enabled.load(Ordering::Acquire) {
                    break;
                }
                if !stats.h264.swap(true, Ordering::AcqRel) {
                    crate::diagnostics::event(
                        "INFO",
                        "decoder",
                        None,
                        "first_decoded_frame",
                        if camera { "camera" } else { "desktop" },
                    );
                }
                frames.send_replace(Some(picture));
                *clock.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
                status.send_if_modified(|s| {
                    if s.stage == ConnectionStage::Picture {
                        *s = ConnectionStatus::phase(ConnectionStage::Connected);
                        true
                    } else {
                        false
                    }
                });
                painted.send_if_modified(|ack| {
                    let changed = !*ack;
                    *ack = true;
                    changed
                });
            }
        }
        Ok(())
    });
    info.enabled.store(true, Ordering::Release);
    let packets = async {
        let mut assembly = AssemblyRtp {
            need_idr: true,
            ..Default::default()
        };
        let mut last_pli = None::<Instant>;
        let mut order = PacketOrder::default();
        let mut watchdog = tokio::time::interval(Duration::from_secs(1));
        loop {
            tokio::select! {
                changed=decoded.changed()=>{
                    if changed.is_err(){break;}
                    video.send_text("snowrc-h264-decoded").await?;
                }
                _=watchdog.tick()=>{
                    if last_output.lock().unwrap_or_else(|e| e.into_inner()).elapsed() > Duration::from_secs(4) { break; }
                }
                next=order.read(&track)=>{
                    if counts.gpu_failed.load(Ordering::Acquire){break;}
                    let packet=next?;
                    if let Some(unit)=assembly.push(&packet)? {
                        if let Some(pts)=info.time(packet.header.timestamp){
                            counts.received(unit.len());
                            if tx.try_send((unit,pts,info.control.load(Ordering::Acquire))).is_err(){assembly.need_idr=true;}
                        }else{assembly.need_idr=true;}
                    }
                    if assembly.need_idr && last_pli.is_none_or(|t|t.elapsed()>Duration::from_millis(200)){
                        peer.write_rtcp(&[Box::new(PictureLossIndication{sender_ssrc:0,media_ssrc:track.ssrc()})]).await?;
                        last_pli=Some(Instant::now());
                    }
                }
            }
        }
        Ok::<(), anyhow::Error>(())
    };
    let result = tokio::select! {
        result=worker => result.context("H.264 解码线程退出").and_then(|v| v),
        result=packets => result,
    };
    if let Err(error) = &result {
        crate::diagnostics::error("video_receive", None, error);
    }
    info.enabled.store(false, Ordering::Release);
    let stage = failed_status.borrow().stage;
    if stage != ConnectionStage::Failed {
        failed_status.send_replace(ConnectionStatus::failure(
            &result.err().unwrap_or_else(|| {
                anyhow!("H.264 视频解码、呈现或数据接收中断，请检查显卡驱动和网络")
            }),
            stage,
        ));
    }
    let _ = video.send_text("snowrc-h264-fallback").await;
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct EncodeMode {
    pub size: [u32; 2],
    pub fps: u32,
}
#[derive(Clone, Copy)]
pub(crate) struct EncodeRequest {
    pub mode: EncodeMode,
    pub bitrate: u32,
    pub idr: bool,
}
pub(crate) struct EncodedUnit {
    pub data: Vec<u8>,
    pub pts: u64,
    pub source: [u32; 2],
}
#[derive(Default)]
pub(crate) struct EncodeState {
    current: Option<(EncodeMode, Encoder, u32)>,
}
impl EncodeState {
    pub fn frame(
        &mut self,
        req: EncodeRequest,
        pts: u64,
        rgb: Option<&[u8]>,
    ) -> Result<Option<EncodedUnit>> {
        let mut idr = req.idr;
        // Focus and refresh feedback change the capture cadence frequently.
        // Retain the reference chain when pixel dimensions are unchanged.
        // Per-frame source timestamps carry the actual variable cadence.
        if self
            .current
            .as_ref()
            .is_none_or(|v| v.0.size != req.mode.size)
        {
            self.current = None;
            let encoder = Encoder::new(req.mode.size, req.mode.fps, req.bitrate, rgb.is_some())?;
            self.current = Some((req.mode, encoder, req.bitrate));
            idr = true;
        }
        let (_, encoder, bitrate) = self.current.as_mut().unwrap();
        // Avoid driver reconfiguration for a tiny change to the measured share.
        let rate = if bitrate.abs_diff(req.bitrate) > *bitrate / 12 {
            *bitrate = req.bitrate;
            req.bitrate
        } else {
            0
        };
        Ok(encoder
            .tick(pts, idr, rate, rgb)?
            .map(|(data, pts)| EncodedUnit {
                data,
                pts,
                source: encoder.source,
            }))
    }
}
pub(super) struct DesktopCapture {
    jobs: mpsc::Sender<(
        EncodeRequest,
        tokio::sync::oneshot::Sender<Result<Option<EncodedUnit>>>,
    )>,
}
impl DesktopCapture {
    pub fn new() -> Self {
        let (jobs, mut rx) = mpsc::channel::<(
            EncodeRequest,
            tokio::sync::oneshot::Sender<Result<Option<EncodedUnit>>>,
        )>(1);
        tokio::task::spawn_blocking(move || {
            let mut desktop = None::<(String, windows::DesktopGuard)>;
            let mut state = EncodeState::default();
            let mut recovery = None::<Instant>;
            while let Some((req, result)) = rx.blocking_recv() {
                let Some(name) = windows::capture_desktop() else {
                    state = EncodeState::default();
                    desktop.take();
                    recovery = None;
                    let _ = result.send(Ok(None));
                    continue;
                };
                if desktop.as_ref().is_none_or(|(previous, _)| *previous != name) {
                    // Destroy desktop-bound DXGI/MF resources before detaching.
                    // The first frame from the new encoder is an IDR frame.
                    state = EncodeState::default();
                    desktop.take();
                    match windows::DesktopGuard::attach() {
                        Ok(guard) => {
                            crate::diagnostics::event("INFO", "desktop_capture", None, "desktop_changed", &name);
                            desktop = Some((name, guard));
                        }
                        Err(_) => { let _ = result.send(Ok(None)); continue; }
                    }
                }
                let frame = state.frame(req, crate::media_clock::source_us(), None);
                let switched = windows::capture_desktop().as_ref() != desktop.as_ref().map(|(name, _)| name);
                let transient = frame.as_ref().err().is_some_and(|error| capture_transition_error(&format!("{error:#}")));
                let retry = frame.is_err() && (switched || (transient && recovery.get_or_insert_with(Instant::now).elapsed() < Duration::from_secs(5)));
                if retry {
                    crate::diagnostics::event("WARN", "desktop_capture", None, "desktop_recovery", "reset DXGI/MF after desktop transition");
                    state = EncodeState::default();
                    desktop.take();
                    std::thread::sleep(Duration::from_millis(100));
                    let _ = result.send(Ok(None));
                } else {
                    if frame.is_ok() { recovery = None; }
                    let _ = result.send(frame);
                }
            }
        });
        Self { jobs }
    }
    pub async fn frame(&self, req: EncodeRequest) -> Result<Option<EncodedUnit>> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.jobs
            .send((req, tx))
            .await
            .map_err(|_| anyhow!("采集线程已停止"))?;
        rx.await?
    }
}
fn capture_transition_error(message: &str) -> bool {
    // DXGI ACCESS_LOST / NOT_CURRENTLY_AVAILABLE and desktop access denied.
    // Encoder/driver failures outside this narrow set remain visible errors.
    ["887A0026", "887A0022", "80070005"].iter().any(|code| message.to_ascii_uppercase().contains(code))
}
impl Sender {
    pub fn request(
        &mut self,
        network: &crate::network::Scheduler,
        camera: bool,
        mode: EncodeMode,
    ) -> EncodeRequest {
        self.frame_period = Duration::from_secs_f64(1.0 / f64::from(mode.fps.max(1)));
        EncodeRequest {
            mode,
            bitrate: self.bitrate(network.video_bitrate(camera)),
            idr: self.feedback.keyframe.swap(false, Ordering::AcqRel),
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    const RED: &[u8] = include_bytes!("../../../tests/fixtures/red-64x64.h264");
    #[test]
    #[ignore = "hardware qualification captures the local desktop without saving frames"]
    fn gdi_desktop_still_encodes_h264_and_decodes() -> Result<()> {
        let _desktop = windows::DesktopGuard::attach()?;
        let mut encoder = Encoder::new_input([640, 360], 30, 4_000_000, 2)?;
        let backend = unsafe { std::ffi::CStr::from_ptr(snow_codec_capture_backend()).to_string_lossy() };
        assert_eq!(backend, "gdi-bgra");
        let mut decoder = Decoder::new().context("系统 H.264 解码器不可用")?;
        for frame in 0..120 {
            if let Some((unit, pts)) = encoder.tick(1_000_000 + frame * 33_333, frame == 0, 0, None)? {
                if let Some(picture) = decoder.picture(&unit, pts, false, false)? {
                    assert!(picture.image.size[0] <= 640 && picture.image.size[1] <= 360);
                    assert!(picture.image.size.iter().all(|dimension| *dimension >= 2));
                    assert!(picture.recording.is_some());
                    return Ok(());
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        bail!("GDI → H.264 硬编码 → 解码没有输出画面");
    }
    #[test]
    fn packet_reordering_handles_rollover_and_expiry() {
        let packet = |seq| Packet {
            header: Header {
                sequence_number: seq,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut q = PacketOrder {
            expected: Some(u16::MAX),
            pending: vec![packet(1), packet(0)],
            ..Default::default()
        };
        assert!(q.take(false).is_none());
        q.pending.push(packet(u16::MAX));
        for expected in [u16::MAX, 0, 1] {
            assert_eq!(q.take(false).unwrap().header.sequence_number, expected);
        }
        q.pending.push(packet(4));
        assert!(q.take(false).is_none());
        assert_eq!(q.take(true).unwrap().header.sequence_number, 4);
    }
    #[cfg(debug_assertions)]
    #[test]
    fn presented_h264_frames_roundtrip_through_mp4() -> Result<()> {
        let mut dec = Decoder::new().context("H.264 decoder unavailable")?;
        let mut recorder = crate::recording::Recorder::default();
        let dir = std::env::temp_dir().join(format!("snowrc-h264-mp4-{}", uuid::Uuid::new_v4()));
        let mut count = 0;
        for i in 0..16 {
            if let Some(pic) = dec.picture(RED, 1_000_000 + i * 33_333, false, false)? {
                let frame = pic
                    .recording
                    .context("decoded frame has no recording data")?;
                recorder.sink.present(&frame);
                if count == 0 {
                    recorder.start(dir.clone(), None, false)?;
                }
                count += 1;
                std::thread::sleep(Duration::from_millis(33));
            }
        }
        recorder.finish_qa()?;
        ensure!(count >= 12);
        crate::recording::verify_qa_mp4(dir.clone(), count, 1)?;
        for entry in std::fs::read_dir(&dir)? {
            std::fs::remove_file(entry?.path())?;
        }
        std::fs::remove_dir(dir)?;
        Ok(())
    }
    #[test]
    fn loss_discards_dependent_frames_until_an_idr() -> Result<()> {
        let mut a = AssemblyRtp::default();
        let packet = |seq, ts, marker, b: Vec<u8>| Packet {
            header: Header {
                sequence_number: seq,
                timestamp: ts,
                marker,
                ..Default::default()
            },
            payload: b.into(),
        };
        assert!(
            a.push(&packet(1, 10, false, vec![0x7c, 0x85, 10]))?
                .is_none()
        );
        assert!(
            a.push(&packet(3, 10, true, vec![0x7c, 0x45, 30]))?
                .is_none()
        );
        assert!(a.push(&packet(4, 11, true, vec![0x41, 0]))?.is_none());
        assert!(a.push(&packet(5, 12, true, vec![0x65, 1]))?.is_some());
        assert!(a.push(&packet(6, 13, true, vec![24, 0])).is_err());
        Ok(())
    }
    #[test]
    fn rtp_timestamp_rollover_preserves_source_clock() {
        let info = StreamInfo::default();
        let origin = u64::from(u32::MAX) * 1000 / 90;
        assert!(info.announce(format!("snowrc-h264:0:{origin}").as_bytes()));
        let next = origin + 20000;
        let decoded = info.time((next * 90 / 1000) as u32).unwrap();
        assert!(decoded.abs_diff(next) < 13);
    }
    #[test]
    fn decodes_real_annex_b_and_keeps_recording_frame() -> Result<()> {
        let mut decoder = Decoder::new().context("系统 H.264 解码器不可用")?;
        for n in 0..5 {
            if let Some(pic) = decoder.picture(RED, 1_000_000 + n * 33_333, false, false)? {
                assert_eq!(pic.image.size, [64, 64]);
                let pixel = if let Some(surface) = pic.recording.as_ref().unwrap().gpu() {
                    let data = surface.download(true)?;
                    egui::Color32::from_rgb(data[0], data[1], data[2])
                } else {
                    pic.image.pixels[0]
                };
                assert!(pixel.r() > 230 && pixel.b() < 25 && pixel.g() < 25);
                assert!(pic.recording.is_some());
                return Ok(());
            }
        }
        bail!("解码器未输出合成画面");
    }
    #[test]
    #[ignore = "hardware qualification using synthetic RGB only"]
    fn synthetic_hardware_roundtrip() -> Result<()> {
        let mode = EncodeMode {
            size: [640, 360],
            fps: 60,
        };
        let mut enc = EncodeState::default();
        let mut dec = Decoder::new().context("no decoder")?;
        let mut rgb = vec![0u8; 640 * 360 * 3];
        let mut shown = 0;
        for n in 0..120 {
            rgb.fill(if n % 2 == 0 { 160 } else { 32 });
            if let Some(frame) = enc.frame(
                EncodeRequest {
                    mode: EncodeMode {
                        fps: if n % 2 == 0 { 30 } else { 60 },
                        ..mode
                    },
                    bitrate: 6_000_000,
                    idr: n == 0,
                },
                1_000_000 + n * 16_667,
                Some(&rgb),
            )? {
                if let Some(pic) = dec.picture(&frame.data, frame.pts, false, true)? {
                    assert_eq!(pic.image.size, [640, 360]);
                    shown += 1;
                }
            }
            assert_eq!(
                enc.current.as_ref().unwrap().0.fps,
                30,
                "cadence change rebuilt encoder"
            );
            std::thread::sleep(Duration::from_millis(16));
        }
        ensure!(shown >= 100, "only {shown} synthetic frames decoded");
        println!("hardware roundtrip decoded {shown} frames");
        Ok(())
    }
}

#[cfg(test)]
mod loopback {
    use super::*;
    use crate::remote::test_signaling::Pair;
    // The fixture emits an independently decodable IDR. No display or sensor is captured.
    const RED: &[u8] = include_bytes!("../../../tests/fixtures/red-64x64.h264");
    async fn transfer(new_host: bool, camera: bool) -> Result<()> {
        let pair = Pair::with_codec(camera, new_host).await?;
        let caller = media_api(APIBuilder::new())?
            .build()
            .new_peer_connection(Default::default())
            .await?;
        let api = if new_host {
            media_api(APIBuilder::new())?
        } else {
            APIBuilder::new()
        };
        let host = api.build().new_peer_connection(Default::default()).await?;
        let (stop, _) = watch::channel(false);
        let (mut viewer, io) = if camera {
            Viewer::new_camera(stop)
        } else {
            Viewer::new(stop)
        };
        let fixture_network = crate::network::Scheduler::default();
        let result=timeout(Duration::from_secs(12),async {
            let send=async {
                let (opened,mut channels)=mpsc::channel(4);
                host.on_data_channel(Box::new(move|c|{let opened=opened.clone();Box::pin(async move{let _=opened.send(c).await;})}));
                let offer=wait_for_signal(&pair.host,&pair.id,false).await?;

                let mut sender=Sender::accept_offer(&host,offer).await?;
                ensure!(sender.is_some()==new_host,"unexpected media capability");
                let sdp=local_sdp(&host,host.create_answer(None).await?).await?;
                pair.host.change(Request::Answer{id:pair.id.clone(),sdp}).await?;
                let video=loop{
                    let channel=channels.recv().await.context("no video channel")?;
                    if channel.label()==if camera {CAMERA}else{VIDEO}{break channel;}
                };
                wait_open(&video).await?;

                loop{
                    if let Some(s)=&mut sender{
                        s.send(RED.to_vec(),crate::media_clock::source_us(),false,&video,&fixture_network,camera).await?;
                    }else{
                        let mut bytes=vec![0,1,0,0];
                        image::codecs::jpeg::JpegEncoder::new(&mut bytes).encode(&vec![100;64*64*3],64,64,image::ExtendedColorType::Rgb8)?;
                        video.send(&bytes.into()).await?;
                    }
                    sleep(Duration::from_millis(20)).await;
                }
                #[allow(unreachable_code)] Ok::<(),anyhow::Error>(())
            };
            tokio::select!{
                r=send=>r,
                r=view(&pair.viewer,&pair.id,&caller,io)=>{r?;bail!("viewer exited without frame");}
                r=async{
                    let found=viewer.frames.wait_for(|f|f.is_some()).await?;
                    let f=found.as_ref().unwrap();
                    ensure!(f.image.size==[64,64] && !f.control && f.recording.is_some(),"incorrect presentation");
                    ensure!(viewer.network_frames.h264.load(Ordering::Acquire)==new_host);
                    Ok(())
                }=>r,
            }
        }).await;
        caller.close().await?;
        host.close().await?;
        result?
    }
    #[tokio::test]
    async fn h264_reaches_normal_viewers_and_legacy_video_is_rejected() -> Result<()> {
        transfer(true, false).await?;
        transfer(true, true).await?;
        let error = transfer(false, false)
            .await
            .expect_err("legacy video must be rejected");
        ensure!(error.to_string().contains("H.264"));
        Ok(())
    }
}
