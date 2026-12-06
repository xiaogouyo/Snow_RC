use super::*;

#[derive(Default)]
pub(super) struct Jobs {
    pub code: String,
    pub sending: Option<Inbox<()>>,
    pub send_after: Option<Instant>,
    pub starting: Option<Inbox<serde_json::Value>>,
    pub polling: Option<Inbox<serde_json::Value>>,
    pub ticket: Option<String>,
    pub poll_after: Option<Instant>,
    pub expires: Option<Instant>,
}

pub(super) async fn post(
    origin: &str,
    path: &str,
    mut body: serde_json::Value,
) -> Result<serde_json::Value> {
    if matches!(path, "/v1/auth/qq/poll" | "/v1/auth/qq/bind" | "/v1/auth/qq/skip") {
        let (installation, previous) = device_registration(origin)?;
        body["installation"] = serde_json::json!(installation);
        body["previous"] = serde_json::json!(previous);
    }
    let backend = client(origin, None, None)?;
    let url = backend.url.join(path)?;
    let response = backend
        .http
        .post(url)
        .timeout(Duration::from_secs(15))
        .json(&body)
        .send()
        .await
        .context("无法连接账号服务")?;
    let status = response.status();
    if path == "/v1/auth/password/change" && !status.is_success() {
        match status {
            reqwest::StatusCode::UNAUTHORIZED => return Err(account_password::Expired.into()),
            reqwest::StatusCode::TOO_MANY_REQUESTS => bail!("请求过于频繁，请稍后重试。"),
            _ if status.is_server_error() => bail!("账号服务暂不可用，请稍后重试。"),
            _ => {}
        }
    }
    let body: serde_json::Value = response
        .json()
        .await
        .context("账号服务响应异常，请升级服务端")?;
    ensure!(
        status.is_success(),
        "{}",
        body["error"].as_str().unwrap_or("账号服务暂不可用")
    );
    Ok(body)
}

impl Desktop {
    pub(super) fn skip_qq_binding(&mut self) {
        let server = self.server.clone();
        let ticket = self.account.ticket.clone().unwrap_or_default();
        let access = (!self.code.trim().is_empty()).then(|| self.code.trim().to_owned());
        self.auth = Some(self.runtime.spawn(async move {
            let reply = post(
                &server,
                "/v1/auth/qq/skip",
                serde_json::json!({"ticket":ticket}),
            )
            .await?;
            save_qq(server, access, reply).map(Some)
        }));
    }
    pub(super) fn cancel_qq(&mut self) {
        if let Some(task) = self.account.starting.take() {
            task.abort();
        }
        if let Some(task) = self.account.polling.take() {
            task.abort();
        }
        self.account.ticket = None;
        self.account.expires = None;
        self.account.code.clear();
    }

    pub(super) fn request_email_code(&mut self) {
        let server = self.server.clone();
        let email = self.email.trim().to_owned();
        let binding = self.account_form == Some(AccountForm::BindQQ);
        let ticket = if binding {
            self.account.ticket.clone().unwrap_or_default()
        } else {
            String::new()
        };
        self.account.sending=Some(self.runtime.spawn(async move {
            post(&server,"/v1/auth/email-code",serde_json::json!({"email":email,"purpose":if binding {"qq_bind"} else {"register"},"ticket":ticket})).await?;
            Ok(())
        }));
    }

    pub(super) fn start_qq(&mut self) {
        self.cancel_qq();
        let server = self.server.clone();
        let name = self.name.clone();
        self.account.starting = Some(self.runtime.spawn(async move {
            post(
                &server,
                "/v1/auth/qq/start",
                serde_json::json!({"name":name}),
            )
            .await
        }));
        self.message("正在打开 QQ 登录…", false);
    }

    pub(super) fn bind_qq(&mut self) {
        let server = self.server.clone();
        let address = self.email.trim().to_owned();
        let code = std::mem::take(&mut self.account.code);
        let password = std::mem::take(&mut self.password);
        let ticket = self.account.ticket.take().unwrap_or_default();
        let retry_ticket = ticket.clone();
        let access = (!self.code.trim().is_empty()).then(|| self.code.trim().to_owned());
        self.account.ticket = Some(retry_ticket);
        self.auth=Some(self.runtime.spawn(async move {
            let reply=post(&server,"/v1/auth/qq/bind",serde_json::json!({"ticket":ticket,"email":address,"code":code,"password":password})).await?;
            save_qq(server,access,reply).map(Some)
        }));
    }

    pub(super) fn tick_account(&mut self, ctx: &egui::Context) {
        if let Some(result) = Self::collect(&self.runtime, &mut self.account.sending) {
            match result {
                Ok(()) => {
                    self.account.send_after = Some(Instant::now() + Duration::from_secs(60));
                    self.message("验证码已发送，10 分钟内有效。", false);
                }
                Err(error) => self.message(format!("{error}"), true),
            }
        }
        if let Some(result) = Self::collect(&self.runtime, &mut self.account.starting) {
            match result.and_then(|body| {
                let ticket = body["ticket"]
                    .as_str()
                    .filter(|v| v.len() == 64 && v.bytes().all(|c| c.is_ascii_hexdigit()))
                    .context("QQ 登录响应异常")?
                    .to_owned();
                let url = Url::parse(body["url"].as_str().context("QQ 登录响应异常")?)?;
                let expected = Url::parse(&self.server)?;
                ensure!(
                    url.origin() == expected.origin()
                        && url.path() == "/auth/qq/authorize"
                        && url.username().is_empty()
                        && url.password().is_none(),
                    "QQ 登录地址异常"
                );
                Ok((ticket, url))
            }) {
                Ok((ticket, url)) => {
                    self.account.ticket = Some(ticket);
                    self.account.expires = Some(Instant::now() + Duration::from_secs(590));
                    self.account.poll_after = Some(Instant::now());
                    ctx.open_url(egui::OpenUrl::new_tab(url.to_string()));
                    self.message("请在浏览器完成 QQ 授权，再返回 SnowRC。", false);
                }
                Err(error) => self.message(format!("{error}"), true),
            }
        }
        if let Some(result) = Self::collect(&self.runtime, &mut self.account.polling) {
            match result {
                Ok(body) => match body["status"].as_str() {
                    Some("bind_required") => {
                        self.account_form = Some(AccountForm::BindQQ);
                        self.email.clear();
                        self.password.clear();
                        self.account.code.clear();
                        self.message(
                            "QQ 授权成功，请绑定并验证邮箱。已有账号请填写原登录密码。",
                            false,
                        );
                    }
                    Some("complete") => {
                        let server = self.server.clone();
                        let access =
                            (!self.code.trim().is_empty()).then(|| self.code.trim().to_owned());
                        self.cancel_qq();
                        self.auth = Some(
                            self.runtime
                                .spawn(async move { save_qq(server, access, body).map(Some) }),
                        );
                    }
                    Some("waiting") => {
                        self.account.poll_after = Some(Instant::now() + Duration::from_secs(3))
                    }
                    _ => {
                        self.cancel_qq();
                        self.message("QQ 登录响应异常，请重试。", true);
                    }
                },
                Err(error) => {
                    self.cancel_qq();
                    self.message(format!("QQ 登录失败：{error}"), true);
                }
            }
        }
        if self.account.expires.is_some_and(|v| v <= Instant::now()) && self.auth.is_none() {
            self.cancel_qq();
            self.account_form = Some(AccountForm::Login);
            self.message("QQ 授权已超时，请重新登录。", true);
        }
        if self.account_form == Some(AccountForm::Login)
            && self.account.polling.is_none()
            && self.account.ticket.is_some()
            && self.account.poll_after.is_some_and(|v| v <= Instant::now())
        {
            let server = self.server.clone();
            let ticket = self.account.ticket.clone().unwrap();
            self.account.polling = Some(self.runtime.spawn(async move {
                post(
                    &server,
                    "/v1/auth/qq/poll",
                    serde_json::json!({"ticket":ticket}),
                )
                .await
            }));
        }
        if self.account.starting.is_some()
            || self.account.polling.is_some()
            || self.account.sending.is_some()
        {
            ctx.request_repaint_after(Duration::from_millis(100));
        } else if self.account.ticket.is_some()
            || self.account.send_after.is_some_and(|v| v > Instant::now())
        {
            ctx.request_repaint_after(Duration::from_secs(1));
        }
    }
}

fn save_qq(
    server: String,
    access_code: Option<String>,
    body: serde_json::Value,
) -> Result<DesktopLogin> {
    let email = body["email"]
        .as_str()
        .context("QQ 登录响应异常")?
        .to_owned();
    let credentials: Credentials = serde_json::from_value(body["credentials"].clone())?;
    let mut backend = client(&server, None, access_code.clone())?;
    let saved = SavedDevice {
        origin: server,
        email: email.clone(),
        credentials,
        access_code,
    };
    fs::write(
        data_folder()?.join("desktop-device.dpapi"),
        dpapi(&serde_json::to_vec(&saved)?, true)?,
    )?;
    backend.credentials = Some(saved.credentials);
    Ok((email, Arc::new(backend)))
}
