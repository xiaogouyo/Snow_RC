# QQ 登录与邮箱验证码配置

本次实现使用系统浏览器 + 服务端 OAuth Authorization Code；客户端不包含 AppKey。QQ 首次登录可选择绑定任意支持的邮箱，也可跳过绑定。邮箱注册必须验证邮件验证码；现有账号密码登录不受影响。

## QQ 互联填写内容

截图是“移动应用”页面。本方案应返回应用管理创建“网站应用”。请按平台实际审核结果办理，不填写 Android 包名或 iOS Bundle ID。

| 字段 | 内容 |
| --- | --- |
| 网站 / 应用名称 | SnowRC |
| 类型 | 软件 / 办公（平台提供其他细分类时选远程办公或效率工具） |
| 网站地址 | `https://rc.snoweven.com/`，须先建设并部署可访问的官网 |
| 网站回调地址 | `https://rc.snoweven.com/auth/qq/callback` |
| 域名（若单列） | `rc.snoweven.com` |
| 图标 | SnowRC 雪花图标，按平台给出的尺寸上传 |
| 权限 | QQ 登录所需基础权限 `get_user_info`；不申请好友或分享权限 |
| 备案号 | 真实备案号，须与域名及主办者信息一致 |

简介可直接填写：

> SnowRC 是一款轻量的远程协助与设备管理工具，支持远程桌面查看、键鼠操作、同账号设备连接与临时协助。通过 QQ 登录和邮箱验证管理账号，远程协助需获得被控端授权。

回调必须完整包含 HTTPS、主机名和路径，不能只填根域名。普通审核规范要求网站及回调地址备案；没有备案时先咨询 QQ 互联的“国际域名接入”官方流程，不能编造备案信息。申请不保证自动通过，官网、下载页及真实 QQ 登录流程均应可用。

- [创建应用](https://wiki.connect.qq.com/__trashed-2/)
- [回调地址规范](https://wiki.connect.qq.com/回调地址常见问题及修改方法/)
- [应用审核规范](https://wiki.connect.qq.com/网站审核规范/)
- [国际域名接入及官方联系入口](https://wiki.connect.qq.com/开发者反馈/)

## 服务端配置

在服务器已有、仅管理员可读的环境文件中设置，不放进客户端、仓库或公共截图：

```ini
SNOWRC_PUBLIC_ORIGIN=https://rc.snoweven.com
SNOWRC_QQ_APP_ID=填写平台分配的AppID
SNOWRC_QQ_APP_KEY=填写平台分配的AppKey
# Resend 邮件发送配置，完成发信域名验证后填写；不配置则明确拒绝发验证码。
SNOWRC_MAIL_API_KEY=填写邮件服务APIKey
SNOWRC_MAIL_FROM=SnowRC <由邮件服务验证过的发信地址>
```

本版邮件实现调用 [Resend HTTPS API](https://resend.com/docs/api-reference/emails/send-email)，复用已有 HTTP 依赖。没有配置邮件服务时不会发送真实邮件，也不会生成可绕过验证的账号。SMTP 尚未实现。

升级服务端前备份 SQLite 数据库。启动时自动创建验证码、QQ 关联及 OAuth 临时流程表，现有账号和设备表保留。此客户端需要配套的新服务端；旧版客户端的无验证码注册会被新服务端拒绝，现有密码登录仍可用。

HTTPS 反向代理需转发 `/v1/auth/*` 和 `/auth/qq/*`，除已有 `/v1/rpc`、`/v1/guest`、`/health` 外不要漏掉新路由。传给服务端的客户端 IP 头必须由可信代理覆盖；不要信任用户自己提交的 IP。OAuth 回调 Cookie 必须经 HTTPS 传输。

## 行为与限制

- 验证码 6 位、10 分钟有效；每地址 60 秒一次，每来源网络每小时 10 次，全服务每小时 100 次。错误验证累计 5 次后失效；使用成功即删除，数据库仅保存带随机盐的摘要。
- QQ 授权 10 分钟有效，浏览器 launch、state 和 HttpOnly Cookie 相互绑定；轮询凭据不进入浏览器 URL，授权票据只能成功兑换一次。
- QQ 绑定新邮箱不强制设置密码；选择设置密码后也可通过邮箱密码登录。绑定已有邮箱需验证码及原账号密码，防止仅凭 QQ 昵称或同名邮箱错误合并账号。
- 跳过绑定先创建 QQ 独立账号；以后在设置 → 关于 → 绑定 QQ / 邮箱重新授权并绑定邮箱，保留该 QQ 账号已有设备 ID。
- 不获取或存储用户 QQ 密码，也不保存 QQ Access Token。QQ OpenID 与邮箱映射仅在服务端。

2026 年 11 月 29 日已部署官网及新版账号后台：官网 `https://rc.snoweven.com/`、注册页 `https://rc.snoweven.com/account`。目前尚缺真实 AppID/AppKey 和邮件服务凭据，真实 QQ 授权与收信仍待联调；注册页会读取实际配置，在未开通时明确禁用对应入口。自动化测试使用隔离数据库和模拟授权身份，不声称代替真实平台验收。
