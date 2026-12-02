use super::*;
use anyhow::bail;
use lettre::{
    AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor,
    message::{Attachment, Mailbox, MultiPart, SinglePart, header::ContentType},
    transport::smtp::authentication::Credentials as SmtpCredentials,
};

#[derive(Clone)]
pub(super) enum Mailer {
    Resend {
        key: String,
        from: String,
    },
    Smtp {
        sender: Mailbox,
        transport: AsyncSmtpTransport<Tokio1Executor>,
    },
}
impl Mailer {
    pub(super) fn configured(get: impl Fn(&str) -> Option<String>) -> Result<Option<Self>> {
        let provider = get("SNOWRC_MAIL_PROVIDER").unwrap_or_else(|| "resend".into());
        match provider.as_str() {
            "qq_smtp" => {
                let user = get("SNOWRC_SMTP_USERNAME").context("缺少 SNOWRC_SMTP_USERNAME")?;
                let secret = get("SNOWRC_SMTP_PASSWORD")
                    .context("缺少 SNOWRC_SMTP_PASSWORD（QQ 邮箱授权码）")?;
                let sender: Mailbox = user.parse().context("SMTP 发信邮箱格式无效")?;
                ensure!(
                    sender.email.domain().eq_ignore_ascii_case("qq.com") && sender.name.is_none(),
                    "QQ SMTP 需要纯 QQ 邮箱地址"
                );
                ensure!(!secret.trim().is_empty(), "SMTP 授权码不能为空");
                let port = get("SNOWRC_SMTP_PORT").unwrap_or_else(|| "465".into());
                let builder = match port.as_str() {
                    "465" => AsyncSmtpTransport::<Tokio1Executor>::relay("smtp.qq.com")?,
                    "587" => AsyncSmtpTransport::<Tokio1Executor>::starttls_relay("smtp.qq.com")?,
                    _ => bail!("QQ SMTP 仅支持 465/TLS 或 587/STARTTLS"),
                };
                Ok(Some(Self::Smtp {
                    sender: Mailbox::new(Some("SnowRC".into()), sender.email),
                    transport: builder
                        .credentials(SmtpCredentials::new(user, secret))
                        .timeout(Some(std::time::Duration::from_secs(12)))
                        .build(),
                }))
            }
            "resend" => match (get("SNOWRC_MAIL_API_KEY"), get("SNOWRC_MAIL_FROM")) {
                (None, None) => Ok(None),
                (Some(key), Some(from)) => Ok(Some(Self::Resend { key, from })),
                _ => bail!("configure both SNOWRC_MAIL_API_KEY and SNOWRC_MAIL_FROM"),
            },
            _ => bail!("未知 SNOWRC_MAIL_PROVIDER"),
        }
    }
    fn html(code: &str, embedded: bool) -> Result<String> {
        ensure!(
            code.len() == 6 && code.bytes().all(|v| v.is_ascii_digit()),
            "验证码必须为六位数字"
        );
        Ok(include_str!("verification-email.html")
            .replace("{{CODE}}", code)
            .replace(
                "{{LOGO}}",
                if embedded {
                    "cid:snowrc-logo"
                } else {
                    "https://rc.snoweven.com/assets/snowrc.png"
                },
            ))
    }
    fn plain(code: &str) -> String {
        format!(
            "你的 SnowRC 验证码为：{code}\n10 分钟内有效，请勿向他人透露。若非本人操作，请忽略此邮件。\n\nSnowRC · 轻盈连接，随时协助\nhttps://rc.snoweven.com/\n此邮件由系统自动发送，请勿直接回复。"
        )
    }
    fn message(sender: &Mailbox, to: &str, code: &str) -> Result<Message> {
        let html = Self::html(code, true)?;
        Ok(Message::builder()
            .from(sender.clone())
            .to(to.parse()?)
            .subject("SnowRC 邮箱验证码")
            .multipart(
                MultiPart::alternative()
                    .singlepart(SinglePart::plain(Self::plain(code)))
                    .multipart(
                        MultiPart::related()
                            .singlepart(SinglePart::html(html))
                            .singlepart(Attachment::new_inline("snowrc-logo".into()).body(
                                include_bytes!("../../../web/assets/snowrc.png").to_vec(),
                                ContentType::parse("image/png")?,
                            )),
                    ),
            )?)
    }
    pub(super) async fn send(&self, http: &reqwest::Client, to: &str, code: &str) -> bool {
        let Ok(html) = Self::html(code, false) else {
            return false;
        };
        let body = Self::plain(code);
        let operation = async {
            match self {
                Self::Resend { key, from } => http
                    .post("https://api.resend.com/emails")
                    .bearer_auth(key)
                    .json(&json!({"from":from,"to":[to],"subject":"SnowRC 邮箱验证码","text":body,"html":html}))
                    .send()
                    .await
                    .is_ok_and(|r| r.status().is_success()),
                Self::Smtp { sender, transport } => {
                    let Ok(message) = Self::message(sender, to, code) else {
                        return false;
                    };
                    transport.send(message).await.is_ok()
                }
            }
        };
        let delivered = tokio::time::timeout(std::time::Duration::from_secs(15), operation)
            .await
            .unwrap_or(false);
        // Never log SMTP credentials, verification codes, full recipient addresses or provider responses.
        if !delivered {
            eprintln!(
                "mail delivery failed provider={}",
                match self {
                    Self::Smtp { .. } => "qq_smtp",
                    Self::Resend { .. } => "resend",
                }
            );
        }
        delivered
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn qq_requires_complete_credentials_and_encrypted_ports() {
        let config = |port: &str, user: &str| {
            Mailer::configured(|key| match key {
                "SNOWRC_MAIL_PROVIDER" => Some("qq_smtp".into()),
                "SNOWRC_SMTP_USERNAME" => Some(user.into()),
                "SNOWRC_SMTP_PASSWORD" => Some("fixture-only".into()),
                "SNOWRC_SMTP_PORT" => Some(port.into()),
                _ => None,
            })
        };
        assert!(config("465", "123456@qq.com").is_ok());
        assert!(config("587", "123456@qq.com").is_ok());
        assert!(config("25", "123456@qq.com").is_err());
        assert!(config("465", "123456@qq.com\r\nBcc: other@example.com").is_err());
        assert!(config("465", "user@example.com").is_err());
        assert!(
            Mailer::configured(|key| (key == "SNOWRC_MAIL_PROVIDER").then(|| "qq_smtp".into()))
                .is_err()
        );
        assert!(Mailer::configured(|_| None).unwrap().is_none());
    }
    #[test]
    fn message_has_brand_sender_and_rejects_header_injection() {
        let sender = "SnowRC <123456@qq.com>".parse().unwrap();
        let message = Mailer::message(&sender, "recipient@example.com", "826491").unwrap();
        let text = String::from_utf8(message.formatted()).unwrap();
        assert!(text.contains("From: SnowRC <123456@qq.com>"));
        assert!(text.contains("multipart/alternative"));
        assert!(text.contains("multipart/related"));
        assert!(text.contains("text/plain"));
        assert!(text.contains("text/html"));
        assert!(text.contains("Content-ID: <snowrc-logo>"));
        assert!(
            Mailer::message(
                &sender,
                "recipient@example.com\r\nBcc: other@example.com",
                "826491"
            )
            .is_err()
        );
    }
    #[test]
    fn template_uses_live_code_and_scales_on_mobile() {
        let html = Mailer::html("123456", true).unwrap();
        assert!(html.contains("123456") && !html.contains("826491"));
        assert!(!html.contains("{{"));
        assert!(html.contains("cid:snowrc-logo") && html.contains("max-width:600px"));
        assert!(Mailer::html("<img/>", true).is_err());
        assert!(Mailer::html("12345", true).is_err());
        assert!(
            Mailer::html("123456", false)
                .unwrap()
                .contains("https://rc.snoweven.com/assets/snowrc.png")
        );
    }
}
