# SnowRC 安装器

透明异形窗口、雪蓝立绘与曲面面板参考用户指定的同账号项目 [SnowDown](https://github.com/xiaogouyo/SnowDown/tree/main/installer)。窗口布局、文字、按钮和进度由 WPF 实时绘制，立绘是独立透明 PNG。插画与基础 XAML 来自该项目；原始插画生成记录见 `assets/PROVENANCE.md`。

主程序保持 Rust。安装器使用 Windows 自带 .NET Framework/WPF，不要求额外 WebView、.NET Desktop Runtime 或解压工具。打包内嵌 gzip 压缩后的 Rust EXE，安装时检查大小与 SHA256。提供当前用户安装、路径选择、桌面/开始菜单快捷方式、系统应用列表卸载登记、覆盖安装与失败恢复。安装进度来自实际写入字节，校验/登记阶段使用不定进度。文件安装后请求一次 UAC，由固定服务初始化入口注册并启动 LocalSystem 后台服务；安装用户 SID 在提权前取得，避免使用替代管理员账号时注册到错误用户。服务初始化失败会明确提示程序文件已安装及服务需要修复，重试安装可以重新完成注册。安装完成不自动授予远控访问权，无人值守仍由被控用户在设置中开启。

不安装远控后台服务、不修改安全策略、不默认设置开机启动。卸载仅移除安装器登记的三个文件及本程序快捷方式，本机账号、偏好和其他文件保留。

```powershell
./scripts/build-installer.ps1
```

产物：`target/releases/v<版本>/SnowRC-v<版本>-windows-x64-setup.exe`。

测试模式仅用于维护者：`--verify-payload` 校验内嵌文件；`--integration-test <全新测试目录>` 在隔离目录/注册表测试分支验证安装、锁定检查、回滚、升级与卸载；`--render-preview <PNG路径> ready|progress|complete` 导出真实控件效果图，不操作桌面。
