# Snow_RC

Rust 远控项目的第一阶段：**自建账号与信令、WebRTC P2P 优先、TURN 中继兜底**。无需安装 Tailscale。同一个 `snowrc` 客户端可发起或接收连接，`snowrc-server` 是部署在服务器上的独立程序。

v0.0.11 是 Windows 远程桌面内测版：支持账号或一次性协助码、有人值守的主屏共享和键鼠控制，提供简约界面与应用内更新。命令行和无人值守模式仍只做数据通道测速；没有开机接收服务。

## Windows 桌面版

桌面客户端显示名为 **SnowRC**，命令与服务端仍使用 Snow_RC 的现有名称。左上角「登录账号」打开独立弹窗，不影响当前页面的布局。

界面按已确认的简约效果图实现，视觉参考 [SnowDown](https://github.com/xiaogouyo/SnowDown/blob/main/src/style.css)：浅色工作空间、蓝色强调、轻量设备列表和独立账号弹窗。移除了侧边栏与标题栏分割线，滚动条位于窗口右侧。按钮悬停与按压、导航高亮、页面及弹窗使用 150～200 毫秒短过渡。全部以现有 Rust/egui 绘制，没有新增依赖、WebView 或运行时图片资源。空闲且没有后台任务时不使用周期重绘；动画期间按需请求帧，远控画面保持原刷新策略。「设置 → 通用 → 外观与交互」可减少动态效果，首次运行遵循 Windows 动画偏好，用户选择仅保存在本机 `appearance.json`。设计基准位于 `docs/ui-reference`，不会打包进客户端。

未登录时可直接在协助首页生成或输入一次性协助码。此模式使用独立的 `/v1/guest` 入口，不发送账号、密码或内测访问码；服务端仍协调打洞，必要时通过 TURN 中继。被控方须选择「仅观看」或「允许键鼠」。协助码五分钟有效，临时访客凭证一小时有效，只支持有人值守。

点击验证码右侧刷新图标可生成临时识别信息，眼睛图标可显示验证码。现有 20 位十六进制协助码按前 12 位识别码、后 8 位验证码分开显示；复制按钮复制完整信息，连接时仍兼容粘贴带空格或连字符的完整旧协助码。同账号最近连接记录仅保存在本机，并通过 Windows DPAPI 加密。

运行 `cargo build --locked --features desktop --bin snowrc`，双击 `target\debug\snowrc.exe` 打开桌面界面。普通用户默认连接官方服务，无需配置网络。需要连接测试服务器时，在「设置 → 关于 SnowRC」连续点击版本号 10 次，解锁开发者网络设置；相邻点击间隔达到 3 秒会重新计数。重启应用后设置页重新锁定，但此前明确保存的开发者配置仍然生效。旧版普通网络设置不再读取。修改并保存后需重新登录。网络配置及设备凭证通过 Windows DPAPI 加密保存；应用不保存账号密码。命令行仍可单独通过 `--server` 指定服务器。

建议两端都使用 v0.0.5。使用同账号时，接收端在首页打开「同账号连接」接收开关，发起端在「我的设备」选择对方并点击「连接」。设备列表支持搜索与在线状态筛选，箭头打开设备详情。被控方可随时点击「停止连接」；控制方点击画面获取键鼠焦点，按 Shift+Esc 释放。关闭应用后不会在后台继续接收。直连或中继只记录在本机诊断日志。

「设置 → 关于」检查 GitHub 正式发行版，点击「下载并更新」可在应用内下载程序、显示进度和取消下载；SHA256 校验通过后点击「立即重启并更新」，应用退出，由独立更新进程替换程序并重启。远控连接进行中需先停止连接。替换失败会尝试恢复原程序，错误写入本机更新目录并显示提示。程序目录需可写。发行版需同时提供 `SnowRC-v版本号-windows-x64.exe` 与 `SHA256SUMS.txt`；只提供 ZIP 的旧发行版不支持应用内安装。v0.0.5 及更早的客户端自身没有下载安装逻辑，首次升级至 v0.0.7 仍需手动替换一次，此后可直接在软件内更新。普通设置隐藏服务器配置，仍需连续点击版本号 10 次进入开发者网络设置。

主屏画面默认 960×540，新版双方可协商最高 1920×1080，采用 JPEG 逐帧传输，有帧积压时等待对方确认，不保证高清或低延迟。支持常用鼠标和键盘输入，不接管锁屏、登录界面或 UAC 安全桌面，也不包含音频、剪贴板同步和多屏切换。

## 管理后台

在部署域名下访问 `/admin`。使用独立管理员账号，登录后可查看账号、在线设备统计和活动会话，并结束会话。管理员密码由 HTTPS 传输，服务器只保存带随机盐的 Argon2id 散列。管理员会话最长 30 分钟；退出后失效。不要提交管理员凭证或散列。

自建部署时，在服务器运行 `snowrc-server hash-admin-password` 生成散列，在仅 root 可读的服务环境文件配置 `SNOWRC_ADMIN_USER`、`SNOWRC_ADMIN_HASH` 和 `SNOWRC_ADMIN_ORIGIN`；让 HTTPS 代理转发 `/admin` 和 `/admin/*` 到后台。更换散列后重启后台会清除现有管理员会话。

## Windows 本机试跑

需要 Rust 工具链及 Visual Studio C++ Build Tools。构建和验证：

```powershell
cargo build --locked
cargo test --locked
```

终端一启动后台（默认只监听本机，数据库默认保存在当前目录）：

```powershell
.\target\debug\snowrc-server.exe
```

用同一个测试账号登录成两个不同设备。在提示时输入密码，最少 12 字节：

```powershell
$client = '.\target\debug\snowrc.exe'
& $client register owner@example.test
& $client --profile A.device.json login owner@example.test 'PC A'
& $client --profile B.device.json login owner@example.test 'PC B'
& $client --profile A.device.json devices
```

终端二运行 `snowrc --profile B.device.json host`，终端三运行 `snowrc --profile A.device.json connect <B设备ID>`。收到请求后在 B 输入 `yes`。A 输出 20 次数据通道往返测量的中位数和 P95。命令里用实际可执行文件路径替换 `snowrc`，用 `devices` 列出的 ID 替换占位符。

无人值守需在 B 执行 `snowrc --profile B.device.json trust <A设备ID>`，再重新运行 `snowrc --profile B.device.json host --unattended`。A 连接时加 `--unattended`。授权是单向的；B 可用 `revoke <A设备ID>` 终止与该设备的无人值守会话，并禁止它再次发起无人值守连接。有值守请求始终要求接受。

直连或中继仅记录在对应设备配置旁的 `*.diagnostics.log`。该数据通道 RTT 不含采集、编码、解码和显示时间，不等于点击到画面延迟。

## 公网双机验证

### 开放访客入口

在现有 HTTPS 站点配置中，新增单独的访客路由，不要移除 `/v1/rpc` 的内测访问限制。以下 Caddy 片段适用于 Caddy 直接接收公网流量的部署：

```caddyfile
@guest {
    method POST
    path /v1/guest
}
handle @guest {
    reverse_proxy 127.0.0.1:8380 {
        header_up X-Snowrc-Client-IP {remote_host}
    }
}
```

将后台绑定到环回地址，仅在本机代理覆盖该头时设置 `SNOWRC_TRUST_LOCAL_PROXY=1`。不启用时使用实际 TCP 对端，不信任客户端提交的 IP；如有 CDN 或上游负载均衡，以上示例会按代理地址合并限额，应先按部署拓扑配置可信代理。访客入口不接受账号登录、注册或账号设备令牌，也不能开启无人值守。

默认风控（每分钟，按 IPv4 地址或 IPv6 /64 计）：

| 操作 | 来源限额 | 临时访客凭证限额 |
| --- | ---: | ---: |
| 创建访客身份 | 12 | 不适用 |
| 生成协助码 | 30 | 6 |
| 尝试匹配协助码（包括失败） | 50 | 10 |
| 请求 ICE / TURN 配置 | 60 | 8 |

访客入口另设每来源每分钟 1500 次请求、每来源最多 12 个未过期访客身份、全局 128 个、每设备同时 1 个协助会话。双方配对并经接收方确认后才可申请 TURN；全局最多保留 4 个未到期访客中继授权，同一会话重复请求不会延长 5 分钟凭证的期限。此授权数不等于 coturn 的实时转发连接数；仍需在 coturn 配置分配数量、生命周期、带宽和禁止转发的目标，并在代理或云侧监控 429 与流量。用于限流的短期来源摘要仍属于运行数据，不要提交到仓库。

封闭内测部署可在 HTTPS 入口要求访问码。向管理员单独领取后，在启动客户端的终端中设置 `SNOWRC_ACCESS_CODE`；它不替代账号密码或被控端授权。不要把访问码保存到仓库或发到公开群组。

内测部署可由 Caddy（HTTPS）、`snowrc.service`（账号和信令）、`coturn.service`（STUN/TURN）组成。云端需要允许 TCP 80/443、UDP 3478 及实际配置的 UDP 中继端口；API 的 8380 端口只在服务器本机监听。

在配有内测访问码的终端里，用 `snowrc --server https://rc.example.com register <邮箱>` 创建账号，然后用同一账号分别在两台电脑执行 `login <邮箱> <设备名>`。各命令都加上同一个 `--server` 参数。运维可运行 `scripts/test-pilot.ps1 -Origin https://rc.example.com` 测试账号和数据通道（会创建一个随机测试账号）。使用时替换为自己的部署域名。

1. 在一台有公网地址的服务器上运行按服务器系统编译的 `snowrc-server`。让 HTTPS 反向代理将 API 请求转发到 `127.0.0.1:8380`，不要公开此 HTTP 端口。通过 `SNOWRC_DB` 指定持久数据库路径。
2. 同一台公网服务器可以运行 coturn。设置 `realm`、`use-auth-secret` 和随机 `static-auth-secret`（至少 32 字节）；在云防火墙放行 UDP 3478 和实际配置的 UDP 中继端口范围。如果云主机绑定的是私有网卡地址，按实际映射配置 coturn `external-ip`。用出站防火墙或 TURN 对端规则拒绝访问服务器本身、环回、私网、链路本地及云元数据地址，并限制并发与带宽；不要把开发用的 TURN 配置直接用于公网。
3. 在 API 服务环境配置 `SNOWRC_STUN_URL=stun:turn.example.com:3478`、`SNOWRC_TURN_URLS=turn:turn.example.com:3478?transport=udp` 与 `SNOWRC_TURN_SECRET`。最后一项与 coturn 的 `static-auth-secret` 相同，不分发给客户端。通过会话授权后，客户端才拿到短时 TURN 凭证。先验证 UDP；受限网络的 TCP/TLS 中继另行做兼容性验证。
4. 在两台 Windows 电脑使用 `--server https://你的API域名`，用同账号登录成两台设备。分别接家宽和手机热点，从诊断日志确认是否直连。再在两端都把 `SNOWRC_TEST_RELAY_ONLY` 设为 `1`，重复验证中继；正常使用时清掉该变量。

当前仅适合封闭内测。设备凭证保存在本机配置文件，勿分享或提交。开放注册前应补上系统凭证存储、账号验证与找回、设备注销与令牌更新、登录与注册限速、TURN 配额以及运维监控。下一阶段才接 Windows 屏幕采集、低延迟编码和独立键鼠通道；跨网打洞率和实际操作延迟须另外测试。

更新下载会扫描 66 个镜像站（列表参考 SnowDown），8 路并发、每站 5 秒。检测面板显示响应延迟和当前源；按响应延迟优先尝试前 5 个可用镜像，失败或校验不符自动切换，最后回退 GitHub 官方通道。SHA256 校验文件始终从官方获取。扫描与下载均可取消，没有新增依赖。

从 v0.0.9 起，版本检查优先读取仓库 updates/latest.json 的静态信息，经 Raw 或仓库文件路径获取，不占用 GitHub REST API 匿名额度；静态通道不可用时才回退 API。静态信息中的附件地址、大小与 SHA256 会严格验证。

## 安装版

从 v0.0.10 起提供 SnowDown 风格的透明异形安装器。运行发行版中带 -setup.exe 后缀的文件，选择独立安装目录；默认当前用户安装，并可创建桌面快捷方式。安装前校验内嵌 Rust 程序，安装失败尝试恢复旧文件、快捷方式与卸载登记。Windows 应用列表提供卸载入口，账号、偏好和非程序文件会保留。已有程序的软件内更新仍使用独立 EXE。维护说明见 installer/README.md，构建脚本为 scripts/build-installer.ps1。

## 独立远程窗口

远程桌面以独立 Windows 窗口打开，主界面继续可用。顶部「桌面」提供自适应、原始比例（传输画面 1:1）、540p/720p/900p/1080p 传输上限和三档画质；这不会改变对方系统显示设置，画面保持源屏比例且不放大。「键鼠」暂停输入，「全屏」切换窗口显示，关闭窗口或「断开连接」结束本次会话。旧被控端保持默认画质，需要两端升级以调节分辨率。
