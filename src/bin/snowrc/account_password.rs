use super::*;

pub(super) struct Required {
    ticket: String,
    email: String,
}
impl std::fmt::Debug for Required {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PasswordChangeRequired")
    }
}
impl std::fmt::Display for Required {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("首次登录必须修改密码")
    }
}
impl std::error::Error for Required {}
impl Required {
    pub fn from_reply(reply: &Value, email: String) -> Result<Self> {
        let ticket = reply["ticket"]
            .as_str()
            .filter(|s| s.len() == 64 && s.bytes().all(|c| c.is_ascii_hexdigit()))
            .context("改密响应异常，请升级服务端")?
            .into();
        Ok(Self { ticket, email })
    }
}
pub(super) struct Form {
    ticket: String,
    email: String,
    new_password: String,
    confirm: String,
    expires: Instant,
    visible: bool,
}
impl Form {
    pub fn new(required: &Required) -> Self {
        Self {
            ticket: required.ticket.clone(),
            email: required.email.clone(),
            new_password: String::new(),
            confirm: String::new(),
            expires: Instant::now() + Duration::from_secs(600),
            visible: false,
        }
    }
}
impl Desktop {
    pub(super) fn password_change_modal(&mut self, ctx: &egui::Context) {
        if let Some(result) = Self::collect(&self.runtime, &mut self.password_update) {
            match result {
                Ok(()) => {
                    if let Some(form) = self.password_change.take() {
                        self.email = form.email;
                    }
                    self.account_form = Some(AccountForm::Login);
                    self.message("密码已修改，请使用新密码重新登录。", false);
                }
                Err(error) => self.message(format!("修改失败：{error}"), true),
            }
        }
        let Some(form) = &mut self.password_change else {
            return;
        };
        if form.expires <= Instant::now() && self.password_update.is_none() {
            self.password_change = None;
            self.account_form = Some(AccountForm::Login);
            self.message("改密凭据已过期，请重新登录。", true);
            return;
        }
        let busy = self.password_update.is_some();
        let mut cancel = false;
        let mut submit = false;
        let screen = ctx.screen_rect().size();
        let margin = if screen.y < 430.0 { 12 } else { 22 };
        let width = (screen.x - f32::from(margin) * 2.0 - 24.0).clamp(120.0, 376.0);
        let id = egui::Id::new("forced_password_change");
        egui::Modal::new(id)
            .area(egui::Modal::default_area(id).default_size(egui::vec2(
                width + f32::from(margin) * 2.0 + 2.0,
                screen.y - 16.0,
            )))
            .backdrop_color(egui::Color32::from_rgba_unmultiplied(38, 50, 70, 100))
            .frame(
                egui::Frame::new()
                    .fill(egui::Color32::WHITE)
                    .corner_radius(16)
                    .inner_margin(margin)
                    .stroke(egui::Stroke::new(1.0_f32, LINE)),
            )
            .show(ctx, |ui| {
                ui.set_width(width);
                ui.horizontal(|ui| {
                    let (rect, _) =
                        ui.allocate_exact_size(egui::vec2(30.0, 30.0), egui::Sense::hover());
                    ui.painter().rect_filled(rect, 8.0, TINT);
                    design::icon(ui, rect.shrink(5.0), design::Icon::Shield, ACCENT);
                    ui.label(
                        RichText::new("设置新的账号密码")
                            .size(20.0)
                            .strong()
                            .color(INK),
                    );
                });
                ui.add_space(8.0);
                // Reserve room for the heading, margins and both actions even at high DPI.
                let body_height = (screen.y - f32::from(margin) * 2.0 - 120.0).max(48.0);
                egui::ScrollArea::vertical()
                    .max_height(body_height)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        ui.label(RichText::new(&form.email).size(14.0).color(MUTED));
                        ui.add_space(6.0);
                        ui.add_enabled_ui(!busy, |ui| {
                            for (field, label, value) in [
                                ("forced_new_password", "新密码", &mut form.new_password),
                                ("forced_confirm_password", "确认新密码", &mut form.confirm),
                            ] {
                                ui.label(label);
                                ui.add_sized(
                                    [ui.available_width(), 36.0],
                                    egui::TextEdit::singleline(value)
                                        .id(egui::Id::new(field))
                                        .password(!form.visible)
                                        .margin(egui::Margin::symmetric(9, 7)),
                                );
                                ui.add_space(4.0);
                            }
                            ui.checkbox(&mut form.visible, "显示密码");
                        });
                        let (hint, color) = if form.new_password.len() > 128 {
                            ("密码最多 128 字节", MUTED)
                        } else if form.new_password.trim().chars().count() < 12 {
                            ("新密码至少需要 12 个字符", MUTED)
                        } else if form.confirm.is_empty() {
                            ("请再次输入新密码", MUTED)
                        } else if form.new_password != form.confirm {
                            ("两次密码不一致", egui::Color32::from_rgb(196, 65, 65))
                        } else {
                            ("两次密码一致", GOOD)
                        };
                        ui.colored_label(color, hint);
                        if self.error
                            && !self.status.is_empty()
                            && self.status != "首次登录必须修改密码"
                        {
                            ui.colored_label(egui::Color32::from_rgb(196, 65, 65), &self.status);
                        }
                    });
                ui.add_space(10.0);
                let valid = form.new_password.trim().chars().count() >= 12
                    && form.new_password.len() <= 128
                    && form.new_password == form.confirm;
                ui.horizontal(|ui| {
                    cancel = ui
                        .add_enabled(
                            !busy,
                            egui::Button::new("取消登录").min_size(egui::vec2(68.0, 38.0)),
                        )
                        .clicked();
                    let label = if busy {
                        "正在修改…"
                    } else {
                        "确认修改并重新登录"
                    };
                    let size = egui::vec2(ui.available_width(), 38.0);
                    submit = ui
                        .add_enabled(
                            !busy && valid,
                            egui::Button::new(RichText::new(label).color(egui::Color32::WHITE))
                                .fill(ACCENT)
                                .corner_radius(8)
                                .min_size(size),
                        )
                        .clicked();
                });
            });
        if cancel {
            self.password_change = None;
            self.message("已取消登录。", false);
        } else if submit {
            let ticket = form.ticket.clone();
            let password = form.new_password.clone();
            self.status.clear();
            let server = self.server.clone();
            self.password_update = Some(self.runtime.spawn(async move {
                let reply = account_auth::post(
                    &server,
                    "/v1/auth/password/change",
                    serde_json::json!({"ticket":ticket,"new_password":password}),
                )
                .await?;
                ensure!(reply["changed"].as_bool() == Some(true), "改密响应异常");
                Ok(())
            }));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn password_dialog_keeps_actions_and_fields_in_view() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mut app = Desktop::new(runtime.handle().clone());
        let required = Required::from_reply(
            &serde_json::json!({"ticket":"b".repeat(64)}),
            "owner@example.test".into(),
        )
        .unwrap();
        app.password_change = Some(Form::new(&required));
        for (w, h) in [(980., 680.), (629., 528.), (480., 360.), (390., 285.)] {
            let ctx = egui::Context::default();
            configure_context(&ctx);
            let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(w, h));
            let mut visible = Vec::new();
            for _ in 0..4 {
                let out = ctx.run(
                    egui::RawInput {
                        screen_rect: Some(rect),
                        ..Default::default()
                    },
                    |ctx| app.password_change_modal(ctx),
                );
                visible.clear();
                for shape in out.shapes {
                    if let egui::Shape::Text(text) = shape.shape {
                        let bounds = text.galley.rect.translate(text.pos.to_vec2());
                        if rect.contains_rect(bounds)
                            && shape.clip_rect.expand(1.).contains_rect(bounds)
                        {
                            visible.push(text.galley.job.text.clone());
                        }
                    }
                }
            }
            for label in ["取消登录", "确认修改并重新登录", "设置新的账号密码"]
            {
                assert!(
                    visible.iter().any(|s| s == label),
                    "{label} clipped at {w}x{h}: {visible:?}"
                );
            }
            if h >= 360. {
                for field in ["forced_new_password", "forced_confirm_password"] {
                    let response = ctx.read_response(egui::Id::new(field)).unwrap();
                    assert!(
                        response.interact_rect.contains_rect(response.rect),
                        "{field} clipped at {h}"
                    );
                }
            }
        }
    }
    #[test]
    fn ime_commit_updates_only_the_focused_masked_password() {
        use eframe::App;
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mut app = Desktop::new(runtime.handle().clone());
        let required = Required::from_reply(
            &serde_json::json!({"ticket":"c".repeat(64)}),
            "owner@example.test".into(),
        )
        .unwrap();
        app.password_change = Some(Form::new(&required));
        let ctx = egui::Context::default();
        configure_context(&ctx);
        for _ in 0..3 {
            let _ = ctx.run(egui::RawInput::default(), |ctx| {
                app.password_change_modal(ctx)
            });
        }
        for field in ["forced_new_password", "forced_confirm_password"] {
            ctx.memory_mut(|m| m.request_focus(egui::Id::new(field)));
            for event in [
                egui::Event::Text("1234567890".into()),
                egui::Event::Ime(egui::ImeEvent::Commit("密码".into())),
            ] {
                let mut raw = egui::RawInput {
                    events: vec![event],
                    ..Default::default()
                };
                app.raw_input_hook(&ctx, &mut raw);
                let out = ctx.run(raw, |ctx| app.password_change_modal(ctx));
                assert!(out.platform_output.ime.is_some());
                assert!(!out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(t) if t.galley.job.text.contains("1234567890"))));
            }
            let form = app.password_change.as_ref().unwrap();
            assert_eq!(form.new_password, "1234567890密码");
            assert_eq!(
                form.confirm,
                if field == "forced_new_password" {
                    ""
                } else {
                    "1234567890密码"
                }
            );
        }
    }
    #[test]
    fn failed_password_update_retains_input_for_retry() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mut app = Desktop::new(runtime.handle().clone());
        let required = Required::from_reply(
            &serde_json::json!({"ticket":"a".repeat(64)}),
            "owner@example.test".into(),
        )
        .unwrap();
        let mut form = Form::new(&required);
        form.new_password = "test-password-2026".into();
        form.confirm = form.new_password.clone();
        app.password_change = Some(form);
        app.password_update = Some(runtime.spawn(async { Err(anyhow!("test unavailable")) }));
        runtime.block_on(async {
            while !app.password_update.as_ref().unwrap().is_finished() {
                tokio::task::yield_now().await;
            }
        });
        let ctx = egui::Context::default();
        configure_context(&ctx);
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            app.password_change_modal(ctx)
        });
        let form = app.password_change.as_ref().unwrap();
        assert_eq!(form.new_password, "test-password-2026");
        assert_eq!(form.confirm, form.new_password);
        assert!(app.password_update.is_none());
        assert!(app.status.contains("test unavailable"));
        assert!(app.backend.is_none());
    }
    #[test]
    fn forced_password_form_is_local_and_does_not_create_a_device_login() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mut app = Desktop::new(runtime.handle().clone());
        let context = egui::Context::default();
        configure_context(&context);
        let required = Required::from_reply(
            &serde_json::json!({"ticket":"a".repeat(64)}),
            "admin@example.test".into(),
        )
        .unwrap();
        app.password_change = Some(Form::new(&required));
        app.account_form = None;
        let output = context.run(egui::RawInput::default(), |ctx| {
            app.password_change_modal(ctx)
        });
        assert_eq!(output.viewport_output.len(), 1);
        assert!(app.password_change.is_some());
        assert!(app.backend.is_none());
        assert!(app.password_update.is_none());
        assert_eq!(
            client("https://example.test", None, None)
                .unwrap()
                .url
                .path(),
            "/v1/auth/client"
        );
    }
    #[test]
    fn challenge_does_not_log_ticket_or_look_like_device_credentials() {
        let value = serde_json::json!({"must_change_password":true,"ticket":"a".repeat(64)});
        let required = Required::from_reply(&value, "admin@example.test".into()).unwrap();
        assert!(!format!("{required:?}").contains(&"a".repeat(64)));
        assert!(serde_json::from_value::<Credentials>(value).is_err());
    }
}
