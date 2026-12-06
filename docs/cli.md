# SnowRC 命令行

Windows 安装包包含 `snowrc-cli.exe`，与 `SnowRC.exe` 放在同一目录。控制台入口会等待操作返回并保留标准输入、JSON 输出和真实退出码。无需修改 PATH。

```powershell
cd C:\SnowRC
.\snowrc-cli.exe --help
.\snowrc-cli.exe --version
.\snowrc-cli.exe control status
.\snowrc-cli.exe control show
.\snowrc-cli.exe control settings
.\snowrc-cli.exe control hide
.\snowrc-cli.exe control disconnect
.\snowrc-cli.exe control logout
.\snowrc-cli.exe control quit
```

`control show` 在界面未运行时启动应用。其他控制命令需要界面已启动；`control status` 在界面未启动时返回 `running:false`。控制通道只允许当前 Windows 用户和当前 Windows 会话使用，并核对正在运行的程序路径。不同安装目录的程序不互相控制。未运行新版控制接口的旧客户端需要退出并启动新程序。

## 更新

```powershell
.\snowrc-cli.exe update --check
.\snowrc-cli.exe update --download-only
.\snowrc-cli.exe update
```

- `--check` 仅检查正式版，不安装。
- `--download-only` 下载并校验 SHA256，保留已准备的更新文件，不安装。
- 不加选项则下载、校验并安装，随后重启应用。
- 界面正在运行时，命令通过本地接口提交更新任务，立即输出 `accepted:true`；通过 `control status` 的 `updating` 和 `update_status` 查询进度。更新使用现有的升级恢复记录和远控续连逻辑，控制窗口应保持打开。
- 界面未运行时，CLI 自行检查、下载及安装；下载完成输出已验证文件路径，安装辅助进程在 CLI 退出后替换程序并启动界面。
- 不接受任意更新 URL 或跳过摘要校验的参数。首次服务初始化或服务刷新仍可能要求 UAC；CLI 不绕过 Windows 授权。

## 远控与无人值守

```powershell
.\snowrc-cli.exe control connect <设备ID>
.\snowrc-cli.exe control connect <设备ID> --view-only
.\snowrc-cli.exe control unattended on
.\snowrc-cli.exe control unattended off
```

以上命令使用界面当前已登录账号，并经过原有会话授权。`--view-only` 保留仅观看限制，不授予键鼠。开启无人值守需要界面已登录，后台任务完成后可用 `control status` 检查 `unattended`。已有桌面连接时应先执行 `disconnect` 并等待 `desktop_active:false`。

原有顶层 `connect` 命令仍用于协议 RTT 探测；实际桌面控制请使用 `control connect`。

## 后台服务与日志

```powershell
.\snowrc-cli.exe service status
.\snowrc-cli.exe service start
.\snowrc-cli.exe service repair
.\snowrc-cli.exe service autostart-on
.\snowrc-cli.exe service autostart-off
.\snowrc-cli.exe logs
.\snowrc-cli.exe logs --export
```

关闭开机自启同时撤销本机无人值守。`logs` 返回日志目录；`logs --export` 导出包含可读取服务日志的 ZIP 并返回文件路径，不弹出资源管理器。

普通成功返回退出码 0；操作失败返回非零，参数错误由命令解析器报告。对于返回 `accepted:true` 的异步任务，退出码只表示任务已提交，最终结果须查询状态。无人值守服务状态、摄像头及远控授权仍由现有实现管理，不提供任意进程执行或系统输入注入命令。

本地验证不会主动连接真实远端、切换无人值守或执行在线升级。真实在线升级重连仍需双机联调。
