//! Narrow, session-bound input broker. No shell, file operations or arbitrary
//! process launch is exposed. Credentials never enter arguments or log messages.
use super::*;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Authorization {
    url: String,
    credentials: Credentials,
    access_code: Option<String>,
    id: String,
    control: bool,
}

fn name(nonce: &str) -> String {
    format!(r"\\.\pipe\SnowRC-input-{nonce}")
}

fn write(pipe: HANDLE, bytes: &[u8]) -> Result<()> {
    ensure!(bytes.len() <= LIMIT, "输入代理消息过大");
    let mut written = 0;
    ensure!(
        unsafe {
            WriteFile(
                pipe,
                bytes.as_ptr(),
                bytes.len() as u32,
                &mut written,
                null_mut(),
            )
        } != 0
            && written as usize == bytes.len(),
        "输入代理通道已关闭"
    );
    Ok(())
}

fn read(pipe: HANDLE, limit: usize) -> Result<Option<Vec<u8>>> {
    let mut data = vec![0; limit];
    let mut count = 0;
    if unsafe {
        ReadFile(
            pipe,
            data.as_mut_ptr(),
            limit as u32,
            &mut count,
            null_mut(),
        )
    } != 0
    {
        ensure!(count != 0, "输入代理通道已关闭");
        return Ok(Some(data[..count as usize].to_vec()));
    }
    ensure!(
        unsafe { GetLastError() } == ERROR_NO_DATA
            && unsafe { PeekNamedPipe(pipe, null_mut(), 0, null_mut(), null_mut(), null_mut()) }
                != 0,
        "输入代理通道已关闭或消息无效"
    );
    Ok(None)
}

fn wait_read(pipe: HANDLE, limit: usize, duration: Duration) -> Result<Vec<u8>> {
    let deadline = Instant::now() + duration;
    loop {
        if let Some(data) = read(pipe, limit)? {
            return Ok(data);
        }
        ensure!(Instant::now() < deadline, "输入代理响应超时");
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// Constructed only for an approved host session. Viewing may use privileged
/// capture, but its agent never creates an input worker.
pub(crate) fn authorization(backend: &Backend, id: &str) -> Result<Authorization> {
    let credentials = backend
        .credentials
        .as_ref()
        .context("输入代理缺少设备凭据")?;
    Ok(Authorization {
        url: backend.url.to_string(),
        credentials: Credentials {
            device: credentials.device.clone(),
            token: credentials.token.clone(),
        },
        access_code: backend.access_code.clone(),
        id: id.into(),
        control: false,
    })
}

pub(crate) struct Client {
    pipe: Handle,
}
// A uniquely owned Windows pipe handle may move between Tokio workers. Access
// is exclusive; no impersonation or desktop attachment happens in this client.
unsafe impl Send for Client {}
impl Client {
    pub(crate) fn connect(auth: Authorization) -> Result<Self> {
        let nonce = uuid::Uuid::new_v4().to_string();
        let expected_pid = super::request_input(nonce.clone())?;
        let deadline = Instant::now() + Duration::from_secs(8);
        let pipe = loop {
            let raw = unsafe {
                CreateFileW(
                    wide(&name(&nonce)).as_ptr(),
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
            if raw != INVALID_HANDLE_VALUE {
                break handle(raw)?;
            }
            ensure!(
                Instant::now() < deadline,
                "服务输入代理未就绪，请更新或修复后台服务"
            );
            std::thread::sleep(Duration::from_millis(10));
        };
        // Authenticate the protected SYSTEM executable before sending secrets.
        unsafe {
            let mut pid = 0;
            ensure!(
                GetNamedPipeServerProcessId(pipe.0, &mut pid) != 0 && pid == expected_pid,
                "输入代理与系统服务启动的进程不匹配"
            );
            let mode = PIPE_READMODE_MESSAGE | PIPE_NOWAIT;
            ensure!(
                SetNamedPipeHandleState(pipe.0, &mode, null(), null()) != 0,
                "输入代理通道初始化失败"
            );
        }
        write(pipe.0, &serde_json::to_vec(&auth)?)?;
        Self::response(&pipe, Duration::from_secs(8))?;
        Ok(Self { pipe })
    }
    fn response(pipe: &Handle, deadline: Duration) -> Result<()> {
        let error: Option<String> = serde_json::from_slice(&wait_read(pipe.0, 2048, deadline)?)?;
        if let Some(error) = error {
            bail!("{error}");
        }
        Ok(())
    }
}

fn allowed(session: &Session, device: &str, permission: bool) -> bool {
    permission
        && session.status == Status::Approved
        && session.target == device
        && session.caller != device
        && !session.camera
        && session.resume_control != Some(false)
}

async fn check(backend: &Backend, id: &str) -> Result<()> {
    let session = backend.session(id).await?;
    let permission: bool = backend
        .call(crate::Request::InputPermission { id: id.into() })
        .await?;
    ensure!(
        allowed(
            &session,
            &backend.credentials.as_ref().context("缺少设备身份")?.device,
            permission
        ),
        "会话未授权桌面控制或授权已撤销"
    );
    Ok(())
}

async fn check_view(backend: &Backend, id: &str) -> Result<()> {
    let session = backend.session(id).await?;
    ensure!(
        session.status == Status::Approved
            && !session.camera
            && session.target == backend.credentials.as_ref().context("缺少设备身份")?.device
            && session.caller != session.target,
        "会话未授权桌面观看"
    );
    Ok(())
}

pub(crate) async fn share(backend: &Backend, id: &str, control: bool) -> Result<()> {
    let mut auth = authorization(backend, id)?;
    auth.control = control;
    let client = tokio::task::spawn_blocking(move || Client::connect(auth)).await??;
    loop {
        if let Some(data) = read(client.pipe.0, 2048)? {
            let error: Option<String> = serde_json::from_slice(&data)?;
            if let Some(error) = error {
                bail!("{error}");
            }
            return Ok(());
        }
        // Dropping this future closes the pipe and cancels the privileged host.
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

pub(crate) fn entry(runtime: &tokio::runtime::Runtime) -> Result<bool> {
    if std::env::args().nth(1).as_deref() != Some("--snowrc-input-agent") {
        return Ok(false);
    }
    let args: Vec<_> = std::env::args().collect();
    ensure!(is_system() && args.len() == 4, "输入代理身份无效");
    let nonce = &args[2];
    ensure!(uuid::Uuid::parse_str(nonce).is_ok(), "输入代理标识无效");
    let pid: u32 = args[3].parse()?;
    let executable = std::env::current_exe()?.canonicalize()?;
    let folder = executable.parent().context("服务目录无效")?;
    let owner: Owner = serde_json::from_slice(&fs::read(folder.join("owner.json"))?)?;
    ensure!(
        executable == worker(&owner.sid)?.canonicalize()?,
        "输入代理路径无效"
    );
    let process =
        handle(unsafe { OpenProcess(SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) })?;
    let mut session = 0;
    let mut own_session = 0;
    ensure!(
        unsafe { ProcessIdToSessionId(pid, &mut session) } != 0
            && unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut own_session) } != 0
            && session == own_session
            && session != 0,
        "输入代理用户会话不匹配"
    );
    let descriptor = Descriptor::new(&pipe_sddl(&owner.sid))?;
    let attributes = descriptor.attributes();
    let pipe = handle(unsafe {
        CreateNamedPipeW(
            wide(&name(nonce)).as_ptr(),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_MESSAGE | PIPE_READMODE_MESSAGE | PIPE_NOWAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            LIMIT as u32,
            LIMIT as u32,
            0,
            &attributes,
        )
    })?;
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        if unsafe { ConnectNamedPipe(pipe.0, null_mut()) } != 0
            || unsafe { GetLastError() } == ERROR_PIPE_CONNECTED
        {
            break;
        }
        ensure!(Instant::now() < deadline, "输入代理等待客户端超时");
        std::thread::sleep(Duration::from_millis(10));
    }
    let mut client = 0;
    ensure!(
        unsafe { GetNamedPipeClientProcessId(pipe.0, &mut client) } != 0 && client == pid,
        "输入代理客户端身份不匹配"
    );
    let auth: Authorization =
        serde_json::from_slice(&wait_read(pipe.0, LIMIT, Duration::from_secs(5))?)?;
    let url = Url::parse(&auth.url)?;
    let trusted = url.origin().ascii_serialization() == "https://rc.snoweven.com"
        || load(folder).is_ok_and(|grant| {
            Url::parse(&grant.profile.origin)
                .is_ok_and(|configured| configured.origin() == url.origin())
        });
    ensure!(
        trusted
            && url.scheme() == "https"
            && url.username().is_empty()
            && url.password().is_none()
            && matches!(url.path(), "/v1/auth/client" | "/v1/rpc")
            && url.query().is_none()
            && url.fragment().is_none(),
        "输入代理协调服务未受信任"
    );
    let backend = Backend {
        http: reqwest::Client::builder()
            .timeout(Duration::from_secs(3))
            .redirect(reqwest::redirect::Policy::none())
            .build()?,
        url,
        credentials: Some(auth.credentials),
        access_code: auth.access_code,
        diagnostics: folder.join("input-agent-network.log"),
    };
    let control = auth.control;
    let initial = runtime.block_on(async {
        if control {
            check(&backend, &auth.id).await
        } else {
            check_view(&backend, &auth.id).await
        }
    });
    write(
        pipe.0,
        &serde_json::to_vec(
            &initial
                .as_ref()
                .err()
                .map(|_| "桌面控制授权校验失败，请检查服务端与客户端版本"),
        )?,
    )?;
    initial?;
    SECURE_DESKTOP.store(true, Ordering::Relaxed);
    crate::remote::windows::set_input_session(&auth.id);
    crate::diagnostics::event(
        "INFO",
        "input_agent",
        Some(&auth.id),
        "authorized",
        &format!("session_id={session} client_pid={pid}"),
    );
    {
        let result = runtime.block_on(async {
            let peer = backend.peer(&auth.id).await?;
            let result = tokio::select! {
                result = crate::remote::share(&backend, &auth.id, &peer,
                    if control { crate::remote::Access::Control } else { crate::remote::Access::View },
                    Arc::new(crate::network::Scheduler::default())) => result,
                result = async {
                    loop {
                        if unsafe { WaitForSingleObject(process.0, 0) } != WAIT_TIMEOUT { return Ok::<(), anyhow::Error>(()); }
                        match read(pipe.0, 128) {
                            Ok(None) => {},
                            Ok(Some(_)) => bail!("输入代理收到未预期的消息"),
                            Err(_) => return Ok(()), // normal UI cancellation
                        }
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                } => result,
            };
            let _ = peer.close().await;
            result
        });
        if let Err(error) = &result {
            crate::diagnostics::error("service_desktop", Some(&auth.id), error);
        }
        let error = result
            .err()
            .map(|error| error.to_string().chars().take(384).collect::<String>());
        let _ = write(pipe.0, &serde_json::to_vec(&error)?);
        // Do not discard the final reply before the UI has consumed it.
        let until = Instant::now() + Duration::from_secs(2);
        while Instant::now() < until && read(pipe.0, 128).is_ok() {
            std::thread::sleep(Duration::from_millis(10));
        }
        return Ok(true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pipe_close_cancels_host_instead_of_looking_like_idle() -> Result<()> {
        let pipe_name = wide(&name(&uuid::Uuid::new_v4().to_string()));
        let server = handle(unsafe {
            CreateNamedPipeW(
                pipe_name.as_ptr(),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_TYPE_MESSAGE
                    | PIPE_READMODE_MESSAGE
                    | PIPE_NOWAIT
                    | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                2048,
                2048,
                0,
                null(),
            )
        })?;
        let client = handle(unsafe {
            CreateFileW(
                pipe_name.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                0,
                null(),
                OPEN_EXISTING,
                0,
                null_mut(),
            )
        })?;
        unsafe {
            ConnectNamedPipe(server.0, null_mut());
        }
        assert!(read(server.0, 128)?.is_none());
        write(client.0, b"null")?;
        assert_eq!(read(server.0, 128)?, Some(b"null".to_vec()));
        drop(client);
        assert!(read(server.0, 128).is_err());
        Ok(())
    }
    #[test]
    fn input_requires_host_control_and_live_desktop_session() {
        let mut session = Session {
            resume_control: None,
            h264: true,
            id: "test".into(),
            caller: "caller".into(),
            target: "host".into(),
            unattended: false,
            camera: false,
            invitation: true,
            status: Status::Approved,
            offer: None,
            answer: None,
        };
        assert!(allowed(&session, "host", true));
        assert!(!allowed(&session, "caller", true));
        assert!(!allowed(&session, "host", false));
        session.resume_control = Some(false);
        assert!(!allowed(&session, "host", true));
        session.resume_control = Some(true);
        session.camera = true;
        assert!(!allowed(&session, "host", true));
        session.camera = false;
        session.status = Status::Closed;
        assert!(!allowed(&session, "host", true));
    }
}
