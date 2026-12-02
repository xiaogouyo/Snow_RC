# QQ SMTP 上线验证

- 2026-12-02（Asia/Shanghai）在现有 0.0.44 服务端增加 SMTP 发信能力并部署。
- 发件人 `SnowRC <snowrc@qq.com>`，连接 `smtp.qq.com:465`，TLS 和 SMTP 认证通过。
- 20 项服务端本地测试通过，1 项视觉导出测试忽略；Linux release 构建成功。
- 私有配置和原程序、数据库备份：服务器 `/opt/snowrc/backups/backend-v0.0.44-20261202T142450Z`。
- 线上后台 SHA256：`3b735f427ce517f60b76d21c6f4d99d4259a8b9ac00847eb336a795865166050`。
- 公开配置 `email_registration=true`、`qq_login=true`，健康检查正常。
- 经用户授权，通过真实官网验证码接口发往其指定测试邮箱，HTTP 200，SMTP 提交成功；返回 60 秒重试间隔、600 秒有效期。未创建账号，未读取或记录验证码。
- 实际收件箱送达情况等待用户确认。源码改动尚未推送 GitHub；此部署不改变已发布 Windows 客户端附件。

授权码仅保存在用户指定的本地忽略文件和服务器私有环境配置中，未进入源码和本文档。

## HTML 样式更新

- 按用户确认的效果图实现蓝白圆角卡片、品牌 Logo、六位大号验证码及有效期和安全提示。验证码保持连续文本，便于复制；窄屏使用可收缩表格布局。
- SMTP 使用 multipart/alternative（纯文本 + HTML），HTML 的 multipart/related 内嵌真实 PNG Logo，避免依赖外部图片加载。Resend 路径同时提供 HTML 和纯文本。
- 新邮件模板测试、MIME 结构和收件人头注入检查共 3 项通过；格式检查通过，Linux release 构建成功。
- 模板上线备份：`/opt/snowrc/backups/backend-v0.0.44-20261202T144357Z`，上线程序 SHA256 `9111e580433be017e3e13b2e23aebe5ddd455456c8cd16cfdbcf6ced76d8e5e5`。
- 经用户请求向此前指定的测试邮箱发送新版邮件：官网接口 HTTP 200、SMTP 接收成功。QQ 邮箱实际渲染仍待用户确认，各邮件客户端可能对圆角和阴影有不同支持。
