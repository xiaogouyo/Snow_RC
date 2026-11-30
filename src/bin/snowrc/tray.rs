//! Interactive notification icon. The service never owns a shell window.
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
    (Action::Exit, "退出", "\u{e8bb}"),
];
const HEADER: u32 = 100;
const FOOTER: u32 = 106;
const NOTIFY: u32 = WM_APP + 1;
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
        // A native menu runs a nested message loop. Keep recording, consent prompts
        // and the renderer on their own thread while the user browses the menu.
        let worker = std::thread::Builder::new()
            .name("snowrc-tray".into())
            .spawn(move || unsafe {
                let hwnd = CreateWindowExW(
                    WS_EX_TOOLWINDOW,
                    w!("STATIC"),
                    w!("SnowRC 通知区域"),
                    WS_POPUP,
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
                let icon = brand_icon();
                let owner = Owner {
                    root: root as HWND,
                    icon,
                    sender,
                    status: shared_status,
                    registered,
                    taskbar: RegisterWindowMessageW(w!("TaskbarCreated")),
                    dpi: Cell::new(96),
                };
                if !icon.is_null()
                    && SetWindowSubclass(hwnd, Some(callback), 1, (&owner as *const Owner) as usize)
                        != 0
                {
                    if owner.taskbar != 0 {
                        ChangeWindowMessageFilterEx(hwnd, owner.taskbar, MSGFLT_ALLOW, null_mut());
                    }
                    owner.register(hwnd);
                    SetTimer(hwnd, 1, 1000, None);
                    if ready.send(hwnd as usize).is_ok() {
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

    pub(super) fn hide(&self) -> bool {
        if !self.available.load(Ordering::Acquire) {
            return false;
        }
        unsafe {
            ShowWindow(self.root as HWND, SW_HIDE);
        }
        true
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
            PostMessageW(self.owner as HWND, WM_CANCELMODE, 0, 0);
            PostMessageW(self.owner as HWND, WM_CLOSE, 0, 0);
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
    fn menu(&self, hwnd: HWND, pos: POINT) {
        unsafe {
            let menu = CreatePopupMenu();
            if menu.is_null() {
                return;
            }
            let mut dpi = 96;
            let mut other = 96;
            GetDpiForMonitor(
                MonitorFromPoint(pos, MONITOR_DEFAULTTONEAREST),
                MDT_EFFECTIVE_DPI,
                &mut dpi,
                &mut other,
            );
            self.dpi.set(dpi.max(96));
            let info = MENUINFO {
                cbSize: size_of::<MENUINFO>() as u32,
                fMask: MIM_BACKGROUND | MIM_STYLE,
                dwStyle: MNS_NOCHECK,
                hbrBack: GetStockObject(WHITE_BRUSH),
                ..Default::default()
            };
            SetMenuInfo(menu, &info);
            for id in HEADER..=FOOTER {
                let label = entry(id).map_or(
                    if id == HEADER {
                        "SnowRC"
                    } else {
                        "服务状态"
                    },
                    |e| e.1,
                );
                let mut wide: Vec<_> = label.encode_utf16().chain(Some(0)).collect();
                let item = MENUITEMINFOW {
                    cbSize: size_of::<MENUITEMINFOW>() as u32,
                    fMask: MIIM_FTYPE | MIIM_STRING | MIIM_ID | MIIM_STATE,
                    fType: MFT_OWNERDRAW,
                    fState: if entry(id).is_some() {
                        MFS_ENABLED
                    } else {
                        MFS_DISABLED
                    },
                    wID: id,
                    dwTypeData: wide.as_mut_ptr(),
                    ..Default::default()
                };
                InsertMenuItemW(menu, id - HEADER, 1, &item);
            }
            SetForegroundWindow(hwnd);
            let id = TrackPopupMenuEx(
                menu,
                TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_RIGHTALIGN | TPM_BOTTOMALIGN | TPM_WORKAREA,
                pos.x,
                pos.y,
                hwnd,
                null(),
            ) as u32;
            DestroyMenu(menu);
            PostMessageW(hwnd, WM_NULL, 0, 0);
            if let Some(&(action, _, _)) = entry(id) {
                self.dispatch(action);
            } else {
                Shell_NotifyIconW(NIM_SETFOCUS, &self.data(hwnd));
            }
        }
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
                        if event == WM_RBUTTONUP || (point.x == -1 && point.y == -1) {
                            GetCursorPos(&mut point);
                        }
                        owner.menu(hwnd, point);
                    }
                    NIN_SELECT | WM_LBUTTONUP => owner.dispatch(Action::Open),
                    n if n == NIN_SELECT + 1 => owner.dispatch(Action::Open),
                    _ => {}
                }
            }
            WM_MEASUREITEM if lp != 0 => {
                let item = &mut *(lp as *mut MEASUREITEMSTRUCT);
                if item.CtlType == ODT_MENU {
                    item.itemWidth = owner.px(256) as u32;
                    item.itemHeight = owner.px(match item.itemID {
                        HEADER => 66,
                        FOOTER => 35,
                        _ => 38,
                    }) as u32;
                    return 1;
                }
            }
            WM_DRAWITEM if lp != 0 => {
                let item = &*(lp as *const DRAWITEMSTRUCT);
                if item.CtlType == ODT_MENU {
                    owner.draw(item);
                    return 1;
                }
            }
            n if n != 0 && n == owner.taskbar => {
                owner.register(hwnd);
            }
            WM_TIMER => {
                if !owner.registered.load(Ordering::Acquire) {
                    owner.register(hwnd);
                }
                if IsWindowVisible(owner.root) == 0 {
                    if !owner.registered.load(Ordering::Acquire) {
                        ShowWindowAsync(owner.root, SW_SHOW);
                    }
                    PostMessageW(owner.root, WM_PAINT, 0, 0);
                }
            }
            WM_CLOSE => {
                EndMenu();
                PostQuitMessage(0);
            }
            _ => return DefSubclassProc(hwnd, msg, wp, lp),
        }
    }
    0
}

fn brand_icon() -> HICON {
    let ico = include_bytes!("../../../installer/assets/icon.ico");
    let count = u16::from_le_bytes([ico[4], ico[5]]) as usize;
    for frame in ico[6..6 + 16 * count].as_chunks::<16>().0 {
        if frame[0] == 48 {
            let offset = u32::from_le_bytes(frame[12..16].try_into().unwrap()) as usize;
            let size = u32::from_le_bytes(frame[8..12].try_into().unwrap());
            if let Some(image) = ico.get(offset..offset + size as usize) {
                return unsafe {
                    CreateIconFromResourceEx(
                        image.as_ptr(),
                        size,
                        1,
                        0x30000,
                        48,
                        48,
                        LR_DEFAULTCOLOR,
                    )
                };
            }
        }
    }
    null_mut()
}

impl Owner {
    fn draw(&self, item: &DRAWITEMSTRUCT) {
        let dc = item.hDC;
        let r = item.rcItem;
        let px = |v| self.px(v);
        let rect = |x, y, right, bottom| RECT {
            left: r.left + px(x),
            top: r.top + px(y),
            right: r.right - px(right),
            bottom: r.bottom - px(bottom),
        };
        let ink = 0x003e281c;
        let muted = 0x00a58f82;
        let accent = 0x00ff7023;
        unsafe {
            let saved = SaveDC(dc);
            FillRect(dc, &r, GetStockObject(WHITE_BRUSH));
            SetBkMode(dc, TRANSPARENT as i32);
            SelectObject(dc, GetStockObject(DC_BRUSH));
            SelectObject(dc, GetStockObject(NULL_PEN));
            let label =
                |value: &str, bounds: RECT, font: *const u16, size, weight, color, align| {
                    let hfont = CreateFontW(
                        -px(size),
                        0,
                        0,
                        0,
                        weight,
                        0,
                        0,
                        0,
                        DEFAULT_CHARSET as u32,
                        0,
                        0,
                        CLEARTYPE_QUALITY as u32,
                        0,
                        font,
                    );
                    let old = SelectObject(dc, hfont);
                    SetTextColor(dc, color);
                    let wide: Vec<_> = value.encode_utf16().collect();
                    let mut bounds = bounds;
                    DrawTextW(
                        dc,
                        wide.as_ptr(),
                        wide.len() as i32,
                        &mut bounds,
                        align | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                    );
                    SelectObject(dc, old);
                    DeleteObject(hfont);
                };
            let font = w!("Microsoft YaHei UI");
            match item.itemID {
                HEADER => {
                    DrawIconEx(
                        dc,
                        r.left + px(14),
                        r.top + px(15),
                        self.icon,
                        px(34),
                        px(34),
                        0,
                        null_mut(),
                        DI_NORMAL,
                    );
                    label(
                        "SnowRC",
                        rect(58, 8, 8, 24),
                        w!("Segoe UI"),
                        16,
                        700,
                        ink,
                        DT_LEFT,
                    );
                    label(
                        "远程协助",
                        rect(58, 32, 8, 8),
                        font,
                        11,
                        400,
                        muted,
                        DT_LEFT,
                    );
                    label(
                        concat!("v", env!("CARGO_PKG_VERSION")),
                        rect(0, 8, 14, 24),
                        w!("Segoe UI"),
                        11,
                        400,
                        muted,
                        DT_RIGHT,
                    );
                }
                FOOTER => {
                    let status = *self.status.lock().unwrap_or_else(|e| e.into_inner());
                    SetDCBrushColor(dc, 0x00f1e6e0);
                    FillRect(
                        dc,
                        &RECT {
                            left: r.left + px(12),
                            right: r.right - px(12),
                            top: r.top + px(2),
                            bottom: r.top + px(3),
                        },
                        GetStockObject(DC_BRUSH),
                    );
                    SetDCBrushColor(
                        dc,
                        match status.service {
                            State::Connected | State::Reachable => 0x0084ad65,
                            State::Failed => 0x006d73d4,
                            State::Checking => muted,
                        },
                    );
                    Ellipse(
                        dc,
                        r.left + px(16),
                        r.top + px(17),
                        r.left + px(22),
                        r.top + px(23),
                    );
                    label(
                        &status.footer(),
                        rect(29, 4, 10, 0),
                        font,
                        11,
                        400,
                        muted,
                        DT_LEFT,
                    );
                }
                id => {
                    if let Some(&(_, title, glyph)) = entry(id) {
                        let active = item.itemState & ODS_SELECTED != 0;
                        if active {
                            SetDCBrushColor(dc, 0x00fff2ea);
                            let row = rect(8, 1, 8, 1);
                            RoundRect(dc, row.left, row.top, row.right, row.bottom, px(12), px(12));
                        }
                        label(
                            glyph,
                            rect(19, 0, 0, 0),
                            w!("Segoe MDL2 Assets"),
                            15,
                            400,
                            if active { accent } else { muted },
                            DT_LEFT,
                        );
                        label(
                            title,
                            rect(47, 0, 12, 0),
                            font,
                            14,
                            400,
                            if active { accent } else { ink },
                            DT_LEFT,
                        );
                    }
                }
            }
            RestoreDC(dc, saved);
        }
    }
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
        // Exercise the real right-click menu. Address only the test owner's
        // queue; no system-wide mouse or keyboard injection is involved.
        let thread = unsafe { GetWindowThreadProcessId(hwnd, null_mut()) };
        unsafe {
            PostMessageW(
                hwnd,
                NOTIFY,
                (350 << 16) | 310,
                (1 << 16) | WM_CONTEXTMENU as isize,
            );
        }
        let mut gui = GUITHREADINFO {
            cbSize: size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        let until = Instant::now() + Duration::from_secs(3);
        while Instant::now() < until {
            unsafe {
                GetGUIThreadInfo(thread, &mut gui);
            }
            if gui.hwndMenuOwner == hwnd {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(gui.hwndMenuOwner, hwnd);
        let mut popup = null_mut();
        let until = Instant::now() + Duration::from_secs(3);
        while Instant::now() < until {
            popup = unsafe { FindWindowExW(null_mut(), popup, w!("#32768"), null()) };
            if !popup.is_null() && unsafe { GetWindowThreadProcessId(popup, null_mut()) } == thread
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!popup.is_null());
        let mut menu = 0;
        assert_ne!(
            unsafe {
                SendMessageTimeoutW(popup, MN_GETHMENU, 0, 0, SMTO_ABORTIFHUNG, 500, &mut menu)
            },
            0
        );
        let menu = menu as HMENU;
        assert_eq!(unsafe { GetMenuItemCount(menu) }, 7);
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{VK_DOWN, VK_RETURN};
        let selected = || {
            (HEADER..=FOOTER)
                .find(|id| unsafe { GetMenuState(menu, *id, MF_BYCOMMAND) } & MF_HILITE != 0)
        };
        for _ in 0..8 {
            if selected() == Some(FOOTER - 1) {
                break;
            }
            unsafe {
                PostMessageW(popup, WM_KEYDOWN, VK_DOWN as usize, 1);
            }
            std::thread::sleep(Duration::from_millis(70));
        }
        assert_eq!(selected(), Some(FOOTER - 1));
        unsafe {
            PostMessageW(popup, WM_KEYDOWN, VK_RETURN as usize, 1);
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
