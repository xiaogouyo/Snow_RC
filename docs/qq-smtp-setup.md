# QQ SMTP 验证码发信

采用 QQ 邮箱 SMTP 中继。用户需实际拥有发件邮箱，在 QQ 邮箱设置的“账号和安全”中启用 SMTP 并生成专用授权码。授权码不同于 QQ 登录密码，只配置在服务器私有环境文件。

服务端变量：

```ini
SNOWRC_MAIL_PROVIDER=qq_smtp
SNOWRC_SMTP_USERNAME=snowrc@qq.com
SNOWRC_SMTP_PASSWORD=填写该邮箱生成的SMTP授权码
SNOWRC_SMTP_PORT=465
```

465 使用隐式 TLS，587 强制 STARTTLS；均验证服务器证书，不提供明文降级。主机固定为 `smtp.qq.com`。显示发件人 SnowRC，真实发件地址与 SMTP 认证邮箱保持一致；无需为 QQ 邮箱地址配置自己的域名 DNS。

邮件注册和 QQ 绑定邮箱沿用服务端随机验证码、10 分钟有效期、错误次数限制、一次性消费和发送限额。SMTP 失败或超时则撤销本次验证码并返回发送失败，不将验证码输出到日志。原有 Resend 配置仍可通过默认 provider 使用。

部署前需要 SMTP 授权码和经用户确认的测试收件地址。先备份环境文件、构建 Linux 后台，完成实际收信验证，再报告开通成功。不能仅凭参数完整或 SMTP 接收成功就认定进入收件箱。QQ 邮箱存在发送限制，实际额度和风控以邮箱返回为准。
