//! Interactive notification icon. The service never owns a shell window.
#[path = "tray_popup.rs"]
mod popup;
use super::service_status::State;
use anyhow::{Context, Result, bail};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::cell::Cell;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
    Graphics::Gdi::*,
    UI::{Controls::*, HiDpi::*, Shell::*, WindowsAndMessaging::*},
};
use windows_sys::core::w;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Action {
    Open,
    Settings,
    Logs,
    Lock,
    Exit,
}

const ITEMS: [(Action, &str, &str); 5] = [
    (Action::Open, "打开主界面", "\u{e8a7}"),
    (Action::Settings, "设置", "\u{e713}"),
    (Action::Logs, "日志", "\u{e8a5}"),
    (Action::Lock, "锁定", "\u{e72e}"),
    (Action::Exit, "退出", "\u{f3b1}"),
];
const HEADER: u32 = 100;
const FOOTER: u32 = 106;
const NOTIFY: u32 = WM_APP + 1;
const SHUTDOWN: u32 = WM_APP + 2;
fn entry(id: u32) -> Option<&'static (Action, &'static str, &'static str)> {
    ITEMS.get(id.checked_sub(HEADER + 1)? as usize)
}

#[derive(Clone, Copy)]
struct Status {
    unattended: bool,
    service: State,
}
impl Status {
    fn footer(self) -> String {
        let mode = if self.unattended {
            "无人值守"
        } else {
            "有人值守"
        };
        let connection = match self.service {
            State::Connected => "服务已连接",
            State::Reachable => "服务可达",
            State::Checking => "正在连接服务",
            State::Failed => "服务连接异常",
        };
        format!("{mode} · {connection}")
    }
}

pub(super) struct CameraWindow(usize);
impl CameraWindow {
    pub(super) fn visible(&self) -> bool {
        unsafe { IsWindowVisible(self.0 as HWND) != 0 && IsIconic(self.0 as HWND) == 0 }
    }
}

pub(super) struct Tray {
    root: usize,
    owner: usize,
    available: Arc<AtomicBool>,
    status: Arc<Mutex<Status>>,
    actions: mpsc::Receiver<Action>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl Tray {
    pub(super) fn attach(context: &eframe::CreationContext<'_>) -> Result<Self> {
        let RawWindowHandle::Win32(handle) = context.window_handle()?.as_raw() else {
            bail!("无法获取 Windows 主窗口");
        };
        Self::start(handle.hwnd.get() as usize)
    }

    fn start(root: usize) -> Result<Self> {
        let available = Arc::new(AtomicBool::new(false));
        let status = Arc::new(Mutex::new(Status {
            unattended: false,
            service: State::Checking,
        }));
        let (sender, actions) = mpsc::channel();
        let (ready, receive) = mpsc::sync_channel(1);
        let shared_status = status.clone();
        let registered = available.clone();
        // Keep tray interactions responsive even while the main window is hidden.
        let worker = std::thread::Builder::new()
            .name("snowrc-tray".into())
            .spawn(move || unsafe {
                SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
                if !popup::register_class() {
                    return;
                }
                let hwnd = CreateWindowExW(
                    WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                    popup::CLASS,
                    w!("SnowRC 通知区域"),
                    WS_POPUP | WS_CLIPCHILDREN,
                    0,
                    0,
                    0,
                    0,
                    null_mut(),
                    null_mut(),
                    null_mut(),
                    null(),
                );
                if hwnd.is_null() {
                    return;
                }
                let icon = super::branding::tray_icon();
                let owner = Owner {
                    root: root as HWND,
                    icon,
                    sender,
                    status: shared_status,
                    registered,
                    taskbar: RegisterWindowMessageW(w!("TaskbarCreated")),
                    dpi: Cell::new(96),
                    hover: Cell::new(None),
                };
                if !icon.is_null()
                    && SetWindowSubclass(hwnd, Some(callback), 1, (&owner as *const Owner) as usize)
                        != 0
                {
                    let buttons_ready = owner.create_buttons(hwnd);
                    if owner.taskbar != 0 {
                        ChangeWindowMessageFilterEx(hwnd, owner.taskbar, MSGFLT_ALLOW, null_mut());
                    }
                    owner.register(hwnd);
                    SetTimer(hwnd, 1, 1000, None);
                    if buttons_ready && ready.send(hwnd as usize).is_ok() {
                        let mut msg = MSG::default();
                        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
                            TranslateMessage(&msg);
                            DispatchMessageW(&msg);
                        }
                    }
                    Shell_NotifyIconW(NIM_DELETE, &owner.data(hwnd));
                    owner.registered.store(false, Ordering::Release);
                    RemoveWindowSubclass(hwnd, Some(callback), 1);
                }
                DestroyWindow(hwnd);
                if !icon.is_null() {
                    DestroyIcon(icon);
                }
            })?;
        let owner = receive.recv().context("无法创建 Windows 托盘")?;
        Ok(Self {
            root,
            owner,
            available,
            status,
            actions,
            worker: Some(worker),
        })
    }

    pub(super) fn available(&self) -> bool {
        self.available.load(Ordering::Acquire)
    }
    pub(super) fn hide(&self) -> bool {
        if !self.available() {
            return false;
        }
        unsafe {
            ShowWindow(self.root as HWND, SW_HIDE);
        }
        true
    }
    pub(super) fn camera_window(&self) -> CameraWindow {
        CameraWindow(self.root)
    }
    pub(super) fn hidden(&self) -> bool {
        unsafe { IsWindowVisible(self.root as HWND) == 0 }
    }
    pub(super) fn show(&self) {
        let hwnd = self.root as HWND;
        unsafe {
            ShowWindow(
                hwnd,
                if IsIconic(hwnd) != 0 {
                    SW_RESTORE
                } else {
                    SW_SHOW
                },
            );
            SetForegroundWindow(hwnd);
        }
    }
    pub(super) fn action(&self) -> Option<Action> {
        self.actions.try_recv().ok()
    }
    pub(super) fn update(&self, unattended: bool, service: State) {
        *self.status.lock().unwrap_or_else(|e| e.into_inner()) = Status {
            unattended,
            service,
        };
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        unsafe {
            PostMessageW(self.owner as HWND, SHUTDOWN, 0, 0);
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

struct Owner {
    root: HWND,
    icon: HICON,
    sender: mpsc::Sender<Action>,
    status: Arc<Mutex<Status>>,
    registered: Arc<AtomicBool>,
    taskbar: u32,
    dpi: Cell<u32>,
    hover: Cell<Option<u32>>,
}

impl Owner {
    fn data(&self, hwnd: HWND) -> NOTIFYICONDATAW {
        let mut data = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: 1,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP,
            uCallbackMessage: NOTIFY,
            hIcon: self.icon,
            ..Default::default()
        };
        for (dest, src) in data.szTip.iter_mut().zip("SnowRC 远程协助".encode_utf16()) {
            *dest = src;
        }
        data
    }
    fn register(&self, hwnd: HWND) {
        let mut data = self.data(hwnd);
        let ok = unsafe { Shell_NotifyIconW(NIM_ADD, &data) != 0 };
        if ok {
            data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
            unsafe {
                Shell_NotifyIconW(NIM_SETVERSION, &data);
            }
        }
        self.registered.store(ok, Ordering::Release);
    }
    fn dispatch(&self, action: Action) {
        if self.sender.send(action).is_ok() {
            // Hidden HWNDs do not reliably receive invalidation-based redraws.
            unsafe {
                PostMessageW(self.root, WM_PAINT, 0, 0);
            }
        }
    }
    fn px(&self, logical: i32) -> i32 {
        (logical * self.dpi.get() as i32 + 48) / 96
    }
}

// The owner lives on this message loop's stack until the subclass is removed.
unsafe extern "system" fn callback(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    _: usize,
    data: usize,
) -> LRESULT {
    let owner = unsafe { &*(data as *const Owner) };
    unsafe {
        match msg {
            NOTIFY => {
                let event = (lp as u32) & 0xffff;
                match event {
                    WM_CONTEXTMENU | WM_RBUTTONUP => {
                        let mut point = POINT {
                            x: wp as i16 as i32,
                            y: (wp >> 16) as i16 as i32,
                        };
                        if point.x == -1 && point.y == -1 {
                            let id = NOTIFYICONIDENTIFIER {
                                cbSize: size_of::<NOTIFYICONIDENTIFIER>() as u32,
                                hWnd: hwnd,
                                uID: 1,
                                ..Default::default()
                            };
                            let mut r = RECT::default();
                            if Shell_NotifyIconGetRect(&id, &mut r) >= 0 {
                                point = POINT {
                                    x: (r.left + r.right) / 2,
                                    y: (r.top + r.bottom) / 2,
                                };
                            } else {
                                GetCursorPos(&mut point);
                            }
                        } else if event == WM_RBUTTONUP {
                            GetCursorPos(&mut point);
                        }
                        owner.menu(hwnd, point);
                    }
                    NIN_SELECT | WM_LBUTTONUP => owner.dispatch(Action::Open),
                    n if n == NIN_SELECT + 1 => owner.dispatch(Action::Open),
                    _ => {}
                }
            }
            WM_COMMAND if (wp >> 16) == BN_CLICKED as usize && lp != 0 => {
                if let Some(&(action, _, _)) = entry(wp as u16 as u32)
                    && GetParent(lp as HWND) == hwnd
                    && IsWindowVisible(hwnd) != 0
                {
                    ShowWindow(hwnd, SW_HIDE);
                    owner.dispatch(action);
                }
            }
            WM_DRAWITEM if lp != 0 => {
                let item = &*(lp as *const DRAWITEMSTRUCT);
                if item.CtlType == ODT_BUTTON {
                    let active = owner
                        .hover
                        .get()
                        .map_or(item.itemState & ODS_FOCUS != 0, |id| id == item.CtlID);
                    owner.draw_part(item.hDC, item.rcItem, item.CtlID, active);
                    return 1;
                }
            }
            WM_PAINT => owner.paint(hwnd),
            WM_ERASEBKGND => return 1,
            WM_ACTIVATE if wp as u16 == WA_INACTIVE as u16 => {
                ShowWindow(hwnd, SW_HIDE);
            }
            WM_CLOSE | WM_CANCELMODE => {
                ShowWindow(hwnd, SW_HIDE);
            }
            n if n != 0 && n == owner.taskbar => {
                owner.register(hwnd);
            }
            WM_TIMER => {
                if !owner.registered.load(Ordering::Acquire) {
                    owner.register(hwnd);
                }
                if IsWindowVisible(hwnd) != 0 {
                    InvalidateRect(hwnd, &owner.footer_rect(hwnd), 0);
                }
                if IsWindowVisible(owner.root) == 0 {
                    if !owner.registered.load(Ordering::Acquire) {
                        ShowWindowAsync(owner.root, SW_SHOW);
                    }
                    PostMessageW(owner.root, WM_PAINT, 0, 0);
                }
            }
            SHUTDOWN => {
                PostQuitMessage(0);
            }
            _ => return DefSubclassProc(hwnd, msg, wp, lp),
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui;
    use std::time::{Duration, Instant};

    #[test]
    fn only_action_rows_dispatch_commands() {
        assert!(entry(HEADER).is_none());
        assert!(entry(FOOTER).is_none());
        let actions: Vec<_> = (HEADER..=FOOTER)
            .filter_map(|id| entry(id).map(|e| e.0))
            .collect();
        assert_eq!(
            actions,
            [
                Action::Open,
                Action::Settings,
                Action::Logs,
                Action::Lock,
                Action::Exit
            ]
        );
        assert_eq!(
            Status {
                unattended: false,
                service: State::Failed
            }
            .footer(),
            "有人值守 · 服务连接异常"
        );
        assert_eq!(
            Status {
                unattended: true,
                service: State::Connected
            }
            .footer(),
            "无人值守 · 服务已连接"
        );
    }

    #[test]
    #[ignore = "requires an interactive Windows Explorer notification area"]
    fn explorer_icon_closes_to_tray_in_both_modes_and_explicit_quit_removes_it() {
        let root = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW,
                w!("STATIC"),
                w!("SnowRC tray test"),
                WS_POPUP,
                0,
                0,
                1,
                1,
                null_mut(),
                null_mut(),
                null_mut(),
                null(),
            )
        };
        assert!(!root.is_null());
        let tray = Tray::start(root as usize).unwrap();
        assert!(tray.available.load(Ordering::Acquire));
        let hwnd = tray.owner as HWND;
        let icon = NOTIFYICONIDENTIFIER {
            cbSize: size_of::<NOTIFYICONIDENTIFIER>() as u32,
            hWnd: hwnd,
            uID: 1,
            ..Default::default()
        };
        let mut rect = RECT::default();
        assert!(unsafe { Shell_NotifyIconGetRect(&icon, &mut rect) } >= 0);
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mut desktop = super::super::Desktop::new(runtime.handle().clone());
        desktop.tray = Some(tray);
        let ctx = egui::Context::default();
        let close_event = || {
            let mut input = egui::RawInput::default();
            input
                .viewports
                .get_mut(&egui::ViewportId::ROOT)
                .unwrap()
                .events
                .push(egui::ViewportEvent::Close);
            input
        };
        for unattended in [false, true] {
            desktop.unattended = unattended;
            desktop.close_behavior = if unattended {
                super::super::CloseBehavior::Exit
            } else {
                super::super::CloseBehavior::Tray
            };
            unsafe {
                ShowWindow(root, SW_SHOWNOACTIVATE);
            }
            let out = ctx.run(close_event(), |ctx| desktop.tick_tray(ctx));
            assert!(
                out.viewport_output[&egui::ViewportId::ROOT]
                    .commands
                    .contains(&egui::ViewportCommand::CancelClose)
            );
            assert!(desktop.tray.as_ref().unwrap().hidden());
            assert!(!desktop.quitting);
            unsafe {
                PostMessageW(hwnd, NOTIFY, 0, (1 << 16) | NIN_SELECT as isize);
            }
            let until = Instant::now() + Duration::from_secs(3);
            while desktop.tray.as_ref().unwrap().hidden() && Instant::now() < until {
                let _ = ctx.run(Default::default(), |ctx| desktop.tick_tray(ctx));
                std::thread::sleep(Duration::from_millis(10));
            }
            assert!(!desktop.tray.as_ref().unwrap().hidden());
        }
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{VK_END, VK_ESCAPE, VK_RETURN};
        let open = || unsafe {
            PostMessageW(
                hwnd,
                NOTIFY,
                (350 << 16) | 310,
                (1 << 16) | WM_CONTEXTMENU as isize,
            );
            let until = Instant::now() + Duration::from_secs(3);
            while IsWindowVisible(hwnd) == 0 && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(10));
            }
            assert_ne!(IsWindowVisible(hwnd), 0);
        };
        open();
        let first = unsafe { GetDlgItem(hwnd, HEADER as i32 + 1) };
        let last = unsafe { GetDlgItem(hwnd, FOOTER as i32 - 1) };
        assert!(!first.is_null() && !last.is_null());
        unsafe {
            assert_ne!(GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST, 0);
            let region = CreateRectRgn(0, 0, 0, 0);
            let kind = GetWindowRgn(hwnd, region);
            let square_corner = PtInRegion(region, 0, 0);
            let inside = PtInRegion(region, 30, 30);
            DeleteObject(region);
            assert_eq!(kind, COMPLEXREGION);
            assert_eq!(square_corner, 0);
            assert_ne!(inside, 0);
            SendMessageW(first, WM_KEYDOWN, VK_ESCAPE as usize, 0);
            assert_eq!(IsWindowVisible(hwnd), 0);
        }
        open();
        unsafe {
            SendMessageW(first, WM_KEYDOWN, VK_END as usize, 0);
            let mut gui = GUITHREADINFO {
                cbSize: size_of::<GUITHREADINFO>() as u32,
                ..Default::default()
            };
            GetGUIThreadInfo(GetWindowThreadProcessId(hwnd, null_mut()), &mut gui);
            assert_eq!(gui.hwndFocus, last);
            PostMessageW(last, WM_KEYDOWN, VK_RETURN as usize, 0);
        }
        let until = Instant::now() + Duration::from_secs(3);
        let issued = loop {
            let out = ctx.run(Default::default(), |ctx| desktop.tick_tray(ctx));
            if desktop.quitting {
                break out;
            }
            assert!(
                Instant::now() < until,
                "Exit was not delivered from the tray menu"
            );
            std::thread::sleep(Duration::from_millis(10));
        };
        assert!(
            issued.viewport_output[&egui::ViewportId::ROOT]
                .commands
                .contains(&egui::ViewportCommand::Close)
        );
        let closing = ctx.run(close_event(), |ctx| desktop.tick_tray(ctx));
        assert!(
            !closing.viewport_output[&egui::ViewportId::ROOT]
                .commands
                .contains(&egui::ViewportCommand::CancelClose)
        );
        drop(desktop);
        assert!(unsafe { Shell_NotifyIconGetRect(&icon, &mut rect) } < 0);
        unsafe {
            DestroyWindow(root);
        }
    }
}
