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
        let width = (ctx.screen_rect().width() - 88.0).clamp(220.0, 390.0);
        egui::Modal::new(egui::Id::new("forced_password_change"))
            .backdrop_color(egui::Color32::from_rgba_unmultiplied(38, 50, 70, 100))
            .frame(
                egui::Frame::new()
                    .fill(egui::Color32::WHITE)
                    .corner_radius(18)
                    .inner_margin(28)
                    .stroke(egui::Stroke::new(1.0_f32, LINE)),
            )
            .show(ctx, |ui| {
                ui.set_width(width);
                egui::ScrollArea::vertical()
                    .max_height((ctx.screen_rect().height() - 96.0).max(180.0))
                    .show(ui, |ui| {
                        ui.vertical_centered(|ui| {
                            let (rect, _) = ui
                                .allocate_exact_size(egui::vec2(58.0, 58.0), egui::Sense::hover());
                            ui.painter().rect_filled(rect, 14.0, TINT);
                            design::icon(ui, rect.shrink(12.0), design::Icon::Shield, ACCENT);
                            ui.add_space(14.0);
                            ui.label(
                                RichText::new("设置新的账号密码")
                                    .size(23.0)
                                    .strong()
                                    .color(INK),
                            );
                            ui.label(
                                RichText::new("首次登录，请先修改初始密码")
                                    .size(13.0)
                                    .color(MUTED),
                            );
                            ui.add_space(12.0);
                            ui.label(RichText::new(&form.email).size(13.0).color(INK));
                        });
                        ui.add_space(22.0);
                        ui.add_enabled_ui(!busy, |ui| {
                            ui.label(RichText::new("新密码").size(13.0));
                            ui.add_sized(
                                [width, 46.0],
                                egui::TextEdit::singleline(&mut form.new_password)
                                    .id_source("forced_new_password")
                                    .password(!form.visible)
                                    .hint_text("至少 12 个字符")
                                    .margin(egui::vec2(12.0, 12.0)),
                            );
                            let length_ok = form.new_password.trim().chars().count() >= 12
                                && form.new_password.len() <= 128;
                            ui.label(
                                RichText::new(if form.new_password.len() > 128 {
                                    "密码过长，请控制在 128 字节以内"
                                } else if length_ok {
                                    "✓ 至少 12 个字符"
                                } else {
                                    "至少 12 个字符"
                                })
                                .size(12.0)
                                .color(if length_ok {
                                    GOOD
                                } else {
                                    MUTED
                                }),
                            );
                            ui.add_space(14.0);
                            ui.label(RichText::new("确认新密码").size(13.0));
                            ui.add_sized(
                                [width, 46.0],
                                egui::TextEdit::singleline(&mut form.confirm)
                                    .id_source("forced_confirm_password")
                                    .password(!form.visible)
                                    .hint_text("再次输入新密码")
                                    .margin(egui::vec2(12.0, 12.0)),
                            );
                            let matches =
                                !form.confirm.is_empty() && form.new_password == form.confirm;
                            ui.label(
                                RichText::new(if matches {
                                    "✓ 两次密码一致"
                                } else if form.confirm.is_empty() {
                                    "请再次输入新密码"
                                } else {
                                    "两次密码不一致"
                                })
                                .size(12.0)
                                .color(if matches {
                                    GOOD
                                } else if form.confirm.is_empty() {
                                    MUTED
                                } else {
                                    egui::Color32::from_rgb(196, 65, 65)
                                }),
                            );
                            ui.checkbox(&mut form.visible, "显示密码");
                        });
                        if self.error
                            && !self.status.is_empty()
                            && self.status != "首次登录必须修改密码"
                        {
                            ui.add_space(8.0);
                            ui.colored_label(egui::Color32::from_rgb(196, 65, 65), &self.status);
                        }
                        ui.add_space(20.0);
                        let valid = form.new_password.trim().chars().count() >= 12
                            && form.new_password.len() <= 128
                            && form.new_password == form.confirm;
                        submit = ui
                            .add_enabled(
                                !busy && valid,
                                egui::Button::new(
                                    RichText::new(if busy {
                                        "正在修改…"
                                    } else {
                                        "确认修改并重新登录"
                                    })
                                    .size(14.0)
                                    .color(egui::Color32::WHITE),
                                )
                                .fill(ACCENT)
                                .corner_radius(9)
                                .min_size(egui::vec2(width, 46.0)),
                            )
                            .clicked();
                        ui.add_space(8.0);
                        ui.vertical_centered(|ui| {
                            cancel = ui
                                .add_enabled(
                                    !busy,
                                    egui::Button::new(RichText::new("取消登录").color(MUTED))
                                        .frame(false),
                                )
                                .clicked();
                        });
                        ui.add_space(16.0);
                        egui::Frame::new()
                            .fill(TINT)
                            .corner_radius(9)
                            .inner_margin(12)
                            .show(ui, |ui| {
                                ui.set_width((width - 24.0).max(0.0));
                                ui.label(
                                    RichText::new("完成修改后，请使用新密码重新登录。")
                                        .size(12.0)
                                        .color(MUTED),
                                );
                            });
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
