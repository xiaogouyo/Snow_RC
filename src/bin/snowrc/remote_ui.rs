//! Lightweight session chrome shared with the main application's native design.
use super::*;
use crate::desktop::design::{self, ACCENT, BACKGROUND, GOOD, INK, Icon, MUTED, SIDEBAR};

impl Viewer {
    fn network_menu(&mut self, ui: &mut egui::Ui) {
        let mut policy = *self.network.borrow();
        let before = policy;
        ui.menu_button("网络 ▼", |ui| {
            ui.set_min_width(275.0);
            ui.label(egui::RichText::new("两路共享的网络稳定策略").strong());
            ui.checkbox(
                &mut policy.smart_fps,
                "智能帧率：前台最高 120 FPS，后台基础 30 FPS",
            );
            ui.add_enabled_ui(!policy.smart_fps, |ui| {
                for (priority, label) in [
                    (crate::network::Priority::Desktop, "远控优先"),
                    (crate::network::Priority::Camera, "摄像头优先"),
                    (crate::network::Priority::Balanced, "两路均衡"),
                ] {
                    ui.radio_value(&mut policy.priority, priority, label);
                }
                ui.separator();
                for (camera, label) in [(false, "远控目标帧率"), (true, "摄像头目标帧率")]
                {
                    ui.horizontal(|ui| {
                        ui.label(label);
                        let value = if camera {
                            &mut policy.camera_fps
                        } else {
                            &mut policy.desktop_fps
                        };
                        egui::ComboBox::from_id_salt(("network_fps", camera))
                            .selected_text(format!("{value} FPS"))
                            .show_ui(ui, |ui| {
                                for fps in [30, 60, 90, 120] {
                                    ui.selectable_value(value, fps, format!("{fps} FPS"));
                                }
                            });
                    });
                }
            });
            ui.horizontal(|ui| {
                ui.label("可用上传带宽预算");
                egui::ComboBox::from_id_salt("network_upload_budget")
                    .selected_text(format!("{} Mbps", policy.upload_mbps))
                    .show_ui(ui, |ui| {
                        for mbps in [1, 2, 4, 8, 16, 32, 64, 128, 256, 512, 1000, 2500, 10000] {
                            ui.selectable_value(
                                &mut policy.upload_mbps,
                                mbps,
                                format!("{mbps} Mbps"),
                            );
                        }
                    });
            });
            ui.checkbox(
                &mut policy.adaptive_desktop,
                "流畅、均衡模式可自动降低分辨率",
            );
            ui.separator();
            ui.checkbox(&mut self.show_stats, "显示详细性能统计");
            ui.small("两路同步生效；预算填写被控端可用上传带宽。");
            ui.small("摄像头保留原生画质，优先调整发送频率。");
            ui.small("实际帧率取决于设备、带宽与延迟，无法硬性保证。");
        });
        if policy != before && policy.valid() {
            self.network.send_replace(policy);
        }
    }
    fn network_status(&self, ctx: &egui::Context) {
        if self.texture.is_none() || self.status.borrow().stage != ConnectionStage::Connected {
            return;
        }
        let policy = *self.network.borrow();
        let (fps, frame_bytes) = self.network_frames.recent_rate();
        let (encode_ms, queue, written, display_fps, source) = self.recorder.sink.metrics();
        let (fresh, repeated) = self.recorder.sink.frame_counts();
        let target = self
            .network_frames
            .target(policy.fps(self.camera))
            .min(self.feedback.borrow().fps);
        let supported = *self.network_supported.borrow();
        let path = *self
            .network_frames
            .relayed
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        egui::TopBottomPanel::bottom(egui::Id::new(("session_network_status", self.camera)))
            .show_separator_line(false)
            .frame(
                egui::Frame::new()
                    .fill(SIDEBAR)
                    .inner_margin(egui::Margin::symmetric(16, 5)),
            )
            .show(ctx, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.small(match path {
                        Some(true) => "TURN 中继",
                        Some(false) => "P2P 直连",
                        None => "正在识别链路",
                    });
                    ui.small(format!(
                        "{} · 接收 {:.1} FPS / 协商目标 {target:.2} FPS",
                        policy.label(),
                        fps
                    ));
                    ui.small(if self.network_frames.h264.load(Ordering::Acquire) { "H.264 / SRTP" } else { "等待 H.264 视频" });
                    if !self.network_frames.h264.load(Ordering::Acquire)
                        && let Some(reason)=self.network_frames.codec_reason.lock().unwrap_or_else(|e|e.into_inner()).as_ref() {
                        ui.small(reason);
                    }
                    if let Some(rtt)=*self.network_frames.rtt_ms.lock().unwrap_or_else(|e|e.into_inner()){ui.small(format!("ICE RTT {rtt:.1} ms"));}
                    if let Some(protocol)=self.network_frames.protocol.lock().unwrap_or_else(|e|e.into_inner()).as_ref(){ui.small(protocol.to_ascii_uppercase());}
                    let (p99,longest)=self.recorder.sink.presentation_intervals();
                    ui.small(format!("呈现新帧 {display_fps:.1} FPS · 实收 {:.1} Mbps · 新帧间隔 P99 {:.1} ms · 最长 {} ms", fps * frame_bytes * 8.0 / 1_000_000.0, p99.as_secs_f64()*1000.0, longest.as_millis()));
                    if self.recorder.busy() {
                        ui.small(format!("录像编码 {encode_ms:.1} ms · 待写 {queue} 帧 · 已提交 {written} 帧"));
                    }
                    ui.small(format!("窗口新帧 {fresh} · 保持/重复帧 {repeated}"));
                    if source.is_none(){ui.colored_label(MUTED,"旧端未提供源时钟，使用本地显示时间轴");}
                    if !supported {
                        ui.colored_label(MUTED, "等待对方确认网络设置；旧客户端需升级。");
                    } else if self.started.elapsed() > Duration::from_secs(4) && fps < target * 0.8
                    {
                        let required_mbps = frame_bytes * 8.0 * target / 1_000_000.0;
                        ui.colored_label(
                            egui::Color32::from_rgb(170, 117, 35),
                            if required_mbps > f64::from(policy.upload_mbps) {
                                format!("按当前帧大小，目标约需 {required_mbps:.1} Mbps，上传预算 {} Mbps", policy.upload_mbps)
                            } else {
                                "接收帧率低于目标，请检查采集性能和链路。".into()
                            },
                        );
                    }
                    if let Some(texture) = &self.texture {
                        ui.small(format!(
                            "当前 {} × {}",
                            texture.size()[0],
                            texture.size()[1]
                        ));
                    }
                });
            });
    }
    pub fn set_recording_directory(&mut self, directory: PathBuf) {
        self.recording_directory = directory;
    }
    fn start_recording(&mut self, audio: Option<crate::recording::AudioFormat>) {
        let with_audio = audio.is_some();
        let audio = audio.map(|format| {
            (
                self.audio_desired.borrow().clone().unwrap_or_default(),
                format,
            )
        });
        match self
            .recorder
            .start(self.recording_directory.clone(), audio, self.camera)
        {
            Ok(()) => {
                self.recording_with_audio = with_audio;
                self.recording_notice.clear();
            }
            Err(error) => {
                self.recording_notice = format!("无法录像：{error:#}");
                self.audio_desired.send_replace(None);
                self.recording_with_audio = false;
            }
        }
    }
    pub(super) fn stop_recording(&mut self) {
        if self.waiting_audio {
            self.recording_notice.clear();
        }
        self.waiting_audio = false;
        self.audio_desired.send_replace(None);
        self.recorder.stop();
        self.recording_with_audio = false;
    }
    pub(super) fn tick_recording(&mut self) {
        if self.status.borrow().stage == ConnectionStage::Reconnecting {
            self.release();
            self.control = false;
            self.stop_recording();
            return;
        }
        if self.closed || self.stop_requested() || !self.is_active() {
            self.stop_recording();
            return;
        }
        let audio = self.audio_state.borrow().clone();
        let requested = self.audio_desired.borrow().clone();
        if self.waiting_audio {
            match audio {
                audio_transport::AudioState::Ready { id, format }
                    if requested.as_ref() == Some(&id) =>
                {
                    self.waiting_audio = false;
                    self.start_recording(Some(format));
                }
                audio_transport::AudioState::Failed { id, message }
                    if id.is_none() || id == requested =>
                {
                    self.waiting_audio = false;
                    self.audio_desired.send_replace(None);
                    self.recording_notice = format!("有声录像未开始：{message}");
                }
                _ => {}
            }
        } else if self.recording_with_audio
            && let audio_transport::AudioState::Failed { id, message } = audio
            && (id.is_none() || id == requested)
        {
            self.recorder.sink.fail(id.as_deref(), message.clone());
            self.stop_recording();
            self.recording_notice = format!("有声录像已停止：{message}");
        }
        if matches!(
            self.recorder.state(),
            crate::recording::State::Failed(_) | crate::recording::State::Saved(_)
        ) && self.audio_desired.borrow().is_some()
        {
            self.audio_desired.send_replace(None);
            self.recording_with_audio = false;
        }
    }
    fn recording_button(&mut self, ui: &mut egui::Ui) {
        let busy = self.recorder.busy();
        if busy || self.waiting_audio {
            if ui
                .button(
                    egui::RichText::new(if self.waiting_audio {
                        "取消麦克风申请"
                    } else {
                        "● 停止录像"
                    })
                    .color(design::ERROR),
                )
                .clicked()
            {
                self.stop_recording();
            }
        } else {
            let enabled = self.is_active()
                && self.texture.is_some()
                && self.last_frame.elapsed() < Duration::from_secs(3);
            ui.add_enabled_ui(enabled, |ui| {
                if self.camera {
                    ui.menu_button("录像 ▼", |ui| {
                        if ui.button("开始录像（无声音）").clicked() {
                            self.start_recording(None);
                            ui.close_menu();
                        }
                        if ui.button("申请麦克风并有声录像").clicked() {
                            self.audio_desired
                                .send_replace(Some(uuid::Uuid::new_v4().to_string()));
                            self.waiting_audio = true;
                            self.recording_notice = "等待被控端同意使用麦克风…".into();
                            ui.close_menu();
                        }
                        ui.separator();
                        ui.small("声音来自被控端默认麦克风，需要对方另行同意。");
                    });
                } else if ui.button("开始录像").clicked() {
                    self.start_recording(None);
                }
            });
        }
    }
    fn recording_status(&mut self, ctx: &egui::Context) {
        use crate::recording::State;
        let status = self.recorder.state();
        if matches!(status, State::Idle) && self.recording_notice.is_empty() {
            return;
        }
        egui::TopBottomPanel::bottom(egui::Id::new(("local_recording_status", self.camera)))
            .show_separator_line(false)
            .frame(
                egui::Frame::new()
                    .fill(SIDEBAR)
                    .inner_margin(egui::Margin::symmetric(16, 7)),
            )
            .show(ctx, |ui| {
                match &status {
                    State::Recording {
                        path,
                        since,
                        segments,
                    } => {
                        let seconds = since.elapsed().as_secs();
                        ui.label(
                            egui::RichText::new(format!(
                                "● 录像中 {:02}:{:02} · {} · 第 {segments} 段",
                                seconds / 60,
                                seconds % 60,
                                if self.recording_with_audio {
                                    "含麦克风声音"
                                } else {
                                    "无声音"
                                }
                            ))
                            .color(design::ERROR),
                        );
                        ui.small(path.display().to_string());
                    }
                    State::Starting => {
                        ui.small("正在创建本地录像…");
                    }
                    State::Finishing => {
                        ui.small("正在完成录像文件，请稍候…");
                    }
                    State::Saved(path) => {
                        ui.small(format!("录像已保存：{}", path.display()));
                    }
                    State::Failed(message) => {
                        let diagnostic = super::connection_status::diagnose(
                            &anyhow!("录像：{message}"),
                            ConnectionStage::Connected,
                        );
                        ui.colored_label(
                            design::ERROR,
                            format!("{}：{message}；已完成片段仍在保存目录。", diagnostic.code),
                        );
                        ui.hyperlink_to(
                            "查看错误码说明",
                            format!("https://rc.snoweven.com/errors.html#{}", diagnostic.code),
                        );
                    }
                    State::Idle => {}
                }
                if !self.recording_notice.is_empty() {
                    ui.small(&self.recording_notice);
                }
            });
    }
    fn toggle_fullscreen(&mut self, ctx: &egui::Context) {
        self.release();
        self.fullscreen = !self.fullscreen;
        self.toolbar_until = Instant::now() + Duration::from_millis(1200);
        ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(self.fullscreen));
    }

    pub(super) fn window_chrome(&mut self, ctx: &egui::Context) {
        self.recording_status(ctx);
        if ctx.input_mut(|input| {
            let mut toggle = false;
            input.events.retain(|event| {
                if let egui::Event::Key {
                    key: egui::Key::F11,
                    pressed,
                    repeat,
                    modifiers,
                    ..
                } = event
                    && modifiers.is_none()
                {
                    toggle |= *pressed && !*repeat;
                    return false;
                }
                true
            });
            toggle
        }) {
            self.toggle_fullscreen(ctx);
        }
        if self.fullscreen {
            let now = Instant::now();
            let pos = ctx.input(|input| input.pointer.hover_pos());
            let visible = self.toolbar_until > now;
            if ctx.memory(|memory| memory.any_popup_open())
                || pos.is_some_and(|p| p.y <= 6.0 || (visible && p.y <= 68.0))
            {
                self.toolbar_until = now + Duration::from_millis(1200);
            }
            if self.toolbar_until <= now {
                return;
            }
            ctx.request_repaint_after(self.toolbar_until.saturating_duration_since(now));
        } else if self.show_stats {
            self.network_status(ctx);
        }
        if !self.fullscreen {
            egui::TopBottomPanel::top(egui::Id::new(("remote_title", self.camera)))
                .exact_height(44.0)
                .show_separator_line(false)
                .frame(egui::Frame::new().fill(SIDEBAR))
                .show(ctx, |ui| {
                    let r = ui.max_rect();
                    let drag = ui.interact(
                        egui::Rect::from_min_max(r.min, r.right_bottom() - egui::vec2(138.0, 0.0)),
                        ui.id().with("session_drag"),
                        egui::Sense::click_and_drag(),
                    );
                    let maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
                    if drag.double_clicked() {
                        ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!maximized));
                    } else if drag.drag_started() {
                        ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
                    }
                    design::brand(
                        ui,
                        egui::Rect::from_min_size(
                            r.min + egui::vec2(14.0, 10.0),
                            egui::vec2(24.0, 24.0),
                        ),
                    );
                    design::text(
                        ui,
                        r.min + egui::vec2(48.0, 12.0),
                        "SnowRC",
                        17.0,
                        INK,
                        true,
                    );
                    let title_rect = egui::Rect::from_min_max(
                        r.min + egui::vec2(145.0, 0.0),
                        r.right_bottom() - egui::vec2(142.0, 0.0),
                    );
                    ui.scope_builder(egui::UiBuilder::new().max_rect(title_rect), |ui| {
                        ui.set_clip_rect(title_rect);
                        design::text(
                            ui,
                            title_rect.min + egui::vec2(0.0, 14.0),
                            &self.title,
                            13.0,
                            MUTED,
                            false,
                        );
                    });
                    for (index, icon, hint, command) in [
                        (
                            0,
                            Icon::Minimize,
                            "最小化",
                            egui::ViewportCommand::Minimized(true),
                        ),
                        (
                            1,
                            Icon::Maximize,
                            "最大化 / 还原",
                            egui::ViewportCommand::Maximized(!maximized),
                        ),
                        (2, Icon::Close, "关闭远控窗口", egui::ViewportCommand::Close),
                    ] {
                        let rect = egui::Rect::from_min_size(
                            egui::pos2(r.right() - 132.0 + index as f32 * 44.0, r.top() + 6.0),
                            egui::vec2(32.0, 32.0),
                        );
                        if design::icon_button(ui, ("session_window", index), rect, icon, hint)
                            .clicked()
                        {
                            if index == 2 {
                                self.stop_recording();
                                self.release();
                                self.closed = true;
                                let _ = self.stop.send_replace(true);
                            }
                            ctx.send_viewport_cmd(command);
                        }
                    }
                });
        }
        if self.camera {
            self.camera_chrome(ctx);
            return;
        }
        egui::TopBottomPanel::top("remote_tools")
            .show_separator_line(false)
            .frame(
                egui::Frame::new()
                    .fill(BACKGROUND)
                    .inner_margin(egui::Margin::symmetric(16, 10)),
            )
            .show(ctx, |ui| {
                ui.spacing_mut().button_padding = egui::vec2(12.0, 8.0);
                ui.spacing_mut().item_spacing.x = 10.0;
                // At narrow sizes, wrap controls instead of clipping the disconnect action.
                ui.horizontal_wrapped(|ui| {
                    let stage = self.status.borrow().stage;
                    let active = self.is_active();
                    let (color, label) = match stage {
                        ConnectionStage::Connected
                            if self.last_frame.elapsed() <= Duration::from_secs(5) =>
                        {
                            (GOOD, "已连接")
                        }
                        ConnectionStage::Failed => (design::ERROR, "连接失败"),
                        ConnectionStage::Ended => (MUTED, "已结束"),
                        ConnectionStage::Connected => (MUTED, "等待画面恢复"),
                        _ => (ACCENT, stage.label()),
                    };
                    let (dot, _) =
                        ui.allocate_exact_size(egui::vec2(8.0, 8.0), egui::Sense::hover());
                    ui.painter().circle_filled(dot.center(), 3.5, color);
                    ui.label(egui::RichText::new(label).size(13.0));
                    ui.add_space(10.0);
                    self.recording_button(ui);
                    self.network_menu(ui);
                    let desktop = ui.menu_button("     桌面 ▼", |ui| {
                        ui.set_min_width(205.0);
                        ui.label(egui::RichText::new("画面缩放").color(MUTED));
                        ui.radio_value(&mut self.fit, true, "自适应窗口");
                        ui.radio_value(&mut self.fit, false, "原始比例 1:1");
                        ui.separator();
                        self.resolution_menu(ui);
                        ui.separator();
                        self.quality_menu(ui);
                        ui.separator();
                        ui.small("调整传输画面，不改变对方系统分辨率。");
                    });
                    design::icon(
                        ui,
                        egui::Rect::from_center_size(
                            desktop.response.rect.left_center() + egui::vec2(19.0, 0.0),
                            egui::vec2(18.0, 18.0),
                        ),
                        Icon::Monitor,
                        ACCENT,
                    );
                    if ui
                        .add_enabled(
                            !self.view_only,
                            egui::Button::new(if self.view_only { "观看" } else { "键鼠" })
                                .selected(self.keyboard),
                        )
                        .on_hover_text("允许 / 暂停发送键鼠输入")
                        .clicked()
                    {
                        self.keyboard = !self.keyboard;
                        self.release();
                    }
                    ui.menu_button(if self.fit { "自适应 ▼" } else { "1:1 ▼" }, |ui| {
                        ui.selectable_value(&mut self.fit, true, "自适应窗口");
                        ui.selectable_value(&mut self.fit, false, "原始比例 1:1");
                    });
                    let settings = *self.settings.borrow();
                    let supported = *self.capabilities.borrow() && active;
                    ui.add_enabled_ui(supported, |ui| {
                        ui.menu_button(
                            format!("{} × {} ▼", settings.width, settings.height),
                            |ui| self.resolution_menu(ui),
                        );
                        ui.menu_button(format!("{} ▼", quality_label(settings.quality)), |ui| {
                            self.quality_menu(ui)
                        });
                    });
                    ui.add_space((ui.available_size_before_wrap().x - 174.0).max(0.0));
                    if ui
                        .button(if self.fullscreen {
                            "退出全屏"
                        } else {
                            "全屏"
                        })
                        .on_hover_text("F11 切换全屏，鼠标移到顶部显示工具栏")
                        .clicked()
                    {
                        self.toggle_fullscreen(ctx);
                    }
                    if ui
                        .add(
                            egui::Button::new(
                                egui::RichText::new(if active {
                                    "断开连接"
                                } else {
                                    "关闭窗口"
                                })
                                .color(design::ERROR),
                            )
                            .fill(BACKGROUND)
                            .stroke(egui::Stroke::new(
                                1.0_f32,
                                egui::Color32::from_rgb(234, 196, 196),
                            )),
                        )
                        .clicked()
                    {
                        self.release();
                        let _ = self.stop.send_replace(true);
                        if !active {
                            self.closed = true;
                        }
                    }
                });
            });
        if self.fullscreen {
            return;
        }
        egui::TopBottomPanel::bottom("remote_hint")
            .show_separator_line(false)
            .frame(
                egui::Frame::new()
                    .fill(SIDEBAR)
                    .inner_margin(egui::Margin::symmetric(16, 7)),
            )
            .show(ctx, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.small(
                        egui::RichText::new(if self.texture.is_some() && self.is_active() {
                            "会话已加密"
                        } else {
                            "SnowRC 远程协助"
                        })
                        .color(MUTED),
                    );
                    ui.separator();
                    if let Some(texture) = &self.texture {
                        ui.small(format!(
                            "实收 {} × {}",
                            texture.size()[0],
                            texture.size()[1]
                        ));
                    }
                    ui.small(if self.input_warning.borrow().is_some() {
                        "RC-207 · 被控端拒绝输入，画面保持连接"
                    } else if self.focused {
                        "正在控制 · Shift + Esc 释放键鼠"
                    } else if self.view_only {
                        "桌面观看 · 不发送键鼠输入"
                    } else if !self.keyboard {
                        "键鼠已暂停"
                    } else if self.control {
                        "点击画面控制 · Shift + Esc 释放键鼠"
                    } else {
                        if self.texture.is_some() {
                            "仅观看 · 未获键鼠授权"
                        } else {
                            "等待共享画面"
                        }
                    });
                });
            });
    }

    fn resolution_menu(&mut self, ui: &mut egui::Ui) {
        ui.label(egui::RichText::new("分辨率").color(MUTED));
        let supported = *self.capabilities.borrow() && self.is_active();
        let mut settings = *self.settings.borrow();
        let source = *self.source.borrow();
        if let Some(source) = source {
            let [w, h] = source.desktop_pixels;
            ui.small(format!("被控端主屏 {w} × {h}"));
        }
        if let Some(frame) = &self.texture {
            let [w, h] = frame.size();
            ui.small(format!("实收画面 {w} × {h}"));
        }
        ui.separator();
        let mut selected = false;
        ui.add_enabled_ui(supported, |ui| {
            if let Some(source) = source {
                let [width, height] = source.desktop_pixels;
                let native = DisplaySettings {
                    width,
                    height,
                    ..settings
                };
                if ui
                    .add_enabled(
                        native.valid(),
                        egui::SelectableLabel::new(
                            settings == native,
                            format!("原始分辨率 · {width} × {height}"),
                        ),
                    )
                    .on_disabled_hover_text("原始尺寸超出单帧上限，请选择下方分辨率。")
                    .clicked()
                {
                    settings = native;
                    selected = true;
                    ui.close_menu();
                }
            }
            for (width, height) in [(1920, 1080), (1600, 900), (1280, 720), (960, 540)] {
                if source.is_some_and(|s| s.desktop_pixels == [width, height]) {
                    continue;
                }
                if ui
                    .selectable_label(
                        (settings.width, settings.height) == (width, height),
                        format!("{width} × {height}"),
                    )
                    .clicked()
                {
                    settings.width = width;
                    settings.height = height;
                    selected = true;
                    ui.close_menu();
                }
            }
        });
        if !supported {
            ui.small("等待对方支持画面设置；旧版请升级。");
        }
        if selected {
            // A manual choice overrides the adaptive resolution preference, including
            // when the user clicks the same target while receiving a reduced stream.
            self.network
                .send_if_modified(|policy| std::mem::replace(&mut policy.adaptive_desktop, false));
            self.feedback
                .send_modify(|feedback| feedback.max_width = 1920);
            self.settings.send_replace(settings);
        }
    }

    fn camera_chrome(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::top("camera_tools")
            .show_separator_line(false)
            .frame(
                egui::Frame::new()
                    .fill(BACKGROUND)
                    .inner_margin(egui::Margin::symmetric(16, 10)),
            )
            .show(ctx, |ui| {
                ui.spacing_mut().button_padding = egui::vec2(12.0, 8.0);
                ui.horizontal_wrapped(|ui| {
                    ui.label(egui::RichText::new("设备摄像头").strong().color(ACCENT));
                    let stage = self.status.borrow().stage;
                    ui.label(
                        egui::RichText::new(if stage == ConnectionStage::Connected {
                            "已连接"
                        } else {
                            stage.label()
                        })
                        .color(if stage == ConnectionStage::Connected {
                            GOOD
                        } else {
                            MUTED
                        }),
                    );
                    ui.separator();
                    ui.label("最高原生画质");
                    self.recording_button(ui);
                    self.network_menu(ui);
                    ui.menu_button(
                        if self.fit {
                            "自适应 ▼"
                        } else {
                            "原始比例 ▼"
                        },
                        |ui| {
                            ui.selectable_value(&mut self.fit, true, "自适应窗口");
                            ui.selectable_value(&mut self.fit, false, "原始比例 1:1");
                        },
                    );
                    ui.add_space((ui.available_size_before_wrap().x - 185.0).max(0.0));
                    if ui
                        .button(if self.fullscreen {
                            "退出全屏"
                        } else {
                            "全屏"
                        })
                        .on_hover_text("F11 切换全屏，鼠标移到顶部显示工具栏")
                        .clicked()
                    {
                        self.toggle_fullscreen(ctx);
                    }
                    if ui
                        .button(
                            egui::RichText::new(if self.is_active() {
                                "断开摄像头"
                            } else {
                                "关闭窗口"
                            })
                            .color(design::ERROR),
                        )
                        .clicked()
                    {
                        let _ = self.stop.send_replace(true);
                        if !self.is_active() {
                            self.closed = true;
                        }
                    }
                });
            });
        if self.fullscreen {
            return;
        }
        egui::TopBottomPanel::bottom("camera_hint")
            .show_separator_line(false)
            .frame(
                egui::Frame::new()
                    .fill(SIDEBAR)
                    .inner_margin(egui::Margin::symmetric(16, 7)),
            )
            .show(ctx, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.small(if self.recording_with_audio {
                        "摄像头共享 · 麦克风仅用于本地录像"
                    } else {
                        "摄像头共享 · 未启用麦克风"
                    });
                    ui.separator();
                    if let Some(texture) = &self.texture {
                        ui.small(format!(
                            "{} × {} · 原生分辨率",
                            texture.size()[0],
                            texture.size()[1]
                        ));
                    }
                    ui.small(if self.network_frames.h264.load(Ordering::Acquire) {
                        "H.264 · 原生分辨率"
                    } else {
                        "等待 H.264 视频"
                    });
                });
            });
    }

    fn quality_menu(&mut self, ui: &mut egui::Ui) {
        ui.label(egui::RichText::new("画面质量").color(MUTED));
        let supported = *self.capabilities.borrow() && self.is_active();
        let mut settings = *self.settings.borrow();
        let before = settings;
        ui.add_enabled_ui(supported, |ui| {
            for quality in [40, 50, 85] {
                if ui
                    .selectable_value(&mut settings.quality, quality, quality_label(quality))
                    .clicked()
                {
                    ui.close_menu();
                }
            }
        });
        ui.small("清晰模式保留所选分辨率，通过 H.264 码率适配上传带宽。");
        if settings != before {
            self.settings.send_replace(settings);
        }
    }
}

fn quality_label(quality: u8) -> &'static str {
    match quality {
        0..=40 => "流畅",
        41..=50 => "均衡",
        _ => "清晰",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parallel_windows_share_policy_but_not_lifetime() {
        let (policy, _) = watch::channel(crate::network::Policy::default());
        let (desktop_stop, _) = watch::channel(false);
        let (camera_stop, _) = watch::channel(false);
        let (desktop, mut desktop_io) =
            Viewer::with_network(desktop_stop.clone(), false, policy.clone());
        let (camera, mut camera_io) =
            Viewer::with_network(camera_stop.clone(), true, policy.clone());
        let selected = crate::network::Policy {
            priority: crate::network::Priority::Camera,
            ..Default::default()
        };
        camera.network.send_replace(selected);
        assert_eq!(*desktop_io.network.borrow_and_update(), selected);
        assert_eq!(*camera_io.network.borrow_and_update(), selected);
        drop(desktop);
        assert!(*desktop_stop.borrow());
        assert!(!*camera_stop.borrow());
        drop(camera);
        assert!(*camera_stop.borrow());
    }
    #[test]
    fn old_audio_approval_or_rejection_cannot_start_or_cancel_new_recording() {
        let (stop, _) = watch::channel(false);
        let (mut viewer, io) = Viewer::new_camera(stop);
        viewer
            .status
            .send_replace(ConnectionStatus::phase(ConnectionStage::Connected));
        let current = uuid::Uuid::new_v4().to_string();
        viewer.audio_desired.send_replace(Some(current));
        viewer.waiting_audio = true;
        io.audio_state
            .send_replace(audio_transport::AudioState::Ready {
                id: uuid::Uuid::new_v4().to_string(),
                format: crate::recording::AudioFormat {
                    rate: 48000,
                    channels: 1,
                },
            });
        viewer.tick_recording();
        assert!(viewer.waiting_audio);
        assert!(!viewer.recorder.busy());
        io.audio_state
            .send_replace(audio_transport::AudioState::Failed {
                id: Some(uuid::Uuid::new_v4().to_string()),
                message: "old request denied".into(),
            });
        viewer.tick_recording();
        assert!(viewer.waiting_audio);
        assert!(!viewer.recorder.busy());
    }

    #[test]
    fn chrome_preserves_session_settings_at_narrow_and_wide_sizes() {
        let context = egui::Context::default();
        crate::desktop::configure_context(&context);
        let (stop, _) = watch::channel(false);
        let (mut viewer, io) = Viewer::new(stop);
        io.capabilities.send_replace(true);
        viewer
            .status
            .send_replace(ConnectionStatus::phase(ConnectionStage::Connected));
        let original = *viewer.settings.borrow();
        for width in [640.0, 1120.0, 1536.0] {
            let output = context.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(width, 720.0),
                    )),
                    ..Default::default()
                },
                |ctx| {
                    viewer.window_chrome(ctx);
                    egui::CentralPanel::default().show(ctx, |ui| {
                        assert!(
                            ui.available_height() > 420.0,
                            "Chrome must leave room for the desktop"
                        );
                    });
                },
            );
            assert_eq!(output.viewport_output.len(), 1);
            if width >= 1120.0 {
                let text_y = |label| {
                    output
                        .shapes
                        .iter()
                        .find_map(|shape| match &shape.shape {
                            egui::Shape::Text(text) if text.galley.job.text == label => {
                                Some(text.pos.y)
                            }
                            _ => None,
                        })
                        .unwrap()
                };
                assert!((text_y("全屏") - text_y("网络 ▼")).abs() < 6.0);
            }
            assert_eq!(*viewer.settings.borrow(), original);
            assert!(!viewer.is_closed());
            assert!(!viewer.stop_requested());
        }
    }
}
