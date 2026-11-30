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
}
const BOOTSTRAP_VERSION: u32 = 6;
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
pub(super) fn installed() -> bool {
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
fn initialized() -> bool {
    installed()
        && controls_available()
        && owner()
            .and_then(|sid| Ok(service_folder(&sid)?.join("owner.json")))
            .ok()
            .and_then(|p| fs::read(p).ok())
            .and_then(|b| serde_json::from_slice::<Owner>(&b).ok())
            .is_some_and(|o| o.bootstrap_version == BOOTSTRAP_VERSION)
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
    if initialized() {
        return Ok(());
    }
    check_transition(service_state())?;
    privileged_setup(true)
}

fn check_transition(state: Option<u32>) -> Result<()> {
    match state {
        Some(SERVICE_START_PENDING) => bail!("Windows 正在启动旧版后台服务，请在状态稳定后重试。"),
        Some(SERVICE_STOP_PENDING) => bail!("Windows 正在停止旧版后台服务，请在状态稳定后重试。"),
        Some(SERVICE_PAUSE_PENDING | SERVICE_CONTINUE_PENDING) => {
            bail!("后台服务正在切换状态，请稍后重试。")
        }
        _ => Ok(()),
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
    service_state() == Some(SERVICE_RUNNING)
}
fn service_state() -> Option<u32> {
    let sid = owner().ok()?;
    unsafe {
        let manager = OpenSCManagerW(std::ptr::null(), std::ptr::null(), SC_MANAGER_CONNECT);
        if manager.is_null() {
            return None;
        }
        let service = OpenServiceW(
            manager,
            wide(&identity(&sid)).as_ptr(),
            SERVICE_QUERY_STATUS,
        );
        let mut value: SERVICE_STATUS = std::mem::zeroed();
        let queried = !service.is_null() && QueryServiceStatus(service, &mut value) != 0;
        if !service.is_null() {
            CloseServiceHandle(service);
        }
        CloseServiceHandle(manager);
        queried.then_some(value.dwCurrentState)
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
    fs::write(
        folder.join("owner.json"),
        serde_json::to_vec(&Owner {
            sid: sid.into(),
            bootstrap_version: BOOTSTRAP_VERSION,
        })?,
    )?;
    Ok(())
}

/// The UAC helper receives an immutable SID, never passwords, tokens, or shell code.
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
            })?,
        )?;
    } else if marker.exists() {
        fs::remove_file(marker)?;
    }
    Ok(())
}

fn status(state: u32) {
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
        dwWin32ExitCode: 0,
        dwServiceSpecificExitCode: 0,
        dwCheckPoint: 0,
        dwWaitHint: if state == SERVICE_STOP_PENDING {
            10000
        } else {
            0
        },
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
        status(SERVICE_STOP_PENDING);
    } else if code == SERVICE_CONTROL_INTERROGATE {
        status(SERVICE_RUNNING);
    }
}
unsafe extern "system" fn service_main(_: u32, _: *mut *mut u16) {
    let result = (|| -> Result<()> {
        let exe = std::env::current_exe()?.canonicalize()?;
        let owner: Owner = serde_json::from_slice(&fs::read(
            exe.parent().context("服务目录缺失")?.join("owner.json"),
        )?)?;
        ensure!(exe == worker(&owner.sid)?.canonicalize()?, "服务路径无效");
        let name = identity(&owner.sid);
        let handle = unsafe { RegisterServiceCtrlHandlerW(wide(&name).as_ptr(), Some(control)) };
        ensure!(!handle.is_null(), "服务控制器注册失败");
        STATUS.store(handle, Ordering::SeqCst);
        STOP.store(false, Ordering::SeqCst);
        status(SERVICE_RUNNING);
        let mut host = system_host::Supervisor::new(&owner.sid)?;
        while !STOP.load(Ordering::SeqCst) {
            let request = REQUEST.swap(0, Ordering::SeqCst);
            if (request == ENABLE_BOOT || request == DISABLE_BOOT)
                && change_boot(&owner.sid, request == ENABLE_BOOT).is_ok()
                && request == DISABLE_BOOT
            {
                STOP.store(true, Ordering::SeqCst);
                status(SERVICE_STOP_PENDING);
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
    status(SERVICE_STOPPED);
}

pub(crate) fn entry() -> Result<bool> {
    let args = std::env::args().collect::<Vec<_>>();
    if args.get(1).map(String::as_str) == Some("--snowrc-service-setup") {
        ensure!(
            args.len() == 4 && matches!(args[2].as_str(), "install" | "remove"),
            "服务设置参数无效"
        );
        configure(&args[3], args[2] == "install")?;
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
    use super::*;
    #[test]
    fn service_migration_waits_for_windows_to_finish_transitions() {
        for state in [
            SERVICE_START_PENDING,
            SERVICE_STOP_PENDING,
            SERVICE_PAUSE_PENDING,
            SERVICE_CONTINUE_PENDING,
        ] {
            assert!(check_transition(Some(state)).is_err());
        }
        for state in [None, Some(SERVICE_STOPPED), Some(SERVICE_RUNNING)] {
            assert!(check_transition(state).is_ok());
        }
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
