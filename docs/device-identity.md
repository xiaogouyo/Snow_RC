# 设备身份（v0.0.54）

一台 Windows 电脑只有一个**机器级设备身份**，重装、覆盖升级、换 Windows 用户都沿用同一个设备 ID；只有显式选择「卸载并注销此设备」才会删除它。

## 存储位置与保护

| 项 | 值 |
| --- | --- |
| 目录 | `%ProgramData%\SnowRC\Identity` |
| 文件 | `identity.json`（`version` / `device` / `key` / `created`） |
| 内容 | 随机 UUIDv4 设备 ID + 32 字节随机密钥 |
| 密钥保护 | DPAPI **LocalMachine** 作用域，附加熵 `SnowRC-device-identity-v1`；文件里只有密文 |
| 写入权限 | 目录由**已提升权限**的安装步骤创建，继承 ProgramData 的 ACL：SYSTEM/Administrators 可写，普通用户只读 |
| 原子性 | 先写 `identity.new` 再重命名覆盖；失败不留半个身份文件 |

身份文件与用户级缓存（`%LOCALAPPDATA%\Snow_RC\*.dpapi`）分开存放：退出登录、换 Windows 用户、清理用户配置都不会丢掉设备身份。

## 身份如何变成"这个设备"

登录前客户端从身份文件取密钥，计算：

```text
installation = hex( HMAC-SHA256( key, "SnowRC-installation-v1|" + 服务器地址 + "|" + device ) )[0..32]
```

只有持有身份文件才能算出该值，它随登录/注册请求发给服务端；服务端用 `device_installations` 记录 `sha256(installation)` 与设备 ID 的对应关系，命中就**复用原设备 ID 并轮换令牌**，不新建离线记录。

- 密钥本身不出机器，包里只有 HMAC 结果；
- 身份文件缺失（未安装、手工删除）时回退到旧版 `installation-id.dpapi` 逻辑，行为与 v0.0.52 一致；
- 历史同名记录不做按名称合并，避免误删同名电脑；需要清理时由用户在设备详情里手动注销。

## 卸载选项

卸载程序明确给出两个选项，升级/覆盖安装**从不注销**设备：

| 选项 | 行为 |
| --- | --- |
| 卸载并保留配置（默认） | 只删程序文件与快捷方式；`identity.json`、账号数据、访问授权全部保留，重装后仍是同一台设备 |
| 卸载并注销此设备 | 先在线调用服务端 `revoke_device`，再删除身份文件与 `%ProgramData%\SnowRC\Identity`（删除需要一次管理员授权）；**不删除 SnowRC 账号** |

离线时无法保证立即注销：卸载程序会明确提示「设备记录会保留到凭据过期」，并引导到其它同账号设备的「我的设备 → 设备详情 → 注销此设备」立即移除。

## 账号侧注销与手动删文件

- 直接删程序目录 ≠ 完整卸载：身份文件保留，重装后恢复原设备 ID。
- 连身份文件也被手工删除时，服务端无法即时得知；此时由用户在其它的同账号设备上注销该设备记录（`Request::RevokeDevice`，幂等，重复调用同样返回成功）。
- 注销会同时结束该设备相关的会话、撤销信任与摄像头授权并清理安装标识映射；设备凭据本身也会因记录删除而失效。

## 服务端接口

```text
{ "op": "revoke_device", "device": "<36 字符 UUID>" }
```

同账号校验 → 删除 `trust` / `camera_trust` / `sessions` / `device_installations` / `devices` 中该设备的记录。仅限已登录设备调用，访客入口拒绝，幂等。
