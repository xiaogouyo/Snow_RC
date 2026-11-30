# 系统无人值守改造验收记录

日期：2026-11-30（北京时间）。服务引导版本从 4 升级到 5，应用版本号暂未发布变更。

实现包括：LocalSystem SCM 服务、当前控制台会话代理、独立于用户配置文件的
SYSTEM DPAPI 授权、受 ACL 保护且核对 SCM PID 的本地配置管道、代理 Job Object
监督、Default/Winlogon 输入桌面绑定、切换桌面短暂重试、应用退出账号和卸载时撤销授权。
移除了依赖 InteractiveToken 的旧登录计划任务。

## 自动化和本机 API 检查

- 客户端全套回归：59 项通过，6 项忽略（需外部服务、摄像头或交互桌面的测试）。
- 随后针对最终服务与退出账号改动重跑 desktop 模块：28 项通过，2 项忽略。
- 单独运行真实 Windows 普通桌面采集测试：1 项通过；仅检查内存中帧数据，没有保存或上传截图。
- 新增管道测试实际创建临时 Windows 命名管道，验证用户数据权限和消息交换、
  用户无 FILE_CREATE_PIPE_INSTANCE 权限、非 SCM 进程不能通过服务身份校验。
- 新增配置边界检查：拒绝非 HTTPS、过长令牌和未知命令；普通进程不能通过命令行获得安全桌面权限。
- DPAPI 测试必须使用真实 Windows 用户配置；不具备用户密钥的沙箱中会返回文件不存在，
  在真实用户环境重新执行后通过。
- Clippy 检查采用 `--features desktop --bin snowrc -- -D warnings`。
- Release 构建成功，生成 `target/system-unattended-preview/SnowRC.exe`（约 20.9 MiB）。
  该文件是本地预览程序，没有推送或发布新版本。
- 预览程序 `--help` 启动检查通过；普通用户直接启动 `--snowrc-system-agent`
  返回身份无效并退出，未安装服务或获取系统权限。

## 尚需实机或虚拟机验收

当前执行进程没有 Windows 管理员令牌。本轮没有安装或替换本机 SCM 服务，
也没有注销、锁屏或重启用户电脑。上述测试不能替代 SYSTEM、Winlogon 和跨注销运行验收。

在测试机完成一次服务版本迁移授权，登录 SnowRC 并开启无人值守后，依次检查：

1. 关闭主界面，已授权同账号控制端仍能连接与操作。
2. 锁屏后能看见 Windows 登录界面，输入有效 Windows 凭据登录。
3. Windows 用户注销后，从控制端重新连接登录界面，再登录进入桌面。
4. 重启被控机，在没有任何 Windows 用户登录前建立连接。
5. 切换 Windows 用户、短暂断网、终止代理后，服务能恢复代理并接受新的授权连接。
6. 退出 SnowRC 账号或关闭无人值守后，已有连接结束；重新启动服务也不恢复被撤销授权。
7. 未授权设备、已撤销信任设备和临时协助请求仍不得自动接入；摄像头、麦克风不自动开启。

不宣称本轮已经验证登录前/注销后实机可用。本版本未实现 Ctrl+Alt+Delete
安全注意序列接口，要求该序列的企业登录策略需要后续适配。

## Windows API 依据

- [CreateProcessAsUserW](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-createprocessasuserw)
- [SetThreadDesktop](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-setthreaddesktop)
