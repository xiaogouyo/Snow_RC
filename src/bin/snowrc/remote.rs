use super::*;
use eframe::egui;
use image::{ImageFormat, ImageReader};
use std::{
    io::Cursor,
    sync::atomic::{AtomicBool, Ordering},
};
use webrtc::data_channel::data_channel_state::RTCDataChannelState;

#[path = "snowrc_windows.rs"]
pub(crate) mod windows;

pub(super) fn interactive_camera_desktop() -> bool {
    !windows::system_mode() && windows::default_desktop()
}
use windows::Event;
#[path = "connection_status.rs"]
mod connection_status;
#[path = "remote_ui.rs"]
mod window_ui;
pub use connection_status::{Stage as ConnectionStage, Status as ConnectionStatus};

#[path = "video_rtp.rs"]
pub(crate) mod video_rtp;
pub(crate) use video_rtp::media_api;
const VIDEO: &str = "snowrc-video-v1";
const CONTROL: &str = "snowrc-control-v1";
const CAMERA: &str = "snowrc-camera-v1";
#[path = "audio_transport.rs"]
mod audio_transport;
#[path = "camera_transport.rs"]
mod camera_transport;
#[path = "reconnect.rs"]
mod reconnect;
pub use audio_transport::{HostAudio, HostState, host_audio_pair};
pub use camera_transport::share as share_camera;
pub(super) use reconnect::view as reconnect_view;
#[cfg(test)]
const CHUNK: usize = 12 * 1024;
#[cfg(test)]
const MAX_JPEG: usize = 12 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct DesktopSource {
    desktop_pixels: [u32; 2],
}

#[cfg(test)]
impl DesktopSource {
    fn output_size(self, settings: DisplaySettings) -> [u32; 2] {
        let [width, height] = self.desktop_pixels.map(u64::from);
        let (w, h) = (
            u64::from(settings.width).min(width),
            u64::from(settings.height).min(height),
        );
        let size = if w * height <= h * width {
            [w, height * w / width]
        } else {
            [width * h / height, h]
        };
        size.map(|n| (n as u32 & !1).max(2))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DisplaySettings {
    pub width: u32,
    pub height: u32,
    pub quality: u8,
}

impl Default for DisplaySettings {
    fn default() -> Self {
        Self {
            width: 1920,
            height: 1080,
            quality: 85,
        }
    }
}

impl DisplaySettings {
    pub(super) fn adaptive_detail(self, policy: crate::network::Policy) -> bool {
        policy.adaptive_desktop && self.quality < 85
    }

    fn valid(self) -> bool {
        (2..=4096).contains(&self.width)
            && (2..=4096).contains(&self.height)
            && self.width * self.height <= 4096 * 2160
            && (30..=85).contains(&self.quality)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Access {
    View,
    Control,
    Camera,
}

#[derive(Clone)]
struct Picture {
    image: Arc<egui::ColorImage>,
    control: bool,
    recording: Option<crate::recording::Frame>,
}

#[derive(Default)]
#[cfg(test)]
struct Assembly {
    jpeg: Vec<u8>,
    next: u16,
    camera: bool,
}

#[cfg(test)]
impl Assembly {
    fn push(&mut self, packet: &[u8]) -> Option<(Vec<u8>, bool)> {
        let [mode, final_chunk, low, high, payload @ ..] = packet else {
            return None;
        };
        let index = u16::from_le_bytes([*low, *high]);
        if index == 0 {
            self.jpeg.clear();
            self.next = 0;
        }
        if *mode > 1
            || *final_chunk > 1
            || index != self.next
            || index == u16::MAX
            || payload.is_empty()
            || payload.len() > CHUNK
            || self.jpeg.len() + payload.len()
                > if self.camera {
                    crate::camera::MAX_FRAME
                } else {
                    MAX_JPEG
                }
        {
            self.jpeg.clear();
            self.next = 0;
            return None;
        }
        self.next += 1;
        self.jpeg.extend_from_slice(payload);
        if *final_chunk == 1 {
            self.next = 0;
            Some((std::mem::take(&mut self.jpeg), *mode == 1))
        } else {
            None
        }
    }
}

#[cfg(test)]
fn decode_picture(
    bytes: impl AsRef<[u8]>,
    control: bool,
    desktop: Option<DisplaySettings>,
) -> Result<Picture> {
    let reader = || ImageReader::with_format(Cursor::new(bytes.as_ref()), ImageFormat::Jpeg);
    let (width, height) = reader().into_dimensions()?;
    ensure!(
        if let Some(settings) = desktop {
            settings.valid()
                && (1..=settings.width).contains(&width)
                && (1..=settings.height).contains(&height)
        } else {
            crate::camera::Mode {
                width,
                height,
                fps_num: 0,
                fps_den: 1,
            }
            .valid()
        },
        "invalid frame dimensions"
    );
    let image = reader().decode()?.into_rgb8();
    Ok(Picture {
        recording: None,
        image: Arc::new(egui::ColorImage::from_rgb(
            [width as usize, height as usize],
            image.as_raw(),
        )),
        control: control && desktop.is_some(),
    })
}

pub struct Viewer {
    session_id: Arc<std::sync::Mutex<Option<String>>>,
    presentation_queue: std::collections::VecDeque<Picture>,
    #[cfg(test)]
    paint_commits: Vec<crate::recording::Frame>,
    pacer: crate::media_clock::Pacer,
    feedback: watch::Sender<crate::network::Feedback>,
    feedback_next: Instant,
    feedback_good: u8,
    feedback_desired: f64,
    display_hz: f64,
    network: watch::Sender<crate::network::Policy>,
    network_supported: watch::Receiver<bool>,
    network_frames: Arc<crate::network::Frames>,
    recorder: crate::recording::Recorder,
    recording_directory: PathBuf,
    recording_notice: String,
    audio_desired: watch::Sender<Option<String>>,
    audio_state: watch::Receiver<audio_transport::AudioState>,
    recording_with_audio: bool,
    waiting_audio: bool,
    camera: bool,
    status: watch::Sender<ConnectionStatus>,
    closed: bool,
    started: Instant,
    frames: watch::Receiver<Option<Picture>>,
    input: mpsc::Sender<Event>,
    move_input: watch::Sender<Option<Event>>,
    texture: Option<egui::TextureHandle>,
    pending_presentation: Option<crate::recording::Frame>,
    control: bool,
    focused: bool,
    view_only: bool,
    dragging: bool,
    last_modifiers: egui::Modifiers,
    last_frame: Instant,
    stop: watch::Sender<bool>,
    settings: watch::Sender<DisplaySettings>,
    capabilities: watch::Receiver<bool>,
    source: watch::Receiver<Option<DesktopSource>>,
    fit: bool,
    fullscreen: bool,
    toolbar_until: Instant,
    show_stats: bool,
    title: String,
    keyboard: bool,
    input_warning: watch::Receiver<Option<String>>,
}

#[derive(Clone)]
pub struct ViewerIo {
    input_warning: watch::Sender<Option<String>>,
    session_id: Arc<std::sync::Mutex<Option<String>>>,
    feedback: watch::Receiver<crate::network::Feedback>,
    network: watch::Receiver<crate::network::Policy>,
    network_supported: watch::Sender<bool>,
    network_frames: Arc<crate::network::Frames>,
    recording: crate::recording::Sink,
    audio_desired: watch::Receiver<Option<String>>,
    audio_cancel: watch::Sender<Option<String>>,
    audio_state: watch::Sender<audio_transport::AudioState>,
    camera: bool,
    status: watch::Sender<ConnectionStatus>,
    frames: watch::Sender<Option<Picture>>,
    input: Arc<tokio::sync::Mutex<mpsc::Receiver<Event>>>,
    move_input: watch::Receiver<Option<Event>>,
    settings: watch::Receiver<DisplaySettings>,
    capabilities: watch::Sender<bool>,
    source: watch::Sender<Option<DesktopSource>>,
}

impl Drop for Viewer {
    fn drop(&mut self) {
        self.audio_desired.send_replace(None);
        self.recorder.stop();
        let _ = self.stop.send_replace(true);
    }
}

impl Viewer {
    pub(super) fn set_view_only(&mut self, view_only: bool) {
        self.release();
        self.view_only = view_only;
        self.control = false;
        self.keyboard = !view_only;
    }

    fn accepts_control(&self, granted: bool) -> bool {
        granted && !self.camera && !self.view_only
    }

    pub(super) fn is_view_only(&self) -> bool {
        self.view_only
    }

    pub fn prepare_shutdown(&mut self) {
        self.stop_recording();
    }
    pub fn new(stop: watch::Sender<bool>) -> (Self, ViewerIo) {
        let (network, network_rx) = watch::channel(crate::network::Policy::default());
        let (feedback, feedback_rx) = watch::channel(crate::network::Feedback::default());
        let (supported, supported_rx) = watch::channel(false);
        let network_frames = Arc::new(crate::network::Frames::default());
        let recorder = crate::recording::Recorder::default();
        let recording = recorder.sink.clone();
        let (audio_desired, audio_requested) = watch::channel(None);
        let (audio_state, audio_status) = watch::channel(audio_transport::AudioState::Off);
        let (frames, frame_rx) = watch::channel(None);
        let (input, input_rx) = mpsc::channel(96);
        let (moves, move_rx) = watch::channel(None);
        let (settings, settings_rx) = watch::channel(DisplaySettings::default());
        let (capabilities, capabilities_rx) = watch::channel(false);
        let (source, source_rx) = watch::channel(None);
        let (status, _) = watch::channel(ConnectionStatus::phase(ConnectionStage::Requesting));
        let (input_warning, input_warning_rx) = watch::channel(None);
        let session_id = Arc::new(std::sync::Mutex::new(None));
        (
            Self {
                input_warning: input_warning_rx,
                session_id: session_id.clone(),
                presentation_queue: std::collections::VecDeque::new(),
                #[cfg(test)]
                paint_commits: Vec::new(),
                pacer: crate::media_clock::Pacer::new(),
                feedback,
                feedback_next: Instant::now(),
                feedback_good: 0,
                feedback_desired: 0.0,
                display_hz: 60.0,
                network,
                network_supported: supported_rx,
                network_frames: network_frames.clone(),
                recorder,
                recording_directory: crate::recording::default_directory(),
                recording_notice: String::new(),
                audio_desired: audio_desired.clone(),
                audio_state: audio_status,
                recording_with_audio: false,
                waiting_audio: false,
                camera: false,
                status: status.clone(),
                closed: false,
                started: Instant::now(),
                frames: frame_rx,
                input,
                move_input: moves,
                texture: None,
                pending_presentation: None,
                control: false,
                focused: false,
                view_only: false,
                dragging: false,
                last_modifiers: egui::Modifiers::NONE,
                last_frame: Instant::now(),
                stop,
                settings,
                capabilities: capabilities_rx,
                source: source_rx,
                fit: true,
                fullscreen: false,
                toolbar_until: Instant::now(),
                show_stats: false,
                title: "远程桌面".into(),
                keyboard: true,
            },
            ViewerIo {
                input_warning,
                session_id,
                feedback: feedback_rx,
                network: network_rx,
                network_supported: supported,
                network_frames,
                recording,
                audio_desired: audio_requested,
                audio_cancel: audio_desired.clone(),
                audio_state,
                camera: false,
                status,
                frames,
                input: Arc::new(tokio::sync::Mutex::new(input_rx)),
                move_input: move_rx,
                settings: settings_rx,
                capabilities,
                source,
            },
        )
    }

    fn send(&self, event: Event) {
        if self.input.try_send(event).is_err() {
            let _ = self.stop.send_replace(true);
        }
    }

    pub fn set_title(&mut self, title: String) {
        self.title = title;
    }

    pub fn new_camera(stop: watch::Sender<bool>) -> (Self, ViewerIo) {
        let (mut viewer, mut io) = Self::new(stop);
        viewer.camera = true;
        viewer.keyboard = false;
        io.camera = true;
        (viewer, io)
    }

    pub fn with_network(
        stop: watch::Sender<bool>,
        camera: bool,
        network: watch::Sender<crate::network::Policy>,
    ) -> (Self, ViewerIo) {
        let (mut viewer, mut io) = if camera {
            Self::new_camera(stop)
        } else {
            Self::new(stop)
        };
        io.network = network.subscribe();
        viewer.network = network;
        (viewer, io)
    }

    pub fn status_sender(&self) -> watch::Sender<ConnectionStatus> {
        self.status.clone()
    }
    pub(crate) fn resumable_session(&self) -> Option<String> {
        if self.closed || self.stop_requested() || !self.is_active() {
            return None;
        }
        self.session_id
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
    pub fn is_closed(&self) -> bool {
        self.closed
    }
    pub fn is_active(&self) -> bool {
        !matches!(
            self.status.borrow().stage,
            ConnectionStage::Failed | ConnectionStage::Ended
        )
    }
    pub fn stop_requested(&self) -> bool {
        *self.stop.borrow()
    }
    pub fn finish(&mut self, result: &Result<String>) {
        self.stop_recording();
        let stage = self.status.borrow().stage;
        self.release();
        // A peer can send its capture error immediately before closing SCTP.
        // Preserve that first failure when the task finishes cleaning up.
        if stage == ConnectionStage::Failed {
            return;
        }
        let status = match result {
            Err(error) => ConnectionStatus::failure(error, stage),
            Ok(message) => {
                if stage == ConnectionStage::Picture && message != "连接已停止。" {
                    self.status.send_replace(ConnectionStatus::failure(
                        &anyhow!("H.264 首帧未到达前会话已结束"),
                        stage,
                    ));
                    return;
                }
                let mut status = ConnectionStatus::phase(ConnectionStage::Ended);
                status.stopped_by_user = message == "连接已停止。";
                status
            }
        };
        self.status.send_replace(status);
    }

    fn release(&mut self) {
        if self.focused {
            self.send(Event::Release);
        }
        self.focused = false;
        self.dragging = false;
        self.last_modifiers = egui::Modifiers::NONE;
    }

    fn media_age(&self) -> Duration {
        if self.network_frames.h264.load(Ordering::Acquire) && !self.camera {
            let latest = *self
                .network_frames
                .idle_at
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            return latest
                .map_or(self.last_frame, |t| t.max(self.last_frame))
                .elapsed();
        }
        self.last_frame.elapsed()
    }

    fn stale_after(&self) -> Duration {
        Duration::from_secs(if self.camera { 30 } else { 5 })
    }

    pub fn show_window(&mut self, ctx: &egui::Context) {
        self.tick_recording();
        let title = self.title.clone();
        ctx.show_viewport_immediate(
            egui::ViewportId::from_hash_of(if self.camera {
                "snowrc_camera"
            } else {
                "snowrc_remote"
            }),
            egui::ViewportBuilder::default()
                .with_icon(crate::desktop::branding::window_icon())
                .with_title(format!(
                    "{title} · {} · SnowRC",
                    if self.camera {
                        "设备摄像头"
                    } else {
                        "远程桌面"
                    }
                ))
                .with_inner_size([1120.0, 720.0])
                .with_min_inner_size([640.0, 420.0])
                .with_decorations(false),
            |ctx, class| {
                let focused = self.is_active()
                    && ctx.input(|i| {
                        i.viewport().focused.unwrap_or(i.focused)
                            && !i.viewport().minimized.unwrap_or(false)
                    });
                self.network.send_if_modified(|policy| {
                    let next = policy.focus(self.camera, focused);
                    if next != *policy {
                        *policy = next;
                        true
                    } else {
                        false
                    }
                });
                if ctx.input(|i| i.viewport().close_requested()) {
                    self.network
                        .send_modify(|policy| *policy = policy.focus(self.camera, false));
                    self.closed = true;
                    self.stop_recording();
                    self.release();
                    let _ = self.stop.send_replace(true);
                    return;
                }
                let content = |this: &mut Self, ctx: &egui::Context| {
                    this.window_chrome(ctx);
                    egui::CentralPanel::default()
                        .frame(
                            egui::Frame::new()
                                .fill(
                                    if this.fullscreen
                                        && this.texture.is_some()
                                        && this.is_active()
                                        && this.media_age() <= this.stale_after()
                                    {
                                        egui::Color32::BLACK
                                    } else {
                                        crate::desktop::design::BACKGROUND
                                    },
                                )
                                .inner_margin(0),
                        )
                        .show(ctx, |ui| {
                            let central_status = this.texture.is_none()
                                || !this.is_active()
                                || this.media_age() > this.stale_after();
                            if this.fit || central_status {
                                this.show(ui);
                            } else {
                                egui::ScrollArea::both()
                                    .auto_shrink([false, false])
                                    .show(ui, |ui| this.show(ui));
                            }
                        });
                };
                if class == egui::ViewportClass::Embedded {
                    egui::Window::new(&title)
                        .default_size([1000.0, 650.0])
                        .show(ctx, |ui| {
                            self.show(ui);
                        });
                } else {
                    content(self, ctx);
                }
                ctx.request_repaint_after(if self.is_active() {
                    Duration::from_secs_f64(1.0 / f64::from(self.network.borrow().fps(self.camera)))
                } else {
                    Duration::from_secs(1)
                });
            },
        );
    }

    pub fn show(&mut self, ui: &mut egui::Ui) {
        if Instant::now() >= self.feedback_next {
            self.feedback_next = Instant::now() + Duration::from_secs(1);
            self.display_hz = crate::media_clock::monitor_hz();
            let policy = *self.network.borrow();
            let requested = self
                .network_frames
                .target(policy.fps(self.camera))
                .min(self.display_hz);
            let (ms, queue, _, _, _) = self.recorder.sink.metrics();
            let mut feedback = *self.feedback.borrow();
            let adaptive_detail = !self.camera && self.settings.borrow().adaptive_detail(policy);
            if !adaptive_detail {
                feedback.max_width = 1920;
            }
            if (self.feedback_desired - requested).abs() > 0.01 {
                self.feedback_desired = requested;
                feedback.fps = requested;
                self.feedback_good = 0;
            }
            // Arrival FPS also reflects the sender and the link. Feeding it back
            // as a receiver limit makes every slow frame lower the next target.
            let stressed = queue > 4 || ms * feedback.fps > 800.0;
            if stressed {
                self.feedback_good = 0;
                if adaptive_detail && feedback.max_width > 640 {
                    feedback.max_width = match feedback
                        .max_width
                        .min(self.texture.as_ref().map_or(1920, |t| t.size()[0] as u32))
                    {
                        1920 => 1600,
                        1600 => 1280,
                        1280 => 960,
                        _ => 640,
                    };
                } else {
                    feedback.fps = (if ms > 0.0 {
                        800.0 / ms
                    } else {
                        feedback.fps * 0.8
                    })
                    .min(feedback.fps * 0.8)
                    .clamp(1.0, 120.0);
                }
            } else {
                self.feedback_good = self.feedback_good.saturating_add(1);
                if self.feedback_good >= 3 {
                    self.feedback_good = 0;
                    feedback.fps = (feedback.fps + (feedback.fps * 0.2).max(5.0)).min(requested);
                    if feedback.fps >= requested && feedback.max_width < 1920 {
                        feedback.max_width = match feedback
                            .max_width
                            .min(self.texture.as_ref().map_or(1920, |t| t.size()[0] as u32))
                        {
                            640 => 960,
                            960 => 1280,
                            1280 => 1600,
                            _ => 1920,
                        };
                    }
                }
            }
            feedback.fps = feedback.fps.min(requested).max(1.0);
            self.feedback.send_replace(feedback);
        }
        let rate = self.feedback.borrow().fps;
        if self.frames.has_changed().unwrap_or(false)
            && let Some(frame) = self.frames.borrow_and_update().as_ref()
        {
            self.presentation_queue.push_back(frame.clone());
            while self.presentation_queue.len() > 3 {
                self.presentation_queue.pop_front();
            }
            while self.presentation_queue.len() > 1
                && self
                    .presentation_queue
                    .iter()
                    .map(|f| f.image.pixels.len() * 4)
                    .sum::<usize>()
                    > 64 * 1024 * 1024
            {
                self.presentation_queue.pop_front();
            }
        }
        let due = self.pacer.due(Instant::now(), rate);
        if due {
            let mut selected = None;
            while let Some(front) = self.presentation_queue.front() {
                let pts = front.recording.as_ref().and_then(|f| f.source_us);
                if !self.pacer.source_ready(pts, Instant::now()) {
                    break;
                }
                selected = self.presentation_queue.pop_front();
            }
            if let Some(frame) = selected {
                let limit = ui.input(|i| i.max_texture_side);
                if frame.image.size.iter().any(|side| *side > limit) {
                    let message = if self.camera {
                        "摄像头分辨率超出当前显卡纹理上限"
                    } else {
                        "桌面分辨率超出当前显卡纹理上限，请选择较低的传输分辨率"
                    };
                    self.status.send_replace(ConnectionStatus::failure(
                        &anyhow!(message),
                        ConnectionStage::Picture,
                    ));
                    let _ = self.stop.send_replace(true);
                    ui.ctx().request_repaint();
                    return;
                }
                self.control = self.accepts_control(frame.control);
                self.pending_presentation = frame.recording.clone();
                self.last_frame = Instant::now();
                if frame.recording.as_ref().and_then(|f| f.gpu()).is_some() {
                    if self
                        .texture
                        .as_ref()
                        .is_none_or(|t| t.size() != frame.image.size)
                    {
                        self.texture = Some(ui.ctx().load_texture(
                            "h264_screen",
                            egui::ColorImage::new(frame.image.size, egui::Color32::BLACK),
                            egui::TextureOptions::LINEAR,
                        ));
                    }
                } else {
                    match &mut self.texture {
                        Some(texture) => texture.set(
                            egui::ImageData::Color(frame.image.clone()),
                            egui::TextureOptions::LINEAR,
                        ),
                        None => {
                            self.texture = Some(ui.ctx().load_texture(
                                "remote_screen",
                                egui::ImageData::Color(frame.image.clone()),
                                egui::TextureOptions::LINEAR,
                            ))
                        }
                    }
                }
            }
        }
        if due && let Some(frame) = &mut self.pending_presentation {
            frame.schedule();
        }
        ui.ctx().request_repaint_after(self.pacer.delay());
        let status = self.status.borrow().clone();
        let stalled = self.texture.is_some() && self.media_age() > self.stale_after();
        if self.texture.is_none()
            || matches!(
                status.stage,
                ConnectionStage::Failed | ConnectionStage::Ended
            )
            || stalled
        {
            self.release();
            let area = ui.available_rect_before_wrap();
            let width = area.width().min(560.0) - 40.0;
            let panel = egui::Rect::from_center_size(area.center(), egui::vec2(width, 310.0));
            ui.scope_builder(egui::UiBuilder::new().max_rect(panel), |ui| {
                ui.vertical_centered(|ui| {
                    ui.add_space(8.0);
                    if let Some(error) = &status.diagnostic {
                        ui.label(
                            egui::RichText::new(error.code)
                                .size(14.0)
                                .color(crate::desktop::design::ERROR),
                        );
                        ui.add_space(12.0);
                        ui.heading(error.title);
                        ui.add_space(14.0);
                        ui.label(error.reason);
                        ui.add_space(14.0);
                        ui.label(
                            egui::RichText::new(error.suggestion)
                                .color(crate::desktop::design::MUTED),
                        );
                        ui.add_space(16.0);
                        ui.small(format!("失败阶段：{}", error.stage.label()));
                        ui.hyperlink_to("查看错误码说明", format!("https://rc.snoweven.com/errors.html#{}", error.code));
                        if ui.button("复制错误信息").clicked() {
                            ui.ctx().copy_text(format!(
                                "SnowRC {}\n{}：{}\n失败阶段：{}\n{}",
                                env!("CARGO_PKG_VERSION"),
                                error.code,
                                error.title,
                                error.stage.label(),
                                error.reason
                            ));
                        }
                    } else if status.stage == ConnectionStage::Ended {
                        ui.heading(if status.stopped_by_user {
                            "连接已停止"
                        } else {
                            "远程会话已结束"
                        });
                        ui.add_space(16.0);
                        ui.label(if status.stopped_by_user {
                            "你已停止本次连接。"
                        } else {
                            "对方已结束共享，或会话已过期。"
                        });
                        ui.label("主窗口仍可使用；请关闭此窗口后重新连接。");
                    } else if stalled {
                        ui.spinner();
                        ui.heading("画面暂时中断");
                        ui.add_space(12.0);
                        ui.label(if self.camera {
                            "超过 30 秒未收到摄像头画面，正在等待恢复。"
                        } else {
                            "超过 5 秒未收到新画面，键鼠已暂停。"
                        });
                        ui.label(if self.camera {
                            "请检查对方摄像头、带宽及共享状态。"
                        } else {
                            "正在等待恢复，请检查对方是否锁屏或网络不稳定。"
                        });
                    } else {
                        ui.spinner();
                        ui.add_space(12.0);
                        ui.heading(status.stage.label());
                        ui.add_space(14.0);
                        ui.label(match status.stage {
                            ConnectionStage::Requesting => "正在验证识别信息并创建协助请求。",
                            ConnectionStage::Approval => {
                                if self.camera {
                                    "请让对方选择摄像头并确认允许共享。"
                                } else {
                                    "临时协助需对方确认。免确认连接请确保两端登录同一账号、被控端已开启无人值守且后台服务在线。"
                                }
                            }
                            ConnectionStage::AuthorizedHost => {
                                "设备已授权，正在等待被控端建立连接。"
                            }
                            ConnectionStage::Negotiating => {
                                "双方正在协商连接，请保持两端程序运行。"
                            }
                            _ => "连接准备完成，等待第一帧远程画面。",
                        });
                    }
                    ui.add_space(12.0);
                    ui.small(format!(
                        "本次连接已用时 {} 秒",
                        self.started.elapsed().as_secs()
                    ));
                });
            });
            return;
        }
        let texture = self.texture.as_ref().unwrap();
        let size = texture.size_vec2();
        let scale = if self.fit {
            (ui.available_width() / size.x).min(ui.available_height().max(1.0) / size.y)
        } else {
            1.0 / ui.ctx().pixels_per_point()
        };
        let image_size = size * scale;
        if self.fit {
            ui.add_space(((ui.available_height() - image_size.y) * 0.5).max(0.0));
        }
        let x_offset = if self.fit {
            ((ui.available_width() - image_size.x) * 0.5).max(0.0)
        } else {
            0.0
        };
        let surface = self
            .pending_presentation
            .as_ref()
            .and_then(|f| f.gpu())
            .cloned();
        let prepare = surface
            .as_ref()
            .map(|_| ui.painter().add(egui::Shape::Noop));
        let uploaded = surface.as_ref().map(|_| Arc::new(AtomicBool::new(false)));
        let response = ui
            .horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                ui.add_space(x_offset);
                ui.add(
                    egui::Image::new((texture.id(), image_size))
                        .sense(egui::Sense::click_and_drag()),
                )
            })
            .inner;
        if let (Some(idx), Some(surface), Some(uploaded)) = (prepare, surface, uploaded.clone()) {
            let texture = texture.id();
            let stats = self.network_frames.clone();
            ui.painter().set(
                idx,
                egui::PaintCallback {
                    rect: response.rect,
                    callback: Arc::new(eframe::egui_glow::CallbackFn::new(move |_, painter| {
                        let ok = painter
                            .texture(texture)
                            .is_some_and(|t| surface.paint(t.0.get()));
                        uploaded.store(ok, Ordering::Release);
                        if !ok {
                            stats.gpu_failed.store(true, Ordering::Release);
                        }
                    })),
                },
            );
        }
        if ui.is_rect_visible(response.rect)
            && let Some(mut frame) = self.pending_presentation.clone()
        {
            frame.rate = self.feedback.borrow().fps;
            #[cfg(test)]
            self.paint_commits.push(frame.clone());
            let sink = self.recorder.sink.clone();
            ui.painter().add(egui::PaintCallback {
                rect: response.rect,
                callback: Arc::new(eframe::egui_glow::CallbackFn::new(move |_, _| {
                    // Runs after the preceding remote image has been processed
                    // by the real GL renderer, not during UI layout/sizing.
                    if uploaded
                        .as_ref()
                        .is_none_or(|ok| ok.load(Ordering::Acquire))
                    {
                        sink.present(&frame);
                    }
                })),
            });
        }
        let can_control = !self.camera
            && self.control
            && self.keyboard
            && self.media_age() < Duration::from_secs(5);
        let (events, window_focused, modifiers) =
            ui.input(|state| (state.events.clone(), state.focused, state.modifiers));
        let quit = events.iter().any(|event| matches!(event, egui::Event::Key {key: egui::Key::Escape, pressed: true, modifiers, ..} if modifiers.shift));
        let outside = events.iter().any(|event| matches!(event, egui::Event::PointerButton {pos, pressed: true, ..} if !response.rect.contains(*pos)));
        if self.focused && (!window_focused || quit || outside || !can_control) {
            self.send(Event::Release);
            self.focused = false;
            self.dragging = false;
            self.last_modifiers = egui::Modifiers::NONE;
        }
        if !can_control || !window_focused || quit {
            return;
        }
        let coordinates = |pos: egui::Pos2| {
            let offset = pos - response.rect.min;
            (
                ((offset.x / response.rect.width()).clamp(0.0, 1.0) * 65535.0) as u16,
                ((offset.y / response.rect.height()).clamp(0.0, 1.0) * 65535.0) as u16,
            )
        };
        if self.focused {
            self.modifiers(modifiers);
        }
        for event in events {
            match event {
                egui::Event::PointerMoved(pos)
                    if self.focused && (response.rect.contains(pos) || self.dragging) =>
                {
                    let (x, y) = coordinates(pos);
                    self.move_input.send_replace(Some(Event::Move(x, y)));
                }
                egui::Event::PointerButton {
                    pos,
                    button,
                    pressed,
                    modifiers,
                } => {
                    let button = match button {
                        egui::PointerButton::Primary => 0,
                        egui::PointerButton::Secondary => 1,
                        egui::PointerButton::Middle => 2,
                        _ => continue,
                    };
                    if pressed && response.rect.contains(pos) {
                        self.focused = true;
                    }
                    if self.focused && (response.rect.contains(pos) || !pressed) {
                        self.modifiers(modifiers);
                        self.dragging = pressed;
                        let (x, y) = coordinates(pos);
                        self.send(Event::Button(x, y, button, pressed));
                    }
                }
                egui::Event::MouseWheel { delta, .. }
                    if self.focused && response.hovered() && delta.y != 0.0 =>
                {
                    self.send(Event::Wheel(if delta.y > 0.0 { 120 } else { -120 }))
                }
                egui::Event::Key {
                    key,
                    physical_key,
                    pressed,
                    modifiers,
                    ..
                } if self.focused => {
                    self.modifiers(modifiers);
                    if let Some(code) = virtual_key(physical_key.unwrap_or(key)) {
                        self.send(Event::Key(code, pressed));
                    }
                }
                _ => {}
            }
        }
    }

    fn modifiers(&mut self, current: egui::Modifiers) {
        for (key, old, new) in [
            (0x10, self.last_modifiers.shift, current.shift),
            (0x11, self.last_modifiers.ctrl, current.ctrl),
            (0x12, self.last_modifiers.alt, current.alt),
        ] {
            if old != new {
                self.send(Event::Key(key, new));
            }
        }
        self.last_modifiers = current;
    }
}

fn virtual_key(key: egui::Key) -> Option<u16> {
    use egui::Key::*;
    Some(match key {
        Backspace => 0x08,
        Tab => 0x09,
        Enter => 0x0d,
        Escape => 0x1b,
        Space => 0x20,
        PageUp => 0x21,
        PageDown => 0x22,
        End => 0x23,
        Home => 0x24,
        ArrowLeft => 0x25,
        ArrowUp => 0x26,
        ArrowRight => 0x27,
        ArrowDown => 0x28,
        Insert => 0x2d,
        Delete => 0x2e,
        Num0 => 0x30,
        Num1 => 0x31,
        Num2 => 0x32,
        Num3 => 0x33,
        Num4 => 0x34,
        Num5 => 0x35,
        Num6 => 0x36,
        Num7 => 0x37,
        Num8 => 0x38,
        Num9 => 0x39,
        A => 0x41,
        B => 0x42,
        C => 0x43,
        D => 0x44,
        E => 0x45,
        F => 0x46,
        G => 0x47,
        H => 0x48,
        I => 0x49,
        J => 0x4a,
        K => 0x4b,
        L => 0x4c,
        M => 0x4d,
        N => 0x4e,
        O => 0x4f,
        P => 0x50,
        Q => 0x51,
        R => 0x52,
        S => 0x53,
        T => 0x54,
        U => 0x55,
        V => 0x56,
        W => 0x57,
        X => 0x58,
        Y => 0x59,
        Z => 0x5a,
        F1 => 0x70,
        F2 => 0x71,
        F3 => 0x72,
        F4 => 0x73,
        F5 => 0x74,
        F6 => 0x75,
        F7 => 0x76,
        F8 => 0x77,
        F9 => 0x78,
        F10 => 0x79,
        F11 => 0x7a,
        F12 => 0x7b,
        Semicolon => 0xba,
        Equals | Plus => 0xbb,
        Comma => 0xbc,
        Minus => 0xbd,
        Period => 0xbe,
        Slash => 0xbf,
        Backtick => 0xc0,
        OpenBracket => 0xdb,
        Backslash => 0xdc,
        CloseBracket => 0xdd,
        Quote => 0xde,
        _ => return None,
    })
}

async fn monitor(
    backend: &Backend,
    id: &str,
    peer: &RTCPeerConnection,
    frames: Option<&crate::network::Frames>,
) -> Result<()> {
    use webrtc::peer_connection::peer_connection_state::RTCPeerConnectionState::*;
    let mut previous = None;
    let mut disconnected_since = None;
    let mut signaling_failed_since = None;
    loop {
        match backend.session(id).await {
            Ok(session) => {
                if session.status != Status::Approved {
                    return Ok(());
                }
                if signaling_failed_since.take().is_some() {
                    crate::diagnostics::event(
                        "INFO",
                        "monitor",
                        Some(id),
                        "signaling_recovered",
                        "media session preserved",
                    );
                }
            }
            Err(error) => {
                if !transient_signaling_error(&error) {
                    return Err(error);
                }
                let since = signaling_failed_since.get_or_insert_with(|| {
                    crate::diagnostics::error("signaling_retry", Some(id), &error);
                    Instant::now()
                });
                // Below the host's 180-second lease; never extend authorization locally.
                if since.elapsed() >= Duration::from_secs(30) {
                    return Err(error);
                }
            }
        }
        match peer.connection_state() {
            Disconnected => {
                let since = disconnected_since.get_or_insert_with(Instant::now);
                ensure!(since.elapsed() < Duration::from_secs(5), "远程连接已断开");
            }
            Failed | Closed => bail!("远程连接已断开"),
            _ => disconnected_since = None,
        }
        let _ = backend.record_path(id, peer, &mut previous).await;
        if let Some(frames) = frames {
            use webrtc::stats::StatsReportType;
            let report = peer.get_stats().await;
            let selected = report
                .reports
                .values()
                .filter_map(|stat| match stat {
                    StatsReportType::CandidatePair(pair) if pair.nominated => Some(pair),
                    _ => None,
                })
                .max_by_key(|p| p.last_packet_received_timestamp);
            let rtt = selected
                .filter(|p| p.responses_received > 0 && p.current_round_trip_time > 0.0)
                .map(|p| p.current_round_trip_time * 1000.0);
            let protocol = selected
                .and_then(|p| report.reports.get(&p.local_candidate_id))
                .and_then(|s| match s {
                    StatsReportType::LocalCandidate(c) => Some(if c.relay_protocol.is_empty() {
                        c.network_type.to_string()
                    } else {
                        c.relay_protocol.clone()
                    }),
                    _ => None,
                });
            *frames.protocol.lock().unwrap_or_else(|e| e.into_inner()) = protocol;
            *frames.rtt_ms.lock().unwrap_or_else(|e| e.into_inner()) = rtt;
            *frames.relayed.lock().unwrap_or_else(|e| e.into_inner()) = previous;
        }
        sleep(POLL).await;
    }
}

fn input_notice(data: &[u8], warning: &watch::Sender<Option<String>>) -> bool {
    if data == b"snowrc-input-ok" {
        warning.send_replace(None);
        return true;
    }
    if let Ok(text) = std::str::from_utf8(data)
        && let Some(reason) = text.strip_prefix("snowrc-input-error:")
        && reason.len() <= 2048
    {
        crate::diagnostics::event("ERROR", "input", None, "RC-207", reason);
        warning.send_replace(Some(reason.to_owned()));
        return true;
    }
    false
}

fn transient_signaling_error(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause.downcast_ref::<reqwest::Error>().is_some_and(|error| {
            error.is_timeout()
                || error.is_connect()
                || error.is_body()
                || error
                    .status()
                    .is_some_and(|status| status.is_server_error() || status.as_u16() == 429)
        })
    })
}

// Keep SCTP callbacks available for chunks, control messages and ACKs while
// the blocking decoder runs. One pending JPEG bounds memory and frame age.
#[cfg(test)]
type EncodedPicture = (Arc<Vec<u8>>, bool, Option<DisplaySettings>);

#[cfg(test)]
async fn decode_stream(
    mut latest: watch::Receiver<Option<EncodedPicture>>,
    frames: watch::Sender<Option<Picture>>,
    status: watch::Sender<ConnectionStatus>,
    clock: Arc<std::sync::Mutex<Instant>>,
) -> Result<()> {
    while latest.changed().await.is_ok() {
        let Some((jpeg, control, settings)) = latest.borrow_and_update().clone() else {
            continue;
        };
        let decoded = tokio::task::spawn_blocking(move || -> Result<_> {
            let mut picture = decode_picture(jpeg.as_slice(), control, settings)?;
            let [width, height] = picture.image.size;
            picture.recording = Some(crate::recording::Frame::new(
                jpeg,
                width as u32,
                height as u32,
            ));
            Ok(picture)
        })
        .await?;
        // Old frames may still be in flight after requesting a smaller size.
        if let Ok(picture) = decoded {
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
        }
    }
    Ok(())
}

async fn wait_open(channel: &RTCDataChannel) -> Result<()> {
    timeout(Duration::from_secs(25), async {
        loop {
            match channel.ready_state() {
                RTCDataChannelState::Open => return Ok(()),
                RTCDataChannelState::Closed => bail!("远程桌面通道已关闭"),
                _ => sleep(Duration::from_millis(50)).await,
            }
        }
    })
    .await
    .context("远程桌面通道连接超时")?
}

pub async fn view(
    backend: &Backend,
    id: &str,
    peer: &RTCPeerConnection,
    io: ViewerIo,
) -> Result<()> {
    crate::diagnostics::event(
        "INFO",
        "viewer",
        Some(id),
        "starting",
        if io.camera { "camera" } else { "desktop" },
    );
    let result = view_inner(backend, id, peer, io).await;
    if let Err(error) = &result {
        crate::diagnostics::error("viewer", Some(id), error);
    }
    crate::diagnostics::event("INFO", "viewer", Some(id), "ended", "");
    result
}

async fn view_inner(
    backend: &Backend,
    id: &str,
    peer: &RTCPeerConnection,
    mut io: ViewerIo,
) -> Result<()> {
    if io.camera {
        return camera_transport::view(backend, id, peer, io).await;
    }
    let video = peer.create_data_channel(VIDEO, None).await?;
    let control = peer.create_data_channel(CONTROL, None).await?;
    let last_picture = Arc::new(std::sync::Mutex::new(Instant::now()));
    let tracks = video_rtp::subscribe(peer, backend.session(id).await?.h264).await?;
    let info = Arc::new(video_rtp::StreamInfo::default());
    let media = video_rtp::receive(
        peer,
        tracks,
        info.clone(),
        video.clone(),
        io.frames.clone(),
        io.status.clone(),
        io.network_frames.clone(),
        false,
        last_picture.clone(),
    );
    let heartbeat = last_picture.clone();
    let qos_supported = io.network_supported.clone();
    let network_frames = io.network_frames.clone();
    let weak = Arc::downgrade(&video);
    let current_settings = io.settings.clone();
    let protocol_status = io.status.clone();
    let input_session = id.to_owned();

    video.on_message(Box::new(move |message| {
        let info = info.clone();
        let heartbeat = heartbeat.clone();
        let protocol_status = protocol_status.clone();
        let input_warning = io.input_warning.clone();
        let input_session = input_session.clone();

        let video = weak.clone();
        let capabilities = io.capabilities.clone();
        let source = io.source.clone();
        let settings = current_settings.clone();

        let qos_supported = qos_supported.clone();
        let network_frames = network_frames.clone();
        Box::pin(async move {
            if message.is_string {
                if let Ok(text) = std::str::from_utf8(&message.data)
                    && let Some(context) = text.strip_prefix("snowrc-host-input-context:")
                    && context.len() <= 2048
                {
                    crate::diagnostics::event("INFO", "input", Some(&input_session), "host_context", context);
                    return;
                }
                if input_notice(&message.data, &input_warning) {
                    return;
                }
                if let Ok(text) = std::str::from_utf8(&message.data)
                    && let Some(reason) = text.strip_prefix("snowrc-codec:")
                    && reason.len() <= 2048
                {
                    *network_frames
                        .codec_reason
                        .lock()
                        .unwrap_or_else(|e| e.into_inner()) = Some(reason.into());
                    let stage = protocol_status.borrow().stage;
                    if stage != ConnectionStage::Failed {
                        protocol_status.send_replace(ConnectionStatus::failure(
                            &anyhow!(reason.to_owned()),
                            stage,
                        ));
                    }
                    return;
                }
                if info.announce(&message.data) {
                    return;
                }
                if message.data.as_ref() == b"snowrc-desktop-idle"
                    && network_frames.h264.load(Ordering::Acquire)
                {
                    *network_frames
                        .idle_at
                        .lock()
                        .unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
                    *heartbeat.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
                    return;
                }
                if crate::network::supported(&message.data) {
                    qos_supported.send_replace(true);
                }
                if message.data.as_ref() == b"snowrc-display-v2" {
                    capabilities.send_replace(true);
                    // The host may have installed its handler after our initial send.
                    let current = *settings.borrow();
                    if let Some(video) = video.upgrade()
                        && let Ok(json) = serde_json::to_string(&current)
                    {
                        let _ = video.send_text(json).await;
                    }
                } else if message.data.len() <= 128
                    && let Ok(report) = serde_json::from_slice::<DesktopSource>(&message.data)
                    && report.desktop_pixels.iter().all(|&n| n > 0)
                {
                    source.send_replace(Some(report));
                }
                return;
            }
            let stage = protocol_status.borrow().stage;
            protocol_status.send_replace(ConnectionStatus::failure(
                &anyhow!("对端发送了不支持的视频格式，请使用 H.264"),
                stage,
            ));
        })
    }));
    let sdp = local_sdp(peer, peer.create_offer(None).await?).await?;
    backend
        .change(Request::Offer { id: id.into(), sdp })
        .await?;
    peer.set_remote_description(RTCSessionDescription::answer(
        timeout(Duration::from_secs(30), wait_for_signal(backend, id, true))
            .await
            .context("连接协商超时")??,
    )?)
    .await?;
    io.status
        .send_replace(ConnectionStatus::phase(ConnectionStage::Picture));
    tokio::select! {
        _ = async {media.await;std::future::pending::<()>().await} => Ok(()),

        result = monitor(backend,id,peer,Some(&io.network_frames)) => result,
        result = async {
            let mut input = io.input.lock().await;
            while input.try_recv().is_ok() {}
            wait_open(&video).await?;
            wait_open(&control).await?;
            *last_picture.lock().unwrap_or_else(|e|e.into_inner())=Instant::now();
            video.send_text("snowrc-display-query").await?;
            let initial = *io.settings.borrow_and_update();
            video.send_text(serde_json::to_string(&initial)?).await?;
            crate::network::query(&video).await?;
            let policy=*io.network.borrow_and_update();crate::network::send_policy(&video,policy).await?;
            let mut queried=Instant::now();
            let mut feedback_due=Instant::now();
            let mut interval = tokio::time::interval(Duration::from_millis(32));
            let mut first_input = true;
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                let event = tokio::select! {
                    biased;
                    changed=io.network.changed()=>{if changed.is_err(){break;}let policy=*io.network.borrow_and_update();crate::network::send_policy(&video,policy).await?;continue;},
                    changed=io.settings.changed()=>{
                        if changed.is_err(){break;}
                        let settings=*io.settings.borrow_and_update();
                        if settings.valid(){video.send_text(serde_json::to_string(&settings)?).await?;}
                        continue;
                    },
                    event = input.recv() => event,
                    _ = interval.tick() => {
                        if Instant::now() >= feedback_due {
                            let feedback=*io.feedback.borrow();
                            crate::network::send_feedback(&video,false,feedback).await?;
                            feedback_due=Instant::now()+Duration::from_secs(1);
                        }
                        if !*io.network_supported.borrow() && queried.elapsed()>Duration::from_secs(2){crate::network::query(&video).await?;let policy=*io.network.borrow();crate::network::send_policy(&video,policy).await?;queried=Instant::now();}
                        ensure!(last_picture.lock().unwrap_or_else(|e|e.into_inner()).elapsed()<Duration::from_secs(20),"画面接收超时");
                        if control.buffered_amount().await > 2048 || !io.move_input.has_changed().unwrap_or(false) { continue; }
                        io.move_input.borrow_and_update().clone()
                    },
                };
                let Some(event) = event else { break; };
                ensure!(control.buffered_amount().await <= 8192, "键鼠队列拥堵，已断开");
                control.send_text(serde_json::to_string(&event)?).await?;
                if first_input {
                    first_input = false;
                    crate::diagnostics::event("INFO", "input", Some(id), "first_sent", "control channel");
                }
            }
            Ok(())
        } => result,
    }
}

pub async fn share(
    backend: &Backend,
    id: &str,
    peer: &RTCPeerConnection,
    access: Access,
    network: Arc<crate::network::Scheduler>,
) -> Result<()> {
    let result = if !windows::system_mode() && super::desktop::windows_service::installed() && access != Access::Camera {
        // Delegate capture as well as input, so UAC/lock transitions cannot
        // strand capture in the unelevated UI's old desktop.
        backend.change(Request::AllowReconnect { id: id.into(), control: access == Access::Control }).await?;
        super::desktop::windows_service::system_host::input_agent::share(backend, id, access == Access::Control).await
    } else { share_inner(backend, id, peer, access, network).await };
    if let Err(error) = &result {
        crate::diagnostics::error("desktop_host", Some(id), error);
    }
    crate::diagnostics::event("INFO", "desktop_host", Some(id), "ended", "");
    result
}

async fn share_inner(
    backend: &Backend,
    id: &str,
    peer: &RTCPeerConnection,
    access: Access,
    network: Arc<crate::network::Scheduler>,
) -> Result<()> {
    crate::diagnostics::event("INFO", "desktop_host", Some(id), "starting", "H.264/SRTP");
    let _network_lease = network.register(false);
    ensure!(access != Access::Camera, "摄像头必须使用独立通道");
    if let Err(error) = backend
        .change(Request::AllowReconnect {
            id: id.into(),
            control: access == Access::Control,
        })
        .await
    {
        crate::diagnostics::error("reconnect_grant", Some(id), &error);
    }
    if access == Access::Control && windows::system_mode() {
        let permitted: bool = backend.call(Request::InputPermission { id: id.into() }).await?;
        ensure!(permitted, "此会话未授权桌面控制，系统输入代理未启动");
    }
    ensure!(
        windows::default_desktop() || windows::system_mode(),
        "Windows 桌面已锁定或不可用"
    );
    let (channels, mut received) = mpsc::channel(4);
    peer.on_data_channel(Box::new(move |channel| {
        let channels = channels.clone();
        Box::pin(async move {
            if !matches!(channel.label(), VIDEO | CONTROL)
                || channels.try_send(channel.clone()).is_err()
            {
                let _ = channel.close().await;
            }
        })
    }));
    let offer = wait_for_signal(backend, id, false).await?;
    let mut stream = video_rtp::Sender::accept_offer(peer, offer).await?;
    let sdp = local_sdp(peer, peer.create_answer(None).await?).await?;
    backend
        .change(Request::Answer { id: id.into(), sdp })
        .await?;
    tokio::select! {
        result = monitor(backend,id,peer,None) => result,
        result = async {
            let (video,control) = timeout(Duration::from_secs(25), async {
                let mut video = None;
                let mut control = None;
                while let Some(channel) = received.recv().await {
                    match channel.label() {
                        VIDEO if video.is_none() => video = Some(channel),
                        CONTROL if control.is_none() => control = Some(channel),
                        _ => { let _ = channel.close().await; }
                    }
                    if video.is_some() && control.is_some() { return video.zip(control); }
                }
                None
            }).await.context("对方需要升级到支持远程桌面的版本")?.context("远程桌面通道不可用")?;
            wait_open(&video).await?;
            wait_open(&control).await?;
            video.send_text(format!("snowrc-host-input-context:{}", windows::host_input_context())).await?;
            let (acks, mut ack) = mpsc::channel(32);
            let (events, mut input) = mpsc::channel(96);
            let overrun = Arc::new(AtomicBool::new(false));
            let fault = overrun.clone();
            let (settings,mut display_settings)=watch::channel(DisplaySettings::default());
            let display_video=Arc::downgrade(&video);
            control.on_message(Box::new(move |message| {
                if access == Access::Control && message.is_string && message.data.len() <= 128
                    && let Ok(event) = serde_json::from_slice::<Event>(&message.data)
                    && events.try_send(event).is_err() { fault.store(true, Ordering::Relaxed); }
                Box::pin(async {})
            }));
            // Settings travel on the video channel and are allowed in view-only
            // sessions too; they can never grant keyboard/mouse permission.
            let stream_feedback=stream.as_ref().map(|s|s.feedback.clone());
            let network_settings=network.clone();
            video.on_message(Box::new(move |message| {
                let stream_feedback=stream_feedback.clone();let video=display_video.clone();let settings=settings.clone();let acks=acks.clone();let network=network_settings.clone();
                Box::pin(async move {
                    if !message.is_string || message.data.len()>512{return;}
                    if let Some(channel)=video.upgrade() && network.handle(&message.data,&channel).await{return;}
                    if let Some(f)=stream_feedback {
                        match message.data.as_ref(){
                            b"snowrc-h264-fallback"=>{f.stop.store(true,Ordering::Release);return;}
                            b"snowrc-h264-decoded"=>{f.confirmed.store(true,Ordering::Release);return;}
                            _=>{}
                        }
                    }
                    if message.data.as_ref()==b"ack"{let _=acks.try_send(());}
                    else if message.data.as_ref()==b"snowrc-display-query"{if let Some(video)=video.upgrade(){let _=video.send_text("snowrc-display-v2").await;}}
                    else if let Ok(value)=serde_json::from_slice::<DisplaySettings>(&message.data) && value.valid(){settings.send_replace(value);}
                })
            }));
            video.send_text("snowrc-display-v2").await?;
            // Viewing never creates a privileged input agent.
            let mut held = if access == Access::Control {
                Some(windows::InputWorker::for_session(backend, id)?)
            } else { None };
            let mut first_input = true;
            let upload = async {
                let mut pending=std::collections::VecDeque::<Instant>::new();

                let mut clock=crate::network::FrameClock::new();

                let mut reported_source = None;
                let mut first_frame = true;
                let capture=stream.as_ref().map(|_|video_rtp::DesktopCapture::new());
                let media_started=Instant::now();
                let mut last_idle=Instant::now();
                let mut last_bootstrap=Instant::now();
                loop {

                    while ack.try_recv().is_ok(){pending.pop_front();}
                    if pending.len()>=network.policy().in_flight(false){timeout(Duration::from_secs(5),ack.recv()).await.context("屏幕画面确认超时")?.context("屏幕通道已关闭")?;pending.pop_front();}
                    if pending.front().is_some_and(|t|t.elapsed()>Duration::from_secs(5)){bail!("屏幕画面确认超时");}
                    let policy=network.policy();
                    let requested=*display_settings.borrow_and_update();
                    if let (Some(sender),Some(worker))=(&mut stream,&capture) {
                        let ready=sender.feedback.confirmed.load(Ordering::Acquire);
                        if !sender.feedback.stop.load(Ordering::Acquire) && (ready || media_started.elapsed()<Duration::from_secs(5)) {
                            let mut size=[requested.width,requested.height];
                            if requested.adaptive_detail(policy) {
                                let cap=network.feedback(false).max_width;
                                if size[0]>cap {size=[cap, (size[1]*cap/size[0]).max(2)];}
                            }
                            let mode=video_rtp::EncodeMode{size,fps:network.fps(false).round().clamp(1.0,120.0) as u32};
                            let mut request=sender.request(&network,false,mode);
                            if !ready && last_bootstrap.elapsed()>=Duration::from_millis(350) {
                                request.idr=true;last_bootstrap=Instant::now();
                            }
                            match worker.frame(request).await {
                                Ok(Some(unit))=>{
                                    if first_frame {
                                        crate::diagnostics::event("INFO", "desktop_host", Some(id), "first_encoded_frame",
                                            &format!("source={}x{} requested={}x{} fps={} bitrate={} bytes={}",unit.source[0],unit.source[1],mode.size[0],mode.size[1],mode.fps,request.bitrate,unit.data.len()));
                                        first_frame=false;
                                    }
                                    last_idle=Instant::now();
                                    let source=DesktopSource{desktop_pixels:unit.source};
                                    if reported_source!=Some(source){video.send_text(serde_json::to_string(&source)?).await?;reported_source=Some(source);}
                                    network.frame(false,unit.data.len());
                                    sender.send(unit.data,unit.pts,access==Access::Control,&video,&network,false).await?;
                                    clock.wait_rate(network.fps(false)).await;
                                    continue;
                                }
                                Ok(None)=>{
                                    if ready && last_idle.elapsed()>Duration::from_secs(1){
                                        video.send_text("snowrc-desktop-idle").await?;last_idle=Instant::now();
                                    }
                                    clock.wait_rate(network.fps(false)).await;continue;
                                }
                                Err(error)=>{
                                    crate::diagnostics::error("desktop_capture_encode", Some(id), &error);
                                    let reason=format!("snowrc-codec:H.264 采集或编码失败：{error:#}");
                                    let _=video.send_text(reason.chars().take(512).collect::<String>()).await;
                                    return Err(error.context("H.264 采集或编码失败"));
                                }
                            }
                        }
                        if sender.feedback.stop.load(Ordering::Acquire) {
                            crate::diagnostics::event("ERROR", "desktop_host", Some(id), "receiver_failed", "H.264 接收端解码或呈现失败");
                            video.send_text("snowrc-codec:H.264 接收端解码或呈现失败").await?;
                        } else if !ready && media_started.elapsed()>=Duration::from_secs(5) {
                            crate::diagnostics::event("ERROR", "desktop_host", Some(id), "first_frame_timeout", "H.264 首帧确认超时");
                            video.send_text("snowrc-codec:H.264 首帧确认超时").await?;
                        }

                    }
                    bail!("H.264 视频不可用，请检查被控端显卡驱动及两端版本");
                }
            };
            tokio::select! {
                result = upload => result,
                result = async {
                    let mut check = tokio::time::interval(Duration::from_millis(200));
                    loop {
                        tokio::select! {
                            event = input.recv() => {
                                let event = event.context("键鼠通道已关闭")?;
                                if first_input {
                                    first_input = false;
                                    crate::diagnostics::event("INFO", "input", Some(id), "first_received", "control channel");
                                }
                                if !overrun.load(Ordering::Relaxed) && let Some(worker) = &held {
                                    if let Err(error) = worker.send(event) {
                                        crate::diagnostics::error("input_queue", Some(id), &error);
                                        video.send_text("snowrc-input-error:键鼠队列繁忙，画面保持连接").await?;
                                    }
                                }
                            },
                            changed = async {
                                match &mut held {
                                    Some(worker) => worker.failure.changed().await,
                                    None => std::future::pending().await,
                                }
                            } => {
                                changed.context("输入线程已关闭")?;
                                let error = held.as_ref().and_then(|worker| worker.failure.borrow().clone());
                                let notice = error.map_or_else(|| "snowrc-input-ok".to_owned(), |reason| format!("snowrc-input-error:{reason}"));
                                video.send_text(notice).await?;
                            },
                            _ = check.tick() => {
                                overrun.store(false, Ordering::Relaxed);
                                ensure!(control.ready_state() == RTCDataChannelState::Open && video.ready_state() == RTCDataChannelState::Open, "远程桌面已断开");
                            }
                        }
                    }
                } => result,
            }
        } => result,
    }
}

#[cfg(debug_assertions)]
pub fn run_window_qa() -> Result<()> {
    struct Preview {
        viewer: Viewer,
        camera: Option<Viewer>,
        started: Instant,
        duration: Duration,
        observed: Arc<AtomicBool>,
        record_directory: Option<PathBuf>,
        recording_started: bool,
        exit_error: Arc<std::sync::Mutex<Option<String>>>,
    }
    impl eframe::App for Preview {
        fn on_exit(&mut self, _: Option<&eframe::glow::Context>) {
            if self.record_directory.is_some() {
                self.viewer.prepare_shutdown();
                if let Some(camera) = &mut self.camera {
                    camera.prepare_shutdown();
                }
                let desktop = self.viewer.recorder.finish_qa();
                let camera = self
                    .camera
                    .as_mut()
                    .map_or(Ok(()), |c| c.recorder.finish_qa());
                if let Err(error) = desktop.and(camera) {
                    *self.exit_error.lock().unwrap() = Some(format!("{error:#}"));
                }
            }
        }
        fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
            egui::CentralPanel::default().show(ctx, |ui| {
                ui.label("SnowRC 独立窗口测试：主窗口保留");
            });
            // This checks native layout, independently of screen-capture permissions.
            self.viewer.last_frame = Instant::now();
            self.viewer.show_window(ctx);
            if let Some(camera) = &mut self.camera {
                camera.last_frame = Instant::now();
                camera.show_window(ctx);
            }
            if !self.recording_started
                && self.viewer.recorder.sink.has_presented()
                && self
                    .camera
                    .as_ref()
                    .is_none_or(|v| v.recorder.sink.has_presented())
                && let Some(directory) = &self.record_directory
            {
                self.viewer
                    .recorder
                    .start(directory.clone(), None, self.viewer.camera)
                    .expect("合成桌面录像启动失败");
                if let Some(camera) = &mut self.camera {
                    camera
                        .recorder
                        .start(directory.clone(), None, true)
                        .expect("合成摄像头录像启动失败");
                }
                self.recording_started = true;
            }
            ctx.input(|i| {
                if i.raw.viewports.len() >= if self.camera.is_some() { 3 } else { 2 } {
                    self.observed.store(true, Ordering::Relaxed);
                }
            });
            if self.started.elapsed() > self.duration {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            ctx.request_repaint_after(Duration::from_millis(30));
        }
    }
    let pixels: Vec<u8> = (0..540)
        .flat_map(|y| (0..960).flat_map(move |x| [30 + (x / 8) as u8, 80 + (y / 6) as u8, 180]))
        .collect();
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new(&mut jpeg).encode(
        &pixels,
        960,
        540,
        image::ExtendedColorType::Rgb8,
    )?;
    let encoded = Arc::new(jpeg);
    let frame = Picture {
        recording: Some(crate::recording::Frame::new(encoded.clone(), 960, 540)),
        image: Arc::new(egui::ColorImage::from_rgb([960, 540], &pixels)),
        control: false,
    };
    let (stop, _) = watch::channel(false);
    let (mut viewer, io) = if std::env::var("SNOWRC_WINDOW_QA_CAMERA").as_deref() == Ok("1") {
        Viewer::new_camera(stop)
    } else {
        Viewer::new(stop)
    };
    viewer.set_title("DESKTOP · 界面验收".into());
    let rendered = viewer.recorder.sink.clone();
    viewer
        .status
        .send_replace(ConnectionStatus::phase(ConnectionStage::Connected));
    io.capabilities.send_replace(true);
    io.frames.send_replace(Some(frame));
    let mut camera_frames = None;
    let camera = if std::env::var("SNOWRC_WINDOW_QA_BOTH").as_deref() == Ok("1") {
        let (stop, _) = watch::channel(false);
        let (mut camera, io) = Viewer::new_camera(stop);
        camera_frames = Some(io.frames.clone());
        camera.set_title("CAMERA · 并行窗口验收".into());
        camera
            .status
            .send_replace(ConnectionStatus::phase(ConnectionStage::Connected));
        io.frames.send_replace(Some(Picture {
            recording: Some(crate::recording::Frame::new(encoded.clone(), 960, 540)),
            image: Arc::new(egui::ColorImage::from_rgb([960, 540], &pixels)),
            control: false,
        }));
        Some(camera)
    } else {
        None
    };
    let observed = Arc::new(AtomicBool::new(false));
    let camera_rendered = camera.as_ref().map(|camera| camera.recorder.sink.clone());
    let result = observed.clone();
    let record_directory = std::env::var_os("SNOWRC_WINDOW_QA_RECORD_DIRECTORY").map(PathBuf::from);
    let verify_directory = record_directory.clone();
    let exit_error = Arc::new(std::sync::Mutex::new(None));
    let exit_result = exit_error.clone();
    eframe::run_native(
        "SnowRC window QA",
        eframe::NativeOptions {
            viewport: egui::ViewportBuilder::default()
                .with_icon(crate::desktop::branding::window_icon())
                .with_inner_size([420.0, 240.0]),
            ..Default::default()
        },
        Box::new(move |context| {
            crate::desktop::branding::set_taskbar_icon(context);
            crate::desktop::configure_context(&context.egui_ctx);
            Ok(Box::new(Preview {
                viewer,
                camera,
                started: Instant::now(),
                duration: Duration::from_secs(
                    std::env::var("SNOWRC_WINDOW_QA_SECONDS")
                        .ok()
                        .and_then(|v| v.parse::<u64>().ok())
                        .unwrap_or(3)
                        .clamp(1, 120),
                ),
                observed,
                record_directory,
                recording_started: false,
                exit_error,
            }))
        }),
    )
    .map_err(|e| anyhow!("{e}"))?;
    drop(camera_frames);
    if let Some(error) = exit_result.lock().unwrap().take() {
        bail!("{error}");
    }
    ensure!(
        result.load(Ordering::Relaxed),
        "远程桌面没有创建独立原生窗口"
    );
    ensure!(rendered.has_presented(), "GL 渲染回调没有提交录像帧");
    ensure!(
        camera_rendered
            .as_ref()
            .is_none_or(|sink| sink.has_presented()),
        "摄像头 GL 回调没有提交录像帧"
    );
    if let Some(directory) = verify_directory {
        crate::recording::verify_qa_mp4(
            directory,
            rendered.accepted() + camera_rendered.as_ref().map_or(0, |s| s.accepted()),
            1 + usize::from(camera_rendered.is_some()),
        )?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "test_signaling.rs"]
mod test_signaling;

#[cfg(test)]
mod tests {
    #[test]
    fn input_denial_and_recovery_keep_video_connected() {
        let (stop, _) = watch::channel(false);
        let (viewer, io) = Viewer::new(stop);
        viewer
            .status
            .send_replace(ConnectionStatus::phase(ConnectionStage::Connected));
        assert!(input_notice(
            b"snowrc-input-error:Windows denied input",
            &io.input_warning
        ));
        assert!(viewer.input_warning.borrow().is_some());
        assert_eq!(viewer.status.borrow().stage, ConnectionStage::Connected);
        assert!(input_notice(b"snowrc-input-ok", &io.input_warning));
        assert!(viewer.input_warning.borrow().is_none());
        assert!(!input_notice(b"unrecognized", &io.input_warning));
        let detail = format!("snowrc-input-error:Windows denied; sent=0 expected=2 os_error=5; {}", "metadata ".repeat(70));
        assert!(detail.len() > 384);
        assert!(input_notice(detail.as_bytes(), &io.input_warning));
        assert!(io.input_warning.borrow().as_ref().unwrap().contains("os_error=5"));
        assert_eq!(viewer.status.borrow().stage, ConnectionStage::Connected);
        let oversized = format!("snowrc-input-error:{}", "x".repeat(2049));
        assert!(!input_notice(oversized.as_bytes(), &io.input_warning));
    }
    #[tokio::test]
    async fn signaling_retries_service_errors_but_never_authorization_denials() {
        use axum::{Router, http::StatusCode, routing::post};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let router = Router::new()
            .route("/retry", post(|| async { StatusCode::SERVICE_UNAVAILABLE }))
            .route("/deny", post(|| async { StatusCode::FORBIDDEN }));
        let server = tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        for (path, retry) in [("retry", true), ("deny", false)] {
            let backend = Backend {
                http: Client::builder().no_proxy().build().unwrap(),
                url: format!("http://{address}/{path}").parse().unwrap(),
                credentials: None,
                access_code: None,
                diagnostics: PathBuf::new(),
            };
            let error = backend
                .session("test-session")
                .await
                .err()
                .expect("request must fail");
            assert_eq!(transient_signaling_error(&error), retry);
        }
        server.abort();
    }

    #[test]
    fn authorized_desktop_click_and_key_reach_input_queue() {
        let ctx = egui::Context::default();
        crate::desktop::configure_context(&ctx);
        let (stop, _) = watch::channel(false);
        let (mut viewer, io) = Viewer::new(stop);
        viewer.control = true;
        viewer.texture = Some(ctx.load_texture(
            "input-test",
            egui::ColorImage::new([640, 360], egui::Color32::WHITE),
            Default::default(),
        ));
        viewer
            .status
            .send_replace(ConnectionStatus::phase(ConnectionStage::Connected));
        let pos = egui::pos2(200.0, 200.0);
        let _ = ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(800.0, 600.0),
                )),
                focused: true,
                events: vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers: Default::default(),
                    },
                    egui::Event::Key {
                        key: egui::Key::A,
                        physical_key: Some(egui::Key::A),
                        pressed: true,
                        repeat: false,
                        modifiers: Default::default(),
                    },
                ],
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| viewer.show(ui));
            },
        );
        let mut queue = io.input.try_lock().unwrap();
        assert!(matches!(queue.try_recv(), Ok(Event::Button(_, _, 0, true))));
        assert!(matches!(queue.try_recv(), Ok(Event::Key(0x41, true))));
    }

    #[test]
    fn desktop_viewing_never_enables_control_even_when_host_grants_it() {
        let (stop, _) = watch::channel(false);
        let (mut viewer, _) = Viewer::new(stop);
        assert!(viewer.accepts_control(true));
        assert!(!viewer.accepts_control(false));
        viewer.set_view_only(true);
        assert!(!viewer.accepts_control(true));
        assert!(!viewer.keyboard);
        viewer.set_view_only(false);
        assert!(viewer.accepts_control(true));
        assert!(!viewer.accepts_control(false));
        viewer.camera = true;
        assert!(!viewer.accepts_control(true));
    }

    #[test]
    fn session_ending_before_first_picture_keeps_a_video_failure() {
        let (stop, _) = watch::channel(false);
        let (mut viewer, _io) = Viewer::new(stop);
        viewer
            .status
            .send_replace(ConnectionStatus::phase(ConnectionStage::Picture));
        viewer.finish(&Ok("远程桌面已结束".into()));
        assert_eq!(viewer.status.borrow().stage, ConnectionStage::Failed);
        assert_eq!(
            viewer.status.borrow().diagnostic.as_ref().unwrap().code,
            "VID-104"
        );
        viewer
            .status
            .send_replace(ConnectionStatus::phase(ConnectionStage::Picture));
        viewer.finish(&Ok("连接已停止。".into()));
        assert_eq!(viewer.status.borrow().stage, ConnectionStage::Ended);
    }
    use super::*;

    #[test]
    fn display_settings_reject_unsupported_dimensions_and_quality() {
        assert!(DisplaySettings::default().valid());
        assert!(
            DisplaySettings {
                width: 1920,
                height: 1080,
                quality: 85
            }
            .valid()
        );
        assert!(
            !DisplaySettings {
                width: 4096,
                height: 2161,
                quality: 85
            }
            .valid()
        );
        assert!(
            !DisplaySettings {
                width: 1920,
                height: 1080,
                quality: 100
            }
            .valid()
        );
        assert!(
            !DisplaySettings {
                width: 0,
                height: 0,
                quality: 50
            }
            .valid()
        );
    }

    #[test]
    fn connection_failure_is_retained_until_window_is_closed() {
        let (stop, _) = watch::channel(false);
        let (mut viewer, _) = Viewer::new(stop);
        viewer
            .status
            .send_replace(ConnectionStatus::phase(ConnectionStage::Approval));
        viewer.finish(&Err(anyhow!("对方拒绝了请求，或请求已过期")));
        viewer.finish(&Ok("连接已停止。".into()));
        assert!(!viewer.is_active());
        assert!(!viewer.is_closed());
        assert_eq!(
            viewer.status.borrow().diagnostic.as_ref().unwrap().code,
            "RC-107"
        );
        assert_eq!(
            viewer.status.borrow().diagnostic.as_ref().unwrap().stage,
            ConnectionStage::Approval
        );
    }

    #[test]
    fn chunks_are_bounded_and_reassembled() {
        let mut frame = Assembly::default();
        assert!(frame.push(&[1, 0, 0, 0, 42]).is_none());
        assert_eq!(frame.push(&[1, 1, 1, 0, 55]), Some((vec![42, 55], true)));
        assert!(frame.push(&[1, 1, 2, 0, 55]).is_none());
        assert!(frame.push(&[2, 1, 0, 0, 55]).is_none());
    }

    #[tokio::test]
    async fn decoder_displays_latest_pending_jpeg_and_keeps_its_recording_timestamp() -> Result<()>
    {
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new(&mut jpeg).encode(
            &[30, 60, 90],
            1,
            1,
            image::ExtendedColorType::Rgb8,
        )?;
        let (latest, encoded) = watch::channel(None);
        for pts in [10, 20, 30] {
            latest.send_replace(Some((
                Arc::new(crate::media_clock::stamp_at(jpeg.clone(), pts)),
                false,
                None,
            )));
        }
        let (frames, mut pictures) = watch::channel(None);
        let (status, state) = watch::channel(ConnectionStatus::phase(ConnectionStage::Picture));
        let decode = decode_stream(
            encoded,
            frames,
            status,
            Arc::new(std::sync::Mutex::new(Instant::now())),
        );
        let verify = async move {
            pictures.changed().await?;
            assert_eq!(
                pictures
                    .borrow()
                    .as_ref()
                    .unwrap()
                    .recording
                    .as_ref()
                    .unwrap()
                    .source_us,
                Some(30)
            );
            assert_eq!(state.borrow().stage, ConnectionStage::Connected);
            drop(latest);
            Ok(())
        };
        tokio::try_join!(decode, verify)?;
        Ok(())
    }

    #[test]
    fn decoder_rejects_oversize_and_invalid_frames() -> Result<()> {
        let hd = Some(DisplaySettings::default());
        assert!(decode_picture(vec![1, 2, 3], false, hd).is_err());
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new(&mut jpeg).encode(
            &[0; 1921 * 3],
            1921,
            1,
            image::ExtendedColorType::Rgb8,
        )?;
        assert!(decode_picture(jpeg, false, hd).is_err());
        Ok(())
    }

    #[test]
    fn camera_decoder_preserves_native_resolution_and_never_grants_input() -> Result<()> {
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 100).encode(
            &vec![90; 2560 * 2 * 3],
            2560,
            2,
            image::ExtendedColorType::Rgb8,
        )?;
        assert!(
            decode_picture(&jpeg, true, Some(DisplaySettings::default())).is_err(),
            "Desktop dimensions stay bounded by the requested resolution"
        );
        let picture = decode_picture(jpeg, true, None)?;
        assert_eq!(picture.image.size, [2560, 2]);
        assert!(
            !picture.control,
            "Even a hostile control bit cannot enable input in camera mode"
        );
        Ok(())
    }

    #[test]
    fn fragment_index_overflow_is_rejected_without_panicking() {
        let mut assembly = Assembly {
            next: u16::MAX,
            camera: true,
            ..Default::default()
        };
        assert!(assembly.push(&[0, 1, 255, 255, 1]).is_none());
        assert!(assembly.jpeg.is_empty());
        assert_eq!(assembly.next, 0);
    }

    #[test]
    fn camera_frame_above_gpu_limit_stops_instead_of_downscaling() {
        let context = egui::Context::default();
        crate::desktop::configure_context(&context);
        let (stop, _receiver) = watch::channel(false);
        let (mut viewer, io) = Viewer::new_camera(stop);
        io.frames.send_replace(Some(Picture {
            recording: None,
            image: Arc::new(egui::ColorImage::from_rgb(
                [2560, 2],
                &vec![0; 2560 * 2 * 3],
            )),
            control: false,
        }));
        let _ = context.run(
            egui::RawInput {
                max_texture_side: Some(2048),
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| viewer.show(ui));
            },
        );
        assert_eq!(
            viewer.status.borrow().diagnostic.as_ref().unwrap().code,
            "CAM-105"
        );
        assert!(viewer.texture.is_none());
        assert!(viewer.stop_requested());
    }

    #[test]
    fn recorder_commits_only_frames_submitted_by_viewer_for_both_stream_types() {
        for camera in [false, true] {
            let context = egui::Context::default();
            crate::desktop::configure_context(&context);
            let (stop, _) = watch::channel(false);
            let (mut viewer, io) = if camera {
                Viewer::new_camera(stop)
            } else {
                Viewer::new(stop)
            };
            viewer
                .status
                .send_replace(ConnectionStatus::phase(ConnectionStage::Connected));
            let mut expected = Vec::new();
            for batch in 0..8 {
                std::thread::sleep(Duration::from_millis(40));
                // Multiple decoded frames arrive between UI submissions. The
                // overwritten frame must never leak into the recording branch.
                let mut selected = 0;
                for offset in 0..3 {
                    let width = if batch < 4 { 320 } else { 640 };
                    let frame =
                        crate::recording::Frame::new(Arc::new(vec![batch, offset]), width, 240);
                    selected = frame.id;
                    io.frames.send_replace(Some(Picture {
                        recording: Some(frame),
                        control: false,
                        image: Arc::new(egui::ColorImage::new(
                            [width as usize, 240],
                            egui::Color32::from_rgb(batch, offset, 10),
                        )),
                    }));
                }
                // Receiving alone is never a recording commit.
                assert_eq!(viewer.recorder.sink.presented_ids(), expected);
                // Egui may perform an initial sizing pass before drawing.
                for _ in 0..2 {
                    let _ = context.run(
                        egui::RawInput {
                            screen_rect: Some(egui::Rect::from_min_size(
                                egui::Pos2::ZERO,
                                egui::vec2(900.0, 700.0),
                            )),
                            ..Default::default()
                        },
                        |ctx| {
                            egui::CentralPanel::default().show(ctx, |ui| viewer.show(ui));
                        },
                    );
                }
                // Execute the same commit body that the GL callback invokes;
                // actual callback execution is covered by native window QA.
                for frame in viewer.paint_commits.drain(..) {
                    viewer.recorder.sink.present(&frame);
                }
                expected.push(selected);
                assert_eq!(
                    viewer.recorder.sink.presented_ids(),
                    expected,
                    "redraws must not duplicate frames; overwritten frames must not be recorded"
                );
                assert_eq!(
                    viewer.texture.as_ref().unwrap().size()[0],
                    if batch < 4 { 320 } else { 640 }
                );
            }
        }
    }
    #[test]
    fn timestamp_buffer_advances_under_continuous_new_arrivals() {
        let ctx = egui::Context::default();
        crate::desktop::configure_context(&ctx);
        let (stop, _) = watch::channel(false);
        let (mut viewer, io) = Viewer::new(stop);
        viewer
            .status
            .send_replace(ConnectionStatus::phase(ConnectionStage::Connected));
        let mut ids = Vec::new();
        for index in 0..6 {
            if index > 0 {
                std::thread::sleep(Duration::from_millis(40));
            }
            let mut jpeg = Vec::new();
            image::codecs::jpeg::JpegEncoder::new(&mut jpeg)
                .encode(&[100; 48], 4, 4, image::ExtendedColorType::Rgb8)
                .unwrap();
            let jpeg = crate::media_clock::stamp_at(jpeg, 1_000_000 + index * 33_333);
            let frame = crate::recording::Frame::new(Arc::new(jpeg), 4, 4);
            ids.push(frame.id);
            io.frames.send_replace(Some(Picture {
                image: Arc::new(egui::ColorImage::new([4, 4], egui::Color32::WHITE)),
                control: false,
                recording: Some(frame),
            }));
            let _ = ctx.run(egui::RawInput::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| viewer.show(ui));
            });
            if index >= 2 {
                assert!(
                    viewer.texture.is_some(),
                    "newer early frames must not starve an eligible buffered frame"
                );
            }
            assert!(viewer.presentation_queue.len() <= 3);
        }
        assert!(ids.contains(&viewer.pending_presentation.as_ref().unwrap().id));
    }

    #[test]
    fn capture_respects_source_aspect_and_selected_bounds() {
        let hd = DisplaySettings::default();
        for (desktop_pixels, expected) in [
            ([3840, 2160], [1920, 1080]),
            ([2560, 1600], [1728, 1080]),
            ([1080, 1920], [606, 1080]),
            ([1366, 768], [1366, 768]),
            ([641, 361], [640, 360]),
        ] {
            assert_eq!(DesktopSource { desktop_pixels }.output_size(hd), expected);
        }
    }

    #[test]
    #[ignore = "requires an unlocked Windows desktop"]
    fn captures_real_windows_desktop() -> Result<()> {
        use windows_sys::Win32::{Graphics::Gdi::*, UI::HiDpi::*};
        // Independent of the capture implementation: display modes always use physical pixels.
        let mut mode = DEVMODEW::default();
        mode.dmSize = std::mem::size_of::<DEVMODEW>() as u16;
        ensure!(
            unsafe { EnumDisplaySettingsW(std::ptr::null(), ENUM_CURRENT_SETTINGS, &mut mode) }
                != 0
        );
        let native = [mode.dmPelsWidth, mode.dmPelsHeight];
        let previous = unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_UNAWARE) };
        ensure!(!previous.is_null());
        let result = (|| -> Result<()> {
            for [width, height] in [[960, 540], [1280, 720], [1920, 1080], native, [960, 540]] {
                let settings = DisplaySettings {
                    width,
                    height,
                    ..Default::default()
                };
                if !settings.valid() {
                    continue;
                }
                let (capture, source) = windows::jpeg_with(settings)?;
                ensure!(
                    source.desktop_pixels == native,
                    "显示模式 {native:?}，采集源 {:?}",
                    source.desktop_pixels
                );
                ensure!(capture.len() <= MAX_JPEG);
                let picture = decode_picture(capture, false, Some(settings))?;
                ensure!(!picture.control);
                ensure!(picture.image.size == source.output_size(settings).map(|d| d as usize));
                ensure!(
                    unsafe {
                        AreDpiAwarenessContextsEqual(
                            GetThreadDpiAwarenessContext(),
                            DPI_AWARENESS_CONTEXT_UNAWARE,
                        )
                    } != 0
                );
                println!(
                    "native={native:?} requested={width}x{height} decoded={:?}",
                    picture.image.size
                );
            }
            Ok(())
        })();
        unsafe {
            SetThreadDpiAwarenessContext(previous);
        }
        result
    }

    #[tokio::test]
    #[ignore = "requires an unlocked Windows desktop"]
    async fn transfers_a_real_view_only_frame() -> Result<()> {
        let pair = test_signaling::Pair::new(false).await?;
        let api = APIBuilder::new().build();
        let host = api.new_peer_connection(RTCConfiguration::default()).await?;
        let caller = api.new_peer_connection(RTCConfiguration::default()).await?;
        let (stop, _) = watch::channel(false);
        let (mut viewer, io) = Viewer::new(stop);
        let result = timeout(Duration::from_secs(30), async {
            tokio::select! {
                result = share(&pair.host,&pair.id,&host,Access::View,Arc::new(crate::network::Scheduler::default())) => { result?; bail!("share ended before receiving a frame") },
                result = view(&pair.viewer,&pair.id,&caller,io) => { result?; bail!("viewer ended before receiving a frame") },
                result = async {
                    {let frame=viewer.frames.wait_for(Option::is_some).await?;let frame=frame.as_ref().context("missing frame")?;ensure!(!frame.control&&frame.image.size[0]>0);}
                    viewer.capabilities.wait_for(|ready|*ready).await?;
                    let source = viewer.source.wait_for(Option::is_some).await?.unwrap();
                    viewer.network.send_modify(|p| p.adaptive_desktop = false);
                    for [width,height] in [[960,540],[1280,720],[1920,1080],source.desktop_pixels,[960,540]] {
                        let settings=DisplaySettings{width,height,quality:50};
                        if !settings.valid() { continue; }
                        let expected=source.output_size(settings).map(|n| n as usize);
                        viewer.settings.send_replace(settings);
                        let frame=viewer.frames.wait_for(|frame|frame.as_ref().is_some_and(|f|f.image.size==expected)).await?;
                        ensure!(!frame.as_ref().unwrap().control,"display settings must not grant control");
                        println!("loopback source={:?}, target={width}x{height}, decoded={expected:?}",source.desktop_pixels);
                    }
                    Ok(())
                } => result,
            }
        }).await;
        let _ = host.close().await;
        let _ = caller.close().await;
        pair.host
            .change(Request::End {
                id: pair.id.clone(),
            })
            .await?;
        result?
    }
}
