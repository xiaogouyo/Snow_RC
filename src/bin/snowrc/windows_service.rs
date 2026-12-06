//! SCM owns the unattended grant and supervises a SYSTEM console-session worker.
//! Executables and service credentials are never loaded from user-writable paths.
use super::*;
use sha2::{Digest, Sha256};
use std::{
    os::windows::{fs::MetadataExt, process::CommandExt},
    sync::atomic::{AtomicBool, AtomicPtr, Ordering},
};
use windows_sys::Win32::{
    Foundation::*,
    System::{Services::*, Threading::*},
    UI::{Shell::*, WindowsAndMessaging::SW_HIDE},
};

#[derive(Serialize, Deserialize)]
struct Owner {
    sid: String,
    #[serde(default)]
    bootstrap_version: u32,
    #[serde(default)]
    app_version: String,
}
const BOOTSTRAP_VERSION: u32 = 9;
#[path = "system_host.rs"]
pub(crate) mod system_host;
const ENABLE_BOOT: u32 = 128;
const DISABLE_BOOT: u32 = 129;
static REQUEST: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static STOP: AtomicBool = AtomicBool::new(false);
static STATUS: AtomicPtr<std::ffi::c_void> = AtomicPtr::new(std::ptr::null_mut());

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(Some(0)).collect()
}
fn tool(name: &str) -> Result<PathBuf> {
    Ok(known_folder(&::windows::Win32::UI::Shell::FOLDERID_System)?.join(name))
}
fn known_folder(id: &::windows::core::GUID) -> Result<PathBuf> {
    use ::windows::Win32::{
        System::Com::CoTaskMemFree,
        UI::Shell::{KF_FLAG_DEFAULT, SHGetKnownFolderPath},
    };
    unsafe {
        let path = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None)?;
        let result = path.to_string();
        CoTaskMemFree(Some(path.0.cast()));
        Ok(PathBuf::from(result?))
    }
}
fn command(name: &str, args: &[&str]) -> Result<std::process::Output> {
    Ok(std::process::Command::new(tool(name)?)
        .args(args)
        .creation_flags(0x08000000)
        .output()?)
}
fn checked(name: &str, args: &[&str]) -> Result<()> {
    ensure!(
        command(name, args)?.status.success(),
        "Windows 后台服务配置失败（{name}）"
    );
    Ok(())
}
fn valid_sid(sid: &str) -> bool {
    (sid.starts_with("S-1-5-21-") || sid.starts_with("S-1-12-1-"))
        && sid.len() < 184
        && sid
            .split('-')
            .skip(1)
            .all(|part| !part.is_empty() && part.parse::<u64>().is_ok())
}
pub(super) fn owner() -> Result<String> {
    static SID: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    if let Some(sid) = SID.get() {
        return Ok(sid.clone());
    }
    let output = command("whoami.exe", &["/user", "/fo", "csv", "/nh"])?;
    let text = String::from_utf8_lossy(&output.stdout);
    let sid = text
        .split('"')
        .find(|s| valid_sid(s))
        .map(str::to_owned)
        .context("无法获取当前 Windows 用户标识")?;
    let _ = SID.set(sid.clone());
    Ok(sid)
}
fn identity(sid: &str) -> String {
    format!("SnowRCBackground-{:x}", Sha256::digest(sid.as_bytes()))[..34].into()
}
fn service_folder(sid: &str) -> Result<PathBuf> {
    ensure!(valid_sid(sid), "Windows 用户标识无效");
    Ok(
        known_folder(&::windows::Win32::UI::Shell::FOLDERID_ProgramFiles)?
            .join("SnowRC")
            .join(identity(sid)),
    )
}
fn worker(sid: &str) -> Result<PathBuf> {
    Ok(service_folder(sid)?.join("SnowRCService.exe"))
}
fn owner_sddl(sid: &str) -> Result<String> {
    ensure!(valid_sid(sid), "用户标识无效");
    // Owner may query/start/stop/send fixed controls. Never grant CHANGE_CONFIG,
    // WRITE_DAC, WRITE_OWNER or DELETE to an unelevated desktop process.
    Ok(format!(
        "D:(A;;GA;;;SY)(A;;GA;;;BA)(A;;CCLCRPWPLOCRRC;;;{sid})"
    ))
}
pub(crate) fn installed() -> bool {
    let Ok(sid) = owner() else { return false };
    unsafe {
        let manager = OpenSCManagerW(std::ptr::null(), std::ptr::null(), SC_MANAGER_CONNECT);
        if manager.is_null() {
            return false;
        }
        let service = OpenServiceW(
            manager,
            wide(&identity(&sid)).as_ptr(),
            SERVICE_QUERY_CONFIG,
        );
        let found = !service.is_null();
        if found {
            CloseServiceHandle(service);
        }
        CloseServiceHandle(manager);
        found
    }
}
pub(super) fn initialized() -> bool {
    installed()
        && controls_available()
        && owner()
            .and_then(|sid| Ok(service_folder(&sid)?.join("owner.json")))
            .ok()
            .and_then(|p| fs::read(p).ok())
            .and_then(|b| serde_json::from_slice::<Owner>(&b).ok())
            .is_some_and(|o| service_version_matches(&o))
}
fn service_version_matches(owner: &Owner) -> bool {
    owner.bootstrap_version == BOOTSTRAP_VERSION && owner.app_version == env!("CARGO_PKG_VERSION")
}
fn controls_available() -> bool {
    let Ok(sid) = owner() else { return false };
    unsafe {
        let manager = OpenSCManagerW(std::ptr::null(), std::ptr::null(), SC_MANAGER_CONNECT);
        if manager.is_null() {
            return false;
        }
        let service = OpenServiceW(
            manager,
            wide(&identity(&sid)).as_ptr(),
            SERVICE_START | SERVICE_QUERY_STATUS | SERVICE_USER_DEFINED_CONTROL,
        );
        let available = !service.is_null();
        if available {
            CloseServiceHandle(service);
        }
        CloseServiceHandle(manager);
        available
    }
}
pub(super) fn initialize() -> Result<()> {
    let sid = owner()?;
    wait_until_stable(|| query_status(&sid), std::thread::sleep, Instant::now)?;
    if initialized() {
        return start_input_service();
    }
    privileged_setup(true)
}

/// Demand-start the installed broker without changing the user's boot or
/// unattended preferences. The owner's SCM ACL grants START, not CONFIG.
pub(crate) fn start_input_service() -> Result<()> {
    let sid = owner()?;
    unsafe {
        let manager = OpenSCManagerW(std::ptr::null(), std::ptr::null(), SC_MANAGER_CONNECT);
        ensure!(!manager.is_null(), "无法连接服务管理器");
        let service = OpenServiceW(manager, wide(&identity(&sid)).as_ptr(), SERVICE_START | SERVICE_QUERY_STATUS);
        CloseServiceHandle(manager);
        ensure!(!service.is_null(), "远控后台服务未安装，请修复服务");
        let started = StartServiceW(service, 0, std::ptr::null());
        let error = GetLastError();
        CloseServiceHandle(service);
        ensure!(started != 0 || error == ERROR_SERVICE_ALREADY_RUNNING,
            "无法启动远控后台服务（Windows 错误 {error}）");
    }
    Ok(())
}

#[derive(Debug)]
pub(super) struct TransitionTimeout;

impl std::fmt::Display for TransitionTimeout {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("等待 Windows 服务切换状态超时。请在 Windows「服务」中查看 SnowRC；状态恢复后可重试初始化。")
    }
}

impl std::error::Error for TransitionTimeout {}

fn pending(state: u32) -> bool {
    matches!(
        state,
        SERVICE_START_PENDING
            | SERVICE_STOP_PENDING
            | SERVICE_PAUSE_PENDING
            | SERVICE_CONTINUE_PENDING
    )
}

fn wait_until_stable(
    mut query: impl FnMut() -> Result<Option<SERVICE_STATUS>>,
    mut sleep: impl FnMut(Duration),
    mut now: impl FnMut() -> Instant,
) -> Result<Option<SERVICE_STATUS>> {
    let start = now();
    let mut progress = None;
    let mut last_change = start;
    loop {
        let status = query()?;
        let Some(value) = status.as_ref().filter(|s| pending(s.dwCurrentState)) else {
            return Ok(status);
        };
        let point = (value.dwCurrentState, value.dwCheckPoint);
        let time = now();
        if progress != Some(point) {
            progress = Some(point);
            last_change = time;
        }
        let hint = if value.dwWaitHint == 0 {
            10_000
        } else {
            value.dwWaitHint.clamp(1_000, 60_000)
        };
        if time.duration_since(last_change) >= Duration::from_millis(hint.into())
            || time.duration_since(start) >= Duration::from_secs(60)
        {
            return Err(TransitionTimeout.into());
        }
        sleep(Duration::from_millis(500));
    }
}

pub(super) fn display_status() -> (String, bool) {
    match owner().and_then(|sid| query_status(&sid)) {
        Err(_) => ("无法读取状态".into(), false),
        Ok(None) => ("未安装".into(), true),
        Ok(Some(s)) => {
            let label = match s.dwCurrentState {
                SERVICE_RUNNING => "正在运行",
                SERVICE_START_PENDING => "正在启动",
                SERVICE_STOP_PENDING => "正在停止",
                SERVICE_PAUSE_PENDING => "正在暂停",
                SERVICE_CONTINUE_PENDING => "正在恢复",
                SERVICE_PAUSED => "已暂停",
                SERVICE_STOPPED if s.dwWin32ExitCode != 0 => {
                    return (
                        format!("已停止（Windows 错误 {}）", s.dwWin32ExitCode),
                        true,
                    );
                }
                SERVICE_STOPPED => "已停止",
                _ => return ("状态未知".into(), false),
            };
            (label.into(), !pending(s.dwCurrentState))
        }
    }
}

fn change_boot(sid: &str, enabled: bool) -> Result<()> {
    unsafe {
        let manager = OpenSCManagerW(std::ptr::null(), std::ptr::null(), SC_MANAGER_CONNECT);
        ensure!(!manager.is_null(), "无法连接服务管理器");
        let service = OpenServiceW(
            manager,
            wide(&identity(sid)).as_ptr(),
            SERVICE_CHANGE_CONFIG,
        );
        if service.is_null() {
            CloseServiceHandle(manager);
            bail!("无法修改后台服务启动方式")
        }
        let ok = ChangeServiceConfigW(
            service,
            SERVICE_NO_CHANGE,
            if enabled {
                SERVICE_AUTO_START
            } else {
                SERVICE_DEMAND_START
            },
            SERVICE_NO_CHANGE,
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null_mut(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
        );
        CloseServiceHandle(service);
        CloseServiceHandle(manager);
        ensure!(ok != 0, "后台服务自启设置失败");
    }
    Ok(())
}

pub(super) fn set_enabled(install: bool) -> Result<()> {
    initialize()?;
    let sid = owner()?;
    unsafe {
        let manager = OpenSCManagerW(std::ptr::null(), std::ptr::null(), SC_MANAGER_CONNECT);
        ensure!(!manager.is_null(), "无法连接服务管理器");
        let service = OpenServiceW(
            manager,
            wide(&identity(&sid)).as_ptr(),
            SERVICE_START | SERVICE_QUERY_STATUS | SERVICE_USER_DEFINED_CONTROL,
        );
        if service.is_null() {
            CloseServiceHandle(manager);
            bail!("服务操作权限不完整，请修复首次初始化")
        }
        let started = StartServiceW(service, 0, std::ptr::null());
        let start_error = GetLastError();
        if started == 0 && start_error != ERROR_SERVICE_ALREADY_RUNNING {
            CloseServiceHandle(service);
            CloseServiceHandle(manager);
            bail!("无法启动后台服务：{start_error}");
        }
        let mut result = false;
        for _ in 0..80 {
            let mut value: SERVICE_STATUS = std::mem::zeroed();
            if QueryServiceStatus(service, &mut value) != 0
                && value.dwCurrentState == SERVICE_RUNNING
            {
                result = ControlService(
                    service,
                    if install { ENABLE_BOOT } else { DISABLE_BOOT },
                    &mut value,
                ) != 0;
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        CloseServiceHandle(service);
        CloseServiceHandle(manager);
        ensure!(result, "后台服务尚未就绪，无法应用自启设置");
    }
    for _ in 0..80 {
        if enabled() == install {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    bail!("后台服务未确认自启设置，请稍后重试")
}

/// Start a demand-start service to revoke a persisted grant without silently
/// turning boot startup back on.
pub(super) fn start_for_revocation() -> Result<()> {
    let sid = owner()?;
    unsafe {
        let manager = OpenSCManagerW(std::ptr::null(), std::ptr::null(), SC_MANAGER_CONNECT);
        ensure!(!manager.is_null(), "无法连接服务管理器");
        let service = OpenServiceW(
            manager,
            wide(&identity(&sid)).as_ptr(),
            SERVICE_START | SERVICE_QUERY_STATUS,
        );
        if service.is_null() {
            CloseServiceHandle(manager);
            bail!("无法访问后台服务");
        }
        let started = StartServiceW(service, 0, std::ptr::null());
        let start_error = GetLastError();
        let mut ready = false;
        if started != 0 || start_error == ERROR_SERVICE_ALREADY_RUNNING {
            for _ in 0..80 {
                let mut status: SERVICE_STATUS = std::mem::zeroed();
                if QueryServiceStatus(service, &mut status) != 0
                    && status.dwCurrentState == SERVICE_RUNNING
                {
                    ready = true;
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        CloseServiceHandle(service);
        CloseServiceHandle(manager);
        ensure!(ready, "无法启动系统服务以撤销无人值守授权");
    }
    Ok(())
}
pub(super) fn uninstall() -> Result<()> {
    if installed() {
        privileged_setup(false)?;
    }
    Ok(())
}

pub(super) fn enabled() -> bool {
    let Ok(sid) = owner() else { return false };
    unsafe {
        let manager = OpenSCManagerW(std::ptr::null(), std::ptr::null(), SC_MANAGER_CONNECT);
        if manager.is_null() {
            return false;
        }
        let name = wide(&identity(&sid));
        let service = OpenServiceW(manager, name.as_ptr(), SERVICE_QUERY_CONFIG);
        let mut needed = 0;
        let mut buffer = vec![0usize; 1024];
        let ok = !service.is_null()
            && QueryServiceConfigW(
                service,
                buffer.as_mut_ptr().cast(),
                (buffer.len() * std::mem::size_of::<usize>()) as u32,
                &mut needed,
            ) != 0;
        let automatic = ok
            && (*(buffer.as_ptr().cast::<QUERY_SERVICE_CONFIGW>())).dwStartType
                == SERVICE_AUTO_START;
        if !service.is_null() {
            CloseServiceHandle(service);
        }
        CloseServiceHandle(manager);
        automatic
    }
}

pub(super) fn worker_executable() -> Result<PathBuf> {
    worker(&owner()?)
}
pub(super) fn running() -> bool {
    owner()
        .and_then(|sid| query_status(&sid))
        .ok()
        .flatten()
        .is_some_and(|s| s.dwCurrentState == SERVICE_RUNNING)
}

fn query_status(sid: &str) -> Result<Option<SERVICE_STATUS>> {
    unsafe {
        let manager = OpenSCManagerW(std::ptr::null(), std::ptr::null(), SC_MANAGER_CONNECT);
        if manager.is_null() {
            return Err(std::io::Error::last_os_error()).context("无法连接 Windows 服务管理器");
        }
        let service = OpenServiceW(manager, wide(&identity(sid)).as_ptr(), SERVICE_QUERY_STATUS);
        if service.is_null() {
            let error = std::io::Error::last_os_error();
            CloseServiceHandle(manager);
            if error.raw_os_error() == Some(ERROR_SERVICE_DOES_NOT_EXIST as i32) {
                return Ok(None);
            }
            return Err(error).context("无法打开 SnowRC 服务状态");
        }
        let mut value: SERVICE_STATUS = std::mem::zeroed();
        let ok = QueryServiceStatus(service, &mut value);
        let error = std::io::Error::last_os_error();
        CloseServiceHandle(service);
        CloseServiceHandle(manager);
        if ok == 0 {
            return Err(error).context("无法读取 SnowRC 服务状态");
        }
        Ok(Some(value))
    }
}
pub(super) fn is_worker() -> bool {
    worker_executable().and_then(|p| Ok(p.canonicalize()?)).ok()
        == std::env::current_exe().and_then(|p| p.canonicalize()).ok()
        && worker_executable().is_ok_and(|p| p.is_file())
}

fn reject_links(folder: &Path) -> Result<()> {
    for path in folder.ancestors() {
        if path.exists() {
            ensure!(
                fs::symlink_metadata(path)?.file_attributes() & 0x400 == 0,
                "服务目录不能包含链接"
            );
        }
    }
    Ok(())
}
fn stop_service(name: &str) -> Result<()> {
    let _ = command("sc.exe", &["stop", name]);
    for _ in 0..100 {
        unsafe {
            let manager = OpenSCManagerW(std::ptr::null(), std::ptr::null(), SC_MANAGER_CONNECT);
            ensure!(!manager.is_null(), "无法连接 Windows 服务管理器");
            let service = OpenServiceW(manager, wide(name).as_ptr(), SERVICE_QUERY_STATUS);
            if service.is_null() {
                CloseServiceHandle(manager);
                return Ok(());
            }
            let mut status: SERVICE_STATUS = std::mem::zeroed();
            let ok = QueryServiceStatus(service, &mut status) != 0;
            CloseServiceHandle(service);
            CloseServiceHandle(manager);
            ensure!(ok, "无法读取后台服务状态");
            if status.dwCurrentState == SERVICE_STOPPED {
                return Ok(());
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    bail!("后台服务尚未停止，请稍后重试")
}

fn configure(sid: &str, install: bool) -> Result<()> {
    ensure!(valid_sid(sid), "用户标识无效");
    let name = identity(sid);
    let folder = service_folder(sid)?;
    reject_links(&folder)?;
    stop_service(&name)?;
    if !install {
        system_host::revoke_on_uninstall(&folder)?;
        let _ = command("schtasks.exe", &["/End", "/TN", &name]);
        let _ = command("schtasks.exe", &["/Delete", "/TN", &name, "/F"]);
        let _ = command("sc.exe", &["delete", &name]);
        // Keep protected binaries for rollback; never recursively remove a service directory.
        return Ok(());
    }
    fs::create_dir_all(&folder)?;
    // Secure both the shared namespace and the per-user service directory.
    // Reset old explicit grants before creating the final restrictive ACL.
    for protected in [folder.parent().context("服务目录无效")?, folder.as_path()] {
        let folder_arg = protected.to_str().context("服务目录无效")?;
        checked("icacls.exe", &[folder_arg, "/setowner", "*S-1-5-32-544"])?;
        checked("icacls.exe", &[folder_arg, "/reset"])?;
        checked(
            "icacls.exe",
            &[
                folder_arg,
                "/inheritance:r",
                "/grant:r",
                "*S-1-5-18:(OI)(CI)F",
                "*S-1-5-32-544:(OI)(CI)F",
                "*S-1-5-32-545:(OI)(CI)RX",
            ],
        )?;
    }
    let target = worker(sid)?;
    for file in [
        &target,
        &folder.join("owner.json"),
        &folder.join("worker.xml"),
    ] {
        if file.exists() {
            ensure!(
                fs::symlink_metadata(file)?.file_attributes() & 0x400 == 0,
                "服务文件不能包含链接"
            );
            let path = file.to_str().context("服务文件路径无效")?;
            checked("icacls.exe", &[path, "/reset"])?;
            checked("icacls.exe", &[path, "/setowner", "*S-1-5-32-544"])?;
        }
    }
    // Stop the old task too before replacing its executable.
    let _ = command("schtasks.exe", &["/End", "/TN", &name]);
    fs::copy(std::env::current_exe()?, &target).context("无法写入服务程序，请稍后重试")?;
    fs::write(
        folder.join("owner.json"),
        serde_json::to_vec(&Owner {
            sid: sid.into(),
            bootstrap_version: 0,
            app_version: String::new(),
        })?,
    )?;
    // Retire the logon-only task; SCM now starts a console agent before logon.
    let _ = command("schtasks.exe", &["/Delete", "/TN", &name, "/F"]);
    for path in [&target, &folder.join("owner.json")] {
        checked(
            "icacls.exe",
            &[
                path.to_str().context("服务文件路径无效")?,
                "/setowner",
                "*S-1-5-32-544",
            ],
        )?;
    }
    let target = target.to_str().context("服务路径无效")?;
    let binary = format!("\"{target}\" --snowrc-windows-service");
    let display = format!("SnowRC 后台服务 [{}]", &name[name.len() - 8..]);
    let created = command(
        "sc.exe",
        &[
            "create",
            &name,
            "binPath=",
            &binary,
            "start=",
            "auto",
            "DisplayName=",
            &display,
        ],
    )?;
    if !created.status.success() {
        checked(
            "sc.exe",
            &[
                "config",
                &name,
                "binPath=",
                &binary,
                "start=",
                "auto",
                "obj=",
                "LocalSystem",
            ],
        )?;
    }
    checked("sc.exe", &["sdset", &name, &owner_sddl(sid)?])?;
    checked(
        "sc.exe",
        &[
            "description",
            &name,
            "SnowRC 无人值守系统服务，支持 Windows 登录前、锁屏和注销后的已授权桌面连接。",
        ],
    )?;
    checked(
        "sc.exe",
        &[
            "failure",
            &name,
            "reset=",
            "86400",
            "actions=",
            "restart/5000/restart/15000/restart/60000",
        ],
    )?;
    checked("sc.exe", &["start", &name])?;
    let status = wait_until_stable(|| query_status(sid), std::thread::sleep, Instant::now)?
        .context("后台服务在初始化期间被移除")?;
    ensure!(
        status.dwCurrentState == SERVICE_RUNNING,
        "后台服务未完成启动（Windows 状态 {}，错误 {}）",
        status.dwCurrentState,
        status.dwWin32ExitCode
    );
    fs::write(
        folder.join("owner.json"),
        serde_json::to_vec(&Owner {
            sid: sid.into(),
            bootstrap_version: BOOTSTRAP_VERSION,
            app_version: env!("CARGO_PKG_VERSION").into(),
        })?,
    )?;
    Ok(())
}

/// Elevate only the interactive desktop entry; service and update helpers keep their own entry paths.
pub(crate) fn elevate_desktop() -> Result<bool> {
    use windows_sys::Win32::Security::{
        GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation,
    };
    unsafe {
        let mut token = std::ptr::null_mut();
        ensure!(
            OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) != 0,
            "无法检查管理员权限"
        );
        let mut elevation: TOKEN_ELEVATION = std::mem::zeroed();
        let mut length = 0;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            (&mut elevation as *mut TOKEN_ELEVATION).cast(),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut length,
        );
        CloseHandle(token);
        ensure!(ok != 0, "无法读取管理员权限状态");
        if elevation.TokenIsElevated != 0 {
            return Ok(false);
        }
        let exe = std::env::current_exe()?;
        let exe = wide(exe.to_str().context("程序路径无效")?);
        let mut info: SHELLEXECUTEINFOW = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
        // Keep these buffers alive throughout ShellExecuteExW.
        let verb = wide("runas");
        let args = wide("desktop");
        info.lpVerb = verb.as_ptr();
        info.lpFile = exe.as_ptr();
        info.lpParameters = args.as_ptr();
        info.nShow = 1;
        if ShellExecuteExW(&mut info) == 0 {
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() == Some(ERROR_CANCELLED as i32) {
                crate::diagnostics::event(
                    "WARN",
                    "startup",
                    None,
                    "elevation_cancelled",
                    "Running without administrator privileges; elevated target windows may reject input",
                );
                return Ok(false);
            }
            return Err(error).context("无法请求管理员运行");
        }
        Ok(true)
    }
}

fn privileged_setup(install: bool) -> Result<()> {
    let sid = owner()?;
    let exe = std::env::current_exe()?;
    let exe = wide(exe.to_str().context("程序路径无效")?);
    let verb = wide("runas");
    let args = wide(&format!(
        "--snowrc-service-setup {} {sid}",
        if install { "install" } else { "remove" }
    ));
    unsafe {
        let mut info: SHELLEXECUTEINFOW = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
        info.fMask = SEE_MASK_NOCLOSEPROCESS;
        info.lpVerb = verb.as_ptr();
        info.lpFile = exe.as_ptr();
        info.lpParameters = args.as_ptr();
        info.nShow = SW_HIDE;
        if ShellExecuteExW(&mut info) == 0 {
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() == Some(ERROR_CANCELLED as i32) {
                bail!("已取消 Windows 管理员授权。")
            }
            return Err(error).context("Windows 无法打开后台服务设置程序");
        }
        let waited = WaitForSingleObject(info.hProcess, 90_000);
        let wait_error = std::io::Error::last_os_error();
        let mut exit = 1;
        let read = GetExitCodeProcess(info.hProcess, &mut exit);
        let exit_error = std::io::Error::last_os_error();
        CloseHandle(info.hProcess);
        ensure!(
            waited != WAIT_TIMEOUT,
            "等待后台服务设置超时，请稍后查看后台状态。"
        );
        if waited != WAIT_OBJECT_0 {
            return Err(wait_error).context("无法等待后台服务设置完成");
        }
        if read == 0 {
            return Err(exit_error).context("无法读取后台服务设置结果");
        }
        ensure!(exit == 0, "后台服务设置程序未能完成（退出码 {exit}）。");
    }
    ensure!(enabled() == install, "后台服务状态与设置不一致");
    let folder = data_folder()?;
    fs::create_dir_all(&folder)?;
    let marker = folder.join("startup-service.json");
    if install {
        fs::write(
            marker,
            serde_json::to_vec(&Owner {
                sid,
                bootstrap_version: BOOTSTRAP_VERSION,
                app_version: env!("CARGO_PKG_VERSION").into(),
            })?,
        )?;
    } else if marker.exists() {
        fs::remove_file(marker)?;
    }
    Ok(())
}

fn report_status(state: u32, exit_code: u32) {
    let handle = STATUS.load(Ordering::SeqCst);
    if handle.is_null() {
        return;
    }
    let value = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: state,
        dwControlsAccepted: if state == SERVICE_RUNNING {
            SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN
        } else {
            0
        },
        dwWin32ExitCode: exit_code,
        dwServiceSpecificExitCode: 0,
        dwCheckPoint: u32::from(pending(state)),
        dwWaitHint: if pending(state) { 10000 } else { 0 },
    };
    unsafe {
        SetServiceStatus(handle, &value);
    }
}
unsafe extern "system" fn control(code: u32) {
    if code == ENABLE_BOOT || code == DISABLE_BOOT {
        REQUEST.store(code, Ordering::SeqCst);
        return;
    }
    if code == SERVICE_CONTROL_STOP || code == SERVICE_CONTROL_SHUTDOWN {
        STOP.store(true, Ordering::SeqCst);
        report_status(SERVICE_STOP_PENDING, 0);
    }
}
unsafe extern "system" fn service_main(argc: u32, argv: *mut *mut u16) {
    // SCM supplies the service name in argv[0]. Register before fallible file IO
    // so even a missing or invalid owner record can report a terminal error.
    if argc == 0 || argv.is_null() || unsafe { (*argv).is_null() } {
        return;
    }
    let handle = unsafe { RegisterServiceCtrlHandlerW(*argv, Some(control)) };
    if handle.is_null() {
        return;
    }
    STATUS.store(handle, Ordering::SeqCst);
    STOP.store(false, Ordering::SeqCst);
    report_status(SERVICE_START_PENDING, 0);
    let result = (|| -> Result<()> {
        let exe = std::env::current_exe()?.canonicalize()?;
        let owner: Owner = serde_json::from_slice(&fs::read(
            exe.parent().context("服务目录缺失")?.join("owner.json"),
        )?)?;
        ensure!(exe == worker(&owner.sid)?.canonicalize()?, "服务路径无效");
        let mut host = system_host::Supervisor::new(&owner.sid)?;
        report_status(SERVICE_RUNNING, 0);
        while !STOP.load(Ordering::SeqCst) {
            let request = REQUEST.swap(0, Ordering::SeqCst);
            if (request == ENABLE_BOOT || request == DISABLE_BOOT)
                && change_boot(&owner.sid, request == ENABLE_BOOT).is_ok()
                && request == DISABLE_BOOT
            {
                STOP.store(true, Ordering::SeqCst);
                report_status(SERVICE_STOP_PENDING, 0);
                continue;
            }
            host.tick()?;
            std::thread::sleep(Duration::from_millis(100));
        }
        drop(host);
        Ok(())
    })();
    if result.is_err() {
        STOP.store(true, Ordering::SeqCst);
    }
    if let Err(error) = &result {
        crate::diagnostics::error("windows_service", None, error);
    }
    let exit_code = result.as_ref().err().map_or(0, |err| {
        err.downcast_ref::<std::io::Error>()
            .and_then(|e| e.raw_os_error())
            .map_or(ERROR_GEN_FAILURE, |code| code as u32)
    });
    report_status(SERVICE_STOPPED, exit_code);
}

pub(crate) fn entry() -> Result<bool> {
    let args = std::env::args().collect::<Vec<_>>();
    if args.get(1).map(String::as_str) == Some("--snowrc-service-setup") {
        ensure!(
            args.len() == 4 && matches!(args[2].as_str(), "install" | "remove"),
            "服务设置参数无效"
        );
        configure(&args[3], args[2] == "install")?;
        if args[2] == "install" {
            // This helper already runs elevated, so it is the only path allowed
            // to create the machine identity under ProgramData. Idempotent: an
            // existing identity is preserved across reinstall and upgrade.
            super::device_identity::ensure()?;
        }
        return Ok(true);
    }
    if args.get(1).map(String::as_str) != Some("--snowrc-windows-service") {
        return Ok(false);
    }
    ensure!(args.len() == 2, "服务参数无效");
    let mut name = wide("SnowRCBackground");
    let table = [
        SERVICE_TABLE_ENTRYW {
            lpServiceName: name.as_mut_ptr(),
            lpServiceProc: Some(service_main),
        },
        SERVICE_TABLE_ENTRYW {
            lpServiceName: std::ptr::null_mut(),
            lpServiceProc: None,
        },
    ];
    ensure!(
        unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) } != 0,
        "请通过 Windows 服务管理器启动后台服务"
    );
    Ok(true)
}

#[cfg(test)]
mod tests {
    #[test]
    fn old_service_metadata_requires_refresh_even_when_bootstrap_matches() {
        let old: Owner = serde_json::from_value(serde_json::json!({
            "sid":"S-1-5-21-test", "bootstrap_version":BOOTSTRAP_VERSION
        }))
        .unwrap();
        assert!(!service_version_matches(&old));
        let mut current = old;
        current.app_version = env!("CARGO_PKG_VERSION").into();
        assert!(service_version_matches(&current));
        current.bootstrap_version = BOOTSTRAP_VERSION - 1;
        assert!(!service_version_matches(&current), "an older desktop input implementation must be refreshed");
        current.bootstrap_version = BOOTSTRAP_VERSION;
        current.app_version = "0.0.38".into();
        assert!(!service_version_matches(&current));
    }
    use super::*;
    #[test]
    fn migration_observes_checkpoints_and_returns_the_terminal_state() {
        use std::cell::Cell;
        fn simulated(states: &[(u32, u32)], repeat_last: bool) -> Result<Option<SERVICE_STATUS>> {
            let elapsed = Cell::new(Duration::ZERO);
            let start = Instant::now();
            let mut index = 0;
            wait_until_stable(
                || {
                    let entry = states
                        .get(index)
                        .or_else(|| if repeat_last { states.last() } else { None });
                    index += 1;
                    Ok(entry.map(|&(state, checkpoint)| SERVICE_STATUS {
                        dwCurrentState: state,
                        dwCheckPoint: checkpoint,
                        dwWaitHint: 1000,
                        ..unsafe { std::mem::zeroed() }
                    }))
                },
                |d| elapsed.set(elapsed.get() + d),
                || start + elapsed.get(),
            )
        }
        for state in [
            SERVICE_START_PENDING,
            SERVICE_STOP_PENDING,
            SERVICE_PAUSE_PENDING,
            SERVICE_CONTINUE_PENDING,
        ] {
            assert!(
                simulated(&[(state, 0)], true)
                    .err()
                    .unwrap()
                    .is::<TransitionTimeout>()
            );
            let stable = simulated(
                &[
                    (state, 0),
                    (state, 0),
                    (state, 1),
                    (state, 1),
                    (SERVICE_RUNNING, 0),
                ],
                true,
            )
            .unwrap()
            .unwrap();
            assert_eq!(stable.dwCurrentState, SERVICE_RUNNING);
        }
        assert!(simulated(&[], false).unwrap().is_none());
        assert_eq!(
            simulated(&[(SERVICE_STOPPED, 0)], true)
                .unwrap()
                .unwrap()
                .dwCurrentState,
            SERVICE_STOPPED
        );
        let advancing: Vec<_> = (0..130).map(|n| (SERVICE_START_PENDING, n)).collect();
        assert!(
            simulated(&advancing, true)
                .err()
                .unwrap()
                .is::<TransitionTimeout>()
        );
    }

    #[test]
    fn owner_can_control_service_but_cannot_replace_system_executable() -> Result<()> {
        use windows_sys::Win32::Security::{ACCESS_ALLOWED_ACE, GetAce, GetSecurityDescriptorDacl};
        #[link(name = "advapi32")]
        unsafe extern "system" {
            fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
                text: *const u16,
                revision: u32,
                descriptor: *mut *mut std::ffi::c_void,
                size: *mut u32,
            ) -> i32;
        }
        let text = wide(&owner_sddl("S-1-5-21-123-456-789-1001")?);
        unsafe {
            let mut descriptor = std::ptr::null_mut();
            ensure!(
                ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    text.as_ptr(),
                    1,
                    &mut descriptor,
                    std::ptr::null_mut()
                ) != 0,
                "SDDL 无法解析"
            );
            let result = (|| -> Result<()> {
                let mut present = 0;
                let mut defaulted = 0;
                let mut acl = std::ptr::null_mut();
                ensure!(
                    GetSecurityDescriptorDacl(descriptor, &mut present, &mut acl, &mut defaulted)
                        != 0
                        && present != 0
                        && !acl.is_null(),
                    "服务 DACL 无效"
                );
                ensure!(
                    (*acl).AceCount == 3,
                    "服务应仅授予 SYSTEM、管理员和绑定用户权限"
                );
                let mut entry = std::ptr::null_mut();
                ensure!(GetAce(acl, 2, &mut entry) != 0, "无法读取用户授权");
                let mask = (*(entry.cast::<ACCESS_ALLOWED_ACE>())).Mask;
                let allowed = SERVICE_QUERY_CONFIG
                    | SERVICE_QUERY_STATUS
                    | SERVICE_START
                    | SERVICE_STOP
                    | SERVICE_INTERROGATE
                    | SERVICE_USER_DEFINED_CONTROL
                    | 0x20000;
                ensure!(
                    mask == allowed,
                    "用户权限不应包含修改服务程序、DACL、所有者或删除服务的能力"
                );
                Ok(())
            })();
            LocalFree(descriptor);
            result
        }
    }
}
