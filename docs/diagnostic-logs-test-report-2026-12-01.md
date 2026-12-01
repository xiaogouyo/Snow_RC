# v0.0.43 日志验证

## 已通过

- `cargo test --offline --features desktop --bin snowrc -- --test-threads=1`：98 项通过，9 项忽略。Windows 正常用户环境运行，未打开真实摄像头或采集真实桌面。
- 新增日志测试覆盖完整 JSON 记录、中文及换行、文件轮换及历史数量上限、凭据过滤及 HRESULT 保留。
- 合成 H.264 解码、加密媒体回环、MP4、服务版本匹配、后台重试及权限检查通过。
- `cargo build --offline --locked --release --features desktop --bin snowrc` 成功。
- 发布构建用无效服务器地址触发启动失败，在隔离的应用数据目录实际生成日志，确认包含 ERROR、startup、0.0.43 和详细错误。
- Windows GUI 子系统、内嵌版本标识、安装包内嵌程序 SHA256 校验通过；产物校验和位于 `target/releases/v0.0.43/SHA256SUMS`。
- `cargo fmt --all -- --check` 和 `git diff --check` 通过。

## 限制

初次沙箱并行运行出现 4 项凭据保护相关失败和 1 项录像时序失败；在正常用户环境串行复核后全部通过。未运行需要 Windows 桌面交互、真实摄像头、公开发行下载或专门硬件资格验证的忽略测试。

托盘菜单的打开文件夹分支已经编译，但本次没有进行真实 Explorer 点击验收，也没有安装替换正在运行的本机服务。服务日志汇集依赖当前用户对应服务目录的读取权限。已报告的目标设备首帧故障还需安装新版并复现；本次完成的是日志能力及本地安装包，未发布 GitHub 或更新线上官网。
