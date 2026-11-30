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
}
impl Form {
    pub fn new(required: &Required) -> Self {
        Self {
            ticket: required.ticket.clone(),
            email: required.email.clone(),
            new_password: String::new(),
            confirm: String::new(),
            expires: Instant::now() + Duration::from_secs(600),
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
        egui::Modal::new(egui::Id::new("forced_password_change")).show(ctx, |ui| {
            ui.set_width(380.0);
            ui.heading("首次登录，请修改密码");
            ui.label(&form.email);
            ui.add_space(10.0);
            ui.label("完成修改后才能使用此账号。客户端仅具有普通远控权限。");
            ui.add_enabled_ui(!busy, |ui| {
                ui.label("新密码");
                ui.add(
                    egui::TextEdit::singleline(&mut form.new_password)
                        .password(true)
                        .hint_text("至少 12 个字符"),
                );
                ui.label("确认新密码");
                ui.add(egui::TextEdit::singleline(&mut form.confirm).password(true));
            });
            let validation = if form.new_password.trim().chars().count() < 12 {
                Some("新密码至少需要 12 个字符。")
            } else if form.new_password.len() > 128 {
                Some("新密码过长，请控制在 128 字节以内。")
            } else if form.confirm.is_empty() {
                Some("请再次输入新密码以确认。")
            } else if form.new_password != form.confirm {
                Some("两次输入的密码不一致，请检查。")
            } else {
                None
            };
            if let Some(message) = validation {
                ui.colored_label(MUTED, message);
            }
            if !self.status.is_empty() && self.status != "首次登录必须修改密码" {
                ui.colored_label(
                    if self.error {
                        egui::Color32::from_rgb(196, 65, 65)
                    } else {
                        MUTED
                    },
                    &self.status,
                );
            }
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                cancel = ui
                    .add_enabled(!busy, egui::Button::new("取消登录"))
                    .clicked();
                submit = ui
                    .add_enabled(
                        !busy
                            && form.new_password.trim().chars().count() >= 12
                            && form.new_password.len() <= 128
                            && form.new_password == form.confirm,
                        egui::Button::new(if busy {
                            "正在修改…"
                        } else {
                            "修改密码"
                        }),
                    )
                    .clicked();
            });
        });
        if cancel {
            self.password_change = None;
            self.message("已取消登录。", false);
        } else if submit {
            let ticket = form.ticket.clone();
            let password = std::mem::take(&mut form.new_password);
            form.confirm.clear();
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
