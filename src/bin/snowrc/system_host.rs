//! Local, owner-ACL'd provisioning pipe. No shell commands, arbitrary paths or
//! executable arguments are accepted from the unelevated UI.
use super::*;
use std::{
    mem::{size_of, zeroed},
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Security::{Authorization::*, *},
    Storage::FileSystem::*,
    System::{JobObjects::*, Pipes::*, RemoteDesktop::*},
};

const LIMIT: usize = 60 * 1024;
const GRANT: &str = "system-grant.dpapi";
const STATE: &str = "system-state.json";
#[path = "input_agent.rs"]
pub(crate) mod input_agent;

pub(super) fn revoke_on_uninstall(folder: &Path) -> Result<()> {
    match fs::remove_file(folder.join(GRANT)) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}
static SECURE_DESKTOP: AtomicBool = AtomicBool::new(false);
pub(crate) fn secure_desktop_allowed() -> bool {
    SECURE_DESKTOP.load(Ordering::Relaxed)
}

fn enable_session_privilege() -> Result<()> {
    unsafe {
        let mut token = null_mut();
        ensure!(
            OpenProcessToken(
                GetCurrentProcess(),
                TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY,
                &mut token
            ) != 0,
            "无法配置系统会话权限"
        );
        let token = Handle(token);
        let mut luid = zeroed();
        ensure!(
            LookupPrivilegeValueW(null(), wide("SeTcbPrivilege").as_ptr(), &mut luid) != 0,
            "无法获取系统会话权限"
        );
        let privileges = TOKEN_PRIVILEGES {
            PrivilegeCount: 1,
            Privileges: [LUID_AND_ATTRIBUTES {
                Luid: luid,
                Attributes: SE_PRIVILEGE_ENABLED,
            }],
        };
        SetLastError(ERROR_SUCCESS);
        ensure!(
            AdjustTokenPrivileges(token.0, 0, &privileges, 0, null_mut(), null_mut()) != 0
                && GetLastError() == ERROR_SUCCESS,
            "系统服务缺少会话管理权限"
        );
    }
    Ok(())
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) enum Request {
    Enable {
        generation: String,
        profile: SavedDevice,
        #[serde(default)]
        camera: Option<String>,
    },
    Resume,
    Pause,
    Disable,
    /// Local stop entry for unattended camera sharing; never carries a target.
    StopCamera,
    InputAgent { nonce: String },
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Grant {
    pub generation: String,
    pub profile: SavedDevice,
    /// Preferred camera for unattended sharing; absent means the first device.
    #[serde(default)]
    pub camera: Option<String>,
}

struct Handle(HANDLE);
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
        "Windows 系统调用失败：{}",
        unsafe { GetLastError() }
    );
    Ok(Handle(value))
}

fn pipe_name(sid: &str) -> String {
    format!(r"\\.\pipe\{}-provision-v5", identity(sid))
}
fn pipe_sddl(sid: &str) -> String {
    // FILE_GENERIC_WRITE includes FILE_CREATE_PIPE_INSTANCE. Grant individual
    // data/attribute rights instead so the owner cannot create a rogue server.
    format!("D:P(A;;GA;;;SY)(A;;0x0012019b;;;{sid})")
}

struct Descriptor(PSECURITY_DESCRIPTOR);
impl Descriptor {
    fn new(sddl: &str) -> Result<Self> {
        let mut descriptor = null_mut();
        ensure!(
            unsafe {
                ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    wide(sddl).as_ptr(),
                    1,
                    &mut descriptor,
                    null_mut(),
                )
            } != 0,
            "安全描述符无效"
        );
        Ok(Self(descriptor))
    }
    fn attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.0,
            bInheritHandle: 0,
        }
    }
}
impl Drop for Descriptor {
    fn drop(&mut self) {
        unsafe {
            LocalFree(self.0);
        }
    }
}

pub(crate) fn is_system() -> bool {
    unsafe {
        let mut token = null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return false;
        }
        let token = Handle(token);
        let mut data = [0usize; 128];
        let mut needed = 0;
        GetTokenInformation(
            token.0,
            TokenUser,
            data.as_mut_ptr().cast(),
            size_of_val(&data) as u32,
            &mut needed,
        ) != 0
            && IsWellKnownSid(
                (*(data.as_ptr().cast::<TOKEN_USER>())).User.Sid,
                WinLocalSystemSid,
            ) != 0
    }
}

/// The SCM PID must match before any device credentials are sent. A local user
/// squatting the pipe name cannot impersonate the privileged service.
fn verify_server(pipe: HANDLE, sid: &str) -> Result<()> {
    struct ServiceHandle(SC_HANDLE);
    impl Drop for ServiceHandle {
        fn drop(&mut self) {
            unsafe {
                CloseServiceHandle(self.0);
            }
        }
    }
    unsafe {
        let manager = ServiceHandle(OpenSCManagerW(null(), null(), SC_MANAGER_CONNECT));
        ensure!(!manager.0.is_null(), "无法连接服务管理器");
        let service = ServiceHandle(OpenServiceW(
            manager.0,
            wide(&identity(sid)).as_ptr(),
            SERVICE_QUERY_STATUS,
        ));
        ensure!(!service.0.is_null(), "无法读取服务状态");
        let mut status: SERVICE_STATUS_PROCESS = zeroed();
        let mut needed = 0;
        ensure!(
            QueryServiceStatusEx(
                service.0,
                SC_STATUS_PROCESS_INFO,
                (&mut status as *mut SERVICE_STATUS_PROCESS).cast(),
                size_of::<SERVICE_STATUS_PROCESS>() as u32,
                &mut needed
            ) != 0,
            "无法验证后台服务"
        );
        let mut pid = 0;
        ensure!(
            GetNamedPipeServerProcessId(pipe, &mut pid) != 0
                && pid != 0
                && pid == status.dwProcessId
                && status.dwCurrentState == SERVICE_RUNNING,
            "后台服务身份不匹配"
        );
    }
    Ok(())
}

pub(crate) fn request(request: Request) -> Result<()> {
    let error: Option<String> = serde_json::from_slice(&exchange(request)?)?;
    if let Some(error) = error { bail!("{error}"); }
    Ok(())
}

fn request_input(nonce: String) -> Result<u32> {
    start_input_service()?;
    let reply: (Option<String>, u32) = serde_json::from_slice(&exchange(Request::InputAgent { nonce })?)?;
    ensure!(reply.0.is_none() && reply.1 != 0, "服务输入代理启动失败");
    Ok(reply.1)
}

fn exchange(request: Request) -> Result<Vec<u8>> {
    let sid = owner()?;
    let bytes = serde_json::to_vec(&request)?;
    ensure!(bytes.len() <= LIMIT, "无人值守配置过大");
    let deadline = Instant::now() + Duration::from_secs(8);
    let pipe = loop {
        let raw = unsafe {
            CreateFileW(
                wide(&pipe_name(&sid)).as_ptr(),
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
            "系统服务未就绪，请重新开启无人值守"
        );
        std::thread::sleep(Duration::from_millis(100));
    };
    verify_server(pipe.0, &sid)?;
    let mode = PIPE_READMODE_MESSAGE | PIPE_NOWAIT;
    ensure!(
        unsafe { SetNamedPipeHandleState(pipe.0, &mode, null(), null()) } != 0,
        "无法设置后台管道"
    );
    let mut written = 0;
    ensure!(
        unsafe {
            WriteFile(
                pipe.0,
                bytes.as_ptr(),
                bytes.len() as u32,
                &mut written,
                null_mut(),
            )
        } != 0
            && written as usize == bytes.len(),
        "无法提交无人值守配置"
    );
    let mut response = [0u8; 2048];
    loop {
        let mut read = 0;
        if unsafe {
            ReadFile(
                pipe.0,
                response.as_mut_ptr(),
                response.len() as u32,
                &mut read,
                null_mut(),
            )
        } != 0
            && read > 0
        {
            return Ok(response[..read as usize].to_vec());
        }
        ensure!(Instant::now() < deadline, "后台设置未得到系统服务确认");
        std::thread::sleep(Duration::from_millis(50));
    }
}

pub(crate) fn state_path() -> Result<PathBuf> {
    Ok(service_folder(&owner()?)?.join(STATE))
}

fn validate(grant: &Grant) -> Result<()> {
    ensure!(
        uuid::Uuid::parse_str(&grant.generation).is_ok(),
        "配置标识无效"
    );
    let url = endpoint(&grant.profile.origin)?;
    ensure!(
        url.scheme() == "https" && url.username().is_empty() && url.password().is_none(),
        "系统无人值守必须使用 HTTPS 服务"
    );
    ensure!(
        !grant.profile.email.is_empty()
            && grant.profile.email.len() <= 254
            && !grant.profile.credentials.token.is_empty()
            && grant.profile.credentials.token.len() <= 4096
            && !grant.profile.credentials.device.is_empty(),
        "设备登录配置无效"
    );
    ensure!(
        grant.camera.as_ref().is_none_or(|id| id.len() <= 4096),
        "摄像头设备标识无效"
    );
    Ok(())
}

fn load(folder: &Path) -> Result<Grant> {
    let bytes = fs::read(folder.join(GRANT))?;
    ensure!(bytes.len() <= LIMIT + 4096, "无人值守配置过大");
    let grant = serde_json::from_slice(&dpapi(&bytes, false)?)?;
    validate(&grant)?;
    Ok(grant)
}

fn store(folder: &Path, grant: &Grant) -> Result<()> {
    validate(grant)?;
    let protected = Descriptor::new("D:P(A;;FA;;;SY)(A;;FA;;;BA)")?;
    let attributes = protected.attributes();
    let bytes = dpapi(&serde_json::to_vec(grant)?, true)?;
    let path = folder.join("system-grant.new");
    // Recreate instead of opening a potentially differently ACL'd file.
    if path.exists() {
        fs::remove_file(&path)?;
    }
    let file = handle(unsafe {
        CreateFileW(
            wide(path.to_str().context("服务路径无效")?).as_ptr(),
            GENERIC_WRITE,
            0,
            &attributes,
            CREATE_NEW,
            FILE_ATTRIBUTE_NORMAL,
            null_mut(),
        )
    })?;
    let mut written = 0;
    ensure!(
        unsafe {
            WriteFile(
                file.0,
                bytes.as_ptr(),
                bytes.len() as u32,
                &mut written,
                null_mut(),
            )
        } != 0
            && written as usize == bytes.len(),
        "无法保存系统无人值守授权"
    );
    ensure!(
        unsafe { FlushFileBuffers(file.0) } != 0,
        "无法提交系统无人值守授权"
    );
    drop(file);
    ensure!(
        unsafe {
            MoveFileExW(
                wide(path.to_str().unwrap()).as_ptr(),
                wide(folder.join(GRANT).to_str().unwrap()).as_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        } != 0,
        "无法更新系统无人值守授权"
    );
    Ok(())
}

struct Agent {
    process: Handle,
    _job: Handle,
    session: u32,
}
impl Drop for Agent {
    fn drop(&mut self) {
        // Only our own fixed child handle, never a PID from an IPC request.
        unsafe {
            if WaitForSingleObject(self.process.0, 2000) == WAIT_TIMEOUT {
                TerminateProcess(self.process.0, 0);
                WaitForSingleObject(self.process.0, 1000);
            }
        }
    }
}
impl Agent {
    fn start(sid: &str, session: u32) -> Result<Self> {
        Self::launch(sid, session, "--snowrc-system-agent")
    }
    fn launch(sid: &str, session: u32, arguments: &str) -> Result<Self> {
        ensure!(
            is_system() && session != 0 && session != u32::MAX,
            "系统会话不可用"
        );
        unsafe {
            let mut original = null_mut();
            ensure!(
                OpenProcessToken(
                    GetCurrentProcess(),
                    TOKEN_DUPLICATE | TOKEN_QUERY,
                    &mut original
                ) != 0,
                "无法读取系统令牌"
            );
            let original = Handle(original);
            let mut token = null_mut();
            ensure!(
                DuplicateTokenEx(
                    original.0,
                    TOKEN_ALL_ACCESS,
                    null(),
                    SecurityImpersonation,
                    TokenPrimary,
                    &mut token
                ) != 0,
                "无法创建桌面代理令牌"
            );
            let token = Handle(token);
            ensure!(
                SetTokenInformation(
                    token.0,
                    TokenSessionId,
                    (&session as *const u32).cast(),
                    size_of::<u32>() as u32
                ) != 0,
                "无法绑定控制台会话"
            );
            let executable = worker(sid)?;
            let executable = wide(executable.to_str().context("服务程序路径无效")?);
            let mut command = wide(&format!("SnowRCService.exe {arguments}"));
            let mut desktop = wide("winsta0\\default");
            let mut startup: STARTUPINFOW = zeroed();
            startup.cb = size_of::<STARTUPINFOW>() as u32;
            startup.lpDesktop = desktop.as_mut_ptr();
            startup.dwFlags = STARTF_USESHOWWINDOW;
            startup.wShowWindow = SW_HIDE as u16;
            let mut process: PROCESS_INFORMATION = zeroed();
            ensure!(
                CreateProcessAsUserW(
                    token.0,
                    executable.as_ptr(),
                    command.as_mut_ptr(),
                    null(),
                    null(),
                    0,
                    CREATE_SUSPENDED | CREATE_NO_WINDOW,
                    null(),
                    wide(service_folder(sid)?.to_str().context("服务目录无效")?).as_ptr(),
                    &startup,
                    &mut process
                ) != 0,
                "无法启动控制台系统代理：{}",
                GetLastError()
            );
            let process_handle = Handle(process.hProcess);
            let thread = Handle(process.hThread);
            let assigned = (|| -> Result<Handle> {
                let job = handle(CreateJobObjectW(null(), null()))?;
                let mut limit: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = zeroed();
                limit.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                ensure!(
                    SetInformationJobObject(
                        job.0,
                        JobObjectExtendedLimitInformation,
                        (&limit as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                        size_of_val(&limit) as u32
                    ) != 0
                        && AssignProcessToJobObject(job.0, process_handle.0) != 0,
                    "无法监督系统桌面代理"
                );
                ensure!(ResumeThread(thread.0) != u32::MAX, "无法运行系统桌面代理");
                Ok(job)
            })();
            match assigned {
                Ok(job) => Ok(Self {
                    process: process_handle,
                    _job: job,
                    session,
                }),
                Err(error) => {
                    TerminateProcess(process_handle.0, 1);
                    Err(error)
                }
            }
        }
    }
}

pub(crate) struct Supervisor {
    sid: String,
    folder: PathBuf,
    pipe: Handle,
    connection: Option<Instant>,
    reply: Option<Vec<u8>>,
    paused: bool,
    agent: Option<Agent>,
    retry: Instant,
    inputs: Vec<Agent>,
}
impl Supervisor {
    pub(crate) fn new(sid: &str) -> Result<Self> {
        ensure!(
            is_system() && valid_sid(sid),
            "后台服务必须使用 LocalSystem"
        );
        enable_session_privilege()?;
        let descriptor = Descriptor::new(&pipe_sddl(sid))?;
        let attributes = descriptor.attributes();
        let pipe = handle(unsafe {
            CreateNamedPipeW(
                wide(&pipe_name(sid)).as_ptr(),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_TYPE_MESSAGE
                    | PIPE_READMODE_MESSAGE
                    | PIPE_NOWAIT
                    | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                LIMIT as u32 + 4096,
                LIMIT as u32 + 4096,
                0,
                &attributes,
            )
        })?;
        let folder = service_folder(sid)?;
        let _ = fs::remove_file(folder.join("system-agent.pause"));
        Ok(Self {
            sid: sid.into(),
            folder,
            pipe,
            connection: None,
            reply: None,
            paused: false,
            agent: None,
            retry: Instant::now(),
            inputs: Vec::new(),
        })
    }
    fn apply(&mut self, request: Request) -> Result<()> {
        match request {
            Request::InputAgent { nonce } => {
                ensure!(uuid::Uuid::parse_str(&nonce).is_ok(), "输入代理标识无效");
                self.inputs.retain(|agent| unsafe { WaitForSingleObject(agent.process.0, 0) } == WAIT_TIMEOUT);
                ensure!(self.inputs.len() < 4, "输入代理数量已达上限");
                let mut pid = 0;
                let mut session = 0;
                ensure!(unsafe { GetNamedPipeClientProcessId(self.pipe.0, &mut pid) } != 0
                    && unsafe { ProcessIdToSessionId(pid, &mut session) } != 0
                    && session != 0 && session != u32::MAX, "无法验证输入代理请求会话");
                // The service chooses the executable, owner and actual caller's
                // session. IPC supplies no command, path or session override.
                self.inputs.push(Agent::launch(&self.sid, session,
                    &format!("--snowrc-input-agent {nonce} {pid}"))?);
            }
            Request::Enable {
                generation,
                profile,
                camera,
            } => {
                let grant = Grant {
                    generation,
                    profile,
                    camera,
                };
                let unchanged = load(&self.folder).is_ok_and(|current| {
                    current.generation == grant.generation
                        && serde_json::to_vec(&current.profile).ok()
                            == serde_json::to_vec(&grant.profile).ok()
                        && current.camera == grant.camera
                });
                if !unchanged {
                    store(&self.folder, &grant)?;
                    self.agent = None;
                }
                let _ = fs::remove_file(self.folder.join("system-agent.pause"));
                self.paused = false;
                change_boot(&self.sid, true)?;
            }
            Request::StopCamera => {
                // The console agent owns the camera; it observes this marker and
                // ends only that session, leaving desktop sharing untouched.
                fs::write(self.folder.join("camera.stop"), b"stop")?;
            }
            Request::Resume => {
                load(&self.folder)?;
                fs::remove_file(self.folder.join("system-agent.pause")).or_else(|e| {
                    if e.kind() == std::io::ErrorKind::NotFound {
                        Ok(())
                    } else {
                        Err(e)
                    }
                })?;
                self.paused = false;
            }
            Request::Pause => {
                fs::write(self.folder.join("system-agent.pause"), b"pause")?;
                self.paused = true;
                self.agent = None;
            }
            Request::Disable => {
                match fs::remove_file(self.folder.join(GRANT)) {
                    Ok(()) => (),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
                    Err(error) => return Err(error.into()),
                }
                self.paused = true;
                self.agent = None;
            }
        }
        self.retry = Instant::now();
        Ok(())
    }
    pub(crate) fn tick(&mut self) -> Result<()> {
        unsafe {
            if self.connection.is_none() {
                if ConnectNamedPipe(self.pipe.0, null_mut()) != 0
                    || GetLastError() == ERROR_PIPE_CONNECTED
                {
                    self.connection = Some(Instant::now());
                }
            } else {
                if self.reply.is_none() {
                    let mut buffer = vec![0u8; LIMIT];
                    let mut read = 0;
                    let ok = ReadFile(
                        self.pipe.0,
                        buffer.as_mut_ptr(),
                        buffer.len() as u32,
                        &mut read,
                        null_mut(),
                    );
                    if ok != 0 && read > 0 {
                        let input = serde_json::from_slice::<Request>(&buffer[..read as usize]).is_ok_and(|r| matches!(r, Request::InputAgent { .. }));
                        let result = serde_json::from_slice::<Request>(&buffer[..read as usize])
                            .map_err(anyhow::Error::from)
                            .and_then(|request| self.apply(request));
                        let error = result.err().map(|_| "系统服务设置未应用，请检查服务状态。");
                        self.reply = Some(if input {
                            let pid = if error.is_none() { self.inputs.last().map_or(0, |agent| GetProcessId(agent.process.0)) } else { 0 };
                            serde_json::to_vec(&(error, pid))?
                        } else { serde_json::to_vec(&error)? });
                    } else if GetLastError() == ERROR_MORE_DATA
                        || GetLastError() == ERROR_BROKEN_PIPE
                    {
                        DisconnectNamedPipe(self.pipe.0);
                        self.connection = None;
                    }
                }
                if let Some(reply) = &self.reply
                    && !reply.is_empty()
                {
                    let mut written = 0;
                    // Client closes after reading the reply; do not disconnect yet,
                    // since DisconnectNamedPipe discards unread response bytes.
                    if WriteFile(
                        self.pipe.0,
                        reply.as_ptr(),
                        reply.len() as u32,
                        &mut written,
                        null_mut(),
                    ) != 0
                    {
                        self.reply = Some(Vec::new());
                    }
                }
                let disconnected = PeekNamedPipe(
                    self.pipe.0,
                    null_mut(),
                    0,
                    null_mut(),
                    null_mut(),
                    null_mut(),
                ) == 0
                    && GetLastError() == ERROR_BROKEN_PIPE;
                if disconnected
                    || self
                        .connection
                        .is_some_and(|time| time.elapsed() > Duration::from_secs(5))
                {
                    DisconnectNamedPipe(self.pipe.0);
                    self.connection = None;
                    self.reply = None;
                }
            }
        }
        let session = unsafe { WTSGetActiveConsoleSessionId() };
        self.inputs.retain(|agent| unsafe { WaitForSingleObject(agent.process.0, 0) } == WAIT_TIMEOUT);
        if self.agent.as_ref().is_some_and(|a| {
            a.session != session || unsafe { WaitForSingleObject(a.process.0, 0) } != WAIT_TIMEOUT
        }) {
            self.agent = None;
        }
        if !self.paused && self.agent.is_none() && Instant::now() >= self.retry {
            self.retry = Instant::now() + Duration::from_secs(3);
            if let Ok(grant) = load(&self.folder) {
                if session != 0 && session != u32::MAX {
                    match Agent::start(&self.sid, session) {
                        Ok(agent) => self.agent = Some(agent),
                        Err(error) => {
                            let _ = background::publish_system(
                                &self.folder,
                                &grant.generation,
                                false,
                                false,
                                &format!("系统桌面代理未就绪：{error}"),
                            );
                        }
                    }
                } else {
                    let _ = background::publish_system(
                        &self.folder,
                        &grant.generation,
                        false,
                        false,
                        "等待 Windows 控制台会话就绪",
                    );
                }
            }
        }
        Ok(())
    }
}

impl Drop for Supervisor {
    fn drop(&mut self) {
        let _ = fs::write(self.folder.join("system-agent.pause"), b"pause");
        self.agent = None;
    }
}

/// Only a protected executable with a real SYSTEM token can enable secure-
/// desktop access. A command-line flag in a normal user process grants nothing.
pub(crate) fn agent_entry(runtime: &tokio::runtime::Runtime) -> Result<bool> {
    if input_agent::entry(runtime)? {
        return Ok(true);
    }
    if std::env::args().nth(1).as_deref() != Some("--snowrc-system-agent") {
        return Ok(false);
    }
    ensure!(
        std::env::args_os().len() == 2 && is_system(),
        "桌面系统代理身份无效"
    );
    let executable = std::env::current_exe()?.canonicalize()?;
    let folder = executable.parent().context("服务目录无效")?;
    let owner: Owner = serde_json::from_slice(&fs::read(folder.join("owner.json"))?)?;
    ensure!(
        executable == worker(&owner.sid)?.canonicalize()?,
        "桌面代理路径无效"
    );
    let grant = load(folder)?;
    SECURE_DESKTOP.store(true, Ordering::Relaxed);
    runtime.block_on(background::run_system(folder, grant))?;
    Ok(true)
}

pub(crate) fn configured(folder: &Path, generation: &str) -> bool {
    !folder.join("system-agent.pause").exists()
        && load(folder).is_ok_and(|g| g.generation == generation)
}

pub(crate) fn state_file(folder: &Path) -> PathBuf {
    folder.join(STATE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pipe_owner_can_exchange_messages_but_cannot_create_a_server_instance() -> Result<()> {
        let sid = owner()?;
        let descriptor = Descriptor::new(&pipe_sddl(&sid))?;
        let mut present = 0;
        let mut defaulted = 0;
        let mut acl = null_mut();
        unsafe {
            ensure!(
                GetSecurityDescriptorDacl(descriptor.0, &mut present, &mut acl, &mut defaulted)
                    != 0
                    && present != 0
                    && !acl.is_null(),
                "管道 DACL 无效"
            );
            assert_eq!((*acl).AceCount, 2);
            let mut entry = null_mut();
            ensure!(GetAce(acl, 1, &mut entry) != 0, "无法读取管道用户权限");
            let mask = (*(entry.cast::<ACCESS_ALLOWED_ACE>())).Mask;
            assert_eq!(mask & FILE_CREATE_PIPE_INSTANCE, 0);
            assert_eq!(
                mask & (FILE_READ_DATA | FILE_WRITE_DATA),
                FILE_READ_DATA | FILE_WRITE_DATA
            );
        }
        // Exercise real Windows pipe permissions and framing without installing
        // a service, capturing a screen, or injecting any keyboard/mouse input.
        let name = wide(&format!(r"\\.\pipe\SnowRC-QA-{}", uuid::Uuid::new_v4()));
        let attributes = descriptor.attributes();
        let server = handle(unsafe {
            CreateNamedPipeW(
                name.as_ptr(),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_TYPE_MESSAGE
                    | PIPE_READMODE_MESSAGE
                    | PIPE_NOWAIT
                    | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                LIMIT as u32 + 4096,
                LIMIT as u32 + 4096,
                0,
                &attributes,
            )
        })?;
        let client = handle(unsafe {
            CreateFileW(
                name.as_ptr(),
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
        })?;
        let mode = PIPE_READMODE_MESSAGE | PIPE_NOWAIT;
        ensure!(
            unsafe { SetNamedPipeHandleState(client.0, &mode, null(), null()) } != 0,
            "不能配置管道客户端"
        );
        let payload = serde_json::to_vec(&Request::Pause)?;
        let mut written = 0;
        ensure!(
            unsafe {
                WriteFile(
                    client.0,
                    payload.as_ptr(),
                    payload.len() as u32,
                    &mut written,
                    null_mut(),
                )
            } != 0,
            "管道发送失败"
        );
        let mut buffer = [0u8; 1024];
        let mut read = 0;
        ensure!(
            unsafe {
                ReadFile(
                    server.0,
                    buffer.as_mut_ptr(),
                    buffer.len() as u32,
                    &mut read,
                    null_mut(),
                )
            } != 0,
            "管道接收失败"
        );
        assert!(matches!(
            serde_json::from_slice::<Request>(&buffer[..read as usize])?,
            Request::Pause
        ));
        // A normal local pipe cannot impersonate the SCM service.
        assert!(verify_server(client.0, &sid).is_err());
        let reply = b"null";
        ensure!(
            unsafe {
                WriteFile(
                    server.0,
                    reply.as_ptr(),
                    reply.len() as u32,
                    &mut written,
                    null_mut(),
                )
            } != 0,
            "管道应答失败"
        );
        ensure!(
            unsafe {
                ReadFile(
                    client.0,
                    buffer.as_mut_ptr(),
                    buffer.len() as u32,
                    &mut read,
                    null_mut(),
                )
            } != 0,
            "管道应答读取失败"
        );
        assert_eq!(
            serde_json::from_slice::<Option<String>>(&buffer[..read as usize])?,
            None
        );
        Ok(())
    }

    #[test]
    fn grant_rejects_insecure_origin_and_unbounded_control_payloads() -> Result<()> {
        let mut grant = Grant {
            generation: uuid::Uuid::new_v4().to_string(),
            profile: SavedDevice {
                origin: "https://rc.snoweven.com".into(),
                email: "owner@example.test".into(),
                credentials: Credentials {
                    device: "device".into(),
                    token: "test-token".into(),
                },
                access_code: None,
            },
            camera: None,
        };
        validate(&grant)?;
        grant.profile.origin = "http://127.0.0.1".into();
        assert!(validate(&grant).is_err());
        grant.profile.origin = "https://rc.snoweven.com".into();
        grant.profile.credentials.token = "x".repeat(4097);
        assert!(validate(&grant).is_err());
        grant.profile.credentials.token = "test-token".into();
        grant.camera = Some("camera".repeat(700));
        assert!(validate(&grant).is_err(), "bounded camera id");
        // The camera stop entry is a fixed command with no target or path.
        let stop = serde_json::to_vec(&Request::StopCamera)?;
        assert!(matches!(
            serde_json::from_slice::<Request>(&stop),
            Ok(Request::StopCamera)
        ));
        assert!(serde_json::from_str::<Request>(r#"{"Execute":{"path":"cmd.exe"}}"#).is_err());
        assert!(
            serde_json::from_str::<Request>(
                r#"{"Enable":{"generation":"x","profile":{},"executable":"cmd.exe"}}"#
            )
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn command_line_cannot_grant_secure_desktop_access() {
        assert!(!secure_desktop_allowed());
        assert!(!is_system(), "Run ordinary tests as a normal Windows user");
    }
}
