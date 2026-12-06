//! Explicitly authorized unattended desktop host, supervised by SCM across logon.
//! The independent process owns its network loop; closing egui cannot stop it.
use super::*;
use std::os::windows::fs::OpenOptionsExt;
use uuid::Uuid;

const CONFIG: &str = "unattended.dpapi";
const LOCK: &str = "unattended.lock";
const PAUSE: &str = "unattended.pause";
const STATE: &str = "unattended-state.json";
/// Local stop entry: the UI drops this marker, the host closes camera sharing.
const CAMERA_STOP: &str = "camera.stop";
const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";

#[derive(Serialize, Deserialize)]
pub(super) struct Config {
    generation: String,
    executable: PathBuf,
    profile: SavedDevice,
    /// Preferred camera symbolic link for unattended sharing; absent means the
    /// first enumerated device.
    #[serde(default)]
    camera: Option<String>,
}

#[derive(Default, Serialize, Deserialize)]
pub(super) struct State {
    pub generation: String,
    pub connected: bool,
    pub sharing: bool,
    /// Unattended camera sharing runs in the background host, not in egui.
    #[serde(default)]
    pub camera: bool,
    /// Device id of the viewer currently receiving the camera.
    #[serde(default)]
    pub camera_viewer: String,
    #[serde(default)]
    pub camera_device: String,
    pub message: String,
    updated: u64,
}

impl State {
    fn new(generation: &str, connected: bool, sharing: bool, message: &str) -> Self {
        Self {
            generation: generation.into(),
            connected,
            sharing,
            camera: false,
            camera_viewer: String::new(),
            camera_device: String::new(),
            message: message.into(),
            updated: now(),
        }
    }
    fn with_camera(mut self, in_use: Option<(String, String)>) -> Self {
        if let Some((viewer, device)) = in_use {
            self.camera = true;
            self.camera_viewer = viewer;
            self.camera_device = device;
        }
        self
    }
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn load(folder: &Path) -> Result<Config> {
    let config: Config = serde_json::from_slice(&dpapi(&fs::read(folder.join(CONFIG))?, false)?)?;
    ensure!(!config.profile.email.is_empty(), "访客模式不能开启无人值守");
    endpoint(&config.profile.origin)?;
    ensure!(
        !config.profile.credentials.token.is_empty(),
        "设备登录已失效"
    );
    ensure!(
        config.camera.as_ref().is_none_or(|id| id.len() <= 4096),
        "摄像头设备标识无效"
    );
    Ok(config)
}

fn lock(folder: &Path) -> std::io::Result<std::fs::File> {
    OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .share_mode(0)
        .open(folder.join(LOCK))
}

fn alive(folder: &Path) -> bool {
    matches!(lock(folder), Err(e) if e.raw_os_error() == Some(32))
}

fn registry(enabled: bool, executable: &Path) -> Result<()> {
    use windows_sys::Win32::{
        Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS},
        System::Registry::*,
    };
    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<_>>();
    let key_name = wide(RUN_KEY);
    let name = wide("SnowRCUnattended");
    let command = if enabled {
        let path = executable.to_str().context("程序路径无法编码")?;
        ensure!(!path.contains('"'), "程序路径无效");
        wide(&format!("\"{path}\" --snowrc-autostart-agent"))
    } else {
        Vec::new()
    };
    let mut key = std::ptr::null_mut();
    unsafe {
        let status = RegCreateKeyExW(
            HKEY_CURRENT_USER,
            key_name.as_ptr(),
            0,
            std::ptr::null(),
            0,
            KEY_SET_VALUE,
            std::ptr::null(),
            &mut key,
            std::ptr::null_mut(),
        );
        ensure!(
            status == ERROR_SUCCESS,
            "无法配置当前用户登录启动：{status}"
        );
        let status = if enabled {
            RegSetValueExW(
                key,
                name.as_ptr(),
                0,
                REG_SZ,
                command.as_ptr().cast(),
                (command.len() * 2) as u32,
            )
        } else {
            RegDeleteValueW(key, name.as_ptr())
        };
        RegCloseKey(key);
        ensure!(
            status == ERROR_SUCCESS || (!enabled && status == ERROR_FILE_NOT_FOUND),
            "无法更新后台启动设置：{status}"
        );
    }
    Ok(())
}

pub(super) fn enabled_for(origin: &str, device: &str) -> bool {
    data_folder()
        .ok()
        .and_then(|p| load(&p).ok())
        .is_some_and(|c| c.profile.origin == origin && c.profile.credentials.device == device)
}

pub(super) fn state() -> State {
    let Ok(folder) = data_folder() else {
        return State::default();
    };
    let Some(config) = load(&folder).ok() else {
        return State::default();
    };
    let read = |path: PathBuf| {
        fs::read(path)
            .ok()
            .and_then(|b| serde_json::from_slice::<State>(&b).ok())
            .filter(|s| s.generation == config.generation && now().saturating_sub(s.updated) < 10)
    };
    // The SCM-backed console agent publishes into the protected service folder;
    // a copied executable started without SCM publishes into the user profile.
    if windows_service::running()
        && let Some(state) = windows_service::system_host::state_path().ok().and_then(read)
    {
        return state;
    }
    read(folder.join(STATE)).unwrap_or_else(|| State {
        message: "后台进程未就绪，重新开启无人值守可重试。".into(),
        ..Default::default()
    })
}

pub(super) fn enable(backend: &Backend, email: &str) -> Result<()> {
    let credentials = backend.credentials.as_ref().context("请先登录账号")?;
    ensure!(!email.is_empty(), "请先登录账号");
    let folder = data_folder()?;
    let profile: SavedDevice = serde_json::from_slice(&dpapi(
        &fs::read(folder.join("desktop-device.dpapi"))?,
        false,
    )?)?;
    ensure!(
        profile.email == email
            && profile.origin == backend.url.origin().ascii_serialization()
            && profile.credentials.device == credentials.device
            && profile.credentials.token == credentials.token,
        "登录信息已变化，请重新登录后开启无人值守"
    );
    if !windows_service::enabled() || !windows_service::running() {
        windows_service::set_enabled(true)?;
    }
    if alive(&folder) {
        pause()?;
    }
    let executable = std::env::current_exe()?.canonicalize()?;
    // Keep the camera the user previously chose; re-enabling must not silently
    // switch the unattended device.
    let camera = load(&folder).ok().and_then(|previous| previous.camera);
    let config = Config {
        generation: Uuid::new_v4().to_string(),
        executable: executable.clone(),
        profile,
        camera,
    };
    fs::write(
        folder.join(CONFIG),
        dpapi(&serde_json::to_vec(&config)?, true)?,
    )?;
    let result = (|| {
        registry(false, &executable)?;
        // Send only the bounded grant to the authenticated SCM pipe. The service
        // encrypts its own copy under SYSTEM, independent of the user's profile.
        let service_config = load(&folder)?;
        windows_service::system_host::request(windows_service::system_host::Request::Enable {
            generation: service_config.generation,
            profile: service_config.profile,
            camera: service_config.camera,
        })
    })();
    if result.is_err() {
        let _ = disable();
    }
    result
}

pub(super) fn resume() -> Result<()> {
    let folder = data_folder()?;
    let config = load(&folder)?;
    if config.executable != std::env::current_exe()?.canonicalize()? {
        bail!("后台模式属于另一安装路径");
    }
    remove(&folder.join(PAUSE))?;
    windows_service::system_host::request(windows_service::system_host::Request::Enable {
        generation: config.generation,
        profile: config.profile,
        camera: config.camera,
    })?;
    Ok(())
}

/// Local stop entry for unattended camera sharing. The host that owns the
/// capture decides; this only drops a marker (or the protected SCM request).
pub(super) fn stop_camera() -> Result<()> {
    if windows_service::running() {
        return windows_service::system_host::request(
            windows_service::system_host::Request::StopCamera,
        );
    }
    let folder = data_folder()?;
    fs::write(folder.join(CAMERA_STOP), b"stop")?;
    Ok(())
}

/// Migrate a previously enabled logon host to the SCM-backed startup mode.
pub(super) fn restore() -> Result<()> {
    if (!windows_service::enabled() || !windows_service::running())
        && let Err(error) = windows_service::set_enabled(true)
    {
        disable()?;
        return Err(error.context("未启用服务自启，已关闭无人值守访问权限"));
    }
    registry(false, &PathBuf::new())?;
    resume()
}

fn remove(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

/// A bounded cooperative stop also releases the executable before an update.
pub(super) fn pause() -> Result<()> {
    let folder = data_folder()?;
    if !folder.join(CONFIG).exists() && !alive(&folder) {
        return Ok(());
    }
    if windows_service::running() {
        windows_service::system_host::request(windows_service::system_host::Request::Pause)?;
    }
    fs::write(folder.join(PAUSE), b"pause")?;
    for _ in 0..80 {
        if !alive(&folder) {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    bail!("后台连接尚未停止，请稍后重试")
}

pub(super) fn disable() -> Result<()> {
    let folder = data_folder()?;
    if windows_service::running() {
        windows_service::system_host::request(windows_service::system_host::Request::Disable)?;
    } else if windows_service::installed() {
        // A stopped service still owns a persisted grant. Start it to revoke;
        // never report success while access could return at the next boot.
        windows_service::start_for_revocation()?;
        windows_service::system_host::request(windows_service::system_host::Request::Disable)?;
    }
    // Delete permission first: even a failed registry cleanup cannot re-enable access.
    remove(&folder.join(CONFIG))?;
    if folder.exists() {
        fs::write(folder.join(PAUSE), b"pause")?;
    }
    registry(false, &PathBuf::new())?;
    for _ in 0..80 {
        if !alive(&folder) {
            remove(&folder.join(STATE))?;
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    bail!("无人值守已关闭，正在等待后台进程退出")
}

pub(crate) fn permitted(session: &Session, device: &str) -> bool {
    session.target == device
        && session.caller != device
        && session.unattended
        && !session.invitation
        && !session.camera
        && session.status == Status::Pending
}

/// Unattended camera requests need no local confirmation: the grant already
/// exists, and the server only promotes same-account requests to unattended.
pub(crate) fn permitted_camera(session: &Session, device: &str) -> bool {
    session.pending_camera_grant_for(device)
}

fn configured(folder: &Path, generation: &str) -> bool {
    !folder.join(PAUSE).exists()
        && load(folder).is_ok_and(|c| {
            c.generation == generation
                && fs::read(folder.join("desktop-device.dpapi"))
                    .ok()
                    .and_then(|b| dpapi(&b, false).ok())
                    .and_then(|b| serde_json::from_slice::<SavedDevice>(&b).ok())
                    .is_some_and(|saved| {
                        saved.origin == c.profile.origin
                            && saved.email == c.profile.email
                            && saved.credentials.device == c.profile.credentials.device
                            && saved.credentials.token == c.profile.credentials.token
                    })
        })
}

fn publish_state(folder: &Path, system: bool, state: &State) -> Result<()> {
    let bytes = serde_json::to_vec(state)?;
    let path = if system {
        windows_service::system_host::state_file(folder)
    } else {
        folder.join(STATE)
    };
    fs::write(path, bytes)?;
    Ok(())
}

pub(super) fn publish_system(
    folder: &Path,
    generation: &str,
    connected: bool,
    sharing: bool,
    message: &str,
) -> Result<()> {
    publish_state(
        folder,
        true,
        &State::new(generation, connected, sharing, message),
    )
}

async fn serve(
    backend: Arc<Backend>,
    session: String,
    mut stop: watch::Receiver<bool>,
    folder: PathBuf,
) -> Result<()> {
    crate::diagnostics::event("INFO", "unattended", Some(&session), "session_start", "");
    let mut peer = None;
    let result = tokio::select! {
        _ = stop.wait_for(|v| *v) => Ok(()),
        result = async {
            // Re-fetch before deciding; trust revocation and expiry are checked on the server too.
            let current = backend.session(&session).await?;
            ensure!(permitted(&current,&backend.credentials.as_ref().context("设备未登录")?.device), "无人值守请求已失效");
            // Capability describes this executable. Desktop availability is
            // checked by the capture worker and reported as a capture failure.
            backend.change(Request::Decide { id: session.clone(), accept: true, h264: true }).await?;
            peer = Some(backend.peer(&session).await?);
            remote::share(&backend,&session,peer.as_ref().unwrap(),if current.resume_control==Some(false) {Access::View}else{Access::Control},Arc::new(crate::network::Scheduler::default())).await
        } => result,
    };
    if let Err(error) = &result {
        crate::diagnostics::error("unattended", Some(&session), error);
    }
    crate::diagnostics::event("INFO", "unattended", Some(&session), "session_end", "");
    let paused = folder.join(PAUSE).exists() || folder.join("system-agent.pause").exists();
    let request = if *stop.borrow() && !paused {
        Request::End { id: session }
    } else {
        Request::Suspend { id: session }
    };
    let _ = backend.change(request).await;
    if let Some(peer) = peer {
        let _ = peer.close().await;
    }
    result
}

/// Resolve the camera used for an unattended session without activating it.
fn resolve_camera(preferred: Option<String>) -> Result<(String, String)> {
    let devices = crate::camera::devices()?;
    ensure!(
        !devices.is_empty(),
        "未检测到摄像头，请检查设备及 Windows 摄像头权限"
    );
    let chosen = preferred
        .and_then(|id| devices.iter().find(|device| device.id == id).cloned())
        .unwrap_or_else(|| devices[0].clone());
    Ok((chosen.id, chosen.name))
}

/// Unattended camera sharing. Runs on the supervised host, so closing the
/// window keeps the camera session alive.
async fn serve_camera(
    backend: Arc<Backend>,
    session: String,
    mut stop: watch::Receiver<bool>,
    mut local_stop: watch::Receiver<bool>,
    folder: PathBuf,
    device: Option<String>,
    label: Arc<std::sync::Mutex<String>>,
) -> Result<()> {
    crate::diagnostics::event("INFO", "unattended_camera", Some(&session), "session_start", "");
    let chosen = match tokio::task::spawn_blocking(move || resolve_camera(device)).await {
        Ok(Ok(chosen)) => chosen,
        Ok(Err(error)) => {
            crate::diagnostics::error("unattended_camera", Some(&session), &error);
            // Fail the request instead of leaving the viewer waiting out its
            // approval timeout with no explanation.
            let _ = backend
                .change(Request::Decide {
                    id: session,
                    accept: false,
                    h264: false,
                })
                .await;
            return Err(error);
        }
        Err(error) => return Err(anyhow!("摄像头设备枚举任务失败：{error}")),
    };
    // The device name feeds the local in-use notice; capture itself only starts
    // inside share_camera, after the server confirms this session.
    if let Ok(mut current) = label.lock() {
        *current = chosen.1.clone();
    }
    let mut peer = None;
    let result = tokio::select! {
        _ = stop.wait_for(|v| *v) => Ok(()),
        _ = local_stop.wait_for(|v| *v) => Ok(()),
        result = async {
            let current = backend.session(&session).await?;
            let device_id = backend.credentials.as_ref().context("设备未登录")?.device.clone();
            ensure!(permitted_camera(&current, &device_id), "无人值守摄像头请求已失效");
            backend.change(Request::Decide { id: session.clone(), accept: true, h264: true }).await?;
            peer = Some(backend.peer(&session).await?);
            // Microphone needs its own consent, so an unattended session never
            // holds a host audio handle: requests expire unanswered.
            let (microphone, audio) = remote::host_audio_pair();
            drop(microphone);
            remote::share_camera(
                &backend,
                &session,
                peer.as_ref().unwrap(),
                chosen.0.clone(),
                audio,
                Arc::new(crate::network::Scheduler::default()),
            )
            .await
        } => result,
    };
    if let Err(error) = &result {
        crate::diagnostics::error("unattended_camera", Some(&session), error);
    }
    crate::diagnostics::event("INFO", "unattended_camera", Some(&session), "session_end", "");
    // 本机停止或关闭无人值守时彻底结束；仅网络中断时保留短期重连窗口。
    let paused = folder.join(PAUSE).exists() || folder.join("system-agent.pause").exists();
    let ending = *local_stop.borrow() || (*stop.borrow() && !paused);
    let _ = backend
        .change(if ending {
            Request::End {
                id: session.clone(),
            }
        } else {
            Request::Suspend {
                id: session.clone(),
            }
        })
        .await;
    if let Some(peer) = peer {
        let _ = peer.close().await;
    }
    result
}

async fn run_loop(folder: &Path, config: Config) -> Result<()> {
    run_host(folder, config, false).await
}

pub(super) async fn run_system(
    folder: &Path,
    grant: windows_service::system_host::Grant,
) -> Result<()> {
    run_host(
        folder,
        Config {
            generation: grant.generation,
            executable: std::env::current_exe()?,
            profile: grant.profile,
            camera: grant.camera,
        },
        true,
    )
    .await
}

async fn run_host(folder: &Path, config: Config, system: bool) -> Result<()> {
    let service_worker = windows_service::is_worker();
    let generation = config.generation;
    let device = config.profile.credentials.device.clone();
    let camera_device = config.camera;
    let backend = Arc::new(client(
        &config.profile.origin,
        Some(config.profile.credentials),
        config.profile.access_code,
    )?);
    let (stop, _) = watch::channel(false);
    let mut sharing: Option<Inbox<()>> = None;
    let mut camera_sharing: Option<Inbox<()>> = None;
    let mut camera_stop: Option<watch::Sender<bool>> = None;
    // (viewer device id, camera name published to the in-use notice)
    let mut camera_peer: Option<(String, Arc<std::sync::Mutex<String>>)> = None;
    let mut poll: Option<Inbox<Vec<Session>>> = None;
    let mut next = Instant::now();
    let mut message = "正在连接协调服务器".to_owned();
    let mut connected = false;
    let mut last_poll_error = None;
    let mut tick = tokio::time::interval(Duration::from_millis(250));
    while if system {
        windows_service::system_host::configured(folder, &generation)
    } else {
        configured(folder, &generation) && (!service_worker || windows_service::running())
    } {
        tick.tick().await;
        // The local stop entry only drops a marker; ending the session is this
        // host's job so the UI never needs the session's credentials.
        if folder.join(CAMERA_STOP).exists() {
            if camera_sharing.is_some()
                && let Some(sender) = camera_stop.take()
            {
                sender.send_replace(true);
                message = "本机已停止摄像头共享".into();
            }
            let _ = remove(&folder.join(CAMERA_STOP));
        }
        if camera_sharing.as_ref().is_some_and(|t| t.is_finished()) {
            let result = camera_sharing.take().unwrap().await;
            camera_stop = None;
            camera_peer = None;
            message = if matches!(result, Ok(Ok(()))) {
                "摄像头共享已结束，等待重连"
            } else {
                "上次摄像头连接已结束，等待重连"
            }
            .into();
            let state = State::new(&generation, connected, sharing.is_some(), &message);
            let _ = publish_state(folder, system, &state);
        }
        if sharing.as_ref().is_some_and(|t| t.is_finished()) {
            let result = sharing.take().unwrap().await;
            message = if matches!(result, Ok(Ok(()))) {
                "等待已授权设备连接"
            } else {
                "上次连接已结束，等待重连"
            }
            .into();
        }
        if poll.as_ref().is_some_and(|t| t.is_finished()) {
            match poll
                .take()
                .unwrap()
                .await
                .context("后台轮询任务退出")
                .and_then(|v| v)
            {
                Ok(pending) => {
                    if last_poll_error.take().is_some() {
                        crate::diagnostics::event("INFO", "unattended_poll", None, "recovered", "");
                    }
                    connected = true;
                    if sharing.is_none() {
                        message = "等待已授权设备连接".into();
                        if let Some(session) = pending.iter().find(|s| permitted(s, &device)) {
                            sharing = Some(tokio::spawn(serve(
                                backend.clone(),
                                session.id.clone(),
                                stop.subscribe(),
                                folder.to_owned(),
                            )));
                            message = "无人值守桌面连接中".into();
                        }
                    }
                    // 无人值守摄像头不需要本机确认：服务器只会把同账号且
                    // 已登记摄像头就绪心跳的请求提升为无人值守会话。
                    if camera_sharing.is_none()
                        && let Some(session) = pending.iter().find(|s| permitted_camera(s, &device))
                    {
                        let (sender, receiver) = watch::channel(false);
                        let label = Arc::new(std::sync::Mutex::new(String::new()));
                        camera_stop = Some(sender);
                        camera_peer = Some((session.caller.clone(), label.clone()));
                        camera_sharing = Some(tokio::spawn(serve_camera(
                            backend.clone(),
                            session.id.clone(),
                            stop.subscribe(),
                            receiver,
                            folder.to_owned(),
                            camera_device.clone(),
                            label,
                        )));
                        message = "无人值守摄像头连接中".into();
                    }
                }
                Err(error) => {
                    let detail = format!("{error:#}");
                    if last_poll_error.as_ref() != Some(&detail) {
                        crate::diagnostics::error("unattended_poll", None, &error);
                        last_poll_error = Some(detail);
                    }
                    connected = false;
                    message = "协调服务暂不可用，正在重试".into();
                }
            }
            next = Instant::now() + Duration::from_secs(if connected { 2 } else { 5 });
            let in_use = camera_peer.as_ref().map(|(viewer, label)| {
                (
                    viewer.clone(),
                    label.lock().map(|name| name.clone()).unwrap_or_default(),
                )
            });
            let state =
                State::new(&generation, connected, sharing.is_some(), &message).with_camera(in_use);
            publish_state(folder, system, &state)?;
        }
        if poll.is_none() && Instant::now() >= next {
            let backend = backend.clone();
            poll = Some(tokio::spawn(async move {
                // 摄像头能力心跳先发：服务器据此把待处理摄像头请求提升为
                // 无人值守，随后再取最新待处理列表。
                let _: Result<Vec<Session>> = backend
                    .call(Request::Pending {
                        ready: Some(snow_rc::protocol::Receiver::Camera),
                    })
                    .await;
                backend
                    .call(Request::Pending {
                        ready: Some(snow_rc::protocol::Receiver::Desktop),
                    })
                    .await
            }));
        }
    }
    stop.send_replace(true);
    if let Some(sender) = camera_stop.take() {
        sender.send_replace(true);
    }
    if let Some(task) = poll {
        task.abort();
    }
    if let Some(mut task) = sharing
        && timeout(Duration::from_secs(6), &mut task).await.is_err()
    {
        task.abort();
    }
    if let Some(mut task) = camera_sharing
        && timeout(Duration::from_secs(6), &mut task).await.is_err()
    {
        task.abort();
    }
    remove(&if system {
        windows_service::system_host::state_file(folder)
    } else {
        folder.join(STATE)
    })?;
    remove(&folder.join(CAMERA_STOP))?;
    Ok(())
}

pub(crate) fn entry(runtime: &tokio::runtime::Runtime) -> Result<bool> {
    let Some(argument) = std::env::args().nth(1) else {
        return Ok(false);
    };
    if argument == "--snowrc-migrate-install" {
        let args: Vec<_> = std::env::args_os().collect();
        ensure!(args.len() == 3, "安装迁移参数无效");
        let folder = data_folder()?;
        let path = folder.join(CONFIG);
        if !path.exists() { return Ok(true); }
        let mut config = load(&folder)?;
        let previous = PathBuf::from(&args[2]).join("SnowRC.exe").canonicalize()?;
        ensure!(config.executable.canonicalize()? == previous, "无人值守配置不属于旧安装目录，未修改配置");
        config.executable = std::env::current_exe()?.canonicalize()?;
        // Only retarget the installed program. Account, generation and grants
        // stay unchanged; the user-bound record remains DPAPI protected.
        let bytes = dpapi(&serde_json::to_vec(&config)?, true)?;
        let temporary = folder.join(format!("install-migration-{}.tmp", Uuid::new_v4()));
        fs::write(&temporary, bytes)?;
        fs::rename(&temporary, &path)?;
        return Ok(true);
    }
    if !matches!(
        argument.as_str(),
        "--snowrc-unattended-agent"
            | "--snowrc-service-agent"
            | "--snowrc-autostart-agent"
            | "--snowrc-stop-agent"
            | "--snowrc-disable-agent"
    ) {
        return Ok(false);
    }
    ensure!(std::env::args_os().len() == 2, "后台参数无效");
    let folder = data_folder()?;
    if argument == "--snowrc-disable-agent" {
        if let Ok(config) = load(&folder)
            && config.executable != std::env::current_exe()?.canonicalize()?
        {
            return Ok(true);
        }
        disable()?;
        windows_service::uninstall()?;
        return Ok(true);
    }
    if argument == "--snowrc-service-agent" {
        ensure!(
            windows_service::is_worker(),
            "会话代理必须使用受保护的服务程序"
        );
        fs::create_dir_all(&folder)?;
        let _exclusive = match lock(&folder) {
            Ok(file) => file,
            Err(e) if e.raw_os_error() == Some(32) => return Ok(true),
            Err(e) => return Err(e.into()),
        };
        loop {
            if folder.join(PAUSE).exists() || !windows_service::running() {
                return Ok(true);
            }
            if let Ok(config) = load(&folder) {
                runtime.block_on(run_loop(&folder, config))?;
                return Ok(true);
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    }
    let Ok(config) = load(&folder) else {
        return Ok(true);
    };
    if config.executable != std::env::current_exe()?.canonicalize()? {
        return Ok(true);
    }
    if argument == "--snowrc-stop-agent" {
        pause()?;
        return Ok(true);
    }
    let _exclusive = match lock(&folder) {
        Ok(file) => file,
        Err(e) if e.raw_os_error() == Some(32) => return Ok(true),
        Err(e) => return Err(e.into()),
    };
    if argument == "--snowrc-autostart-agent" {
        remove(&folder.join(PAUSE))?;
    }
    // A previous update can leave a pause marker. Startup does not silently bypass it.
    runtime.block_on(run_loop(&folder, config))?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test]
    async fn headless_host_retries_and_revoking_permission_closes_the_session() -> Result<()> {
        use axum::{Json, Router, extract::State, routing::post};
        use std::sync::Mutex;
        #[derive(Default)]
        struct Calls {
            polls: AtomicUsize,
            decisions: Mutex<Vec<String>>,
            ended: AtomicUsize,
        }
        async fn handler(
            State(calls): State<Arc<Calls>>,
            Json(request): Json<Value>,
        ) -> (axum::http::StatusCode, Json<Value>) {
            let status = axum::http::StatusCode::OK;
            let session = |id: &str, unattended: bool, camera: bool, state: &str| {
                serde_json::json!({
                    "id":id,"caller":"trusted","target":"host","unattended":unattended,"camera":camera,
                    "status":state,"offer":null,"answer":null
                })
            };
            match request["op"].as_str().unwrap_or_default() {
                "pending" if calls.polls.fetch_add(1, Ordering::SeqCst) == 0 => (
                    axum::http::StatusCode::SERVICE_UNAVAILABLE,
                    Json(serde_json::json!({"error":"test transient outage"})),
                ),
                "pending" => (
                    status,
                    Json(serde_json::json!([
                        session("attended", false, false, "pending"),
                        session("approved-desktop", true, false, "pending")
                    ])),
                ),
                "session" => (
                    status,
                    Json(session(
                        "approved-desktop",
                        true,
                        false,
                        if calls.decisions.lock().unwrap().is_empty() {
                            "pending"
                        } else {
                            "approved"
                        },
                    )),
                ),
                "decide" => {
                    calls
                        .decisions
                        .lock()
                        .unwrap()
                        .push(request["id"].as_str().unwrap().into());
                    (status, Json(serde_json::json!({})))
                }
                "ice" => {
                    // Keep setup in flight until permission is revoked. This
                    // lifecycle test must not depend on local capture hardware.
                    sleep(Duration::from_secs(30)).await;
                    (status, Json(serde_json::json!([])))
                }
                "end" => {
                    calls.ended.fetch_add(1, Ordering::SeqCst);
                    (status, Json(serde_json::json!({})))
                }
                _ => (
                    axum::http::StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({})),
                ),
            }
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let origin = format!("http://{}", listener.local_addr()?);
        let calls = Arc::new(Calls::default());
        let app = Router::new()
            .route("/v1/auth/client", post(handler))
            .with_state(calls.clone());
        let server = tokio::spawn(async move { axum::serve(listener, app).await });
        let folder = std::env::temp_dir().join(format!("snowrc-headless-{}", Uuid::new_v4()));
        fs::create_dir(&folder)?;
        let config = Config {
            generation: "qa".into(),
            executable: std::env::current_exe()?,
            profile: SavedDevice {
                origin,
                email: "owner@example.com".into(),
                credentials: Credentials {
                    device: "host".into(),
                    token: "test-only-token".into(),
                },
                access_code: None,
            },
            camera: None,
        };
        fs::write(
            folder.join(CONFIG),
            dpapi(&serde_json::to_vec(&config)?, true)?,
        )?;
        fs::write(
            folder.join("desktop-device.dpapi"),
            dpapi(&serde_json::to_vec(&config.profile)?, true)?,
        )?;
        let host_folder = folder.clone();
        let host = tokio::spawn(async move { run_loop(&host_folder, config).await });
        timeout(Duration::from_secs(12), async {
            while calls.decisions.lock().unwrap().is_empty() {
                sleep(Duration::from_millis(50)).await;
            }
        })
        .await?;
        assert!(
            calls.polls.load(Ordering::SeqCst) >= 2,
            "a transient outage must be retried without a GUI"
        );
        assert_eq!(
            *calls.decisions.lock().unwrap(),
            vec!["approved-desktop"],
            "attended requests must never be auto-approved"
        );
        fs::remove_file(folder.join(CONFIG))?;
        timeout(Duration::from_secs(8), host).await???;
        assert_eq!(
            calls.ended.load(Ordering::SeqCst),
            1,
            "turning the mode off must close its active session"
        );
        assert!(!folder.join(STATE).exists());
        server.abort();
        fs::remove_dir_all(folder)?;
        Ok(())
    }
    #[test]
    fn only_unattended_desktop_for_this_device_can_be_auto_approved() {
        let mut session = Session {
            resume_control: None,
            h264: false,
            invitation: false,
            id: "test".into(),
            caller: "trusted".into(),
            target: "host".into(),
            unattended: true,
            camera: false,
            status: Status::Pending,
            offer: None,
            answer: None,
        };
        assert!(permitted(&session, "host"));
        session.camera = true;
        assert!(!permitted(&session, "host"));
        session.camera = false;
        session.unattended = false;
        assert!(!permitted(&session, "host"));
        session.unattended = true;
        session.target = "other".into();
        assert!(!permitted(&session, "host"));
        session.target = "host".into();
        session.status = Status::Closed;
        assert!(!permitted(&session, "host"));
    }
    #[test]
    fn unattended_camera_is_auto_approved_without_local_confirmation() {
        let mut session = Session {
            resume_control: None,
            h264: false,
            invitation: false,
            id: "cam".into(),
            caller: "trusted".into(),
            target: "host".into(),
            unattended: true,
            camera: true,
            status: Status::Pending,
            offer: None,
            answer: None,
        };
        // 无人值守摄像头不需要本机点击确认，也不再要求界面窗口可见。
        assert!(permitted_camera(&session, "host"));
        assert!(!permitted(&session, "host"));
        assert!(
            !permitted_camera(&session, "trusted"),
            "发起端不能给自己授权"
        );
        session.invitation = true;
        assert!(!permitted_camera(&session, "host"), "邀请请求仍需本机确认");
        session.invitation = false;
        session.unattended = false;
        assert!(
            !permitted_camera(&session, "host"),
            "有人值守摄像头仍需本机确认"
        );
        session.unattended = true;
        session.status = Status::Approved;
        assert!(!permitted_camera(&session, "host"));
    }
    #[test]
    fn local_stop_marker_ends_only_the_camera_session() -> Result<()> {
        let folder = std::env::temp_dir().join(format!("snowrc-camera-{}", Uuid::new_v4()));
        fs::create_dir(&folder)?;
        assert!(!folder.join(CAMERA_STOP).exists());
        fs::write(folder.join(CAMERA_STOP), b"stop")?;
        assert!(folder.join(CAMERA_STOP).exists(), "界面只写停止标记");
        remove(&folder.join(CAMERA_STOP))?;
        assert!(!folder.join(CAMERA_STOP).exists(), "宿主停止后清除标记");
        assert!(!folder.join(PAUSE).exists(), "桌面共享不受影响");
        fs::remove_dir_all(folder)?;
        Ok(())
    }
    #[test]
    fn state_records_the_camera_in_use_notice() {
        let state = State::new("gen", true, false, "摄像头连接中")
            .with_camera(Some(("viewer-id".into(), "Integrated Camera".into())));
        assert!(state.camera);
        assert_eq!(state.camera_viewer, "viewer-id");
        assert_eq!(state.camera_device, "Integrated Camera");
        let idle = State::new("gen", true, false, "等待");
        assert!(!idle.camera, "没有摄像头会话时不显示使用提示");
        // 旧版状态文件没有摄像头字段，必须按未共享处理。
        let legacy: State = serde_json::from_str(
            r#"{"generation":"gen","connected":true,"sharing":false,"message":"x","updated":0}"#,
        )
        .unwrap();
        assert!(!legacy.camera && legacy.camera_viewer.is_empty());
    }
    #[test]
    fn permission_is_dpapi_protected_and_missing_corrupt_or_changed_config_fails_closed()
    -> Result<()> {
        let folder = std::env::temp_dir().join(format!("snowrc-background-{}", Uuid::new_v4()));
        fs::create_dir(&folder)?;
        let config = Config {
            generation: "first".into(),
            executable: std::env::current_exe()?,
            profile: SavedDevice {
                origin: "https://example.com".into(),
                email: "owner@example.com".into(),
                credentials: Credentials {
                    device: "host".into(),
                    token: "secret-token".into(),
                },
                access_code: None,
            },
            camera: None,
        };
        assert!(!configured(&folder, "first"));
        let bytes = dpapi(&serde_json::to_vec(&config)?, true)?;
        assert!(!String::from_utf8_lossy(&bytes).contains("secret-token"));
        fs::write(folder.join(CONFIG), bytes)?;
        fs::write(
            folder.join("desktop-device.dpapi"),
            dpapi(&serde_json::to_vec(&config.profile)?, true)?,
        )?;
        assert!(configured(&folder, "first"));
        assert!(!configured(&folder, "other"));
        let guard = lock(&folder)?;
        assert!(alive(&folder));
        drop(guard);
        assert!(!alive(&folder));
        fs::write(folder.join(PAUSE), b"pause")?;
        assert!(!configured(&folder, "first"));
        fs::remove_file(folder.join(PAUSE))?;
        fs::write(folder.join(CONFIG), b"damaged")?;
        assert!(!configured(&folder, "first"));
        fs::remove_dir_all(folder)?;
        Ok(())
    }
}
