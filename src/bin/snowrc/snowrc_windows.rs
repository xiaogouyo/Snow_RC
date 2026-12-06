use std::{
    collections::HashSet,
    mem::{size_of, zeroed},
    ptr::{NonNull, null_mut},
};

use anyhow::{Context, Result, ensure};
use image::{ExtendedColorType, codecs::jpeg::JpegEncoder};
use windows_sys::Win32::{
    Foundation::POINT,
    Graphics::Gdi::*,
    System::StationsAndDesktops::*,
    UI::{HiDpi::*, Input::KeyboardAndMouse::*},
};

pub fn system_mode() -> bool {
    super::super::desktop::windows_service::system_host::secure_desktop_allowed()
}

thread_local! {
    static INPUT_SESSION: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
    static INPUT_FAILURE: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}
pub(crate) fn set_input_session(id: &str) {
    INPUT_SESSION.with(|session| *session.borrow_mut() = Some(id.into()));
    super::super::diagnostics::event("INFO", "input", Some(id), "worker_context", &input_context());
}

pub fn default_desktop() -> bool {
    input_desktop(system_mode())
}

pub(super) fn capture_desktop() -> Option<String> {
    if system_mode() && !active_session() { return None; }
    unsafe {
        let desktop = OpenInputDesktop(0, 0, DESKTOP_READOBJECTS);
        if desktop.is_null() { return None; }
        let name = desktop_name(desktop);
        CloseDesktop(desktop);
        (name.eq_ignore_ascii_case("Default") || (system_mode() && name.eq_ignore_ascii_case("Winlogon"))).then_some(name)
    }
}

fn active_session() -> bool {
    use windows_sys::Win32::System::{RemoteDesktop::*, Threading::GetCurrentProcessId};
    unsafe {
        let mut session = 0;
        if ProcessIdToSessionId(GetCurrentProcessId(), &mut session) == 0 || session == 0 { return false; }
        let mut data = null_mut();
        let mut length = 0;
        if WTSQuerySessionInformationW(null_mut(), session, WTSConnectState, &mut data, &mut length) == 0 { return false; }
        let active = length as usize >= size_of::<WTS_CONNECTSTATE_CLASS>()
            && *(data.cast::<WTS_CONNECTSTATE_CLASS>()) == WTSActive;
        WTSFreeMemory(data.cast());
        active
    }
}

fn input_desktop(allow_secure: bool) -> bool {
    if allow_secure && !active_session() { return false; }
    unsafe {
        let desktop = OpenInputDesktop(0, 0, DESKTOP_READOBJECTS);
        if desktop.is_null() {
            return false;
        }
        let mut name = [0u16; 64];
        let mut length = 0;
        let ok = GetUserObjectInformationW(
            desktop,
            UOI_NAME,
            name.as_mut_ptr().cast(),
            size_of::<[u16; 64]>() as u32,
            &mut length,
        );
        CloseDesktop(desktop);
        let name = String::from_utf16_lossy(
            &name[..name
                .iter()
                .position(|value| *value == 0)
                .unwrap_or(name.len())],
        );
        ok != 0
            && (name.eq_ignore_ascii_case("Default")
                || (allow_secure && name.eq_ignore_ascii_case("Winlogon")))
    }
}

/// A fresh capture/input worker attaches only for the native call, and restores
/// its original desktop before returning to Tokio's shared blocking pool.
pub(super) struct DesktopGuard {
    original: HDESK,
    input: HDESK,
}
// Include mapped generic write rights, not only WRITEOBJECTS: opening a
// desktop can succeed while SendInput is still denied with Win32 error 5.
const INPUT_DESKTOP_ACCESS: u32 = DESKTOP_READOBJECTS
    | DESKTOP_WRITEOBJECTS
    | DESKTOP_CREATEWINDOW
    | DESKTOP_SWITCHDESKTOP
    | windows_sys::Win32::Foundation::GENERIC_WRITE;
impl DesktopGuard {
    pub(super) fn attach() -> Result<Self> {
        ensure!(default_desktop(), "Windows 输入桌面暂不可用");
        if !system_mode() {
            return Ok(Self {
                original: null_mut(),
                input: null_mut(),
            });
        }
        unsafe {
            let original =
                GetThreadDesktop(windows_sys::Win32::System::Threading::GetCurrentThreadId());
            ensure!(!original.is_null(), "无法获取当前线程桌面");
            let input = OpenInputDesktop(
                0,
                0,
                INPUT_DESKTOP_ACCESS,
            );
            ensure!(!input.is_null(), "无法打开系统输入桌面：{}", std::io::Error::last_os_error());
            if SetThreadDesktop(input) == 0 {
                let error = std::io::Error::last_os_error();
                CloseDesktop(input);
                anyhow::bail!("无法绑定系统输入桌面：{error}");
            }
            Ok(Self { original, input })
        }
    }
}
impl Drop for DesktopGuard {
    fn drop(&mut self) {
        if !self.input.is_null() {
            unsafe {
                SetThreadDesktop(self.original);
                CloseDesktop(self.input);
            }
        }
    }
}

#[cfg(test)]
struct Capture {
    screen: HDC,
    memory: HDC,
    bitmap: HBITMAP,
    original: HGDIOBJ,
}

#[cfg(test)]
impl Drop for Capture {
    fn drop(&mut self) {
        unsafe {
            if !self.original.is_null() {
                SelectObject(self.memory, self.original);
            }
            if !self.bitmap.is_null() {
                DeleteObject(self.bitmap);
            }
            if !self.memory.is_null() {
                DeleteDC(self.memory);
            }
            if !self.screen.is_null() {
                ReleaseDC(null_mut(), self.screen);
            }
        }
    }
}

// Capture borrows a Tokio worker. Restore its previous coordinate system on every exit.
#[cfg(test)]
struct PhysicalPixels(DPI_AWARENESS_CONTEXT);

#[cfg(test)]
impl PhysicalPixels {
    fn enter() -> Result<Self> {
        let previous =
            unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        ensure!(!previous.is_null(), "无法切换到物理像素坐标");
        Ok(Self(previous))
    }
}

#[cfg(test)]
impl Drop for PhysicalPixels {
    fn drop(&mut self) {
        unsafe {
            SetThreadDpiAwarenessContext(self.0);
        }
    }
}

#[cfg(test)]
pub(super) fn jpeg_with(
    settings: super::DisplaySettings,
) -> Result<(Vec<u8>, super::DesktopSource)> {
    ensure!(settings.valid(), "画面设置无效");
    let _desktop = DesktopGuard::attach()?;
    let _physical_pixels = PhysicalPixels::enter()?;
    let mut capture = Capture {
        screen: null_mut(),
        memory: null_mut(),
        bitmap: null_mut(),
        original: null_mut(),
    };
    let (source, width, height, bgra) = unsafe {
        let monitor = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        let mut info: MONITORINFO = zeroed();
        info.cbSize = size_of::<MONITORINFO>() as u32;
        ensure!(
            GetMonitorInfoW(monitor, &mut info) != 0,
            "无法读取主屏幕尺寸"
        );
        let rect = info.rcMonitor;
        let source_w = rect.right - rect.left;
        let source_h = rect.bottom - rect.top;
        ensure!(source_w > 0 && source_h > 0, "主屏幕不可用");
        let source = super::DesktopSource {
            desktop_pixels: [source_w as u32, source_h as u32],
        };
        let [width, height] = source.output_size(settings).map(|d| d as i32);
        capture.screen = GetDC(null_mut());
        ensure!(!capture.screen.is_null(), "无法读取主屏幕");
        capture.memory = CreateCompatibleDC(capture.screen);
        ensure!(!capture.memory.is_null(), "无法创建采集缓冲区");
        let mut info: BITMAPINFO = zeroed();
        info.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
        info.bmiHeader.biWidth = width;
        info.bmiHeader.biHeight = -height;
        info.bmiHeader.biPlanes = 1;
        info.bmiHeader.biBitCount = 32;
        info.bmiHeader.biCompression = BI_RGB;
        let mut pixels = null_mut();
        capture.bitmap = CreateDIBSection(
            capture.screen,
            &info,
            DIB_RGB_COLORS,
            &mut pixels,
            null_mut(),
            0,
        );
        let pixels = NonNull::new(pixels).context("无法分配屏幕采集缓冲区")?;
        ensure!(!capture.bitmap.is_null(), "无法创建采集位图");
        capture.original = SelectObject(capture.memory, capture.bitmap);
        ensure!(!capture.original.is_null(), "无法选中采集位图");
        if width != source_w || height != source_h {
            SetStretchBltMode(capture.memory, HALFTONE);
            SetBrushOrgEx(capture.memory, 0, 0, null_mut());
        }
        ensure!(
            StretchBlt(
                capture.memory,
                0,
                0,
                width,
                height,
                capture.screen,
                rect.left,
                rect.top,
                source_w,
                source_h,
                SRCCOPY | CAPTUREBLT
            ) != 0,
            "主屏幕采集失败"
        );
        GdiFlush();
        let data =
            std::slice::from_raw_parts(pixels.as_ptr().cast::<u8>(), (width * height * 4) as usize);
        (source, width as u32, height as u32, data)
    };
    let rgb = bgra
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|pixel| [pixel[2], pixel[1], pixel[0]])
        .collect::<Vec<_>>();
    let mut jpeg = Vec::new();
    JpegEncoder::new_with_quality(&mut jpeg, settings.quality).encode(
        &rgb,
        width,
        height,
        ExtendedColorType::Rgb8,
    )?;
    Ok((jpeg, source))
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub enum Event {
    Move(u16, u16),
    Button(u16, u16, u8, bool),
    Wheel(i16),
    Key(u16, bool),
    Release,
}

#[derive(Default)]
pub struct Input {
    keys: HashSet<u16>,
    buttons: HashSet<u8>,
    desktop: String,
}

/// Windows desktop attachment and held keys must stay on one native thread.
/// Tokio tasks may move between workers after every await.
pub struct InputWorker {
    sender: Option<std::sync::mpsc::SyncSender<Event>>,
    thread: Option<std::thread::JoinHandle<()>>,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    pub failure: tokio::sync::watch::Receiver<Option<String>>,
}
impl InputWorker {
    pub(crate) fn for_session(_backend: &super::Backend, id: &str) -> Result<Self> {
        let id = id.to_owned();
        Self::spawn(move || {
            set_input_session(&id);
            let mut input = Input::default();
            move |event| {
                INPUT_FAILURE.with(|failure| failure.borrow_mut().take());
                input.apply(event).map_err(|error| {
                    let detail = INPUT_FAILURE.with(|failure| failure.borrow().clone());
                    anyhow::anyhow!("{error}; {}", detail.unwrap_or_else(input_context))
                })
            }
        })
    }
    pub fn new() -> Result<Self> {
        Self::spawn(|| {
            let mut input = Input::default();
            move |event| input.apply(event)
        })
    }
    fn spawn<F: FnMut(Event) -> Result<()> + 'static>(
        make: impl FnOnce() -> F + Send + 'static,
    ) -> Result<Self> {
        let (sender, receiver) = std::sync::mpsc::sync_channel(96);
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let cancelled = stop.clone();
        let (failure, errors) = tokio::sync::watch::channel(None);
        let thread = std::thread::Builder::new()
            .name("snowrc-input".into())
            .spawn(move || {
                let mut apply = make();
                while !cancelled.load(std::sync::atomic::Ordering::Acquire) {
                    match receiver.recv_timeout(std::time::Duration::from_millis(50)) {
                        Ok(event) => {
                            let error = apply(event).err().map(|error| error.to_string());
                            failure.send_if_modified(|previous| {
                                if *previous == error {
                                    false
                                } else {
                                    *previous = error;
                                    true
                                }
                            });
                        }
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                        Err(_) => break,
                    }
                }
                // Input's Drop releases held keys on this same thread.
            })?;
        Ok(Self {
            sender: Some(sender),
            thread: Some(thread),
            stop,
            failure: errors,
        })
    }
    pub fn send(&self, event: Event) -> Result<()> {
        self.sender
            .as_ref()
            .context("输入线程已关闭")?
            .try_send(event)
            .map_err(|_| anyhow::anyhow!("输入队列已满或输入线程已停止"))
    }
}
impl Drop for InputWorker {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Release);
        self.sender.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod input_worker_tests {
    use super::*;
    #[test]
    #[ignore = "requires an interactive desktop; sends only zero relative mouse motion"]
    fn native_desktop_write_access_accepts_zero_motion_input() {
        std::thread::spawn(|| unsafe {
            use windows_sys::Win32::{Foundation::{SetLastError, GetLastError}, System::Threading::GetCurrentThreadId};
            let original = GetThreadDesktop(GetCurrentThreadId());
            let limited = DESKTOP_READOBJECTS | DESKTOP_WRITEOBJECTS | DESKTOP_CREATEWINDOW | DESKTOP_SWITCHDESKTOP;
            for (label, rights) in [("previous", limited), ("generic-write", INPUT_DESKTOP_ACCESS)] {
                let input = OpenInputDesktop(0, 0, rights);
                assert!(!input.is_null(), "{label}: {}", std::io::Error::last_os_error());
                if SetThreadDesktop(input)==0 {
                    let error = std::io::Error::last_os_error();
                    CloseDesktop(input);
                    panic!("{label}: {error}");
                }
                let guard = DesktopGuard { original, input };
                // No clicks, keys, focus changes or absolute cursor movement.
                let event = mouse(MOUSEEVENTF_MOVE, 0, 0, 0);
                SetLastError(0);
                let sent = SendInput(1, &event, size_of::<INPUT>() as i32);
                let error = GetLastError();
                eprintln!("{label}: sent={sent} expected=1 os_error={error}; {}", input_context());
                drop(guard);
                if label=="generic-write" { assert_eq!(sent, 1, "native input denied: os_error={error}"); }
            }
        }).join().unwrap();
    }

    #[test]
    fn denied_input_does_not_kill_worker_and_next_input_can_recover() {
        let (processed, done) = std::sync::mpsc::channel();
        let mut worker = InputWorker::spawn(move || {
            let mut first = true;
            move |_| {
                if first {
                    first = false;
                    anyhow::bail!("Windows denied test input");
                }
                processed.send(()).unwrap();
                Ok(())
            }
        })
        .unwrap();
        worker.send(Event::Release).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while worker.failure.borrow().is_none() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        worker.send(Event::Release).unwrap();
        done.recv_timeout(std::time::Duration::from_secs(2))
            .unwrap();
        while worker.failure.borrow().is_some() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert!(!worker.thread.as_ref().unwrap().is_finished());
        worker.failure.borrow_and_update();
    }
    #[test]
    fn input_worker_owns_a_native_thread_and_joins_on_disconnect() {
        let worker = InputWorker::new().unwrap();
        assert_ne!(
            worker.thread.as_ref().unwrap().thread().id(),
            std::thread::current().id()
        );
        let errors = worker.failure.clone();
        drop(worker);
        assert!(
            errors.has_changed().is_err(),
            "worker must finish even with no incoming events"
        );
        assert!(errors.borrow().is_none());
    }
}

const BUTTONS: [(u32, u32); 3] = [
    (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
    (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
    (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
];

fn mouse(flags: u32, x: i32, y: i32, data: u32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: x,
                dy: y,
                mouseData: data,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn key(code: u16, pressed: bool) -> INPUT {
    let extended = matches!(code, 0x21..=0x28 | 0x2d | 0x2e);
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: code,
                wScan: 0,
                dwFlags: (if extended { KEYEVENTF_EXTENDEDKEY } else { 0 })
                    | (if pressed { 0 } else { KEYEVENTF_KEYUP }),
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn report_input_failure(message: &str) {
    // Preserve the actual failed call before diagnostics touch GetLastError.
    // This bounded, metadata-only snapshot also travels to the controller log.
    INPUT_FAILURE.with(|failure| *failure.borrow_mut() = Some(message.chars().take(768).collect()));
    static LAST: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if last.is_none_or(|t| t.elapsed() >= std::time::Duration::from_secs(5)) {
        *last = Some(std::time::Instant::now());
        INPUT_SESSION.with(|session| super::super::diagnostics::event("ERROR", "input", session.borrow().as_deref(), "injection_failed", message));
    }
}

fn desktop_name(desktop: HDESK) -> String {
    let mut data = [0u16; 128];
    let mut count = 0;
    if unsafe { GetUserObjectInformationW(desktop, UOI_NAME, data.as_mut_ptr().cast(), size_of_val(&data) as u32, &mut count) } == 0 {
        return "unavailable".into();
    }
    String::from_utf16_lossy(&data[..data.iter().position(|v| *v == 0).unwrap_or(data.len())])
}

fn integrity(process: windows_sys::Win32::Foundation::HANDLE) -> Option<u32> {
    use windows_sys::Win32::{Foundation::CloseHandle, Security::*, System::Threading::OpenProcessToken};
    unsafe {
        let mut token = null_mut();
        if OpenProcessToken(process, TOKEN_QUERY, &mut token) == 0 { return None; }
        let mut data = [0usize; 128];
        let mut size = 0;
        let ok = GetTokenInformation(token, TokenIntegrityLevel, data.as_mut_ptr().cast(), size_of_val(&data) as u32, &mut size);
        let result = if ok != 0 {
            let sid = (*(data.as_ptr().cast::<TOKEN_MANDATORY_LABEL>())).Label.Sid;
            let count = *GetSidSubAuthorityCount(sid);
            if count > 0 { Some(*GetSidSubAuthority(sid, u32::from(count - 1))) } else { None }
        } else { None };
        CloseHandle(token);
        result
    }
}

fn input_context() -> String {
    use windows_sys::Win32::{Foundation::CloseHandle, System::{RemoteDesktop::ProcessIdToSessionId, Threading::*}, UI::WindowsAndMessaging::*};
    unsafe {
        let mut session = u32::MAX;
        ProcessIdToSessionId(GetCurrentProcessId(), &mut session);
        let mut target = 0;
        GetWindowThreadProcessId(GetForegroundWindow(), &mut target);
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, target);
        let target_integrity = if process.is_null() { None } else { let level = integrity(process); CloseHandle(process); level };
        let desktop = OpenInputDesktop(0, 0, DESKTOP_READOBJECTS);
        let name = if desktop.is_null() { "unavailable".into() } else { let name = desktop_name(desktop); CloseDesktop(desktop); name };
        let thread_desktop = GetThreadDesktop(GetCurrentThreadId());
        let mut receiving_input = 0i32;
        let mut length = 0;
        let input_object = GetUserObjectInformationW(thread_desktop, UOI_IO,
            (&mut receiving_input as *mut i32).cast(), size_of::<i32>() as u32, &mut length);
        let mut station = [0u16; 128];
        let station_ok = GetUserObjectInformationW(GetProcessWindowStation(), UOI_NAME,
            station.as_mut_ptr().cast(), size_of_val(&station) as u32, &mut length);
        let station = if station_ok!=0 { String::from_utf16_lossy(&station[..station.iter().position(|v| *v==0).unwrap_or(station.len())]) } else { "unavailable".into() };
        let active = (input_object != 0).then_some(receiving_input != 0);
        format!("pid={} session_id={session} integrity={:?} foreground_pid={target} foreground_integrity={target_integrity:?} window_station={station} input_desktop={name} thread_desktop={} thread_is_input={active:?} system_agent={}",
            GetCurrentProcessId(), integrity(GetCurrentProcess()), desktop_name(thread_desktop), system_mode())
    }
}

pub(crate) fn host_input_context() -> String {
    format!("version={}; {}", env!("CARGO_PKG_VERSION"), input_context())
}

fn send(inputs: &[INPUT]) -> bool {
    unsafe { windows_sys::Win32::Foundation::SetLastError(0); }
    let sent = unsafe {
        SendInput(
            inputs.len() as u32,
            inputs.as_ptr(),
            size_of::<INPUT>() as i32,
        )
    };
    let os_error = unsafe { windows_sys::Win32::Foundation::GetLastError() };
    if sent != inputs.len() as u32 {
        // Do not record input contents. UIPI can block SendInput without an OS error.
        report_input_failure(&format!(
            "sent={sent} expected={} os_error={os_error}; {}; cause=undetermined (UIPI is not reported by SendInput)",
            inputs.len(),
            input_context()
        ));
        false
    } else {
        true
    }
}

impl Input {
    pub fn apply(&mut self, event: Event) -> Result<()> {
        let _desktop = match DesktopGuard::attach() {
            Ok(desktop) => desktop,
            Err(error) => {
                self.desktop.clear();
                report_input_failure(&format!("input desktop: {error}; {}", input_context()));
                return Err(error);
            }
        };
        let desktop = unsafe { desktop_name(GetThreadDesktop(windows_sys::Win32::System::Threading::GetCurrentThreadId())) };
        if self.desktop != desktop {
            // Do not carry a held modifier/button across desktop boundaries.
            self.release();
            INPUT_SESSION.with(|session| super::super::diagnostics::event("INFO", "input", session.borrow().as_deref(), "desktop_changed", &format!("from={} to={desktop}; {}", self.desktop, input_context())));
            self.desktop = desktop;
        }
        let move_to = |x: u16, y: u16| {
            mouse(
                MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_MOVE,
                x.into(),
                y.into(),
                0,
            )
        };
        match event {
            Event::Move(x, y) => {
                ensure!(
                    send(&[move_to(x, y)]),
                    "Windows 拒绝鼠标输入，请检查被控端运行权限与输入桌面"
                );
            }
            Event::Button(x, y, button, down) if usize::from(button) < BUTTONS.len() => {
                let (press, release) = BUTTONS[usize::from(button)];
                ensure!(
                    send(&[
                        move_to(x, y),
                        mouse(if down { press } else { release }, 0, 0, 0),
                    ]),
                    "Windows 拒绝鼠标按钮输入，请检查被控端运行权限与输入桌面"
                );
                {
                    if down {
                        self.buttons.insert(button);
                    } else {
                        self.buttons.remove(&button);
                    }
                }
            }
            Event::Wheel(delta) => {
                ensure!(
                    send(&[mouse(
                        MOUSEEVENTF_WHEEL,
                        0,
                        0,
                        i32::from(delta.clamp(-480, 480)) as u32,
                    )]),
                    "Windows 拒绝滚轮输入，请检查被控端运行权限与输入桌面"
                );
            }
            Event::Key(code, down) if matches!(code, 0x08 | 0x09 | 0x0d | 0x10..=0x12 | 0x1b | 0x20..=0x28 | 0x2d | 0x2e | 0x30..=0x39 | 0x41..=0x5a | 0x70..=0x7b | 0xba..=0xc0 | 0xdb..=0xde) =>
            {
                ensure!(
                    send(&[key(code, down)]),
                    "Windows 拒绝键盘输入，请检查被控端运行权限与输入桌面"
                );
                {
                    if down {
                        self.keys.insert(code);
                    } else {
                        self.keys.remove(&code);
                    }
                }
            }
            Event::Release => self.release(),
            _ => {}
        }
        Ok(())
    }

    fn release(&mut self) {
        for code in self.keys.drain() {
            send(&[key(code, false)]);
        }
        for button in self.buttons.drain() {
            send(&[mouse(BUTTONS[usize::from(button)].1, 0, 0, 0)]);
        }
    }
}

impl Drop for Input {
    fn drop(&mut self) {
        if let Ok(_desktop) = DesktopGuard::attach() {
            self.release();
        }
    }
}
