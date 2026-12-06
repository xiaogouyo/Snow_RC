//! Local GUI control. Same Windows owner/session only; bounded messages and no
//! shell commands, arbitrary executable paths or control-permission overrides.
use super::*;
use std::{
    mem::size_of,
    ptr::{null, null_mut},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc as channel,
    },
};
use windows_sys::Win32::{
    Foundation::*,
    Security::{Authorization::*, *},
    Storage::FileSystem::*,
    System::{Pipes::*, RemoteDesktop::*, Threading::*},
};

#[derive(Clone, Debug, Serialize, Deserialize, clap::Subcommand)]
#[serde(deny_unknown_fields)]
pub(crate) enum Action {
    Status,
    Show,
    Hide,
    Settings,
    Quit,
    Logout,
    Disconnect,
    /// Start desktop control using the logged-in GUI account and normal authorization.
    Connect {
        target: String,
        #[arg(long)]
        view_only: bool,
    },
    /// Change this device's unattended setting (requires GUI login for on).
    Unattended {
        #[arg(value_enum)]
        mode: Switch,
    },
    #[command(hide = true)]
    Update {
        #[arg(long)]
        check: bool,
        #[arg(long)]
        download_only: bool,
    },
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, clap::ValueEnum)]
pub(crate) enum Switch {
    On,
    Off,
}
#[derive(Clone, Copy, Debug, clap::ValueEnum)]
pub(crate) enum ServiceAction {
    Status,
    Start,
    Repair,
    AutostartOn,
    AutostartOff,
}

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(Some(0)).collect()
}
struct Handle(HANDLE);
unsafe impl Send for Handle {}
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}
fn handle(value: HANDLE) -> Result<Handle> {
    ensure!(
        !value.is_null() && value != INVALID_HANDLE_VALUE,
        "Windows IPC 错误 {}",
        unsafe { GetLastError() }
    );
    Ok(Handle(value))
}
fn pipe_name() -> Result<String> {
    use sha2::{Digest, Sha256};
    let sid = windows_service::owner()?;
    let mut session = 0;
    ensure!(
        unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut session) } != 0,
        "无法读取当前用户会话"
    );
    Ok(format!(
        r"\\.\pipe\SnowRC-control-{:x}-{session}",
        Sha256::digest(sid.as_bytes())
    ))
}
fn read(pipe: HANDLE) -> Result<Option<Vec<u8>>> {
    let mut bytes = [0u8; 8192];
    let mut count = 0;
    if unsafe {
        ReadFile(
            pipe,
            bytes.as_mut_ptr(),
            bytes.len() as u32,
            &mut count,
            null_mut(),
        )
    } != 0
    {
        ensure!(count > 0, "CLI 连接已关闭");
        return Ok(Some(bytes[..count as usize].to_vec()));
    }
    ensure!(
        unsafe { GetLastError() } == ERROR_NO_DATA
            && unsafe { PeekNamedPipe(pipe, null_mut(), 0, null_mut(), null_mut(), null_mut()) }
                != 0,
        "CLI 连接已关闭或消息超出限制"
    );
    Ok(None)
}
fn write(pipe: HANDLE, bytes: &[u8]) -> Result<()> {
    ensure!(bytes.len() <= 8192, "CLI 消息超出限制");
    let mut count = 0;
    ensure!(
        unsafe {
            WriteFile(
                pipe,
                bytes.as_ptr(),
                bytes.len() as u32,
                &mut count,
                null_mut(),
            )
        } != 0
            && count as usize == bytes.len(),
        "CLI 响应发送失败"
    );
    Ok(())
}
fn verify_server(pipe: HANDLE) -> Result<()> {
    unsafe {
        let mut pid = 0;
        ensure!(
            GetNamedPipeServerProcessId(pipe, &mut pid) != 0,
            "无法验证 SnowRC 进程"
        );
        let process = handle(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid))?;
        let mut path = vec![0u16; 32768];
        let mut length = path.len() as u32;
        ensure!(
            QueryFullProcessImageNameW(process.0, 0, path.as_mut_ptr(), &mut length) != 0,
            "无法读取 SnowRC 路径"
        );
        ensure!(
            PathBuf::from(String::from_utf16_lossy(&path[..length as usize])).canonicalize()?
                == std::env::current_exe()?.canonicalize()?,
            "正在运行的 SnowRC 来自不同路径，请使用同一安装目录的 CLI"
        );
    }
    Ok(())
}
pub(crate) fn request(action: &Action) -> Result<Option<Value>> {
    request_named(action, &pipe_name()?)
}
fn request_named(action: &Action, name: &str) -> Result<Option<Value>> {
    let pipe = unsafe {
        CreateFileW(
            wide(name).as_ptr(),
            FILE_READ_DATA
                | FILE_WRITE_DATA
                | FILE_READ_ATTRIBUTES
                | FILE_WRITE_ATTRIBUTES
                | SYNCHRONIZE,
            0,
            null(),
            OPEN_EXISTING,
            SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
            null_mut(),
        )
    };
    if pipe == INVALID_HANDLE_VALUE {
        let error = unsafe { GetLastError() };
        if error == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        bail!("SnowRC 控制通道不可用（Windows {error}），请稍后重试");
    }
    let pipe = handle(pipe)?;
    verify_server(pipe.0)?;
    let mode = PIPE_READMODE_MESSAGE | PIPE_NOWAIT;
    ensure!(
        unsafe { SetNamedPipeHandleState(pipe.0, &mode, null(), null()) } != 0,
        "无法配置 CLI 通道"
    );
    write(pipe.0, &serde_json::to_vec(action)?)?;
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(bytes) = read(pipe.0)? {
            let reply: Value = serde_json::from_slice(&bytes)?;
            ensure!(
                reply["ok"] == true,
                "{}",
                reply["error"].as_str().unwrap_or("CLI 操作失败")
            );
            return Ok(Some(reply["result"].clone()));
        }
        ensure!(
            Instant::now() < deadline,
            "SnowRC 控制请求超时，请用 status 确认操作结果"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

pub(crate) struct Job {
    pub action: Action,
    reply: channel::SyncSender<Value>,
}
pub(crate) struct Server {
    jobs: channel::Receiver<Job>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}
impl Server {
    pub(crate) fn new(ctx: egui::Context) -> Result<Self> {
        Self::new_named(ctx, &pipe_name()?)
    }
    fn new_named(ctx: egui::Context, name: &str) -> Result<Self> {
        let sid = windows_service::owner()?;
        let sddl = wide(&format!("D:P(A;;GA;;;SY)(A;;0x0012019b;;;{sid})"));
        let mut descriptor = null_mut();
        ensure!(
            unsafe {
                ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    sddl.as_ptr(),
                    1,
                    &mut descriptor,
                    null_mut(),
                )
            } != 0,
            "无法创建 CLI 安全描述符"
        );
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor,
            bInheritHandle: 0,
        };
        let raw = unsafe {
            CreateNamedPipeW(
                wide(name).as_ptr(),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_TYPE_MESSAGE
                    | PIPE_READMODE_MESSAGE
                    | PIPE_NOWAIT
                    | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                8192,
                8192,
                0,
                &attributes,
            )
        };
        unsafe {
            LocalFree(descriptor);
        }
        let pipe = handle(raw)?;
        let (send, jobs) = channel::sync_channel::<Job>(8);
        let stop = Arc::new(AtomicBool::new(false));
        let cancelled = stop.clone();
        let thread = std::thread::Builder::new()
            .name("snowrc-cli".into())
            .spawn(move || {
                let pipe = pipe;
                while !cancelled.load(Ordering::Acquire) {
                    if unsafe { ConnectNamedPipe(pipe.0, null_mut()) } == 0
                        && unsafe { GetLastError() } != ERROR_PIPE_CONNECTED
                    {
                        std::thread::sleep(Duration::from_millis(20));
                        continue;
                    }
                    let until = Instant::now() + Duration::from_secs(8);
                    let result = (|| -> Result<()> {
                        while !cancelled.load(Ordering::Acquire) && Instant::now() < until {
                            if let Some(bytes) = read(pipe.0)? {
                                let action = serde_json::from_slice::<Action>(&bytes)?;
                                let (reply, receive) = channel::sync_channel(1);
                                send.try_send(Job { action, reply })
                                    .map_err(|_| anyhow!("CLI 请求繁忙"))?;
                                ctx.request_repaint();
                                let value = loop {
                                    if let Ok(value) =
                                        receive.recv_timeout(Duration::from_millis(20))
                                    {
                                        break value;
                                    }
                                    ensure!(
                                        !cancelled.load(Ordering::Acquire)
                                            && Instant::now() < until,
                                        "CLI 操作等待超时"
                                    );
                                };
                                write(pipe.0, &serde_json::to_vec(&value)?)?;
                                while Instant::now() < until
                                    && !cancelled.load(Ordering::Acquire)
                                    && read(pipe.0).is_ok()
                                {
                                    std::thread::sleep(Duration::from_millis(10));
                                }
                                return Ok(());
                            }
                            std::thread::sleep(Duration::from_millis(10));
                        }
                        Ok(())
                    })();
                    if let Err(error) = result {
                        let _ = write(
                            pipe.0,
                            &serde_json::to_vec(
                                &serde_json::json!({"ok":false,"error":error.to_string()}),
                            )
                            .unwrap_or_default(),
                        );
                    }
                    unsafe {
                        DisconnectNamedPipe(pipe.0);
                    }
                }
            })?;
        Ok(Self {
            jobs,
            stop,
            thread: Some(thread),
        })
    }
}
impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Desktop {
    pub(super) fn tick_cli(&mut self, ctx: &egui::Context) {
        while let Some(job) = self
            .cli
            .as_ref()
            .and_then(|server| server.jobs.try_recv().ok())
        {
            let result = self.control(job.action, ctx);
            let reply = match result {
                Ok(result) => serde_json::json!({"ok":true,"result":result}),
                Err(error) => serde_json::json!({"ok":false,"error":error.to_string()}),
            };
            let _ = job.reply.try_send(reply);
        }
    }
    fn control(&mut self, action: Action, ctx: &egui::Context) -> Result<Value> {
        match action {
            Action::Status => {
                return Ok(
                    serde_json::json!({"running":true,"version":env!("CARGO_PKG_VERSION"),
                "logged_in": self.backend.is_some() && !self.guest, "unattended":self.unattended,
                "desktop_active":self.kind_busy(false),"camera_active":self.kind_busy(true),
                "updating":self.update_download.is_some() || self.update_install.is_some(),"update_status":self.update_notice}),
                );
            }
            Action::Show => {
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                if let Some(tray) = &self.tray {
                    tray.show();
                }
            }
            Action::Hide => ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false)),
            Action::Settings => {
                self.open_page(Page::Settings);
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                if let Some(tray) = &self.tray {
                    tray.show();
                }
            }
            Action::Quit => self.quit(ctx),
            Action::Logout => {
                self.sign_out()?;
            }
            Action::Disconnect => {
                if let Some(stop) = &self.stop {
                    stop.send_replace(true);
                }
                if let Some(stop) = &self.camera_stop {
                    stop.send_replace(true);
                }
            }
            Action::Connect { target, view_only } => {
                ensure!(!self.kind_busy(false), "已有桌面连接，请先 disconnect");
                ensure!(!target.is_empty() && target.len() <= 128, "设备 ID 无效");
                let backend = self
                    .backend
                    .clone()
                    .filter(|_| !self.guest)
                    .context("请先在 SnowRC 中登录账号")?;
                self.outgoing_camera = false;
                self.connection_mode(backend, None, target, None, view_only);
            }
            Action::Unattended { mode } => {
                ensure!(
                    self.background_change.is_none() && self.startup_init.is_none(),
                    "后台服务正在切换"
                );
                let desired = matches!(mode, Switch::On);
                let backend = self.backend.clone().filter(|_| !self.guest);
                ensure!(!desired || backend.is_some(), "请先在 SnowRC 中登录账号");
                let email = self.email.clone();
                self.background_change = Some(self.runtime.spawn(async move {
                    tokio::task::spawn_blocking(move || {
                        if desired {
                            background::enable(backend.context("请先登录")?.as_ref(), &email)?;
                        } else {
                            background::disable()?;
                        }
                        Ok(desired)
                    })
                    .await?
                }));
            }
            Action::Update {
                check,
                download_only,
            } => {
                ensure!(!(check && download_only), "--check 与 --download-only 不能同时使用");
                ensure!(
                    self.update_check.is_none()
                        && self.update_download.is_none()
                        && self.update_install.is_none(),
                    "已有更新任务"
                );
                self.cli_update_after_check = (!check).then_some(download_only);
                self.cli_download_only = download_only;
                self.update_progress = Arc::new(updater::Progress::default());
                self.available_update = None;
                self.prepared_update = None;
                self.update_notice = "正在检查更新…".into();
                self.update_check = Some(self.runtime.spawn(check_release()));
            }
        }
        Ok(
            serde_json::json!({"accepted":true,"message":"操作已提交，使用 control status 查看状态"}),
        )
    }
}

pub(crate) async fn dispatch(command: &crate::Command) -> Option<Result<()>> {
    if !matches!(
        command,
        crate::Command::Control { .. }
            | crate::Command::Update { .. }
            | crate::Command::Service { .. }
            | crate::Command::Logs { .. }
    ) {
        return None;
    }
    Some(async {
        let value = match command {
            crate::Command::Control { action } => match request(action)? {
                Some(value) => value,
                None if matches!(action, Action::Status) => serde_json::json!({"running":false,"version":env!("CARGO_PKG_VERSION")}),
                None if matches!(action, Action::Show) => {
                    std::process::Command::new(std::env::current_exe()?).arg("desktop").spawn()?;
                    serde_json::json!({"started":true})
                },
                None => bail!("SnowRC 界面未运行，请先执行 control show"),
            },
            crate::Command::Update { check, download_only } => {
                ensure!(!(*check && *download_only), "--check 与 --download-only 不能同时使用");
                if let Some(value) = request(&Action::Update { check: *check, download_only: *download_only })? { value }
                else if let Some(available) = check_release().await? {
                    let version = available.version.clone();
                    if *check { serde_json::json!({"update_available":true,"version":version}) }
                    else {
                        let prepared = updater::download(available, Arc::new(updater::Progress::default())).await?;
                        if !download_only { updater::install(&prepared)?; }
                        serde_json::json!({"version":version,"verified":true,"download_only":download_only,"path":prepared.staged,"restart_scheduled":!download_only})
                    }
                } else { serde_json::json!({"update_available":false,"version":env!("CARGO_PKG_VERSION")}) }
            },
            crate::Command::Service { action } => {
                match action {
                    ServiceAction::Status => {},
                    ServiceAction::Start => windows_service::start_input_service()?,
                    ServiceAction::Repair => windows_service::initialize()?,
                    ServiceAction::AutostartOn => windows_service::set_enabled(true)?,
                    ServiceAction::AutostartOff => { background::disable()?; windows_service::set_enabled(false)?; },
                }
                let (status, _) = windows_service::display_status();
                serde_json::json!({"installed":windows_service::installed(),"autostart":windows_service::enabled(),"status":status})
            },
            crate::Command::Logs { export } => {
                let path = if *export {
                    let service = windows_service::worker_executable().ok().and_then(|p| p.parent().map(|p| p.join("logs")));
                    crate::diagnostics::export_zip_quiet(service.as_deref())?
                } else { crate::diagnostics::folder() };
                serde_json::json!({"path":path})
            },
            _ => unreachable!(),
        };
        println!("{}", serde_json::to_string(&value)?);
        Ok(())
    }.await)
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    #[test]
    fn cli_parses_updates_and_viewing_without_creating_a_control_grant() {
        assert!(crate::Args::try_parse_from(["SnowRC", "update", "--check"]).is_ok());
        assert!(
            crate::Args::try_parse_from(["SnowRC", "update", "--check", "--download-only"])
                .is_err()
        );
        let args = crate::Args::try_parse_from([
            "SnowRC",
            "control",
            "connect",
            "device-id",
            "--view-only",
        ])
        .unwrap();
        assert!(matches!(
            args.command,
            crate::Command::Control {
                action: Action::Connect {
                    view_only: true,
                    ..
                }
            }
        ));
        assert!(serde_json::from_str::<Action>(r#"{"Execute":{"path":"cmd.exe"}}"#).is_err());
        assert!(
            serde_json::from_str::<Action>(
                r#"{"Connect":{"target":"id","view_only":true,"grant_control":true}}"#
            )
            .is_err()
        );
    }
    #[test]
    fn cli_pipe_roundtrip_and_drop_do_not_need_a_gui_or_touch_real_instances() -> Result<()> {
        let name = format!(r"\\.\pipe\SnowRC-control-test-{}", uuid::Uuid::new_v4());
        let server = Server::new_named(egui::Context::default(), &name)?;
        let client = std::thread::spawn(move || request_named(&Action::Status, &name));
        let job = server.jobs.recv_timeout(Duration::from_secs(3))?;
        assert!(matches!(job.action, Action::Status));
        job.reply
            .send(serde_json::json!({"ok":true,"result":{"running":true,"test_only":true}}))?;
        assert_eq!(client.join().unwrap()?.unwrap()["test_only"], true);
        let start = Instant::now();
        drop(server);
        assert!(start.elapsed() < Duration::from_secs(1));
        Ok(())
    }
}
