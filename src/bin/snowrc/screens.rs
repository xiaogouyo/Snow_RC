//! The approved 1536×1024 reference is laid out at 75% in a 1152×768 viewport.
//! All controls are native egui widgets; reference PNGs are never loaded at runtime.
use super::*;
use design::{Icon, SIDEBAR, icon, icon_button, text};

fn at(origin: egui::Pos2, x: f32, y: f32, width: f32, height: f32) -> egui::Rect {
    egui::Rect::from_min_size(origin + egui::vec2(x, y), egui::vec2(width, height))
}

fn link(ui: &mut egui::Ui, id: &str, rect: egui::Rect, label: &str, size: f32) -> egui::Response {
    let response = ui.interact(rect, ui.id().with(id), egui::Sense::click());
    text(ui, rect.left_top(), label, size, ACCENT, false);
    if response.hovered() || response.has_focus() {
        ui.painter().hline(
            rect.x_range(),
            rect.bottom(),
            egui::Stroke::new(1.0_f32, ACCENT),
        );
    }
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn separator(ui: &egui::Ui, origin: egui::Pos2, width: f32, y: f32) {
    ui.painter().hline(
        origin.x..=origin.x + width,
        origin.y + y,
        egui::Stroke::new(1.0_f32, LINE),
    );
}

fn input(
    ui: &mut egui::Ui,
    rect: egui::Rect,
    id: &str,
    value: &mut String,
    hint: &str,
    secret: bool,
) -> egui::Response {
    // Account fields retain focus when the modal changes height or shows async notices.
    let widget_id = if id.starts_with("account_") {
        egui::Id::new(("snowrc_account_input", id))
    } else {
        ui.make_persistent_id(id)
    };
    ui.put(
        rect,
        egui::TextEdit::singleline(value)
            .id(widget_id)
            .desired_width(rect.width())
            .clip_text(true)
            .hint_text(RichText::new(hint).color(MUTED))
            .font(egui::FontId::proportional(14.0))
            .password(secret)
            .frame(false)
            .margin(egui::Margin::symmetric(0, 6)),
    )
}

fn input_outline(ui: &egui::Ui, rect: egui::Rect, focused: bool) {
    let radius = if rect.height() >= 48.0 || rect.height() < 38.0 {
        18.0
    } else {
        10.0
    };
    ui.painter().rect_filled(rect, radius, Color32::WHITE);
    ui.painter().rect_stroke(
        rect,
        radius,
        egui::Stroke::new(1.0_f32, if focused { ACCENT } else { FIELD_LINE }),
        egui::StrokeKind::Inside,
    );
}

fn button(ui: &mut egui::Ui, rect: egui::Rect, enabled: bool, label: &str) -> egui::Response {
    ui.scope_builder(egui::UiBuilder::new().max_rect(rect), |ui| {
        if !enabled {
            ui.disable();
        }
        action_round(
            ui,
            enabled,
            label,
            rect.size(),
            if rect.height() >= 48.0 { 17.0 } else { 9.0 },
        )
    })
    .inner
}

impl Desktop {
    pub(super) fn reference_notice(&mut self, ctx: &egui::Context) {
        if let Some(message) = self.developer.notice(Instant::now()) {
            // Independent from background download/login notices; every click
            // refreshes one toast without blocking the next version click.
            egui::Area::new(egui::Id::new("developer_mode_notice"))
                .order(egui::Order::Tooltip)
                .interactable(false)
                .anchor(egui::Align2::CENTER_TOP, egui::vec2(0.0, 58.0))
                .show(ctx, |ui| {
                    egui::Frame::new().fill(Color32::WHITE).corner_radius(14)
                        .inner_margin(14)
                        .stroke(egui::Stroke::new(1.0_f32, LINE))
                        .shadow(egui::epaint::Shadow { offset: [0, 4], blur: 18, spread: 0, color: Color32::from_black_alpha(16) })
                        .show(ui, |ui| { ui.colored_label(ACCENT, message); });
                });
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        // 摄像头使用提示与本机停止入口：界面内共享与后台服务共享都从这里结束。
        let local = self.authorized_camera_peer.clone();
        if local.is_some() || self.background_state.camera {
            let (text, device) = match &local {
                Some(peer) => (format!("正在向 {peer} 共享本机摄像头"), String::new()),
                None => (
                    format!(
                        "后台服务正在向 {} 共享本机摄像头",
                        self.background_camera_peer()
                    ),
                    self.background_state.camera_device.clone(),
                ),
            };
            egui::TopBottomPanel::top("active_camera_share").show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.colored_label(ACCENT, text);
                    if !device.is_empty() {
                        ui.small(compact(&device, 40));
                    }
                    if ui.button("停止共享摄像头").clicked() {
                        if local.is_some() {
                            if let Some(stop) = &self.camera_stop {
                                stop.send_replace(true);
                            }
                        } else {
                            self.stop_background_camera();
                        }
                    }
                });
            });
            ctx.request_repaint_after(Duration::from_millis(500));
        }
        if self.status.is_empty() && self.stop.is_none() && self.camera_stop.is_none() {
            return;
        }
        if self.stop.is_none()
            && self.camera_stop.is_none()
            && self.notice_since.elapsed() > Duration::from_secs(8)
        {
            return;
        }
        egui::Area::new(egui::Id::new("notice"))
            .order(egui::Order::Tooltip)
            .anchor(egui::Align2::RIGHT_BOTTOM, egui::vec2(-24.0, -24.0))
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(Color32::WHITE)
                    .corner_radius(10)
                    .inner_margin(14)
                    .stroke(egui::Stroke::new(1.0_f32, LINE))
                    .shadow(egui::epaint::Shadow {
                        offset: [0, 4],
                        blur: 18,
                        spread: 0,
                        color: Color32::from_black_alpha(16),
                    })
                    .show(ui, |ui| {
                        ui.set_max_width(400.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.colored_label(
                                if self.error {
                                    Color32::from_rgb(181, 81, 86)
                                } else {
                                    MUTED
                                },
                                compact(&self.status, 100),
                            );
                            if (self.stop.is_some() || self.camera_stop.is_some())
                                && ui.button("停止全部连接").clicked()
                            {
                                self.stop_all();
                            }
                            if ui.small_button("×").clicked() {
                                self.status.clear();
                            }
                        });
                    });
            });
        if self.stop.is_none() && self.camera_stop.is_none() {
            ctx.request_repaint_after(
                Duration::from_secs(8).saturating_sub(self.notice_since.elapsed()),
            );
        }
    }
    pub(super) fn reference_navigation(&mut self, ctx: &egui::Context) {
        egui::SidePanel::left("navigation")
            .exact_width(196.0)
            .resizable(false)
            .show_separator_line(false)
            .frame(egui::Frame::new().fill(SIDEBAR))
            .show(ctx, |ui| {
                let rect = ui.max_rect();
                let o = rect.min;
                design::brand(ui, at(o, 25.0, 18.0, 27.0, 27.0));
                text(ui, o + egui::vec2(61.0, 17.0), "SnowRC", 23.0, INK, true);
                let avatar = at(o, 20.0, 83.0, 38.0, 38.0);
                ui.painter()
                    .circle_filled(avatar.center(), 19.0, Color32::from_rgb(224, 231, 243));
                icon(ui, avatar.shrink(7.0), Icon::User, MUTED);
                let signed_in = self.backend.is_some() && !self.guest;
                let name = if signed_in {
                    if self.email.starts_with("qq:") { "QQ 用户".into() } else { compact(self.email.split('@').next().unwrap_or(&self.email), 11) }
                } else {
                    "未登录".into()
                };
                text(ui, o + egui::vec2(74.0, 84.0), &name, 16.0, INK, false);
                if signed_in {
                    if link(
                        ui,
                        "sidebar_account",
                        at(o, 74.0, 106.0, 72.0, 24.0),
                        "个人账号",
                        13.0,
                    ).clicked() {
                        self.settings_tab = SettingsTab::Account;
                        self.open_page(Page::Settings);
                    }
                } else if link(
                    ui,
                    "sidebar_login",
                    at(o, 74.0, 106.0, 72.0, 19.0),
                    "登录账号",
                    13.0,
                )
                .clicked()
                {
                    self.open_login();
                }
                for (page, label, y, glyph) in [
                    (Page::Assist, "远程协助", 162.0, Icon::Monitor),
                    (Page::Devices, "我的设备", 212.0, Icon::Laptop),
                    (Page::Settings, "设置", rect.height() - 104.0, Icon::Gear),
                ] {
                    let row = at(o, 9.0, y, 178.0, 44.0);
                    let response =
                        ui.interact(row, ui.id().with(("nav", label)), egui::Sense::click());
                    let selected = self.page == page;
                    let level = design::interaction(ui, &response, "selected", selected);
                    let hover = design::interaction(
                        ui,
                        &response,
                        "hover",
                        response.hovered() || response.has_focus(),
                    );
                    ui.painter().rect_filled(
                        row,
                        16.0,
                        design::mix(SIDEBAR, TINT, level.max(hover * 0.5)),
                    );
                    let color = design::mix(INK, ACCENT, level);
                    icon(ui, at(row.min, 18.0, 12.0, 22.0, 22.0), glyph, color);
                    text(
                        ui,
                        row.min + egui::vec2(58.0, 11.0),
                        label,
                        16.0,
                        color,
                        false,
                    );
                    if response
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .clicked()
                    {
                        self.open_page(page);
                    }
                }
                let status_color = match self.service.state {
                    service_status::State::Connected | service_status::State::Reachable => GOOD,
                    service_status::State::Checking => ACCENT,
                    service_status::State::Failed => design::ERROR,
                };
                ui.painter().circle_filled(
                    o + egui::vec2(31.0, rect.height() - 43.0),
                    3.0,
                    status_color,
                );
                text(
                    ui,
                    o + egui::vec2(46.0, rect.height() - 52.0),
                    self.service.label(),
                    12.0,
                    MUTED,
                    false,
                );
                ui.interact(at(o, 20.0, rect.height() - 58.0, rect.width() - 30.0, 30.0), ui.id().with("service_status"), egui::Sense::hover())
                    .on_hover_text(format!("客户端 ↔ P2P 协调服务器\n{}\n此状态表示协调服务连通性，不代表与远端设备已建立连接。", self.service.detail));
            });
    }

    pub(super) fn reference_header(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::top("workspace_header")
            .exact_height(49.0)
            .show_separator_line(false)
            .frame(egui::Frame::new().fill(BACKGROUND))
            .show(ctx, |ui| {
                let rect = ui.max_rect();
                let o = rect.min;
                let drag = ui.interact(
                    at(o, 0.0, 0.0, (rect.width() - 211.0).max(0.0), 49.0),
                    ui.id().with("drag"),
                    egui::Sense::click_and_drag(),
                );
                let maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
                if drag.double_clicked() {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!maximized));
                } else if drag.drag_started() {
                    ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
                }
                text(
                    ui,
                    o + egui::vec2(24.0, 15.0),
                    match self.page {
                        Page::Assist => "远程协助",
                        Page::Devices => "我的设备",
                        Page::Settings => "设置",
                    },
                    15.0,
                    INK,
                    false,
                );
                let version = at(o, rect.width() - 208.0, 17.0, 66.0, 18.0);
                if link(
                    ui,
                    "header_version",
                    version,
                    concat!("v", env!("CARGO_PKG_VERSION")),
                    12.0,
                )
                .on_hover_text("版本与更新")
                .clicked()
                {
                    self.open_page(Page::Settings);
                    self.settings_tab = SettingsTab::About;
                }
                for (index, glyph, hint, command) in [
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
                    (2, Icon::Close, "关闭主窗口", egui::ViewportCommand::Close),
                ] {
                    if icon_button(
                        ui,
                        ("window", index),
                        at(
                            o,
                            rect.width() - 139.0 + index as f32 * 45.0,
                            8.0,
                            32.0,
                            32.0,
                        ),
                        glyph,
                        hint,
                    )
                    .clicked()
                    {
                        ctx.send_viewport_cmd(command);
                    }
                }
            });
    }

    pub(super) fn reference_assistance(
        &mut self,
        ui: &mut egui::Ui,
        account: Option<&Arc<Backend>>,
    ) {
        let (area, _) = ui.allocate_exact_size(
            egui::vec2(ui.available_width(), 579.0),
            egui::Sense::hover(),
        );
        let o = area.min;
        let width = area.width();
        let ready = self.auth.is_none() && self.issuing.is_none() && self.actions.is_none();
        text(ui, o, "T H I S   D E V I C E", 10.0, MUTED, false);
        text(
            ui,
            o + egui::vec2(0.0, 23.0),
            "允许连接本设备",
            24.0,
            INK,
            true,
        );
        text(
            ui,
            o + egui::vec2(0.0, 86.0),
            "本机识别码",
            14.0,
            MUTED,
            false,
        );
        let active = self
            .issued_code
            .clone()
            .filter(|(_, until)| *until > Instant::now());
        let displayed = if let Some((code, _)) = &active {
            format!("{} {} {}", &code[..4], &code[4..8], &code[8..12])
        } else {
            "— — —".into()
        };
        let number_size = if displayed.chars().count() > 12 {
            31.0
        } else {
            36.0
        };
        text(
            ui,
            o + egui::vec2(0.0, 110.0),
            &displayed,
            number_size,
            INK,
            false,
        );
        let split = (width * 0.39).max(260.0);
        let copy = at(o, split - 36.0, 116.0, 28.0, 28.0);
        if icon_button(
            ui,
            "copy_code",
            copy,
            Icon::Copy,
            "复制协助邀请（含验证码）",
        )
        .clicked()
        {
            if let Some((code, until)) = &active {
                let seconds = until.saturating_duration_since(Instant::now()).as_secs();
                ui.ctx().copy_text(format!("我的识别码：{}\n验证码：{}\n使用 SnowRC 即可对我发起远程协助，无需登录账号。\n本次邀请剩余有效时间：{:02}:{:02}，仅限本次协助，连接前需我确认。\nSnowRC 下载地址：https://github.com/xiaogouyo/Snow_RC/releases/latest",&code[..12],&code[12..],seconds/60,seconds%60));
                self.message("已复制识别码、验证码和下载地址。", false);
            } else {
                self.message("请先生成有效的临时识别信息。", true);
            }
        }
        ui.painter().vline(
            o.x + split + 12.0,
            (o.y + 94.0)..=(o.y + 145.0),
            egui::Stroke::new(1.0_f32, LINE),
        );
        let right = split + 54.0;
        text(
            ui,
            o + egui::vec2(right, 86.0),
            if self.fixed_verification.is_some() {
                "固定验证码"
            } else {
                "临时验证码"
            },
            14.0,
            MUTED,
            false,
        );
        {
            let secret = if active.is_none() {
                "— — —".into()
            } else if self.show_code {
                active
                    .as_ref()
                    .map_or("— — —".into(), |(code, _)| code[12..].to_owned())
            } else {
                "••••••••".into()
            };
            text(ui, o + egui::vec2(right, 117.0), &secret, 19.0, INK, false);
            if icon_button(
                ui,
                "reveal_code",
                at(o, right + 148.0, 115.0, 28.0, 28.0),
                Icon::Eye,
                "显示 / 隐藏验证码",
            )
            .clicked()
            {
                self.show_code = !self.show_code;
            }
            if icon_button(
                ui,
                "regenerate",
                at(o, right + 189.0, 115.0, 28.0, 28.0),
                Icon::Refresh,
                "生成 / 刷新临时识别信息",
            )
            .clicked()
                && ready
            {
                self.refresh_invitation();
            }
        }
        icon(ui, at(o, 0.0, 171.0, 19.0, 19.0), Icon::Shield, MUTED);
        text(
            ui,
            o + egui::vec2(28.0, 171.0),
            "连接前需在本机确认",
            12.0,
            MUTED,
            false,
        );
        if let Some((_, until)) = &active {
            let seconds = until.saturating_duration_since(Instant::now()).as_secs();
            text(
                ui,
                o + egui::vec2(right, 171.0),
                &format!("{:02}:{:02} 后失效", seconds / 60, seconds % 60),
                11.0,
                MUTED,
                false,
            );
            if link(
                ui,
                "cancel_code",
                at(o, right + 112.0, 171.0, 56.0, 16.0),
                "取消接收",
                11.0,
            )
            .clicked()
                && ready
                && let Some(backend) = self.backend.clone()
            {
                self.start(
                    async move {
                        backend.change(Request::CancelCode).await?;
                        Ok("已取消接收。".into())
                    },
                    "正在取消…",
                );
                self.issued_code = None;
                self.receive = account.is_some();
            }
        } else if link(
            ui,
            "generate",
            at(o, right, 171.0, 140.0, 17.0),
            if ready {
                "生成临时识别信息"
            } else {
                "正在生成…"
            },
            11.0,
        )
        .clicked()
            && ready
        {
            self.refresh_invitation();
        }
        separator(ui, o, width, 225.0);
        text(
            ui,
            o + egui::vec2(0.0, 271.0),
            "连接远程设备",
            23.0,
            INK,
            true,
        );
        text(
            ui,
            o + egui::vec2(0.0, 307.0),
            "输入对方识别码，开始远程协助",
            13.0,
            MUTED,
            false,
        );
        let form_width = (width * 0.72).min(570.0);
        let form = at(o, 0.0, 349.0, form_width, 50.0);
        input_outline(ui, form, false);
        icon(
            ui,
            at(form.min, 18.0, 14.0, 22.0, 22.0),
            Icon::Monitor,
            MUTED,
        );
        let middle = form_width * 0.6;
        // Inspect paste before TextEdit flattens multiline invitation text.
        // Never read or poll the system clipboard outside an explicit paste.
        let focused = ui.memory(|memory| memory.focused());
        if self.account_form.is_none()
            && [
                ui.make_persistent_id("remote_identifier"),
                ui.make_persistent_id("remote_verification"),
            ]
            .into_iter()
            .any(|id| Some(id) == focused)
        {
            let pasted = ui.input(|input| {
                input.events.iter().find_map(|event| {
                    if let egui::Event::Paste(value) = event {
                        pasted_assistance(value).map(|fields| (value.clone(), fields))
                    } else {
                        None
                    }
                })
            });
            if let Some((value, (identifier, verification))) = pasted {
                ui.input_mut(|input| {
                    input
                        .events
                        .retain(|event| !matches!(event,egui::Event::Paste(text)if text==&value))
                });
                self.remote_code = identifier;
                self.remote_verification = verification;
                self.message("已识别并填入远控信息，请确认后连接。", false);
            }
        }
        let id = input(
            ui,
            at(form.min, 58.0, 9.0, middle - 70.0, 32.0),
            "remote_identifier",
            &mut self.remote_code,
            "对方识别码",
            false,
        );
        ui.painter().vline(
            form.left() + middle,
            (form.top() + 15.0)..=(form.bottom() - 15.0),
            egui::Stroke::new(1.0_f32, LINE),
        );
        let verification = input(
            ui,
            at(
                form.min,
                middle + 24.0,
                9.0,
                form_width - middle - 36.0,
                32.0,
            ),
            "remote_verification",
            &mut self.remote_verification,
            "验证码",
            false,
        );
        if id.has_focus() || verification.has_focus() {
            ui.painter().rect_stroke(
                form,
                14,
                egui::Stroke::new(1.0_f32, ACCENT.gamma_multiply(0.6)),
                egui::StrokeKind::Inside,
            );
        }
        let connect_rect = at(o, form_width + 10.0, 349.0, 112.0, 50.0);
        let connect_ready = ready && !self.kind_busy(self.outgoing_camera);
        let connect = button(ui, connect_rect, connect_ready, "    连接");
        icon(
            ui,
            at(connect_rect.min, 18.0, 15.0, 20.0, 20.0),
            Icon::Arrow,
            Color32::WHITE,
        );
        let enter = (id.lost_focus() || verification.lost_focus())
            && ui.input(|i| i.key_pressed(egui::Key::Enter));
        if connect_ready && (connect.clicked() || enter) {
            if let Some(backend) = account {
                if let Ok(invitation) =
                    join_identifier(&self.remote_code, &self.remote_verification)
                {
                    self.connection(backend.clone(), None, invitation, None);
                } else {
                    match account_target(&self.remote_code, &self.remote_verification) {
                        Ok(target) => self.connection(backend.clone(), None, target, None),
                        Err(error) => self.message(error.to_string(), true),
                    }
                }
            } else {
                match join_identifier(&self.remote_code, &self.remote_verification) {
                    Ok(code) => self.guest_action(GuestAction::Connect(code)),
                    Err(error) => self.message(error.to_string(), true),
                }
            }
        }
        for (camera, label, x) in [(false, "远程桌面", 0.0), (true, "设备摄像头", 126.0)] {
            let row = at(o, x, 414.0, 120.0, 28.0);
            if ui
                .interact(
                    row,
                    ui.id().with(("connection_mode", camera)),
                    egui::Sense::click(),
                )
                .clicked()
                && self.auth.is_none()
            {
                self.outgoing_camera = camera;
            }
            ui.painter().circle_stroke(
                row.min + egui::vec2(8.0, 12.0),
                7.0,
                egui::Stroke::new(
                    1.5_f32,
                    if self.outgoing_camera == camera {
                        ACCENT
                    } else {
                        MUTED
                    },
                ),
            );
            if self.outgoing_camera == camera {
                ui.painter()
                    .circle_filled(row.min + egui::vec2(8.0, 12.0), 3.5, ACCENT);
            }
            text(ui, row.min + egui::vec2(24.0, 2.0), label, 13.0, INK, false);
        }
        text(
            ui,
            o + egui::vec2(0.0, 450.0),
            if self.outgoing_camera {
                "对方确认后打开摄像头 · 最高原生画质 · 不含声音"
            } else {
                "临时协助无需登录，对方确认后开始连接。"
            },
            11.0,
            MUTED,
            false,
        );
        text(
            ui,
            o + egui::vec2(0.0, 480.0),
            "最近连接",
            13.0,
            MUTED,
            false,
        );
        let recent: Vec<_> = self
            .recent
            .iter()
            .filter(|r| r.origin == self.server && r.email == self.email && account.is_some())
            .take(2)
            .cloned()
            .collect();
        if recent.is_empty() {
            text(
                ui,
                o + egui::vec2(0.0, 520.0),
                "暂无最近连接",
                12.0,
                MUTED,
                false,
            );
        }
        for (index, entry) in recent.iter().enumerate() {
            let chip = at(o, index as f32 * 203.0, 513.0, 180.0, 53.0);
            ui.painter().rect_filled(chip, 14.0, SIDEBAR);
            icon(ui, at(chip.min, 18.0, 16.0, 22.0, 22.0), Icon::Laptop, INK);
            text(
                ui,
                chip.min + egui::vec2(61.0, 9.0),
                &compact(&entry.name, 9),
                13.0,
                INK,
                false,
            );
            text(
                ui,
                chip.min + egui::vec2(61.0, 30.0),
                &compact(&entry.device, 12),
                11.0,
                MUTED,
                false,
            );
            if ui
                .interact(chip, ui.id().with(("recent", index)), egui::Sense::click())
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .clicked()
                && ready
                && let Some(backend) = account
            {
                self.connection(backend.clone(), None, entry.device.clone(), None);
            }
        }
    }

    pub(super) fn reference_devices(&mut self, ui: &mut egui::Ui, backend: Option<&Arc<Backend>>) {
        let (area, _) = ui.allocate_exact_size(
            egui::vec2(ui.available_width(), 525.0),
            egui::Sense::hover(),
        );
        let o = area.min;
        let w = area.width();
        text(ui, o, "M Y   D E V I C E S", 10.0, MUTED, false);
        text(ui, o + egui::vec2(0.0, 23.0), "我的设备", 25.0, INK, true);
        text(
            ui,
            o + egui::vec2(0.0, 65.0),
            "管理同账号设备，随时发起远程连接",
            13.0,
            MUTED,
            false,
        );
        if icon_button(
            ui,
            "refresh_devices",
            at(o, w - 77.0, 21.0, 28.0, 28.0),
            Icon::Refresh,
            "刷新设备列表",
        )
        .clicked()
        {
            self.next_refresh = Instant::now();
        }
        text(
            ui,
            o + egui::vec2(w - 43.0, 25.0),
            "刷新",
            13.0,
            MUTED,
            false,
        );
        let search = at(o, 0.0, 110.0, (w * 0.42).min(338.0), 36.0);
        input_outline(
            ui,
            search,
            ui.memory(|m| m.has_focus(ui.make_persistent_id("device_search"))),
        );
        icon(
            ui,
            at(search.min, 14.0, 8.0, 20.0, 20.0),
            Icon::Search,
            MUTED,
        );
        input(
            ui,
            at(search.min, 48.0, 3.0, search.width() - 62.0, 30.0),
            "device_search",
            &mut self.device_search,
            "搜索设备",
            false,
        );
        let filters = at(o, search.width() + 14.0, 110.0, 168.0, 36.0);
        if let Some(filter) = design::segmented(
            ui,
            "device_filter",
            filters,
            [(0, "全部"), (1, "在线"), (2, "离线")],
            self.device_filter,
        ) {
            self.device_filter = filter;
        }
        let Some(backend) = backend else {
            icon(
                ui,
                at(o, w * 0.5 - 22.0, 217.0, 44.0, 44.0),
                Icon::Monitor,
                MUTED,
            );
            text(
                ui,
                o + egui::vec2(w * 0.5 - 100.0, 280.0),
                "登录后查看自己的设备",
                17.0,
                INK,
                false,
            );
            if button(
                ui,
                at(o, w * 0.5 - 60.0, 324.0, 120.0, 38.0),
                self.auth.is_none(),
                "登录账号",
            )
            .clicked()
            {
                self.open_login();
            }
            return;
        };
        let own = &backend.credentials.as_ref().expect("signed in").device;
        let query = self.device_search.trim().to_lowercase();
        let mut devices: Vec<_> = self
            .snapshot
            .devices
            .iter()
            .filter(|d| {
                (d.name.to_lowercase().contains(&query) || d.id.to_lowercase().contains(&query))
                    && (self.device_filter == 0 || (self.device_filter == 1) == d.online)
            })
            .collect();
        devices.sort_by_key(|d| (&d.id != own, !d.online));
        if !devices
            .iter()
            .any(|d| Some(&d.id) == self.details_device.as_ref())
        {
            self.details_device = devices.first().map(|d| d.id.clone());
        }
        let left = (w * 0.43).min(400.0);
        let y = 170.0;
        let height = (ui.clip_rect().bottom() - o.y - y - 20.0).clamp(330.0, 920.0);
        let list = at(o, 0.0, y, left, height);
        ui.scope_builder(egui::UiBuilder::new().max_rect(list), |ui| {
            ui.set_width(left);
            egui::ScrollArea::vertical()
                .id_salt("device_list")
                .max_height(height)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    if devices.is_empty() {
                        ui.colored_label(
                            MUTED,
                            if self.snapshot.devices.is_empty() {
                                "暂无设备"
                            } else {
                                "没有符合条件的设备"
                            },
                        );
                    }
                    for device in devices {
                        let current = &device.id == own;
                        let (row, _) = ui.allocate_exact_size(
                            egui::vec2(ui.available_width(), 59.0),
                            egui::Sense::hover(),
                        );
                        let response = ui
                            .interact(
                                row,
                                ui.id().with(("device", &device.id)),
                                egui::Sense::click(),
                            )
                            .on_hover_cursor(egui::CursorIcon::PointingHand);
                        if response.clicked() {
                            self.details_device = Some(device.id.clone());
                        }
                        let selected = Some(&device.id) == self.details_device.as_ref();
                        response.widget_info(|| {
                            egui::WidgetInfo::selected(
                                egui::WidgetType::SelectableLabel,
                                true,
                                selected,
                                &device.name,
                            )
                        });
                        if selected || response.hovered() || response.has_focus() {
                            ui.painter().rect_filled(
                                row,
                                10,
                                if selected { TINT } else { SIDEBAR },
                            );
                        }
                        let color = if selected { ACCENT } else { INK };
                        icon(
                            ui,
                            at(row.min, 12.0, 18.0, 23.0, 23.0),
                            if current { Icon::Monitor } else { Icon::Laptop },
                            color,
                        );
                        let label = at(row.min, 46.0, 6.0, row.width() - 59.0, 23.0);
                        ui.painter_at(label).text(
                            label.min,
                            egui::Align2::LEFT_TOP,
                            &device.name,
                            egui::FontId::proportional(15.0),
                            color,
                        );
                        let online = if device.online { "在线" } else { "离线" };
                        ui.painter().circle_filled(
                            row.min + egui::vec2(50.0, 41.0),
                            3.0,
                            if device.online { GOOD } else { MUTED },
                        );
                        text(
                            ui,
                            row.min + egui::vec2(59.0, 31.0),
                            &if current {
                                format!("{online} · 本机")
                            } else {
                                online.into()
                            },
                            12.0,
                            MUTED,
                            false,
                        );
                        ui.add_space(2.0);
                    }
                });
        });
        let detail = at(o, left + 20.0, y, w - left - 20.0, height);
        ui.scope_builder(egui::UiBuilder::new().max_rect(detail), |ui| {
            ui.set_width(detail.width());
            egui::Frame::new()
                .fill(Color32::WHITE)
                .corner_radius(14)
                .stroke(egui::Stroke::new(1.0_f32, LINE))
                .inner_margin(18)
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    self.device_inspector(ui, backend, own);
                });
        });
        ui.expand_to_include_rect(list);
    }

    pub(super) fn reference_settings(&mut self, ui: &mut egui::Ui) {
        let (area, _) = ui.allocate_exact_size(
            egui::vec2(ui.available_width(), 144.0),
            egui::Sense::hover(),
        );
        let o = area.min;
        let w = area.width();
        text(ui, o, "P R E F E R E N C E S", 10.0, MUTED, false);
        text(ui, o + egui::vec2(0.0, 23.0), "设置", 25.0, INK, true);
        text(
            ui,
            o + egui::vec2(0.0, 65.0),
            "让 SnowRC 更符合你的使用习惯。",
            13.0,
            MUTED,
            false,
        );
        let mut tab_x = 0.0;
        for (page, label, width) in [
            (SettingsTab::General, "通用", 50.0),
            (SettingsTab::Account, "账号管理", 78.0),
            (SettingsTab::Access, "访问授权", 78.0),
            (SettingsTab::About, "关于", 50.0),
        ] {
            let tab = at(o, tab_x, 107.0, width, 34.0);
            tab_x += width + 24.0;
            let selected = self.settings_tab == page;
            text(
                ui,
                tab.min + egui::vec2(8.0, 0.0),
                label,
                15.0,
                if selected { ACCENT } else { INK },
                false,
            );
            if selected {
                ui.painter().hline(
                    tab.x_range(),
                    o.y + 141.0,
                    egui::Stroke::new(2.0_f32, ACCENT),
                );
            }
            if ui
                .interact(
                    tab,
                    ui.id().with(("settings_tab", label)),
                    egui::Sense::click(),
                )
                .clicked()
            {
                self.settings_tab = page;
            }
        }
        separator(ui, o, w, 143.0);
        if self.settings_tab == SettingsTab::Account {
            self.reference_account_settings(ui, o, w);
            return;
        }
        if self.settings_tab == SettingsTab::Access {
            ui.add_space(26.0);
            self.access_settings(ui);
            return;
        }
        ui.expand_to_include_rect(at(o, 0.0, 0.0, w, self.settings_footer_y() + 40.0));
        if self.settings_tab == SettingsTab::General {
            text(ui, o + egui::vec2(0.0, 174.0), "本机信息", 18.0, INK, true);
            text(ui, o + egui::vec2(0.0, 213.0), "设备名称", 14.0, INK, false);
            text(
                ui,
                o + egui::vec2(0.0, 236.0),
                "用于在设备列表中识别这台电脑。",
                12.0,
                MUTED,
                false,
            );
            let value = at(o, w * 0.56, 215.0, w * 0.44, 34.0);
            ui.painter().rect_filled(value, 9.0, SIDEBAR);
            ui.painter().rect_stroke(
                value,
                9,
                egui::Stroke::new(1.0_f32, FIELD_LINE),
                egui::StrokeKind::Inside,
            );
            text(
                ui,
                value.min + egui::vec2(16.0, 8.0),
                &compact(&self.name, 25),
                13.0,
                MUTED,
                false,
            );
            separator(ui, o, w, 275.0);
            text(
                ui,
                o + egui::vec2(0.0, 304.0),
                "外观与交互",
                18.0,
                INK,
                true,
            );
            text(
                ui,
                o + egui::vec2(0.0, 341.0),
                "减少动态效果",
                14.0,
                INK,
                false,
            );
            text(
                ui,
                o + egui::vec2(0.0, 365.0),
                "关闭页面与弹窗的过渡动画。",
                12.0,
                MUTED,
                false,
            );
            if design::toggle(
                ui,
                "reduce_motion",
                "减少动态效果",
                at(o, w - 46.0, 347.0, 46.0, 24.0),
                &mut self.reduce_motion,
            )
            .changed()
            {
                let result = (|| -> Result<()> {
                    let folder = data_folder()?;
                    fs::create_dir_all(&folder)?;
                    fs::write(
                        folder.join("appearance.json"),
                        serde_json::to_vec(&self.reduce_motion)?,
                    )?;
                    Ok(())
                })();
                if let Err(error) = result {
                    self.message(format!("无法保存界面偏好：{error}"), true);
                }
            }
            text(
                ui,
                o + egui::vec2(0.0, 400.0),
                "有人值守时关闭主窗口",
                14.0,
                INK,
                false,
            );
            let choices = at(o, w - 246.0, 391.0, 246.0, 36.0);
            if let Some(behavior) = design::segmented(
                ui,
                "close_behavior",
                choices,
                CloseBehavior::OPTIONS,
                self.close_behavior,
            ) && let Err(error) = self.save_close_behavior(behavior)
            {
                self.message(format!("无法保存关闭偏好：{error}"), true);
            }
            separator(ui, o, w, 433.0);
            text(ui, o + egui::vec2(0.0, 460.0), "本地录像", 18.0, INK, true);
            text(
                ui,
                o + egui::vec2(0.0, 497.0),
                "录像保存目录",
                14.0,
                INK,
                false,
            );
            let recording_rect = at(o, 0.0, 525.0, (w - 182.0).max(100.0), 36.0);
            input_outline(
                ui,
                recording_rect,
                ui.memory(|m| m.has_focus(ui.make_persistent_id("recording_path"))),
            );
            input(
                ui,
                recording_rect.shrink2(egui::vec2(10.0, 1.0)),
                "recording_path",
                &mut self.recording_draft,
                "选择录像保存目录",
                false,
            );
            if button(
                ui,
                at(o, w - 166.0, 525.0, 82.0, 36.0),
                self.recording_picker.is_none(),
                "选择目录",
            )
            .clicked()
            {
                self.recording_picker = Some(self.runtime.spawn(async {
                    tokio::task::spawn_blocking(crate::recording::choose_directory).await?
                }));
            }
            if button(
                ui,
                at(o, w - 74.0, 525.0, 74.0, 36.0),
                self.recording_save.is_none(),
                "保存",
            )
            .clicked()
            {
                let directory = PathBuf::from(self.recording_draft.trim());
                let config = data_folder().map(|p| p.join("recording.json"));
                self.recording_save = Some(self.runtime.spawn(async move {
                    let config = config?;
                    tokio::task::spawn_blocking(move || {
                        crate::recording::save_directory(&config, &directory)?;
                        Ok(directory)
                    })
                    .await?
                }));
            }
            text(
                ui,
                o + egui::vec2(0.0, 577.0),
                "远控与摄像头录像保存在本机；目录变更对下一段录像生效。",
                12.0,
                MUTED,
                false,
            );
            text(
                ui,
                o + egui::vec2(0.0, 601.0),
                "MP4 · 按接收帧时间戳录像 · 分辨率变化或 15 分钟自动分段",
                12.0,
                MUTED,
                false,
            );
            separator(ui, o, w, 634.0);
            text(
                ui,
                o + egui::vec2(0.0, 662.0),
                "后台与自启",
                18.0,
                INK,
                true,
            );
            text(
                ui,
                o + egui::vec2(0.0, 702.0),
                "开机自启（后台服务）",
                14.0,
                INK,
                false,
            );
            if std::mem::take(&mut self.scroll_to_background) {
                ui.scroll_to_rect(at(o, 0.0, 656.0, w, 28.0), Some(egui::Align::Min));
            }
            text(
                ui,
                o + egui::vec2(0.0, 728.0),
                &self.service_status,
                12.0,
                MUTED,
                false,
            );
            let mut startup = self.startup_enabled;
            ui.add_enabled_ui(
                self.startup_init.is_none()
                    && self.startup_change.is_none()
                    && self.background_change.is_none()
                    && !self.any_activity(),
                |ui| {
                    design::toggle(
                        ui,
                        "startup_service",
                        "开机自启",
                        at(o, w - 46.0, 700.0, 46.0, 24.0),
                        &mut startup,
                    );
                },
            );
            if startup != self.startup_enabled {
                self.startup_change = Some(self.runtime.spawn(async move {
                    tokio::task::spawn_blocking(move || {
                        if !startup {
                            background::disable()?;
                        }
                        windows_service::set_enabled(startup)?;
                        Ok(startup)
                    })
                    .await?
                }));
            }
            if self.startup_init.is_none()
                && let Some(issue) = &self.startup_issue
            {
                ui.put(
                    at(o, 0.0, 750.0, w - 120.0, 42.0),
                    egui::Label::new(RichText::new(issue).size(12.0).color(INK))
                        .halign(egui::Align::Min)
                        .wrap(),
                )
                .on_hover_text(issue);
                if (!self.transition_timeout || self.service_stable)
                    && self.startup_change.is_none()
                    && self.background_change.is_none()
                    && !self.any_activity()
                    && link(
                        ui,
                        "retry_service_setup",
                        at(o, w - 110.0, 750.0, 110.0, 28.0),
                        "重试初始化",
                        13.0,
                    )
                    .clicked()
                {
                    self.begin_service_setup();
                }
            } else {
                let hint = if self.startup_init.is_some() {
                    "正在检查或初始化 Windows 后台服务…"
                } else {
                    "首次运行完成管理员初始化后，日常自启与无人值守切换无需再次提权。"
                };
                text(ui, o + egui::vec2(0.0, 754.0), hint, 12.0, MUTED, false);
            }
            text(
                ui,
                o + egui::vec2(0.0, 798.0),
                "本机无人值守",
                14.0,
                INK,
                false,
            );
            let mut desired = self.unattended;
            ui.add_enabled_ui(
                (self.unattended || (self.backend.is_some() && !self.guest))
                    && !self.any_activity()
                    && self.startup_init.is_none()
                    && self.background_change.is_none()
                    && self.startup_change.is_none(),
                |ui| {
                    design::toggle(
                        ui,
                        "unattended_background",
                        "本机无人值守",
                        at(o, w - 46.0, 796.0, 46.0, 24.0),
                        &mut desired,
                    );
                },
            );
            if desired != self.unattended {
                let backend = self.backend.clone();
                let email = self.email.clone();
                self.background_change = Some(self.runtime.spawn(async move {
                    tokio::task::spawn_blocking(move || {
                        if desired {
                            background::enable(backend.context("请先登录账号")?.as_ref(), &email)?;
                        } else {
                            background::disable()?;
                        }
                        Ok(desired)
                    })
                    .await?
                }));
            }
            for (y, label) in [
                (831.0, "开启后，同一账号下的设备可免确认连接本机。"),
                (
                    855.0,
                    "开机只启动后台服务。关闭主界面会退出应用，已授权桌面连接由服务保持；双击应用可重新管理。关闭开机自启会同时关闭本机无人值守。",
                ),
                (
                    879.0,
                    "同账号设备可免确认连接本机桌面和摄像头，由后台服务执行，关闭主界面不影响；主界面打开时显示摄像头使用提示与本机停止入口。麦克风需单独确认。",
                ),
            ] {
                text(ui, o + egui::vec2(0.0, y), label, 12.0, MUTED, false);
            }
            let status = if self.background_change.is_some() {
                "正在应用后台设置…".to_owned()
            } else if self.unattended {
                format!("后台状态：{}", self.background_state.message)
            } else if self.guest || self.backend.is_none() {
                "请先登录账号，再开启无人值守。".into()
            } else {
                "本机无人值守已关闭，临时协助需本机确认。".into()
            };
            text(
                ui,
                o + egui::vec2(0.0, 913.0),
                &status,
                12.0,
                if self.unattended && self.background_state.connected {
                    GOOD
                } else {
                    MUTED
                },
                false,
            );
            separator(ui, o, w, 950.0);
            text(
                ui,
                o + egui::vec2(0.0, 976.0),
                "协助验证码",
                18.0,
                INK,
                true,
            );
            let fixed = self.fixed_verification.is_some();
            let mode = if fixed {
                "当前使用固定验证码"
            } else {
                "当前使用随机验证码"
            };
            text(ui, o + egui::vec2(0.0, 1012.0), mode, 14.0, INK, false);
            text(
                ui,
                o + egui::vec2(0.0, 1040.0),
                "固定码为 8 位数字或 A–F。每份邀请限用一次，访客连接前需本机确认。",
                12.0,
                MUTED,
                false,
            );
            let width = (w - 232.0).clamp(100.0, 270.0);
            let rect = at(o, 0.0, 1070.0, width, 34.0);
            input_outline(
                ui,
                rect,
                ui.memory(|m| m.has_focus(ui.make_persistent_id("fixed_verification"))),
            );
            input(
                ui,
                rect.shrink2(egui::vec2(8.0, 1.0)),
                "fixed_verification",
                &mut self.verification_draft,
                "输入新验证码",
                true,
            );
            let ready = self.issuing.is_none()
                && self.auth.is_none()
                && self.actions.is_none()
                && self.backend.is_some();
            let valid = snow_rc::protocol::valid_verification(&self.verification_draft);
            if button(
                ui,
                at(o, width + 8.0, 1070.0, 98.0, 34.0),
                ready && valid,
                "保存固定码",
            )
            .clicked()
                && ready
                && valid
                && let Some(backend) = self.backend.clone()
            {
                self.issue_invitation(
                    backend,
                    Some(Some(self.verification_draft.to_ascii_uppercase())),
                );
            }
            if button(
                ui,
                at(o, width + 114.0, 1070.0, 98.0, 34.0),
                ready && fixed,
                "恢复随机",
            )
            .clicked()
                && ready
                && fixed
                && let Some(backend) = self.backend.clone()
            {
                self.issue_invitation(backend, Some(None));
            }
            separator(ui, o, w, 1128.0);
            self.reference_about(ui, o, w, 1156.0);
        } else {
            self.reference_about(ui, o, w, 183.0);
        }
        text(
            ui,
            o + egui::vec2(0.0, self.settings_footer_y()),
            "更轻盈的连接体验。",
            11.0,
            MUTED,
            false,
        );
        if self.developer.unlocked {
            let network_y = self.settings_footer_y() + 60.0;
            ui.scope_builder(
                egui::UiBuilder::new().max_rect(at(o, 0.0, network_y, w, 300.0)),
                |ui| self.reference_developer(ui),
            );
            ui.expand_to_include_rect(at(o, 0.0, network_y, w, 310.0));
        }
    }

    fn reference_account_settings(&mut self, ui: &mut egui::Ui, o: egui::Pos2, w: f32) {
        let card = at(o, 0.0, 174.0, w, 300.0);
        ui.expand_to_include_rect(card.expand(8.0));
        ui.painter().rect_filled(card, 18.0, Color32::WHITE);
        ui.painter().rect_stroke(
            card,
            18.0,
            egui::Stroke::new(1.0_f32, FIELD_LINE),
            egui::StrokeKind::Inside,
        );
        let p = card.min + egui::vec2(24.0, 24.0);
        text(ui, p, "账号管理", 18.0, INK, true);
        let signed_in = self.backend.is_some() && !self.guest;
        let identity = if signed_in {
            if self.email.starts_with("qq:") {
                "QQ 用户"
            } else {
                &self.email
            }
        } else if self.guest {
            "访客模式"
        } else {
            "尚未登录"
        };
        ui.put(
            at(p, 0.0, 38.0, (w - 48.0).max(1.0), 48.0),
            egui::Label::new(RichText::new(identity).size(16.0).color(INK)).wrap(),
        );
        if self.backend.is_none() {
            text(
                ui,
                p + egui::vec2(0.0, 98.0),
                "登录后即可管理同账号设备。",
                13.0,
                MUTED,
                false,
            );
            if button(ui, at(p, 0.0, 190.0, 126.0, 40.0), true, "登录账号").clicked() {
                self.open_login();
            }
            return;
        }
        if signed_in
            && link(
                ui,
                "bind_qq_email",
                at(p, 0.0, 96.0, 150.0, 24.0),
                "绑定 QQ / 邮箱",
                13.0,
            )
            .clicked()
        {
            self.account_form = Some(AccountForm::Login);
            self.start_qq();
        }
        let blocked = if self.any_activity() {
            Some("请先结束桌面和摄像头连接，再退出登录。")
        } else if self.background_change.is_some() || self.startup_change.is_some() {
            Some("正在保存后台设置，请稍后退出登录。")
        } else if self.issuing.is_some() {
            Some("正在更新协助验证码，请稍后退出登录。")
        } else {
            None
        };
        ui.put(
            at(p, 0.0, 134.0, (w - 48.0).max(1.0), 48.0),
            egui::Label::new(RichText::new(
                blocked.unwrap_or("退出后将清除本机登录状态，并关闭本机无人值守。"),
            ))
            .wrap(),
        );
        if button(
            ui,
            at(p, 0.0, 214.0, 126.0, 40.0),
            blocked.is_none(),
            if self.guest {
                "退出访客模式"
            } else {
                "退出登录"
            },
        )
        .clicked()
        {
            self.leave_account();
        }
    }

    fn reference_about(&mut self, ui: &mut egui::Ui, o: egui::Pos2, w: f32, y: f32) {
        text(ui, o + egui::vec2(0.0, y), "关于 SnowRC", 18.0, INK, true);
        text(
            ui,
            o + egui::vec2(0.0, y + 40.0),
            "当前版本",
            14.0,
            INK,
            false,
        );
        let version = at(o, w - 170.0, y + 39.0, 68.0, 24.0);
        ui.painter().rect_filled(version, 12.0, SIDEBAR);
        text(
            ui,
            version.min + egui::vec2(12.0, 4.0),
            concat!("v", env!("CARGO_PKG_VERSION")),
            11.0,
            MUTED,
            false,
        );
        if ui
            .interact(
                version,
                ui.id().with("version_unlock"),
                egui::Sense::click(),
            )
            .clicked()
        {
            self.developer.tap(Instant::now());
        }
        if link(
            ui,
            "check_update",
            at(o, w - 90.0, y + 42.0, 89.0, 19.0),
            if self.update_check.is_some() {
                "正在检查…"
            } else {
                "检查更新"
            },
            13.0,
        )
        .clicked()
            && self.update_check.is_none()
            && self.update_download.is_none()
            && self.prepared_update.is_none()
        {
            self.update_version = None;
            self.available_update = None;
            self.update_notice = "正在检查 GitHub 版本…".into();
            self.update_check = Some(self.runtime.spawn(check_release()));
        }
        text(
            ui,
            o + egui::vec2(0.0, y + 84.0),
            "GitHub 发行版",
            14.0,
            INK,
            false,
        );
        if link(
            ui,
            "release_history",
            at(o, w - 110.0, y + 85.0, 90.0, 18.0),
            "查看发行记录",
            13.0,
        )
        .clicked()
        {
            ui.ctx().open_url(egui::OpenUrl::new_tab(RELEASES));
        }
        icon(
            ui,
            at(o, w - 15.0, y + 85.0, 16.0, 16.0),
            Icon::External,
            ACCENT,
        );
        if !self.update_notice.is_empty() {
            text(
                ui,
                o + egui::vec2(0.0, y + 119.0),
                &self.update_notice,
                11.0,
                MUTED,
                false,
            );
        }
        if self.update_notice.starts_with("请去官网下载完整版")
            && link(ui, "manual_update_website", at(o, w - 130.0, y + 119.0, 130.0, 20.0), "前往官网下载完整版 ↗", 12.0).clicked()
        {
            ui.ctx().open_url(egui::OpenUrl::new_tab("https://rc.snoweven.com/"));
        }
        if let Some(version) = &self.update_version.clone()
            && self.update_download.is_none()
            && self.prepared_update.is_none()
            && link(
                ui,
                "download_update",
                at(o, w - 125.0, y + 119.0, 125.0, 20.0),
                &format!("下载并更新 {version}"),
                12.0,
            )
            .clicked()
            && let Some(available) = self.available_update.clone()
        {
            self.update_progress = Arc::new(updater::Progress::default());
            self.cli_download_only = false;
            self.update_download = Some(
                self.runtime
                    .spawn(updater::download(available, self.update_progress.clone())),
            );
            self.update_notice = "正在下载更新…".into();
            self.mirror_panel = false;
        }
        self.reference_update_panel(ui, o, w, y + 150.0);
        if self.prepared_update.is_some()
            && self.update_install.is_none()
            && link(
                ui,
                "install_update",
                at(o, w - 170.0, y + 165.0, 150.0, 24.0),
                "重试安装并重启",
                14.0,
            )
            .clicked()
        {
            self.start_update_install();
        }
    }

    fn update_panel_height(&self) -> f32 {
        let scan = self
            .update_progress
            .scan
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if self.update_download.is_none() && self.prepared_update.is_none() && scan.nodes.is_empty()
        {
            return 0.0;
        }
        190.0
            + if self.mirror_panel {
                32.0 + scan.nodes.len() as f32 * 28.0
            } else {
                0.0
            }
    }

    fn settings_footer_y(&self) -> f32 {
        let panel_height = self.update_panel_height();
        let (about_y, footer): (f32, f32) = if self.settings_tab == SettingsTab::About {
            (183.0, 614.0)
        } else {
            (1156.0, 1310.0)
        };
        if panel_height == 0.0 {
            return footer;
        }
        (about_y + 150.0 + panel_height + 110.0).max(footer)
    }

    fn reference_update_panel(&mut self, ui: &mut egui::Ui, o: egui::Pos2, w: f32, y: f32) {
        use std::sync::atomic::Ordering;
        if self.update_panel_height() == 0.0 {
            return;
        }
        let (mut nodes, source, scanning) = {
            let scan = self
                .update_progress
                .scan
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            (scan.nodes.clone(), scan.source.clone(), scan.scanning)
        };
        // Available nodes lead in latency order; failures stay visible below them.
        nodes.sort_by_key(|n| {
            (
                if n.status == "可用" {
                    0
                } else if matches!(n.status.as_str(), "检测中" | "等待检测") {
                    1
                } else {
                    2
                },
                n.latency.unwrap_or(u64::MAX),
            )
        });
        let available = nodes.iter().filter(|n| n.status == "可用").count();
        let done = nodes
            .iter()
            .filter(|n| !matches!(n.status.as_str(), "等待检测" | "检测中"))
            .count();
        let active = self.update_download.is_some();
        let ready = self.prepared_update.is_some();
        let disclosure = at(o, 16.0, y + 124.0, w - 32.0, 26.0);
        if ui
            .interact(
                disclosure,
                ui.id().with("mirror_details"),
                egui::Sense::click(),
            )
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .clicked()
        {
            self.mirror_panel = !self.mirror_panel;
        }
        let height = self.update_panel_height();
        let panel = at(o, 0.0, y, w, height);
        ui.painter()
            .rect_filled(panel, 10.0, TINT.gamma_multiply(0.5));
        let p = panel.min + egui::vec2(16.0, 16.0);
        let inner = (w - 32.0).max(1.0);
        text(
            ui,
            p,
            if self.update_install.is_some() {
                "正在自动安装并重启"
            } else if ready {
                "更新已准备就绪"
            } else if scanning && active {
                "正在选择合适的下载源"
            } else if active {
                "正在下载更新"
            } else {
                "本次更新检测记录"
            },
            15.0,
            INK,
            true,
        );
        if active
            && link(
                ui,
                "cancel_update",
                at(p, inner - 72.0, 2.0, 72.0, 20.0),
                "取消更新",
                12.0,
            )
            .clicked()
        {
            self.update_progress.cancel.store(true, Ordering::Relaxed);
        }
        let received = self.update_progress.received.load(Ordering::Relaxed);
        let total = self.update_progress.total.load(Ordering::Relaxed);
        let ratio = if scanning && active {
            done as f32 / nodes.len().max(1) as f32
        } else if ready {
            1.0
        } else {
            received as f32 / total.max(1) as f32
        };
        let track = at(p, 0.0, 38.0, inner, 6.0);
        ui.painter().rect_filled(track, 3.0, LINE);
        if ratio > 0.0 {
            ui.painter().rect_filled(
                egui::Rect::from_min_size(
                    track.min,
                    egui::vec2(inner * ratio.clamp(0.0, 1.0), 6.0),
                ),
                3.0,
                ACCENT,
            );
        }
        let summary = if ready {
            "文件校验通过，可重启完成更新。".into()
        } else if scanning && active {
            format!("正在检测可用节点 · {done} / {}", nodes.len())
        } else if active {
            format!(
                "{:.1} / {:.1} MB",
                received as f64 / 1048576.0,
                total as f64 / 1048576.0
            )
        } else {
            format!("已检测 {done} 个节点 · {available} 个可用")
        };
        text(ui, p + egui::vec2(0.0, 51.0), &summary, 12.0, MUTED, false);
        text(ui, p + egui::vec2(0.0, 80.0), "下载源", 12.0, INK, false);
        text(
            ui,
            p + egui::vec2(70.0, 80.0),
            &compact(
                if source.is_empty() {
                    "自动选择"
                } else {
                    &source
                },
                45,
            ),
            12.0,
            MUTED,
            false,
        );
        text(
            ui,
            p + egui::vec2(0.0, 108.0),
            if self.mirror_panel {
                "⌄  收起节点检测详情"
            } else {
                "›  展开节点检测详情"
            },
            12.0,
            ACCENT,
            false,
        );
        text(
            ui,
            p + egui::vec2((inner - 140.0).max(200.0), 109.0),
            &format!("已找到 {available} 个可用节点"),
            11.0,
            MUTED,
            false,
        );
        if self.mirror_panel {
            let table = p + egui::vec2(0.0, 141.0);
            ui.painter()
                .rect_filled(at(table, 0.0, 0.0, inner, 26.0), 5.0, SIDEBAR);
            for (x, label) in [
                (10.0, "下载源"),
                (inner * 0.53, "状态"),
                (inner * 0.81, "响应时间"),
            ] {
                text(ui, table + egui::vec2(x, 6.0), label, 11.0, MUTED, false);
            }
            let best = nodes
                .iter()
                .find(|n| n.status == "可用")
                .map(|n| n.host.as_str());
            for (index, node) in nodes.iter().enumerate() {
                let row = table + egui::vec2(0.0, 32.0 + index as f32 * 28.0);
                let host = if Some(node.host.as_str()) == best {
                    format!("{} · 推荐", node.host)
                } else {
                    node.host.clone()
                };
                text(
                    ui,
                    row + egui::vec2(10.0, 0.0),
                    &compact(&host, 29),
                    12.0,
                    INK,
                    false,
                );
                let color = if node.status == "可用" { GOOD } else { MUTED };
                ui.painter()
                    .circle_filled(row + egui::vec2(inner * 0.53 + 3.0, 8.0), 3.0, color);
                let status = if matches!(
                    node.status.as_str(),
                    "可用" | "检测中" | "等待检测" | "超时"
                ) {
                    &node.status
                } else {
                    "不可用"
                };
                let response = ui.interact(
                    at(row, inner * 0.53, 0.0, inner * 0.27, 23.0),
                    ui.id().with(("mirror_status", &node.host)),
                    egui::Sense::hover(),
                );
                response.on_hover_text(&node.status);
                text(
                    ui,
                    row + egui::vec2(inner * 0.53 + 15.0, 0.0),
                    status,
                    12.0,
                    color,
                    false,
                );
                text(
                    ui,
                    row + egui::vec2(inner * 0.81, 0.0),
                    &node
                        .latency
                        .map_or_else(|| "—".into(), |ms| format!("{ms} ms")),
                    12.0,
                    MUTED,
                    false,
                );
            }
        }
        // Both details and the integrity note use the updated height on the click frame.
        icon(
            ui,
            at(o, 16.0, y + height - 29.0, 16.0, 16.0),
            Icon::Shield,
            MUTED,
        );
        text(
            ui,
            o + egui::vec2(40.0, y + height - 28.0),
            "下载完成后自动校验文件完整性",
            11.0,
            MUTED,
            false,
        );
        ui.expand_to_include_rect(panel);
    }

    fn reference_developer(&mut self, ui: &mut egui::Ui) {
        let exit = ui.horizontal(|ui| {
            ui.heading("开发者模式");
            ui.button("退出开发者模式").clicked()
        }).inner;
        if exit {
            self.developer.exit(Instant::now());
            return;
        }
        ui.horizontal(|ui| {
            if ui
                .add_enabled(self.actions.is_none(), primary("导出全部日志 ZIP"))
                .clicked()
            {
                let service = windows_service::worker_executable()
                    .ok()
                    .and_then(|p| p.parent().map(|p| p.join("logs")));
                self.start(
                    async move {
                        let archive = tokio::task::spawn_blocking(move || {
                            crate::diagnostics::export_zip(service.as_deref())
                        })
                        .await??;
                        Ok(format!("日志压缩包已导出：{}", archive.display()))
                    },
                    "正在导出日志…",
                );
            }
            ui.label("常规日志 32 MB；关键错误独立保留。");
        });
        ui.heading("开发者设置 · 网络");
        ui.label("服务器地址");
        field(
            ui,
            &mut self.draft.server,
            "HTTPS 服务器地址",
            false,
            egui::vec2(ui.available_width(), 38.0),
        );
        ui.label("内测访问码");
        field(
            ui,
            &mut self.draft.code,
            "内测访问码",
            true,
            egui::vec2(ui.available_width(), 38.0),
        );
        ui.label("保存后重新登录生效。");
        if ui
            .add_enabled(
                self.auth.is_none() && !self.any_activity() && self.issuing.is_none(),
                primary("保存设置"),
            )
            .clicked()
        {
            match self.save_network() {
                Ok(()) => self.message("网络设置已保存。", false),
                Err(e) => self.message(e.to_string(), true),
            }
        }
    }

    pub(super) fn reference_account(&mut self, ctx: &egui::Context) {
        let Some(form) = self.account_form else {
            self.modal_visible = false;
            return;
        };
        if !self.modal_visible {
            self.modal_started = Instant::now();
            self.modal_visible = true;
        }
        let binding = form == AccountForm::BindQQ;
        let register = form != AccountForm::Login;
        let progress = design::entrance(ctx, self.modal_started, self.reduce_motion);
        let height = if register { 566.0 } else { 560.0 };
        let id = egui::Id::new("snowrc_account");
        let modal = egui::Modal::new(id)
            .area(egui::Modal::default_area(id).anchor(
                egui::Align2::CENTER_CENTER,
                egui::vec2(0.0, 8.0 * (1.0 - progress)),
            ))
            .frame(design::modal_frame(32))
            .backdrop_color(design::backdrop(progress))
            .show(ctx, |ui| {
                ui.multiply_opacity(0.6 + 0.4 * progress);
                let (area, _) =
                    ui.allocate_exact_size(egui::vec2(330.0, height - 64.0), egui::Sense::hover());
                let o = area.min;
                let w = area.width();
                design::brand(ui, at(o, 0.0, -5.0, 30.0, 30.0));
                let mut close = false;
                if icon_button(
                    ui,
                    "close_account",
                    at(o, w - 10.0, -14.0, 26.0, 26.0),
                    Icon::Close,
                    "关闭",
                )
                .clicked()
                    && self.auth.is_none()
                {
                    close = true;
                }
                text(
                    ui,
                    o + egui::vec2(0.0, 43.0),
                    if binding {
                        "绑定邮箱"
                    } else if register {
                        "创建 SnowRC 账号"
                    } else {
                        "登录 SnowRC"
                    },
                    24.0,
                    INK,
                    true,
                );
                text(
                    ui,
                    o + egui::vec2(0.0, 80.0),
                    if binding {
                        "绑定后，QQ 与邮箱登录使用同一账号"
                    } else if register {
                        "一个账号，连接你的所有设备"
                    } else {
                        "登录后，即可连接同账号设备"
                    },
                    13.0,
                    MUTED,
                    false,
                );
                text(ui, o + egui::vec2(0.0, 122.0), "邮箱", 14.0, INK, false);
                let mail = at(o, 0.0, 146.0, w, 40.0);
                input_outline(ui, mail, false);
                icon(ui, at(mail.min, 14.0, 10.0, 20.0, 20.0), Icon::Mail, MUTED);
                let email = input(
                    ui,
                    at(mail.min, 46.0, 5.0, w - 60.0, 30.0),
                    "account_email",
                    &mut self.email,
                    "请输入邮箱",
                    false,
                );
                text(ui, o + egui::vec2(0.0, 204.0), "密码", 14.0, INK, false);
                let password = at(o, 0.0, 228.0, w, 40.0);
                input_outline(ui, password, false);
                icon(
                    ui,
                    at(password.min, 14.0, 10.0, 20.0, 20.0),
                    Icon::Lock,
                    MUTED,
                );
                let secret = input(
                    ui,
                    at(password.min, 46.0, 5.0, w - 89.0, 30.0),
                    "account_password",
                    &mut self.password,
                    if binding {
                        "新邮箱可留空；已有账号填原密码"
                    } else if register {
                        "设置登录密码"
                    } else {
                        "请输入密码"
                    },
                    !self.show_password,
                );
                if icon_button(
                    ui,
                    "show_password",
                    at(password.min, w - 34.0, 5.0, 30.0, 30.0),
                    Icon::Eye,
                    "显示 / 隐藏密码",
                )
                .clicked()
                {
                    self.show_password = !self.show_password;
                }
                for (response, rect) in [(&email, mail), (&secret, password)] {
                    if response.has_focus() {
                        ui.painter().rect_stroke(
                            rect,
                            10,
                            egui::Stroke::new(1.0_f32, ACCENT.gamma_multiply(0.6)),
                            egui::StrokeKind::Inside,
                        );
                    }
                }
                if register {
                    let strength = snow_rc::password::assess(&self.password);
                    let hint = if binding && self.password.is_empty() {
                        "新邮箱可留空，已有邮箱填写原密码".to_owned()
                    } else if binding {
                        format!(
                            "密码强度：{}　·　新密码须中或高，已有邮箱填原密码",
                            strength.label()
                        )
                    } else if self.password.is_empty() {
                        "至少 8 个字符，强度须达到中或高".to_owned()
                    } else {
                        format!(
                            "密码强度：{}　·　至少 8 个字符，接受中或高",
                            strength.label()
                        )
                    };
                    text(
                        ui,
                        o + egui::vec2(0.0, 278.0),
                        &hint,
                        11.0,
                        if !binding && !self.password.is_empty() && strength.error().is_some() {
                            design::ERROR
                        } else {
                            MUTED
                        },
                        false,
                    );
                }
                if register {
                    let verification = at(o, 0.0, 306.0, w - 112.0, 40.0);
                    input_outline(ui, verification, false);
                    input(
                        ui,
                        verification.shrink2(egui::vec2(12.0, 5.0)),
                        "account_verification",
                        &mut self.account.code,
                        "6 位邮箱验证码",
                        false,
                    );
                    let remaining = self
                        .account
                        .send_after
                        .map_or(0, |v| v.saturating_duration_since(Instant::now()).as_secs());
                    let sending = self.account.sending.is_some();
                    if button(
                        ui,
                        at(o, w - 102.0, 306.0, 102.0, 40.0),
                        !sending && remaining == 0 && self.email.contains('@'),
                        &if sending {
                            "发送中…".into()
                        } else if remaining > 0 {
                            format!("{remaining} 秒后重试")
                        } else {
                            "发送验证码".into()
                        },
                    )
                    .clicked()
                    {
                        self.request_email_code();
                    }
                }
                if !self.status.is_empty() {
                    text(
                        ui,
                        o + egui::vec2(0.0, if register { 355.0 } else { 282.0 }),
                        &compact(&self.status, 35),
                        11.0,
                        if self.error { design::ERROR } else { MUTED },
                        false,
                    );
                }
                let submit_y = if register { 382.0 } else { 320.0 };
                let ready = self.auth.is_none()
                    && !self.email.trim().is_empty()
                    && (binding || !self.password.is_empty())
                    && (!register
                        || (self.account.code.len() == 6
                            && self.account.code.bytes().all(|c| c.is_ascii_digit())));
                let submit = button(
                    ui,
                    at(o, 0.0, submit_y, w, 40.0),
                    ready,
                    if binding {
                        "绑定并登录"
                    } else if register {
                        "注册账号"
                    } else {
                        "登录"
                    },
                );
                let enter = (email.lost_focus() || secret.lost_focus())
                    && ui.input(|i| i.key_pressed(egui::Key::Enter));
                if ready && (submit.clicked() || enter) {
                    if register
                        && !binding
                        && let Some(message) = snow_rc::password::assess(&self.password).error()
                    {
                        self.message(message, true);
                    } else if binding {
                        self.bind_qq();
                    } else {
                        self.authenticate(register);
                    }
                }
                if !register {
                    let qq_busy = self.account.starting.is_some() || self.account.ticket.is_some();
                    if button(
                        ui,
                        at(o, 0.0, submit_y + 50.0, w, 34.0),
                        self.auth.is_none() && !qq_busy,
                        if qq_busy {
                            "等待 QQ 授权…"
                        } else {
                            "QQ 账号登录"
                        },
                    )
                    .clicked()
                    {
                        self.start_qq();
                    }
                    if qq_busy
                        && link(
                            ui,
                            "cancel_qq",
                            at(o, w - 72.0, submit_y + 88.0, 72.0, 18.0),
                            "取消授权",
                            12.0,
                        )
                        .clicked()
                    {
                        self.cancel_qq();
                    }
                }
                let prompt_y = submit_y + if register { 58.0 } else { 100.0 };
                text(
                    ui,
                    o + egui::vec2(94.0 - 24.0, prompt_y),
                    if register {
                        "已有账号？"
                    } else {
                        "还没有账号？"
                    },
                    12.0,
                    MUTED,
                    false,
                );
                if link(
                    ui,
                    "switch_account_form",
                    at(o, 180.0, prompt_y, 76.0, 18.0),
                    if register {
                        "返回登录"
                    } else {
                        "注册账号"
                    },
                    12.0,
                )
                .clicked()
                    && self.auth.is_none()
                {
                    self.cancel_qq();
                    self.account_form = Some(if register {
                        AccountForm::Login
                    } else {
                        AccountForm::Register
                    });
                    self.password.clear();
                    self.show_password = false;
                    self.message("", false);
                }
                if link(
                    ui,
                    "continue_guest",
                    at(o, 116.0, prompt_y + 35.0, 105.0, 18.0),
                    if binding {
                        "暂不绑定，QQ 登录"
                    } else {
                        "继续免登录使用"
                    },
                    12.0,
                )
                .clicked()
                    && self.auth.is_none()
                {
                    if binding {
                        self.skip_qq_binding();
                    } else {
                        close = true;
                        self.page = Page::Assist;
                    }
                }
                if close {
                    self.cancel_qq();
                    self.account_form = None;
                    self.password.clear();
                    self.show_password = false;
                }
            });
        if modal.should_close() && self.auth.is_none() {
            self.cancel_qq();
            self.account_form = None;
            self.password.clear();
            self.show_password = false;
        }
    }

    fn device_inspector(&mut self, ui: &mut egui::Ui, backend: &Arc<Backend>, own: &str) {
        let selected = self
            .details_device
            .as_ref()
            .and_then(|id| self.snapshot.devices.iter().find(|d| &d.id == id));
        let Some(device) = selected else {
            ui.colored_label(MUTED, "选择设备以查看详情");
            return;
        };
        let current = device.id == own;
        ui.label(
            RichText::new(if current {
                "当前设备"
            } else {
                "设备详情"
            })
            .size(13.0)
            .color(MUTED),
        );
        ui.add_space(5.0);
        ui.label(
            egui::RichText::new(&device.name)
                .strong()
                .size(20.0)
                .color(INK),
        );
        ui.add_space(12.0);
        ui.colored_label(
            if device.online { GOOD } else { MUTED },
            if device.online {
                "设备在线"
            } else {
                "设备离线"
            },
        );
        ui.add_space(8.0);
        ui.colored_label(MUTED, "设备 ID");
        ui.add(
            egui::Label::new(RichText::new(&device.id).size(13.0).color(INK))
                .selectable(true)
                .wrap(),
        );
        ui.add_space(12.0);
        ui.separator();
        ui.add_space(8.0);
        if current {
            ui.colored_label(
                INK,
                if self.unattended {
                    "本机无人值守已开启"
                } else {
                    "本机无人值守已关闭"
                },
            );
            if ui.link("打开后台与自启设置").clicked() {
                self.settings_tab = SettingsTab::General;
                self.open_page(Page::Settings);
                self.scroll_to_background = true;
            }
            return;
        }
        let id = device.id.clone();
        let online = device.online;
        ui.colored_label(INK, "远程连接");
        ui.add_space(6.0);
        let mut connect = None;
        ui.horizontal_wrapped(|ui| {
            for (camera, view_only, label) in [
                (false, false, "桌面控制"),
                (false, true, "桌面观看"),
                (true, true, "摄像头"),
            ] {
                let enabled = online && !self.kind_busy(camera);
                if action(ui, enabled, label, egui::vec2(88.0, 32.0)).clicked() && enabled {
                    connect = Some((camera, view_only));
                }
            }
        });
        if let Some((camera, view_only)) = connect {
            self.outgoing_camera = camera;
            self.connection_mode(backend.clone(), None, id.clone(), None, view_only);
        }
        if !online {
            ui.colored_label(MUTED, "设备离线，上线后可连接。");
        }
        ui.add_space(12.0);
        ui.separator();
        ui.add_space(6.0);
        ui.colored_label(INK, "设备授权");
        // Account-side removal is the only way to drop a device whose local
        // identity file is already gone; it never touches the SnowRC account.
        if ui
            .link("注销此设备（解除绑定并结束授权）")
            .on_hover_text("删除该设备的登录凭据与访问授权；设备需重新登录。账号与历史记录保留。")
            .clicked()
        {
            let backend = backend.clone();
            let target = id.clone();
            self.start(
                async move {
                    backend
                        .change(Request::RevokeDevice {
                            device: target.clone(),
                        })
                        .await?;
                    Ok(format!("已注销设备 {}", &target[..8.min(target.len())]))
                },
                "正在注销设备…",
            );
            self.next_refresh = Instant::now();
        }
        ui.colored_label(MUTED, "注销后该设备需重新登录；SnowRC 账号不受影响。");
    }

    fn access_settings(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new("本机访问授权").size(18.0).strong().color(INK));
        ui.add_space(6.0);
        ui.colored_label(
            MUTED,
            "开启本机无人值守后，同账号设备自动允许访问，无需逐台授权。",
        );
        ui.add_space(14.0);
        let backend = self.backend.clone();
        let Some((backend, own)) = backend
            .as_ref()
            .filter(|_| !self.guest)
            .and_then(|b| b.credentials.as_ref().map(|creds| (b, &creds.device)))
        else {
            if ui.link("登录账号以管理授权设备").clicked() {
                self.open_login();
            }
            return;
        };
        let mut peers = self
            .snapshot
            .devices
            .iter()
            .filter(|d| &d.id != own)
            .peekable();
        if peers.peek().is_none() {
            ui.colored_label(MUTED, "暂无其他同账号设备");
            return;
        }
        for device in peers {
            ui.separator();
            ui.label(RichText::new(&device.name).strong().color(INK));
            ui.label(RichText::new(&device.id).size(12.0).color(MUTED));
            ui.label(if self.unattended {
                "同账号免确认访问已开启"
            } else {
                "请在通用设置开启本机无人值守"
            });
        }
    }
}
#[cfg(test)]
mod device_page_tests {
    use super::*;

    #[test]
    fn personal_account_opens_settings_with_visible_sign_out() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mut app = Desktop::new(runtime.handle().clone());
        app.backend = Some(Arc::new(Backend {
            http: Client::new(),
            url: "http://localhost/".parse().unwrap(),
            credentials: Some(Credentials {
                device: "test-device".into(),
                token: String::new(),
            }),
            diagnostics: PathBuf::new(),
            access_code: None,
        }));
        app.guest = false;
        app.email = "account@example.com".into();
        app.page = Page::Assist;
        let ctx = egui::Context::default();
        configure_context(&ctx);
        let frame = |app: &mut Desktop, events| {
            labels(&ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1152.0, 768.0),
                    )),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    app.reference_navigation(ctx);
                    egui::CentralPanel::default().show(ctx, |ui| {
                        if app.page == Page::Settings {
                            app.reference_settings(ui);
                        }
                    });
                },
            ))
        };
        let rows = frame(&mut app, vec![]);
        let pos = rows
            .iter()
            .find(|(label, _)| label == "个人账号")
            .unwrap()
            .1
            + egui::vec2(8.0, 8.0);
        for pressed in [true, false] {
            frame(
                &mut app,
                vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
            );
        }
        assert!(app.page == Page::Settings);
        assert!(app.settings_tab == SettingsTab::Account);
        let rows = frame(&mut app, vec![]);
        for expected in [
            "账号管理",
            "account@example.com",
            "退出登录",
            "绑定 QQ / 邮箱",
        ] {
            assert!(
                rows.iter()
                    .any(|(label, pos)| label == expected && pos.y < 768.0),
                "missing visible {expected}"
            );
        }
        app.backend = None;
        app.guest = false;
        let rows = frame(&mut app, vec![]);
        assert!(rows.iter().any(|(label, _)| label == "尚未登录"));
        assert!(!rows.iter().any(|(label, _)| label == "退出登录"));
        app.backend = Some(Arc::new(Backend {
            http: Client::new(),
            url: "http://localhost/".parse().unwrap(),
            credentials: None,
            diagnostics: PathBuf::new(),
            access_code: None,
        }));
        app.guest = true;
        let rows = frame(&mut app, vec![]);
        assert!(rows.iter().any(|(label, _)| label == "退出访客模式"));
    }

    fn labels(output: &egui::FullOutput) -> Vec<(String, egui::Pos2)> {
        output
            .shapes
            .iter()
            .filter_map(|shape| match &shape.shape {
                egui::Shape::Text(text) => Some((text.galley.job.text.clone(), text.pos)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn list_selection_filter_and_detail_actions_share_one_page() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mut desktop = Desktop::new(runtime.handle().clone());
        let backend = Arc::new(Backend {
            http: Client::new(),
            url: "http://localhost/".parse().unwrap(),
            credentials: Some(Credentials {
                device: "own-id".into(),
                token: String::new(),
            }),
            diagnostics: PathBuf::new(),
            access_code: None,
        });
        desktop.snapshot.devices = vec![
            Device {
                id: "other-id".into(),
                name: "Notebook".into(),
                online: false,
            },
            Device {
                id: "own-id".into(),
                name: "Workstation".into(),
                online: true,
            },
        ];
        let ctx = egui::Context::default();
        configure_context(&ctx);
        let frame = |app: &mut Desktop, events: Vec<egui::Event>| {
            let raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(620.0, 660.0),
                )),
                events,
                ..Default::default()
            };
            let output = ctx.run(raw, |ctx| {
                egui::CentralPanel::default()
                    .show(ctx, |ui| app.reference_devices(ui, Some(&backend)));
            });
            assert_eq!(output.viewport_output.len(), 1);
            labels(&output)
        };
        let rows = frame(&mut desktop, vec![]);
        let pos = |text: &str| rows.iter().find(|(s, _)| s == text).unwrap().1;
        assert!(pos("当前设备").x > pos("Notebook").x + 130.0);
        assert_eq!(desktop.details_device.as_deref(), Some("own-id"));
        assert!(!rows.iter().any(|(s, _)| s.contains("发起无人值守桌面连接")));
        let click = pos("Notebook") + egui::vec2(6.0, 6.0);
        for pressed in [true, false] {
            frame(
                &mut desktop,
                vec![
                    egui::Event::PointerMoved(click),
                    egui::Event::PointerButton {
                        pos: click,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
            );
        }
        let selected = frame(&mut desktop, vec![]);
        assert_eq!(desktop.details_device.as_deref(), Some("other-id"));
        for label in [
            "设备详情",
            "other-id",
            "桌面控制",
            "桌面观看",
            "摄像头",
            "设备离线，上线后可连接。",
        ] {
            assert!(selected.iter().any(|(s, _)| s == label), "missing {label}");
        }
        for label in ["已授权桌面", "本机访问授权", "授权此设备", "撤销授权"] {
            assert!(
                !selected.iter().any(|(s, _)| s == label),
                "unexpected {label}"
            );
        }
        desktop.device_filter = 1;
        frame(&mut desktop, vec![]);
        assert_eq!(desktop.details_device.as_deref(), Some("own-id"));
        desktop.device_search = "missing".into();
        let empty = frame(&mut desktop, vec![]);
        assert!(desktop.details_device.is_none());
        assert!(empty.iter().any(|(s, _)| s == "没有符合条件的设备"));
        let output = ctx.run(Default::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| desktop.reference_settings(ui));
        });
        let rows = labels(&output);
        assert_eq!(rows.iter().filter(|(s, _)| s == "本机无人值守").count(), 1);
        assert!(
            !rows
                .iter()
                .any(|(s, _)| s == "发起无人值守桌面连接" || s == "后台接收远程桌面连接")
        );
        // Navigate through the actual settings tab. The device-page search above
        // must not filter the authorization list, including its offline devices.
        desktop.backend = Some(backend);
        desktop.guest = false;
        let settings = |app: &mut Desktop, events| {
            labels(&ctx.run(
                egui::RawInput {
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| app.reference_settings(ui));
                },
            ))
        };
        let click_label = |app: &mut Desktop, rows: &[(String, egui::Pos2)], label: &str| {
            let pos = rows.iter().find(|(s, _)| s == label).unwrap().1 + egui::vec2(4.0, 5.0);
            for pressed in [true, false] {
                settings(
                    app,
                    vec![
                        egui::Event::PointerMoved(pos),
                        egui::Event::PointerButton {
                            pos,
                            button: egui::PointerButton::Primary,
                            pressed,
                            modifiers: egui::Modifiers::NONE,
                        },
                    ],
                );
            }
        };
        click_label(&mut desktop, &rows, "访问授权");
        let access = settings(&mut desktop, vec![]);
        for label in [
            "本机访问授权",
            "Notebook",
            "other-id",
            "请在通用设置开启本机无人值守",
        ] {
            assert!(access.iter().any(|(s, _)| s == label), "missing {label}");
        }
        assert!(!access.iter().any(|(s, _)| s == "own-id"));
        assert!(desktop.trust.is_none());
        desktop.guest = true;
        let guest = settings(&mut desktop, vec![]);
        assert!(guest.iter().any(|(s, _)| s == "登录账号以管理授权设备"));
        assert!(!guest.iter().any(|(s, _)| s == "撤销授权"));
    }
}

#[cfg(test)]
mod paste_ui_tests {
    use super::*;
    #[test]
    fn chinese_ime_commits_at_the_caret_and_enter_keeps_account_focus() {
        use eframe::App;
        use egui::{Event, ImeEvent};
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mut app = Desktop::new(runtime.handle().clone());
        // Isolate input submission from startup auto-login using a saved profile.
        if let Some(task) = app.auth.take() {
            task.abort();
        }
        for mode in [AccountForm::Login, AccountForm::Register] {
            app.account_form = Some(mode);
            for (field, suffix) in [("account_email", "@qq.com"), ("account_password", "密码")] {
                app.email.clear();
                app.password.clear();
                let ctx = egui::Context::default();
                configure_context(&ctx);
                let id = egui::Id::new(("snowrc_account_input", field));
                let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(980., 680.));
                for _ in 0..3 {
                    let _ = ctx.run(
                        egui::RawInput {
                            screen_rect: Some(rect),
                            ..Default::default()
                        },
                        |ctx| app.reference_account(ctx),
                    );
                }
                ctx.memory_mut(|m| m.request_focus(id));
                let enter = Event::Key {
                    key: egui::Key::Enter,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                };
                for events in [
                    vec![Event::Text("123".into())],
                    vec![Event::Ime(ImeEvent::Commit(suffix.into())), enter],
                    vec![
                        Event::Ime(ImeEvent::Enabled),
                        Event::Ime(ImeEvent::Preedit("ce".into())),
                    ],
                    vec![
                        Event::Ime(ImeEvent::Disabled),
                        Event::Ime(ImeEvent::Commit("测".into())),
                        Event::Ime(ImeEvent::Disabled),
                    ],
                ] {
                    let mut raw = egui::RawInput {
                        screen_rect: Some(rect),
                        events,
                        ..Default::default()
                    };
                    app.raw_input_hook(&ctx, &mut raw);
                    let out = ctx.run(raw, |ctx| app.reference_account(ctx));
                    assert!(
                        out.platform_output.ime.is_some(),
                        "lost IME focus for {field}"
                    );
                    assert!(app.auth.is_none(), "candidate selection submitted the form");
                }
                let value = if field == "account_email" {
                    &app.email
                } else {
                    &app.password
                };
                assert_eq!(value, &format!("123{suffix}测"));
            }
        }
    }
    #[test]
    fn email_typing_keeps_qq_domain_across_modal_layout_changes() {
        let context = egui::Context::default();
        configure_context(&context);
        let mut email = String::new();
        // Typed characters, not a single paste: includes repeated q and the period.
        for (index, character) in "123456789@qq.com".chars().enumerate() {
            let _ = context.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(600.0, 600.0),
                    )),
                    events: vec![egui::Event::Text(character.to_string())],
                    ..Default::default()
                },
                |ctx| {
                    ctx.memory_mut(|memory| {
                        memory
                            .request_focus(egui::Id::new(("snowrc_account_input", "account_email")))
                    });
                    egui::CentralPanel::default().show(ctx, |ui| {
                        // A changed layout must not create a different TextEdit identity.
                        for _ in 0..index % 3 {
                            ui.label("async notice");
                        }
                        input(
                            ui,
                            egui::Rect::from_min_size(
                                egui::pos2(20.0, 100.0),
                                egui::vec2(180.0, 30.0),
                            ),
                            "account_email",
                            &mut email,
                            "请输入邮箱",
                            false,
                        );
                    });
                },
            );
        }
        assert_eq!(email, "123456789@qq.com");
    }

    #[test]
    fn mirror_details_expand_inline_without_creating_another_viewport() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mut desktop = Desktop::new(runtime.handle().clone());
        desktop.settings_tab = SettingsTab::About;
        desktop.update_progress.scan.lock().unwrap().nodes = vec![
            update_mirrors::Node {
                host: "fast.example".into(),
                status: "可用".into(),
                latency: Some(120),
            },
            update_mirrors::Node {
                host: "slow.example".into(),
                status: "超时".into(),
                latency: None,
            },
        ];
        let context = egui::Context::default();
        configure_context(&context);
        let collapsed = desktop.update_panel_height();
        // Native pointer press/release exercises the real disclosure hit target.
        for (frame, pressed) in [None, Some(true), Some(false)].into_iter().enumerate() {
            let mut raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(800.0, 900.0),
                )),
                time: Some(frame as f64 / 30.0),
                ..Default::default()
            };
            if let Some(pressed) = pressed {
                let pos = egui::pos2(80.0, 140.0);
                raw.events.push(egui::Event::PointerMoved(pos));
                raw.events.push(egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                });
            }
            let output = context.run(raw, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    desktop.reference_update_panel(ui, egui::pos2(8.0, 8.0), 650.0, 0.0);
                });
            });
            assert_eq!(
                output.viewport_output.len(),
                1,
                "Mirror detection must stay in the root page"
            );
        }
        assert!(desktop.mirror_panel);
        assert!(desktop.update_panel_height() > collapsed + 56.0);
        assert!(desktop.settings_footer_y() > 183.0 + 150.0 + desktop.update_panel_height());
        desktop.mirror_panel = false;
        assert_eq!(desktop.update_panel_height(), collapsed);
    }

    #[test]
    fn invitation_paste_fills_both_fields_before_text_edit_consumes_it() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mut desktop = Desktop::new(runtime.handle().clone());
        desktop.account_form = None;
        let context = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        fonts.families.insert(
            egui::FontFamily::Name("snowrc-semibold".into()),
            fonts.families[&egui::FontFamily::Proportional].clone(),
        );
        context.set_fonts(fonts);
        for frame in 0..2 {
            let mut raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1152.0, 768.0),
                )),
                ..Default::default()
            };
            if frame == 1 {
                raw.events.push(egui::Event::Paste("我的识别码：BFD8 D804 862A\n临时验证码：a1b2c3d4\nSnowRC 下载地址：https://github.com/xiaogouyo/Snow_RC/releases/latest".into()));
            }
            let _ = context.run(raw, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    if frame == 0 {
                        ui.memory_mut(|memory| {
                            memory.request_focus(ui.make_persistent_id("remote_identifier"))
                        });
                    }
                    desktop.reference_assistance(ui, None);
                });
            });
        }
        assert_eq!(desktop.remote_code, "BFD8D804862A");
        assert_eq!(desktop.remote_verification, "A1B2C3D4");
        assert!(
            desktop.activity.is_none(),
            "Pasting must not connect automatically"
        );
    }
}
