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
    let widget_id = ui.make_persistent_id(id);
    ui.put(
        rect,
        egui::TextEdit::singleline(value)
            .id(widget_id)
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
        if self.status.is_empty() && self.stop.is_none() {
            return;
        }
        if self.stop.is_none() && self.notice_since.elapsed() > Duration::from_secs(8) {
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
                            if let Some(stop) = &self.stop
                                && ui.button("停止连接").clicked()
                            {
                                let _ = stop.send(true);
                            }
                            if ui.small_button("×").clicked() {
                                self.status.clear();
                            }
                        });
                    });
            });
        if self.stop.is_none() {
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
                    compact(self.email.split('@').next().unwrap_or(&self.email), 11)
                } else {
                    "未登录".into()
                };
                text(ui, o + egui::vec2(74.0, 84.0), &name, 16.0, INK, false);
                if signed_in {
                    text(
                        ui,
                        o + egui::vec2(74.0, 106.0),
                        "个人账号",
                        13.0,
                        ACCENT,
                        false,
                    );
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
                let connected = self.backend.is_some() && !self.error;
                let busy = self.auth.is_some();
                ui.painter().circle_filled(
                    o + egui::vec2(31.0, rect.height() - 43.0),
                    3.0,
                    if connected { GOOD } else { MUTED },
                );
                text(
                    ui,
                    o + egui::vec2(46.0, rect.height() - 52.0),
                    if connected {
                        "服务就绪"
                    } else if busy {
                        "正在连接"
                    } else {
                        "尚未连接"
                    },
                    12.0,
                    MUTED,
                    false,
                );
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
                    self.settings_about = true;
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
                    (2, Icon::Close, "关闭", egui::ViewportCommand::Close),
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
        let ready = self.auth.is_none() && self.activity.is_none() && self.issuing.is_none();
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
        let signed_id = account
            .and_then(|b| b.credentials.as_ref())
            .map(|c| c.device.clone());
        let displayed = if let Some(id) = &signed_id {
            compact(id, 12)
        } else if let Some((code, _)) = &active {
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
            "复制协助邀请（含临时验证码）",
        )
        .clicked()
        {
            if let Some(id) = signed_id {
                ui.ctx().copy_text(format!("我的识别码：{id}\n使用 SnowRC 登录同一账号，即可对我发起远程协助。\nSnowRC 下载地址：https://github.com/xiaogouyo/Snow_RC/releases/latest"));
                self.message("已复制同账号协助邀请。", false);
            } else if let Some((code, until)) = &active {
                let seconds = until.saturating_duration_since(Instant::now()).as_secs();
                ui.ctx().copy_text(format!("我的识别码：{}\n临时验证码：{}\n使用 SnowRC 即可对我发起远程协助，无需登录账号。\n验证码剩余有效时间：{:02}:{:02}，仅限本次协助，连接前需我确认。\nSnowRC 下载地址：https://github.com/xiaogouyo/Snow_RC/releases/latest",&code[..12],&code[12..],seconds/60,seconds%60));
                self.message("已复制识别码、临时验证码和下载地址。", false);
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
            if account.is_some() {
                "同账号连接"
            } else {
                "临时验证码"
            },
            14.0,
            MUTED,
            false,
        );
        if account.is_some() {
            text(
                ui,
                o + egui::vec2(right, 117.0),
                if self.receive {
                    "接收已开启"
                } else {
                    "接收未开启"
                },
                20.0,
                INK,
                false,
            );
            let previous = self.receive;
            design::toggle(
                ui,
                "receive",
                at(o, right + 152.0, 120.0, 38.0, 22.0),
                &mut self.receive,
            );
            if previous != self.receive {
                self.next_refresh = Instant::now();
            }
        } else {
            let secret = if self.show_code {
                active
                    .as_ref()
                    .map_or("— — —".into(), |(code, _)| code[12..].to_owned())
            } else {
                "● ● ● ● ● ●".into()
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
                self.guest_action(GuestAction::Generate);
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
                self.receive = false;
            }
        } else if account.is_none()
            && link(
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
            self.guest_action(GuestAction::Generate);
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
        let connect = button(ui, connect_rect, ready, "    连接");
        icon(
            ui,
            at(connect_rect.min, 18.0, 15.0, 20.0, 20.0),
            Icon::Arrow,
            Color32::WHITE,
        );
        let enter = (id.lost_focus() || verification.lost_focus())
            && ui.input(|i| i.key_pressed(egui::Key::Enter));
        if ready && (connect.clicked() || enter) {
            if let Some(backend) = account {
                let target = self.remote_code.trim().to_owned();
                if target.is_empty() {
                    self.message("请输入对方识别码。", true);
                } else {
                    self.connection(backend.clone(), None, target, None);
                }
            } else {
                match join_identifier(&self.remote_code, &self.remote_verification) {
                    Ok(code) => self.guest_action(GuestAction::Connect(code)),
                    Err(error) => self.message(error.to_string(), true),
                }
            }
        }
        ui.painter().circle_stroke(
            o + egui::vec2(9.0, 427.0),
            8.0,
            egui::Stroke::new(1.5_f32, ACCENT),
        );
        ui.painter()
            .circle_filled(o + egui::vec2(9.0, 427.0), 4.5, ACCENT);
        text(
            ui,
            o + egui::vec2(30.0, 417.0),
            "远程桌面",
            14.0,
            INK,
            false,
        );
        text(
            ui,
            o + egui::vec2(112.0, 417.0),
            if account.is_some() {
                "同账号设备可直接选择连接"
            } else {
                "免登录即可使用"
            },
            13.0,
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
        input_outline(ui, search, false);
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
        ui.scope_builder(
            egui::UiBuilder::new().max_rect(at(o, search.width() + 16.0, 110.0, 130.0, 36.0)),
            |ui| {
                egui::ComboBox::from_id_salt("device_filter")
                    .width(116.0)
                    .selected_text(["全部设备", "在线设备", "离线设备"][self.device_filter])
                    .show_ui(ui, |ui| {
                        for (index, label) in
                            ["全部设备", "在线设备", "离线设备"].into_iter().enumerate()
                        {
                            ui.selectable_value(&mut self.device_filter, index, label);
                        }
                    });
            },
        );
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
        let query = self.device_search.to_lowercase();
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
        let mut connect = None;
        let mut details = None;
        if devices.is_empty() {
            text(
                ui,
                o + egui::vec2(0.0, 210.0),
                if self.snapshot.devices.is_empty() {
                    "正在获取设备列表…"
                } else {
                    "没有符合条件的设备"
                },
                14.0,
                MUTED,
                false,
            );
        }
        // Only visible rows are painted; the outer page scrolls for longer lists.
        for (index, device) in devices.iter().enumerate() {
            let y = 181.0 + index as f32 * 86.0;
            let is_own = &device.id == own;
            let glyph = at(o, 0.0, y, 54.0, 50.0);
            ui.painter()
                .rect_filled(glyph, 14.0, TINT.gamma_multiply(0.65));
            icon(
                ui,
                glyph.shrink(15.0),
                if is_own { Icon::Monitor } else { Icon::Laptop },
                INK,
            );
            text(
                ui,
                o + egui::vec2(76.0, y + 2.0),
                &compact(&device.name, 23),
                17.0,
                INK,
                false,
            );
            text(
                ui,
                o + egui::vec2(76.0, y + 29.0),
                if is_own {
                    "当前设备"
                } else {
                    "同账号设备"
                },
                13.0,
                MUTED,
                false,
            );
            let color = if device.online {
                Color32::from_rgb(0, 192, 126)
            } else {
                MUTED
            };
            ui.painter()
                .circle_filled(o + egui::vec2(w - 254.0, y + 25.0), 4.0, color);
            text(
                ui,
                o + egui::vec2(w - 239.0, y + 14.0),
                if device.online { "在线" } else { "离线" },
                14.0,
                if device.online { INK } else { MUTED },
                false,
            );
            if is_own {
                text(
                    ui,
                    o + egui::vec2(w - 172.0, y + 14.0),
                    "本机",
                    13.0,
                    MUTED,
                    false,
                );
            } else if button(
                ui,
                at(o, w - 154.0, y + 7.0, 84.0, 32.0),
                device.online && self.activity.is_none(),
                "连接",
            )
            .clicked()
            {
                connect = Some(device.id.clone());
            }
            if icon_button(
                ui,
                ("device_details", &device.id),
                at(o, w - 36.0, y + 8.0, 30.0, 30.0),
                Icon::Chevron,
                "设备详情",
            )
            .clicked()
            {
                details = Some(device.id.clone());
            }
            separator(ui, o, w, y + 69.0);
        }
        let count = devices.len();
        drop(devices);
        let footer_y = (181.0 + count as f32 * 86.0 + 24.0).max(445.0);
        icon(ui, at(o, 0.0, footer_y, 19.0, 19.0), Icon::Lock, MUTED);
        text(
            ui,
            o + egui::vec2(30.0, footer_y),
            "登录同一账号，即可发现自己的设备。",
            12.0,
            MUTED,
            false,
        );
        ui.expand_to_include_rect(at(o, 0.0, footer_y, 1.0, 30.0));
        if let Some(target) = connect {
            self.connection(backend.clone(), None, target, None);
        }
        if let Some(id) = details {
            self.details_device = Some(id);
        }
    }

    pub(super) fn reference_settings(&mut self, ui: &mut egui::Ui) {
        let (area, _) = ui.allocate_exact_size(
            egui::vec2(
                ui.available_width(),
                if self.update_download.is_some() || self.prepared_update.is_some() {
                    755.0
                } else {
                    645.0
                },
            ),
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
        for (index, label) in ["通用", "关于"].into_iter().enumerate() {
            let tab = at(o, index as f32 * 80.0, 107.0, 50.0, 34.0);
            let selected = self.settings_about == (index == 1);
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
                    ui.id().with(("settings_tab", index)),
                    egui::Sense::click(),
                )
                .clicked()
            {
                self.settings_about = index == 1;
            }
        }
        separator(ui, o, w, 143.0);
        if !self.settings_about {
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
                o + egui::vec2(0.0, 401.0),
                "默认跟随系统设置，可在此调整。",
                12.0,
                MUTED,
                false,
            );
            separator(ui, o, w, 433.0);
            self.reference_about(ui, o, w, 460.0);
        } else {
            self.reference_about(ui, o, w, 183.0);
            if self.backend.is_some()
                && button(
                    ui,
                    at(o, 0.0, 365.0, 126.0, 36.0),
                    self.activity.is_none() && self.issuing.is_none(),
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
        text(
            ui,
            o + egui::vec2(
                0.0,
                if self.update_download.is_some() || self.prepared_update.is_some() {
                    715.0
                } else {
                    614.0
                },
            ),
            "更轻盈的连接体验。",
            11.0,
            MUTED,
            false,
        );
        if self.developer.unlocked {
            let network_y = if self.update_download.is_some() || self.prepared_update.is_some() {
                780.0
            } else {
                666.0
            };
            ui.scope_builder(
                egui::UiBuilder::new().max_rect(at(o, 0.0, network_y, w, 300.0)),
                |ui| self.reference_developer(ui),
            );
            ui.expand_to_include_rect(at(o, 0.0, network_y, w, 310.0));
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
            && self.developer.tap(Instant::now())
        {
            self.message("已解锁开发者设置。", false);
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
            self.update_download = Some(
                self.runtime
                    .spawn(updater::download(available, self.update_progress.clone())),
            );
            self.update_notice = "正在下载更新…".into();
            self.mirror_panel = true;
        }
        if self.update_download.is_some() {
            use std::sync::atomic::Ordering;
            let total = self.update_progress.total.load(Ordering::Relaxed);
            let received = self.update_progress.received.load(Ordering::Relaxed);
            let ratio = if total > 0 {
                received as f32 / total as f32
            } else {
                0.0
            };
            let scan = self
                .update_progress
                .scan
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let scanning = scan.scanning;
            let done = scan
                .nodes
                .iter()
                .filter(|n| !matches!(n.status.as_str(), "等待检测" | "检测中"))
                .count();
            drop(scan);
            let progress_rect = at(o, 0.0, y + 151.0, w - 80.0, 24.0);
            ui.put(
                progress_rect,
                egui::ProgressBar::new(if scanning {
                    done as f32 / update_mirrors::HOSTS.len() as f32
                } else {
                    ratio
                })
                .text(if scanning {
                    format!("正在扫描镜像 {done}/{}", update_mirrors::HOSTS.len())
                } else {
                    format!(
                        "{:.1} / {:.1} MB",
                        received as f64 / 1048576.0,
                        total as f64 / 1048576.0
                    )
                }),
            );
            if link(
                ui,
                "cancel_update",
                at(o, w - 55.0, y + 153.0, 55.0, 20.0),
                "取消下载",
                12.0,
            )
            .clicked()
            {
                self.update_progress.cancel.store(true, Ordering::Relaxed);
            }
        }
        let (mirror_count, source) = {
            let scan = self
                .update_progress
                .scan
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            (scan.nodes.len(), scan.source.clone())
        };
        if mirror_count > 0 {
            text(
                ui,
                o + egui::vec2(0.0, y + 185.0),
                &format!(
                    "下载源：{}",
                    if source.is_empty() {
                        "正在检测"
                    } else {
                        &source
                    }
                ),
                11.0,
                MUTED,
                false,
            );
            if link(
                ui,
                "mirror_details",
                at(o, w - 120.0, y + 184.0, 120.0, 20.0),
                "查看镜像检测",
                12.0,
            )
            .clicked()
            {
                self.mirror_panel = true;
            }
        }
        if self.prepared_update.is_some()
            && link(
                ui,
                "install_update",
                at(o, w - 150.0, y + 151.0, 150.0, 24.0),
                "立即重启并更新",
                14.0,
            )
            .clicked()
        {
            if self.activity.is_some() {
                self.update_notice = "请先结束远程连接，再重启更新。".into();
            } else if let Some(prepared) = &self.prepared_update {
                match updater::install(prepared) {
                    Ok(()) => ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close),
                    Err(error) => self.update_notice = format!("无法安装：{error}"),
                }
            }
        }
    }

    pub(super) fn reference_mirrors(&mut self, ctx: &egui::Context) {
        if !self.mirror_panel {
            return;
        }
        let (nodes, source, scanning) = {
            let scan = self
                .update_progress
                .scan
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            (scan.nodes.clone(), scan.source.clone(), scan.scanning)
        };
        let mut open = true;
        egui::Window::new("更新镜像检测")
            .open(&mut open)
            .resizable(true)
            .default_width(600.0)
            .default_height(450.0)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .show(ctx, |ui| {
                let done = nodes
                    .iter()
                    .filter(|n| !matches!(n.status.as_str(), "等待检测" | "检测中"))
                    .count();
                ui.label(format!(
                    "{done}/{} 已检测 · 8 路并发 · 每站最多 5 秒",
                    nodes.len()
                ));
                ui.label(if scanning {
                    "正在检测当前更新包，按响应延迟选择下载源。".into()
                } else {
                    format!("当前下载源：{source}")
                });
                ui.label(
                    RichText::new("镜像文件必须通过 GitHub 官方 SHA256 校验，失败自动切换。")
                        .color(MUTED),
                );
                ui.separator();
                egui::ScrollArea::vertical()
                    .max_height(360.0)
                    .show(ui, |ui| {
                        egui::Grid::new("mirror_results")
                            .striped(true)
                            .min_col_width(150.0)
                            .show(ui, |ui| {
                                ui.strong("镜像站");
                                ui.strong("状态");
                                ui.strong("响应延迟");
                                ui.end_row();
                                for node in nodes {
                                    ui.label(node.host);
                                    ui.label(node.status);
                                    ui.label(
                                        node.latency
                                            .map_or_else(|| "—".into(), |ms| format!("{ms} ms")),
                                    );
                                    ui.end_row();
                                }
                            });
                    });
            });
        self.mirror_panel = open;
    }

    fn reference_developer(&mut self, ui: &mut egui::Ui) {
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
                self.auth.is_none() && self.activity.is_none() && self.issuing.is_none(),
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
        let register = form == AccountForm::Register;
        let progress = design::entrance(ctx, self.modal_started, self.reduce_motion);
        let height = if register { 480.0 } else { 452.0 };
        let id = egui::Id::new("snowrc_account");
        let modal = egui::Modal::new(id)
            .area(egui::Modal::default_area(id).anchor(
                egui::Align2::CENTER_CENTER,
                egui::vec2(0.0, 8.0 * (1.0 - progress)),
            ))
            .frame(
                egui::Frame::new()
                    .fill(Color32::WHITE)
                    .corner_radius(16)
                    .inner_margin(32)
                    .stroke(egui::Stroke::new(1.0_f32, LINE))
                    .shadow(egui::epaint::Shadow {
                        offset: [0, 12],
                        blur: 36,
                        spread: 0,
                        color: Color32::from_black_alpha(23),
                    }),
            )
            .backdrop_color(Color32::from_rgba_unmultiplied(
                84,
                108,
                148,
                (58.0 * progress) as u8,
            ))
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
                    if register {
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
                    if register {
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
                    if register {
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
                    text(
                        ui,
                        o + egui::vec2(0.0, 278.0),
                        "至少 12 个字符",
                        11.0,
                        MUTED,
                        false,
                    );
                }
                let submit_y = if register { 318.0 } else { 296.0 };
                let ready = self.auth.is_none()
                    && !self.email.trim().is_empty()
                    && !self.password.is_empty();
                let submit = button(
                    ui,
                    at(o, 0.0, submit_y, w, 40.0),
                    ready,
                    if register { "注册账号" } else { "登录" },
                );
                let enter = (email.lost_focus() || secret.lost_focus())
                    && ui.input(|i| i.key_pressed(egui::Key::Enter));
                if ready && (submit.clicked() || enter) {
                    if register && self.password.chars().count() < 12 {
                        self.message("密码至少需要 12 个字符。", true);
                    } else {
                        self.authenticate(register);
                    }
                }
                let prompt_y = submit_y + 58.0;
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
                    "继续免登录使用",
                    12.0,
                )
                .clicked()
                    && self.auth.is_none()
                {
                    close = true;
                    self.page = Page::Assist;
                }
                if close {
                    self.account_form = None;
                    self.password.clear();
                    self.show_password = false;
                }
            });
        if modal.should_close() && self.auth.is_none() {
            self.account_form = None;
            self.password.clear();
            self.show_password = false;
        }
    }

    pub(super) fn reference_details(&mut self, ctx: &egui::Context) {
        let Some(id) = self.details_device.clone() else {
            return;
        };
        let Some(device) = self.snapshot.devices.iter().find(|d| d.id == id) else {
            self.details_device = None;
            return;
        };
        let name = device.name.clone();
        let mut open = true;
        let mut trust = false;
        let mut revoke = false;
        egui::Window::new("设备详情")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .show(ctx, |ui| {
                ui.heading(&name);
                ui.label(&id);
                ui.add_space(12.0);
                if self
                    .backend
                    .as_ref()
                    .and_then(|b| b.credentials.as_ref())
                    .is_some_and(|c| c.device != id)
                {
                    ui.label("授权仅用于无人值守连接测速。");
                    ui.add_enabled_ui(self.activity.is_none(), |ui| {
                        trust = ui.button("授权此设备").clicked();
                        revoke = ui.button("撤销授权").clicked();
                    });
                }
            });
        if !open {
            self.details_device = None;
        }
        if trust {
            self.details_device = None;
            self.trust = Some((id.clone(), name));
        }
        if revoke && let Some(backend) = self.backend.clone() {
            self.start(
                async move {
                    backend
                        .change(Request::Trust {
                            device: id,
                            enabled: false,
                        })
                        .await?;
                    Ok("已撤销无人值守授权。".into())
                },
                "正在撤销…",
            );
        }
    }
}

#[cfg(test)]
mod paste_ui_tests {
    use super::*;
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
