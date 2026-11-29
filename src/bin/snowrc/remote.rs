use super::*;
use eframe::egui;
use image::{ImageFormat, ImageReader};
use std::{
    io::Cursor,
    sync::atomic::{AtomicBool, Ordering},
};
use webrtc::data_channel::data_channel_state::RTCDataChannelState;

#[path = "snowrc_windows.rs"]
mod windows;
use windows::Event;
#[path = "connection_status.rs"]
mod connection_status;
pub use connection_status::{Stage as ConnectionStage, Status as ConnectionStatus};

const VIDEO: &str = "snowrc-video-v1";
const CONTROL: &str = "snowrc-control-v1";
const CHUNK: usize = 12 * 1024;
const MAX_JPEG: usize = 2 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DisplaySettings {
    pub width: u32,
    pub height: u32,
    pub quality: u8,
}

impl Default for DisplaySettings {
    fn default() -> Self {
        Self {
            width: 960,
            height: 540,
            quality: 50,
        }
    }
}

impl DisplaySettings {
    fn valid(self) -> bool {
        matches!(
            (self.width, self.height),
            (960, 540) | (1280, 720) | (1600, 900) | (1920, 1080)
        ) && (30..=85).contains(&self.quality)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Access {
    View,
    Control,
}

struct Picture {
    image: egui::ColorImage,
    control: bool,
}

#[derive(Default)]
struct Assembly {
    jpeg: Vec<u8>,
    next: u16,
}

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
            || payload.is_empty()
            || payload.len() > CHUNK
            || self.jpeg.len() + payload.len() > MAX_JPEG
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

fn decode(bytes: Vec<u8>, control: bool) -> Result<Picture> {
    let reader = || ImageReader::with_format(Cursor::new(&bytes), ImageFormat::Jpeg);
    let (width, height) = reader().into_dimensions()?;
    ensure!(
        (1..=1920).contains(&width) && (1..=1080).contains(&height),
        "invalid frame dimensions"
    );
    let image = reader().decode()?.into_rgb8();
    Ok(Picture {
        image: egui::ColorImage::from_rgb([width as usize, height as usize], image.as_raw()),
        control,
    })
}

pub struct Viewer {
    status: watch::Sender<ConnectionStatus>,
    closed: bool,
    started: Instant,
    frames: watch::Receiver<Option<Picture>>,
    input: mpsc::Sender<Event>,
    move_input: watch::Sender<Option<Event>>,
    texture: Option<egui::TextureHandle>,
    control: bool,
    focused: bool,
    dragging: bool,
    last_modifiers: egui::Modifiers,
    last_frame: Instant,
    stop: watch::Sender<bool>,
    settings: watch::Sender<DisplaySettings>,
    capabilities: watch::Receiver<bool>,
    fit: bool,
    fullscreen: bool,
    title: String,
    keyboard: bool,
}

pub struct ViewerIo {
    status: watch::Sender<ConnectionStatus>,
    frames: watch::Sender<Option<Picture>>,
    input: mpsc::Receiver<Event>,
    move_input: watch::Receiver<Option<Event>>,
    settings: watch::Receiver<DisplaySettings>,
    capabilities: watch::Sender<bool>,
}

impl Viewer {
    pub fn new(stop: watch::Sender<bool>) -> (Self, ViewerIo) {
        let (frames, frame_rx) = watch::channel(None);
        let (input, input_rx) = mpsc::channel(96);
        let (moves, move_rx) = watch::channel(None);
        let (settings, settings_rx) = watch::channel(DisplaySettings::default());
        let (capabilities, capabilities_rx) = watch::channel(false);
        let (status, _) = watch::channel(ConnectionStatus::phase(ConnectionStage::Requesting));
        (
            Self {
                status: status.clone(),
                closed: false,
                started: Instant::now(),
                frames: frame_rx,
                input,
                move_input: moves,
                texture: None,
                control: false,
                focused: false,
                dragging: false,
                last_modifiers: egui::Modifiers::NONE,
                last_frame: Instant::now(),
                stop,
                settings,
                capabilities: capabilities_rx,
                fit: true,
                fullscreen: false,
                title: "远程桌面".into(),
                keyboard: true,
            },
            ViewerIo {
                status,
                frames,
                input: input_rx,
                move_input: move_rx,
                settings: settings_rx,
                capabilities,
            },
        )
    }

    fn send(&self, event: Event) {
        if self.input.try_send(event).is_err() {
            let _ = self.stop.send(true);
        }
    }

    pub fn set_title(&mut self, title: String) {
        self.title = title;
    }

    pub fn status_sender(&self) -> watch::Sender<ConnectionStatus> {
        self.status.clone()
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
        let stage = self.status.borrow().stage;
        self.release();
        let status = match result {
            Err(error) => ConnectionStatus::failure(error, stage),
            Ok(message) => {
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

    pub fn show_window(&mut self, ctx: &egui::Context) {
        let title = self.title.clone();
        ctx.show_viewport_immediate(
            egui::ViewportId::from_hash_of("snowrc_remote"),
            egui::ViewportBuilder::default()
                .with_title(format!("{title} · SnowRC"))
                .with_inner_size([1120.0, 720.0])
                .with_min_inner_size([640.0, 420.0]),
            |ctx, class| {
                if ctx.input(|i| i.viewport().close_requested()) {
                    self.closed = true;
                    self.release();
                    let _ = self.stop.send(true);
                    return;
                }
                let previous_visuals = ctx.style().visuals.clone();
                let mut visuals = egui::Visuals::dark();
                visuals.panel_fill = egui::Color32::from_rgb(24, 25, 28);
                ctx.set_visuals(visuals);
                let content = |this: &mut Self, ctx: &egui::Context| {
                    egui::TopBottomPanel::top("remote_tools")
                        .frame(
                            egui::Frame::new()
                                .fill(egui::Color32::from_rgb(29, 30, 33))
                                .inner_margin(10),
                        )
                        .show(ctx, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(&title);
                                ui.separator();
                                ui.menu_button("桌面", |ui| {
                                    ui.label("画面尺寸");
                                    ui.radio_value(&mut this.fit, true, "自适应窗口");
                                    ui.radio_value(&mut this.fit, false, "原始比例（1:1）");
                                    ui.separator();
                                    let supported = *this.capabilities.borrow();
                                    ui.add_enabled_ui(supported, |ui| {
                                        let mut settings = *this.settings.borrow();
                                        let previous = settings;
                                        ui.menu_button(
                                            format!(
                                                "传输分辨率 {} × {}",
                                                settings.width, settings.height
                                            ),
                                            |ui| {
                                                for (width, height) in [
                                                    (960, 540),
                                                    (1280, 720),
                                                    (1600, 900),
                                                    (1920, 1080),
                                                ] {
                                                    let selected =
                                                        (settings.width, settings.height)
                                                            == (width, height);
                                                    if ui
                                                        .selectable_label(
                                                            selected,
                                                            format!("{width} × {height}"),
                                                        )
                                                        .clicked()
                                                    {
                                                        settings.width = width;
                                                        settings.height = height;
                                                        ui.close_menu();
                                                    }
                                                }
                                            },
                                        );
                                        ui.menu_button("画面质量", |ui| {
                                            for (quality, label) in
                                                [(40, "流畅"), (50, "均衡"), (85, "清晰")]
                                            {
                                                ui.selectable_value(
                                                    &mut settings.quality,
                                                    quality,
                                                    label,
                                                );
                                            }
                                        });
                                        if settings != previous {
                                            this.settings.send_replace(settings);
                                        }
                                    });
                                    if !supported {
                                        ui.label("等待对方支持画面设置；旧版请升级。");
                                    }
                                    ui.small("调整共享画面，不改变对方系统显示设置。");
                                });
                                if ui
                                    .selectable_label(this.keyboard, "键鼠")
                                    .on_hover_text("允许 / 暂停发送键鼠输入")
                                    .clicked()
                                {
                                    this.keyboard = !this.keyboard;
                                    this.release();
                                }
                                if ui
                                    .button(if this.fullscreen {
                                        "退出全屏"
                                    } else {
                                        "全屏"
                                    })
                                    .clicked()
                                {
                                    this.fullscreen = !this.fullscreen;
                                    ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(
                                        this.fullscreen,
                                    ));
                                }
                                if ui
                                    .button(
                                        if matches!(
                                            this.status.borrow().stage,
                                            ConnectionStage::Failed | ConnectionStage::Ended
                                        ) {
                                            "关闭窗口"
                                        } else {
                                            "断开连接"
                                        },
                                    )
                                    .clicked()
                                {
                                    this.release();
                                    let _ = this.stop.send(true);
                                    if matches!(
                                        this.status.borrow().stage,
                                        ConnectionStage::Failed | ConnectionStage::Ended
                                    ) {
                                        this.closed = true;
                                    }
                                }
                            });
                        });
                    egui::TopBottomPanel::bottom("remote_hint").show(ctx, |ui| {
                        ui.horizontal(|ui| {
                            ui.small(if this.focused {
                                "正在控制 · Shift+Esc 释放键鼠"
                            } else if this.control {
                                "点击画面控制 · Shift+Esc 释放键鼠"
                            } else {
                                "仅观看 / 等待共享画面"
                            });
                            if let Some(texture) = &this.texture {
                                ui.small(format!("{} × {}", texture.size()[0], texture.size()[1]));
                            }
                        });
                    });
                    egui::CentralPanel::default()
                        .frame(
                            egui::Frame::new()
                                .fill(egui::Color32::from_rgb(16, 17, 19))
                                .inner_margin(0),
                        )
                        .show(ctx, |ui| {
                            let central_status = this.texture.is_none()
                                || !this.is_active()
                                || this.last_frame.elapsed() > Duration::from_secs(5);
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
                    Duration::from_millis(25)
                } else {
                    Duration::from_secs(1)
                });
                ctx.set_visuals(previous_visuals);
            },
        );
    }

    pub fn show(&mut self, ui: &mut egui::Ui) {
        if self.frames.has_changed().unwrap_or(false) {
            let latest = self.frames.borrow_and_update();
            if let Some(frame) = latest.as_ref() {
                self.control = frame.control;
                self.last_frame = Instant::now();
                match &mut self.texture {
                    Some(texture) => texture.set(frame.image.clone(), egui::TextureOptions::LINEAR),
                    None => {
                        self.texture = Some(ui.ctx().load_texture(
                            "remote_screen",
                            frame.image.clone(),
                            egui::TextureOptions::LINEAR,
                        ))
                    }
                }
            }
        }
        let status = self.status.borrow().clone();
        let stalled = self.texture.is_some() && self.last_frame.elapsed() > Duration::from_secs(5);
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
                                .color(egui::Color32::from_rgb(240, 151, 117)),
                        );
                        ui.add_space(12.0);
                        ui.heading(error.title);
                        ui.add_space(14.0);
                        ui.label(error.reason);
                        ui.add_space(14.0);
                        ui.label(
                            egui::RichText::new(error.suggestion)
                                .color(egui::Color32::from_rgb(165, 182, 204)),
                        );
                        ui.add_space(16.0);
                        ui.small(format!("失败阶段：{}", error.stage.label()));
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
                        ui.label("超过 5 秒未收到新画面，键鼠已暂停。");
                        ui.label("正在等待恢复，请检查对方是否锁屏或网络不稳定。");
                    } else {
                        ui.spinner();
                        ui.add_space(12.0);
                        ui.heading(status.stage.label());
                        ui.add_space(14.0);
                        ui.label(match status.stage {
                            ConnectionStage::Requesting => "正在验证识别信息并创建协助请求。",
                            ConnectionStage::Approval => {
                                "请让对方在 SnowRC 中选择仅观看或允许键鼠。"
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
        let can_control =
            self.control && self.keyboard && self.last_frame.elapsed() < Duration::from_secs(5);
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

async fn monitor(backend: &Backend, id: &str, peer: &RTCPeerConnection) -> Result<()> {
    use webrtc::peer_connection::peer_connection_state::RTCPeerConnectionState::*;
    let mut previous = None;
    loop {
        if backend.session(id).await?.status != Status::Approved {
            return Ok(());
        }
        if matches!(peer.connection_state(), Disconnected | Failed | Closed) {
            bail!("远程连接已断开");
        }
        let _ = backend.record_path(id, peer, &mut previous).await;
        sleep(POLL).await;
    }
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
    mut io: ViewerIo,
) -> Result<()> {
    let video = peer.create_data_channel(VIDEO, None).await?;
    let control = peer.create_data_channel(CONTROL, None).await?;
    let assembly = Arc::new(std::sync::Mutex::new(Assembly::default()));
    let last_picture = Arc::new(std::sync::Mutex::new(Instant::now()));
    let picture_clock = last_picture.clone();
    let frame_status = io.status.clone();
    let weak = Arc::downgrade(&video);
    video.on_message(Box::new(move |message| {
        let assembly = assembly.clone();
        let frames = io.frames.clone();
        let video = weak.clone();
        let capabilities = io.capabilities.clone();
        let status = frame_status.clone();
        let clock = picture_clock.clone();
        Box::pin(async move {
            if message.is_string {
                if message.data.as_ref() == b"snowrc-display-v2" {
                    capabilities.send_replace(true);
                }
                return;
            }
            let packet = assembly
                .lock()
                .ok()
                .and_then(|mut state| state.push(&message.data));
            if let Some((jpeg, control)) = packet {
                if let Ok(Ok(frame)) =
                    tokio::task::spawn_blocking(move || decode(jpeg, control)).await
                {
                    frames.send_replace(Some(frame));
                    *clock.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
                    if !matches!(
                        status.borrow().stage,
                        ConnectionStage::Failed | ConnectionStage::Ended
                    ) {
                        status.send_replace(ConnectionStatus::phase(ConnectionStage::Connected));
                    }
                }
                if let Some(video) = video.upgrade() {
                    let _ = video.send_text("ack").await;
                }
            }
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
        result = monitor(backend,id,peer) => result,
        result = async {
            wait_open(&video).await?;
            wait_open(&control).await?;
            *last_picture.lock().unwrap_or_else(|e|e.into_inner())=Instant::now();
            video.send_text("snowrc-display-query").await?;
            let mut interval = tokio::time::interval(Duration::from_millis(32));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                let event = tokio::select! {
                    biased;
                    changed=io.settings.changed()=>{
                        if changed.is_err(){break;}
                        let settings=*io.settings.borrow_and_update();
                        if settings.valid(){video.send_text(serde_json::to_string(&settings)?).await?;}
                        continue;
                    },
                    event = io.input.recv() => event,
                    _ = interval.tick() => {
                        ensure!(last_picture.lock().unwrap_or_else(|e|e.into_inner()).elapsed()<Duration::from_secs(20),"画面接收超时");
                        if control.buffered_amount().await > 2048 || !io.move_input.has_changed().unwrap_or(false) { continue; }
                        io.move_input.borrow_and_update().clone()
                    },
                };
                let Some(event) = event else { break; };
                ensure!(control.buffered_amount().await <= 8192, "键鼠队列拥堵，已断开");
                control.send_text(serde_json::to_string(&event)?).await?;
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
) -> Result<()> {
    ensure!(windows::default_desktop(), "Windows 桌面已锁定或不可用");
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
    peer.set_remote_description(RTCSessionDescription::offer(
        wait_for_signal(backend, id, false).await?,
    )?)
    .await?;
    let sdp = local_sdp(peer, peer.create_answer(None).await?).await?;
    backend
        .change(Request::Answer { id: id.into(), sdp })
        .await?;
    tokio::select! {
        result = monitor(backend,id,peer) => result,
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
            let (acks, mut ack) = mpsc::channel(1);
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
            video.on_message(Box::new(move |message| {
                let video=display_video.clone();let settings=settings.clone();let acks=acks.clone();
                Box::pin(async move {
                    if !message.is_string || message.data.len()>128{return;}
                    if message.data.as_ref()==b"ack"{let _=acks.try_send(());}
                    else if message.data.as_ref()==b"snowrc-display-query"{if let Some(video)=video.upgrade(){let _=video.send_text("snowrc-display-v2").await;}}
                    else if let Ok(value)=serde_json::from_slice::<DisplaySettings>(&message.data) && value.valid(){settings.send_replace(value);}
                })
            }));
            video.send_text("snowrc-display-v2").await?;
            let mut held = windows::Input::default();
            let upload = async {
                loop {
                    let settings=*display_settings.borrow_and_update();
                    let frame = tokio::task::spawn_blocking(move||windows::jpeg_with(settings)).await??;
                    ensure!(frame.len() <= MAX_JPEG, "屏幕画面超过传输上限");
                    while ack.try_recv().is_ok() {}
                    let count = frame.len().div_ceil(CHUNK);
                    for (index, piece) in frame.chunks(CHUNK).enumerate() {
                        let [low,high] = (index as u16).to_le_bytes();
                        let mut packet = vec![u8::from(access == Access::Control),u8::from(index+1 == count),low,high];
                        packet.extend_from_slice(piece);
                        video.send(&packet.into()).await?;
                    }
                    timeout(Duration::from_secs(5), ack.recv()).await.context("对方未收到屏幕画面")?.context("屏幕通道已关闭")?;
                    sleep(Duration::from_millis(85)).await;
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
                                ensure!(windows::default_desktop() && !overrun.load(Ordering::Relaxed), "本机桌面不可用或键鼠队列已满");
                                held.apply(event);
                            },
                            _ = check.tick() => {
                                ensure!(windows::default_desktop() && !overrun.load(Ordering::Relaxed), "本机桌面不可用或键鼠队列已满");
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
        started: Instant,
        observed: Arc<AtomicBool>,
    }
    impl eframe::App for Preview {
        fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
            egui::CentralPanel::default().show(ctx, |ui| {
                ui.label("SnowRC 独立窗口测试：主窗口保留");
            });
            self.viewer.show_window(ctx);
            ctx.input(|i| {
                if i.raw.viewports.len() >= 2 {
                    self.observed.store(true, Ordering::Relaxed);
                }
            });
            if self.started.elapsed() > Duration::from_secs(3) {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            ctx.request_repaint_after(Duration::from_millis(30));
        }
    }
    let frame = decode(windows::jpeg_with(DisplaySettings::default())?, false)?;
    let (stop, _) = watch::channel(false);
    let (viewer, io) = Viewer::new(stop);
    io.frames.send_replace(Some(frame));
    let observed = Arc::new(AtomicBool::new(false));
    let result = observed.clone();
    eframe::run_native(
        "SnowRC window QA",
        eframe::NativeOptions {
            viewport: egui::ViewportBuilder::default().with_inner_size([420.0, 240.0]),
            ..Default::default()
        },
        Box::new(move |_| {
            Ok(Box::new(Preview {
                viewer,
                started: Instant::now(),
                observed,
            }))
        }),
    )
    .map_err(|e| anyhow!("{e}"))?;
    ensure!(
        result.load(Ordering::Relaxed),
        "远程桌面没有创建独立原生窗口"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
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
                width: 3840,
                height: 2160,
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

    #[test]
    fn decoder_rejects_oversize_and_invalid_frames() -> Result<()> {
        assert!(decode(vec![1, 2, 3], false).is_err());
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new(&mut jpeg).encode(
            &[0; 1921 * 3],
            1921,
            1,
            image::ExtendedColorType::Rgb8,
        )?;
        assert!(decode(jpeg, false).is_err());
        Ok(())
    }

    #[test]
    #[ignore = "requires an unlocked Windows desktop"]
    fn captures_real_windows_desktop() -> Result<()> {
        let capture = windows::jpeg()?;
        assert!(!capture.is_empty() && capture.len() <= MAX_JPEG);
        let picture = decode(capture, false)?;
        assert!(!picture.control);
        assert!(picture.image.size[0] > 0 && picture.image.size[1] > 0);
        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires an unlocked Windows desktop"]
    async fn transfers_a_real_view_only_frame() -> Result<()> {
        use axum::{Json, Router, extract::State, routing::post};
        let state = Arc::new(std::sync::Mutex::new(Session {
            id: "test".into(),
            caller: "viewer".into(),
            target: "host".into(),
            unattended: false,
            status: Status::Approved,
            offer: None,
            answer: None,
        }));
        let router = Router::new()
            .route(
                "/v1/rpc",
                post(
                    |State(state): State<Arc<std::sync::Mutex<Session>>>,
                     Json(request): Json<Request>| async move {
                        let mut session = state.lock().unwrap();
                        Json(match request {
                            Request::Offer { sdp, .. } => {
                                session.offer = Some(sdp);
                                Value::Null
                            }
                            Request::Answer { sdp, .. } => {
                                session.answer = Some(sdp);
                                Value::Null
                            }
                            Request::Session { .. } => serde_json::to_value(&*session).unwrap(),
                            _ => Value::Null,
                        })
                    },
                ),
            )
            .with_state(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}/v1/rpc", listener.local_addr()?).parse()?;
        let server = tokio::spawn(async move { axum::serve(listener, router).await });
        let log = std::env::temp_dir().join(format!(
            "snowrc-frame-{}.diagnostics.log",
            uuid::Uuid::new_v4()
        ));
        let backend = Backend {
            http: Client::new(),
            url,
            credentials: None,
            diagnostics: log.clone(),
            access_code: None,
        };
        let api = APIBuilder::new().build();
        let host = api.new_peer_connection(RTCConfiguration::default()).await?;
        let caller = api.new_peer_connection(RTCConfiguration::default()).await?;
        let (stop, _) = watch::channel(false);
        let (mut viewer, io) = Viewer::new(stop);
        let result = timeout(Duration::from_secs(30), async {
            tokio::select! {
                result = share(&backend,"test",&host,Access::View) => { result?; bail!("share ended before receiving a frame") },
                result = view(&backend,"test",&caller,io) => { result?; bail!("viewer ended before receiving a frame") },
                result = async {
                    {let frame=viewer.frames.wait_for(Option::is_some).await?;let frame=frame.as_ref().context("missing frame")?;ensure!(!frame.control&&frame.image.size[0]>0);}
                    viewer.capabilities.wait_for(|ready|*ready).await?;
                    let settings=DisplaySettings{width:1280,height:720,quality:65};
                    let reference=decode(windows::jpeg_with(settings)?,false)?.image.size;
                    viewer.settings.send_replace(settings);
                    let frame=viewer.frames.wait_for(|frame|frame.as_ref().is_some_and(|f|f.image.size==reference)).await?;
                    ensure!(!frame.as_ref().unwrap().control,"display settings must not grant control");
                    Ok(())
                } => result,
            }
        }).await;
        let _ = host.close().await;
        let _ = caller.close().await;
        server.abort();
        let _ = fs::remove_file(log);
        result?
    }
}
