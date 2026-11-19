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

const VIDEO: &str = "snowrc-video-v1";
const CONTROL: &str = "snowrc-control-v1";
const CHUNK: usize = 12 * 1024;
const MAX_JPEG: usize = 512 * 1024;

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
        (1..=960).contains(&width) && (1..=540).contains(&height),
        "invalid frame dimensions"
    );
    let image = reader().decode()?.into_rgb8();
    Ok(Picture {
        image: egui::ColorImage::from_rgb([width as usize, height as usize], image.as_raw()),
        control,
    })
}

pub struct Viewer {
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
}

pub struct ViewerIo {
    frames: watch::Sender<Option<Picture>>,
    input: mpsc::Receiver<Event>,
    move_input: watch::Receiver<Option<Event>>,
}

impl Viewer {
    pub fn new(stop: watch::Sender<bool>) -> (Self, ViewerIo) {
        let (frames, frame_rx) = watch::channel(None);
        let (input, input_rx) = mpsc::channel(96);
        let (moves, move_rx) = watch::channel(None);
        (
            Self {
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
            },
            ViewerIo {
                frames,
                input: input_rx,
                move_input: move_rx,
            },
        )
    }

    fn send(&self, event: Event) {
        if self.input.try_send(event).is_err() {
            let _ = self.stop.send(true);
        }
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
        ui.heading("远程桌面");
        ui.label(if self.control {
            "点画面获取键鼠焦点 · Shift + Esc 释放控制"
        } else {
            "仅观看，或正在等待对方共享屏幕"
        });
        let Some(texture) = &self.texture else {
            return;
        };
        let size = texture.size_vec2();
        let scale = (ui.available_width() / size.x).min(ui.available_height().max(100.0) / size.y);
        let response = ui.add(
            egui::Image::new((texture.id(), size * scale)).sense(egui::Sense::click_and_drag()),
        );
        let can_control = self.control && self.last_frame.elapsed() < Duration::from_secs(5);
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
            return Ok(());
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
    let weak = Arc::downgrade(&video);
    video.on_message(Box::new(move |message| {
        let assembly = assembly.clone();
        let frames = io.frames.clone();
        let video = weak.clone();
        Box::pin(async move {
            if message.is_string {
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
        wait_for_signal(backend, id, true).await?,
    )?)
    .await?;
    tokio::select! {
        result = monitor(backend,id,peer) => result,
        result = async {
            wait_open(&video).await?;
            wait_open(&control).await?;
            let mut interval = tokio::time::interval(Duration::from_millis(32));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                let event = tokio::select! {
                    biased;
                    event = io.input.recv() => event,
                    _ = interval.tick() => {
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
            video.on_message(Box::new(move |message| {
                if message.is_string && message.data.as_ref() == b"ack" { let _ = acks.try_send(()); }
                Box::pin(async {})
            }));
            let fault = overrun.clone();
            control.on_message(Box::new(move |message| {
                if access == Access::Control && message.is_string && message.data.len() <= 128
                    && let Ok(event) = serde_json::from_slice::<Event>(&message.data)
                    && events.try_send(event).is_err() { fault.store(true, Ordering::Relaxed); }
                Box::pin(async {})
            }));
            let mut held = windows::Input::default();
            let upload = async {
                loop {
                    let frame = tokio::task::spawn_blocking(windows::jpeg).await??;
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

#[cfg(test)]
mod tests {
    use super::*;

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
            &[0; 961 * 3],
            961,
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
                frame = viewer.frames.wait_for(Option::is_some) => {
                    let frame = frame?;
                    let frame = frame.as_ref().context("missing frame")?;
                    ensure!(!frame.control && frame.image.size[0] > 0);
                    Ok(())
                }
            }
        }).await;
        let _ = host.close().await;
        let _ = caller.close().await;
        server.abort();
        let _ = fs::remove_file(log);
        result?
    }
}
