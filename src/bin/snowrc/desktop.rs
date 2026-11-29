use super::remote::{self, Access};
use super::*;
use eframe::egui::{self, Color32, RichText};
use snow_rc::protocol::AssistanceCode;
use std::future::Future;

type Inbox<T> = tokio::task::JoinHandle<Result<T>>;
type DesktopLogin = (String, Arc<Backend>);

const RELEASES: &str = "https://github.com/xiaogouyo/Snow_RC/releases";

#[derive(Deserialize)]
struct GithubRelease {
    tag_name: String,
    draft: bool,
    prerelease: bool,
}

fn release_version(tag: &str) -> Option<(u32, u32, u32)> {
    let mut parts = tag.strip_prefix('v').unwrap_or(tag).split('.');
    let version = (
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
    );
    parts.next().is_none().then_some(version)
}

async fn check_release() -> Result<Option<String>> {
    let releases: Vec<GithubRelease> = Client::builder()
        .timeout(Duration::from_secs(10))
        .user_agent(concat!("SnowRC/", env!("CARGO_PKG_VERSION")))
        .build()?
        .get("https://api.github.com/repos/xiaogouyo/Snow_RC/releases?per_page=30")
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let current = release_version(env!("CARGO_PKG_VERSION")).context("invalid current version")?;
    Ok(newer_release(releases, current))
}

fn newer_release(releases: Vec<GithubRelease>, current: (u32, u32, u32)) -> Option<String> {
    releases
        .into_iter()
        .filter(|release| !release.draft && !release.prerelease)
        .filter_map(|release| release_version(&release.tag_name))
        .filter(|version| *version > current)
        .max()
        .map(|(major, minor, patch)| format!("v{major}.{minor}.{patch}"))
}

const DEFAULT_SERVER: &str = "https://rc.snoweven.com";
const DEVELOPER_NETWORK_FILE: &str = "developer-network.dpapi";
const DEVELOPER_TAPS: u8 = 10;
const DEVELOPER_TAP_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Default)]
struct DeveloperUnlock {
    taps: u8,
    last_tap: Option<Instant>,
    unlocked: bool,
}

impl DeveloperUnlock {
    fn tap(&mut self, now: Instant) -> bool {
        if self.unlocked {
            return false;
        }
        if self
            .last_tap
            .is_some_and(|last| now.duration_since(last) >= DEVELOPER_TAP_TIMEOUT)
        {
            self.taps = 0;
        }
        self.last_tap = Some(now);
        self.taps += 1;
        self.unlocked = self.taps == DEVELOPER_TAPS;
        self.unlocked
    }
}
const ACCENT: Color32 = Color32::from_rgb(51, 119, 237);
const INK: Color32 = Color32::from_rgb(38, 50, 70);
const MUTED: Color32 = Color32::from_rgb(92, 108, 132);
const LINE: Color32 = Color32::from_rgb(227, 234, 243);
const FIELD_LINE: Color32 = Color32::from_rgb(193, 206, 224);
const TINT: Color32 = Color32::from_rgb(234, 242, 255);
const BACKGROUND: Color32 = Color32::from_rgb(246, 248, 251);
const GOOD: Color32 = Color32::from_rgb(5, 123, 97);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Assist,
    Devices,
    Settings,
}

enum GuestAction {
    Generate,
    Connect(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AccountForm {
    Login,
    Register,
}

#[derive(Serialize, Deserialize)]
struct NetworkSettings {
    server: String,
    code: String,
}

fn card() -> egui::Frame {
    egui::Frame::new()
        .fill(Color32::WHITE)
        .stroke(egui::Stroke::new(1.0_f32, LINE))
        .corner_radius(11)
        .inner_margin(19)
}

fn primary(label: &str) -> egui::Button<'_> {
    egui::Button::new(RichText::new(label).color(Color32::WHITE).strong())
        .fill(ACCENT)
        .min_size(egui::vec2(100.0, 35.0))
        .corner_radius(8)
}

fn action(ui: &mut egui::Ui, enabled: bool, label: &str, size: egui::Vec2) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
    let fill = if !enabled {
        Color32::from_rgb(166, 196, 245)
    } else if response.hovered() {
        Color32::from_rgb(33, 102, 222)
    } else {
        ACCENT
    };
    ui.painter().rect_filled(rect, 8.0, fill);
    ui.painter().text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        label,
        egui::FontId::proportional(17.0),
        Color32::WHITE,
    );
    response
}

fn nav_row(ui: &mut egui::Ui, page: Page, label: &str, selected: bool) -> egui::Response {
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 48.0), egui::Sense::click());
    if selected || response.hovered() {
        ui.painter().rect_filled(rect, 9.0, TINT);
    }
    let color = if selected { ACCENT } else { INK };
    let icon = rect.left_center() + egui::vec2(28.0, 0.0);
    let stroke = egui::Stroke::new(1.7_f32, if selected { ACCENT } else { MUTED });
    if page == Page::Assist {
        for (offset, direction) in [(-3.0, -1.0), (3.0, 1.0)] {
            let center = icon + egui::vec2(0.0, offset);
            let tip = center + egui::vec2(11.0 * direction, 0.0);
            ui.painter()
                .line_segment([center - egui::vec2(6.0 * direction, 0.0), tip], stroke);
            for rise in [-4.0, 4.0] {
                ui.painter()
                    .line_segment([tip, tip + egui::vec2(-4.0 * direction, rise)], stroke);
            }
        }
    } else {
        ui.painter().rect_stroke(
            egui::Rect::from_center_size(icon - egui::vec2(0.0, 2.0), egui::vec2(22.0, 16.0)),
            2,
            stroke,
            egui::StrokeKind::Inside,
        );
        ui.painter().line_segment(
            [icon + egui::vec2(-5.0, 9.0), icon + egui::vec2(5.0, 9.0)],
            stroke,
        );
    }
    ui.painter().text(
        rect.left_center() + egui::vec2(59.0, 0.0),
        egui::Align2::LEFT_CENTER,
        label,
        egui::FontId::proportional(18.0),
        color,
    );
    response
}

fn field(
    ui: &mut egui::Ui,
    value: &mut String,
    hint: &str,
    secret: bool,
    size: egui::Vec2,
) -> egui::Response {
    let stroke = egui::Stroke::new(1.0_f32, FIELD_LINE);
    let response = ui.scope(|ui| {
        let visuals = ui.visuals_mut();
        visuals.widgets.inactive.bg_stroke = stroke;
        visuals.widgets.hovered.bg_stroke = egui::Stroke::new(1.0_f32, ACCENT);
        visuals.widgets.active.bg_stroke = egui::Stroke::new(1.0_f32, ACCENT);
        visuals.widgets.inactive.corner_radius = 8.into();
        visuals.widgets.hovered.corner_radius = 8.into();
        visuals.widgets.active.corner_radius = 8.into();
        ui.add_sized(
            [size.x, size.y],
            egui::TextEdit::singleline(value)
                .hint_text(RichText::new(hint).color(MUTED))
                .font(egui::FontId::proportional(16.0))
                .password(secret)
                .background_color(Color32::WHITE)
                .margin(egui::Margin::symmetric(13, 10)),
        )
    });
    response.inner
}

fn compact(text: &str, limit: usize) -> String {
    let mut characters = text.chars();
    let prefix: String = characters.by_ref().take(limit).collect();
    if characters.next().is_some() {
        format!("{prefix}…")
    } else {
        prefix
    }
}

#[derive(Serialize, Deserialize)]
struct SavedDevice {
    origin: String,
    email: String,
    credentials: Credentials,
    access_code: Option<String>,
}

fn data_folder() -> Result<PathBuf> {
    Ok(
        PathBuf::from(std::env::var_os("LOCALAPPDATA").context("无法定位本机应用目录")?)
            .join("Snow_RC"),
    )
}

fn dpapi(bytes: &[u8], protect: bool) -> Result<Vec<u8>> {
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::{
        Foundation::LocalFree,
        Security::Cryptography::{
            CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
        },
    };
    let input = CRYPT_INTEGER_BLOB {
        cbData: bytes.len().try_into()?,
        pbData: bytes.as_ptr().cast_mut(),
    };
    let mut output = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: null_mut(),
    };
    unsafe {
        let success = if protect {
            CryptProtectData(
                &input,
                null(),
                null(),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        } else {
            CryptUnprotectData(
                &input,
                null_mut(),
                null(),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        };
        if success == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        let decoded = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        LocalFree(output.pbData.cast());
        Ok(decoded)
    }
}

fn saved_access_code() -> Option<String> {
    let saved = fs::read_to_string(data_folder().ok()?.join("pilot-access.dpapi")).ok()?;
    let (pairs, remainder) = saved.trim().as_bytes().as_chunks::<2>();
    if !remainder.is_empty() {
        return None;
    }
    let bytes = pairs
        .iter()
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok())
        .collect::<Option<Vec<_>>>()?;
    let decoded = dpapi(&bytes, false).ok()?;
    let (pairs, remainder) = decoded.as_chunks::<2>();
    if !remainder.is_empty() {
        return None;
    }
    let utf16 = pairs
        .iter()
        .copied()
        .map(u16::from_le_bytes)
        .collect::<Vec<_>>();
    String::from_utf16(&utf16).ok()
}

fn client(
    origin: &str,
    credentials: Option<Credentials>,
    access_code: Option<String>,
) -> Result<Backend> {
    let folder = data_folder()?;
    fs::create_dir_all(&folder)?;
    Ok(Backend {
        http: Client::builder()
            .timeout(Duration::from_secs(5))
            .redirect(reqwest::redirect::Policy::none())
            .build()?,
        url: endpoint(origin)?,
        credentials,
        diagnostics: folder.join("desktop.diagnostics.log"),
        access_code,
    })
}

#[derive(Default)]
struct Snapshot {
    devices: Vec<Device>,
    pending: Vec<Session>,
}

struct Desktop {
    update_check: Option<Inbox<Option<String>>>,
    update_notice: String,
    update_version: Option<String>,
    runtime: tokio::runtime::Handle,
    server: String,
    email: String,
    password: String,
    name: String,
    code: String,
    draft: NetworkSettings,
    developer: DeveloperUnlock,
    page: Page,
    target: Option<String>,
    guest: bool,
    guest_action: Option<GuestAction>,
    account_form: Option<AccountForm>,
    remote_code: String,
    issued_code: Option<(String, Instant)>,
    issuing: Option<Inbox<AssistanceCode>>,
    backend: Option<Arc<Backend>>,
    auth: Option<Inbox<Option<DesktopLogin>>>,
    refresh: Option<Inbox<Snapshot>>,
    activity: Option<Inbox<String>>,
    stop: Option<watch::Sender<bool>>,
    viewer: Option<remote::Viewer>,
    next_refresh: Instant,
    snapshot: Snapshot,
    receive: bool,
    unattended: bool,
    outgoing_unattended: bool,
    trust: Option<(String, String)>,
    status: String,
    error: bool,
}

impl Desktop {
    fn new(runtime: tokio::runtime::Handle) -> Self {
        let saved_network = data_folder()
            .ok()
            .and_then(|folder| fs::read(folder.join(DEVELOPER_NETWORK_FILE)).ok())
            .and_then(|bytes| dpapi(&bytes, false).ok())
            .and_then(|bytes| serde_json::from_slice::<NetworkSettings>(&bytes).ok())
            .filter(|settings| endpoint(&settings.server).is_ok());
        let server = saved_network
            .as_ref()
            .map_or_else(|| DEFAULT_SERVER.into(), |settings| settings.server.clone());
        let code = saved_network.map_or_else(
            || saved_access_code().unwrap_or_default(),
            |settings| settings.code,
        );
        let mut desktop = Self {
            update_check: None,
            update_notice: String::new(),
            update_version: None,
            runtime,
            draft: NetworkSettings {
                server: server.clone(),
                code: code.clone(),
            },
            developer: DeveloperUnlock::default(),
            server,
            email: String::new(),
            password: String::new(),
            name: std::env::var("COMPUTERNAME").unwrap_or_else(|_| "Windows PC".into()),
            code,
            page: Page::Assist,
            target: None,
            guest: false,
            guest_action: None,
            account_form: None,
            remote_code: String::new(),
            issued_code: None,
            issuing: None,
            backend: None,
            auth: None,
            refresh: None,
            activity: None,
            stop: None,
            viewer: None,
            next_refresh: Instant::now(),
            snapshot: Snapshot::default(),
            receive: false,
            unattended: false,
            outgoing_unattended: false,
            trust: None,
            status: String::new(),
            error: false,
        };
        if let Ok(path) = data_folder().map(|folder| folder.join("desktop-device.dpapi"))
            && let Ok(bytes) = fs::read(path)
            && let Ok(clear) = dpapi(&bytes, false)
            && let Ok(saved) = serde_json::from_slice::<SavedDevice>(&clear)
            && saved.origin == desktop.server
        {
            desktop.message("正在恢复设备登录…", false);
            desktop.auth = Some(desktop.runtime.spawn(async move {
                let backend = client(&saved.origin, Some(saved.credentials), saved.access_code)?;
                backend
                    .call::<Vec<Device>>(Request::Devices)
                    .await
                    .context("无法恢复设备登录，请重新登录")?;
                Ok(Some((saved.email, Arc::new(backend))))
            }));
        }
        desktop
    }

    fn message(&mut self, status: impl Into<String>, error: bool) {
        let status = status.into();
        self.status = if error && status == "cannot reach Snow_RC server" {
            "无法连接服务器。请检查网络后重试。".into()
        } else {
            status.replace(&self.server, "服务器")
        };
        self.error = error;
    }

    fn sign_out(&mut self) -> Result<()> {
        if self.guest
            && let Some(backend) = self.backend.clone()
        {
            self.runtime.spawn(async move {
                let _ = backend.change(Request::CancelCode).await;
            });
        }
        match fs::remove_file(data_folder()?.join("desktop-device.dpapi")) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        if let Some(task) = self.refresh.take() {
            task.abort();
        }
        self.backend = None;
        self.snapshot = Snapshot::default();
        self.receive = false;
        self.unattended = false;
        self.outgoing_unattended = false;
        self.trust = None;
        self.target = None;
        self.guest = false;
        self.issued_code = None;
        self.remote_code.clear();
        self.password.clear();
        Ok(())
    }

    fn save_network(&mut self) -> Result<()> {
        ensure!(self.developer.unlocked, "开发者设置尚未解锁");
        let server = endpoint(self.draft.server.trim())
            .context("请输入有效的 HTTPS 服务器地址")?
            .origin()
            .ascii_serialization();
        let code = self.draft.code.trim().to_owned();
        if !code.is_empty() {
            reqwest::header::HeaderValue::from_str(&code).context("内测访问码格式无效")?;
        }
        if server != self.server || code != self.code {
            self.sign_out()?;
        }
        let folder = data_folder()?;
        fs::create_dir_all(&folder)?;
        let settings = NetworkSettings { server, code };
        fs::write(
            folder.join(DEVELOPER_NETWORK_FILE),
            dpapi(&serde_json::to_vec(&settings)?, true)?,
        )?;
        self.server.clone_from(&settings.server);
        self.code.clone_from(&settings.code);
        self.draft = settings;
        Ok(())
    }

    fn collect<T>(
        runtime: &tokio::runtime::Handle,
        task: &mut Option<Inbox<T>>,
    ) -> Option<Result<T>> {
        if task.as_ref().is_some_and(|task| task.is_finished()) {
            return task.take().map(|task| {
                runtime
                    .block_on(task)
                    .map_err(Into::into)
                    .and_then(|result| result)
            });
        }
        None
    }

    fn authenticate(&mut self, register: bool) {
        let server = self.server.trim().to_owned();
        let email = self.email.trim().to_owned();
        let password = std::mem::take(&mut self.password);
        let name = self.name.clone();
        let access_code = (!self.code.trim().is_empty()).then(|| self.code.trim().to_owned());
        self.message("正在联系服务器…", false);
        self.auth = Some(self.runtime.spawn(async move {
            let mut backend = client(&server, None, access_code.clone())?;
            if register {
                backend
                    .change(Request::Register { email, password })
                    .await?;
                Ok(None)
            } else {
                let credentials = backend
                    .call(Request::Login {
                        email: email.clone(),
                        password,
                        name,
                    })
                    .await?;
                let saved = SavedDevice {
                    origin: server,
                    email: email.clone(),
                    credentials,
                    access_code,
                };
                fs::write(
                    data_folder()?.join("desktop-device.dpapi"),
                    dpapi(&serde_json::to_vec(&saved)?, true)?,
                )?;
                backend.credentials = Some(saved.credentials);
                Ok(Some((email, Arc::new(backend))))
            }
        }));
    }

    fn start(&mut self, task: impl Future<Output = Result<String>> + Send + 'static, status: &str) {
        self.message(status, false);
        self.activity = Some(self.runtime.spawn(task));
    }

    fn guest_action(&mut self, action: GuestAction) {
        if let Some(backend) = self.backend.clone() {
            self.perform_guest_action(backend, action);
            return;
        }
        self.guest_action = Some(action);
        let server = self.server.clone();
        let name = self.name.clone();
        self.password.clear();
        self.message("正在开启免登录协助…", false);
        self.auth = Some(self.runtime.spawn(async move {
            let mut backend = client(&server, None, None)?;
            backend.url.set_path("/v1/guest");
            backend.credentials = Some(backend.call(Request::Guest { name }).await?);
            Ok(Some((String::new(), Arc::new(backend))))
        }));
    }

    fn perform_guest_action(&mut self, backend: Arc<Backend>, action: GuestAction) {
        match action {
            GuestAction::Generate => {
                self.issuing = Some(
                    self.runtime
                        .spawn(async move { backend.call(Request::IssueCode).await }),
                );
                self.message("正在生成协助码…", false);
            }
            GuestAction::Connect(code) => self.connection(backend, None, code, None),
        }
    }

    fn open_login(&mut self) {
        if self.auth.is_none() && self.activity.is_none() && self.issuing.is_none() {
            self.message("", false);
            self.account_form = Some(AccountForm::Login);
        }
    }

    fn guest_assist(&mut self, ui: &mut egui::Ui) {
        let ready = self.auth.is_none() && self.activity.is_none() && self.issuing.is_none();
        ui.add_space(57.0);
        ui.label(
            RichText::new("允许连接本设备")
                .size(29.0)
                .strong()
                .color(INK),
        );
        ui.add_space(25.0);
        let now = Instant::now();
        let active = self.issued_code.clone().filter(|(_, until)| *until > now);
        let code_width = ui.available_width() * 0.74;
        ui.horizontal_top(|ui| {
            ui.vertical(|ui| {
                ui.set_width(code_width - 15.0);
                ui.label(RichText::new("本机协助码").size(15.0).color(MUTED));
                ui.add_space(4.0);
                if let Some((code, _)) = &active {
                    let grouped = code
                        .as_bytes()
                        .chunks(4)
                        .map(|part| std::str::from_utf8(part).unwrap_or_default())
                        .collect::<Vec<_>>()
                        .join("-");
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(grouped)
                                .monospace()
                                .size(((code_width - 78.0) / 15.0).clamp(13.0, 30.0))
                                .strong(),
                        );
                        if ui
                            .add(
                                egui::Button::new(RichText::new("复制").color(ACCENT)).frame(false),
                            )
                            .clicked()
                        {
                            ui.ctx().copy_text(code.clone());
                        }
                    });
                } else if ui
                    .add_enabled(
                        ready,
                        primary(if self.issuing.is_some() || self.guest_action.is_some() {
                            "正在生成…"
                        } else {
                            "生成协助码"
                        }),
                    )
                    .clicked()
                {
                    self.guest_action(GuestAction::Generate);
                }
            });
            let (divider, _) = ui.allocate_exact_size(egui::vec2(1.0, 48.0), egui::Sense::hover());
            ui.painter().rect_filled(divider, 0.0, LINE);
            ui.vertical(|ui| {
                ui.label(RichText::new("一次性有效").size(15.0).color(MUTED));
                if let Some((_, until)) = &active {
                    let seconds = until.saturating_duration_since(now).as_secs();
                    ui.label(
                        RichText::new(format!("剩余 {:02}:{:02}", seconds / 60, seconds % 60))
                            .size(17.0)
                            .color(ACCENT)
                            .strong(),
                    );
                } else {
                    ui.label(RichText::new("有效期 5 分钟").color(MUTED));
                }
            });
        });
        ui.add_space(11.0);
        ui.horizontal_wrapped(|ui| {
            let (rect, _) = ui.allocate_exact_size(egui::vec2(18.0, 18.0), egui::Sense::hover());
            ui.painter()
                .circle_stroke(rect.center(), 7.0, egui::Stroke::new(1.3_f32, MUTED));
            ui.painter().text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                "i",
                egui::FontId::proportional(12.0),
                MUTED,
            );
            ui.label(RichText::new("连接前需在本机确认").color(MUTED));
            if active.is_some()
                && ui
                    .add_enabled(ready, egui::Button::new("取消接收"))
                    .clicked()
                && let Some(backend) = self.backend.clone()
            {
                self.start(
                    async move {
                        backend.change(Request::CancelCode).await?;
                        Ok("已取消接收。".into())
                    },
                    "正在取消…",
                );
                self.issued_code = None;
                self.receive = false;
            }
        });

        ui.add_space(108.0);
        ui.label(RichText::new("远程连接设备").size(29.0).strong().color(INK));
        ui.add_space(33.0);
        ui.horizontal(|ui| {
            let width = (ui.available_width() * 0.75).max(120.0);
            let input = field(
                ui,
                &mut self.remote_code,
                "输入对方协助码",
                false,
                egui::vec2(width, 49.0),
            );
            ui.add_space(13.0);
            let valid = ready && !self.remote_code.trim().is_empty();
            let clicked = ui
                .add_enabled_ui(valid, |ui| {
                    action(
                        ui,
                        valid,
                        "连接",
                        egui::vec2(ui.available_width().max(86.0), 49.0),
                    )
                })
                .inner
                .clicked();
            if valid
                && (clicked
                    || (input.lost_focus()
                        && ui.input(|input| input.key_pressed(egui::Key::Enter))))
            {
                let code = std::mem::take(&mut self.remote_code);
                self.guest_action(GuestAction::Connect(code));
            }
        });
        ui.add_space(12.0);
        ui.horizontal(|ui| {
            let (rect, _) = ui.allocate_exact_size(egui::vec2(18.0, 18.0), egui::Sense::hover());
            ui.painter()
                .circle_stroke(rect.center(), 7.5, egui::Stroke::new(1.5_f32, ACCENT));
            ui.painter().circle_filled(rect.center(), 5.0, ACCENT);
            ui.label(RichText::new("远程桌面").color(INK));
            ui.label(RichText::new("│  临时协助无需登录").color(MUTED));
        });
    }

    fn connection(
        &mut self,
        backend: Arc<Backend>,
        session: Option<String>,
        target: String,
        access: Option<Access>,
    ) {
        let (stop, mut stopped) = watch::channel(false);
        let viewer = if session.is_none() && !self.outgoing_unattended {
            let (viewer, io) = remote::Viewer::new(stop.clone());
            self.viewer = Some(viewer);
            Some(io)
        } else {
            None
        };
        self.stop = Some(stop);
        let unattended = self.outgoing_unattended;
        let guest = self.guest;
        self.start(async move {
            let hosting = session.is_some();
            let id = match session {
                Some(id) => id,
                None => backend.call::<Session>(if guest { Request::JoinCode { code: target } } else { Request::Begin { target, unattended } }).await?.id,
            };
            let result = async {
                if hosting {
                    backend.change(Request::Decide { id: id.clone(), accept: true }).await?;
                } else {
                    loop {
                        match backend.session(&id).await?.status {
                            Status::Approved => break,
                            Status::Pending => sleep(POLL).await,
                            Status::Closed => bail!("对方拒绝了请求，或请求已过期"),
                        }
                    }
                }
                backend.peer(&id).await
            };
            let ready = tokio::select! {
                _ = stopped.wait_for(|value| *value) => None,
                result = result => Some(result),
            };
            let result = match ready {
                None => Ok("连接已停止。".into()),
                Some(Err(error)) => Err(error),
                Some(Ok(peer)) => {
                let result = tokio::select! {
                    result = async {
                        if let Some(access) = access {
                            remote::share(&backend, &id, &peer, access).await?;
                            Ok("屏幕共享已结束。".into())
                        } else if let Some(io) = viewer {
                            remote::view(&backend, &id, &peer, io).await?;
                            Ok("远程桌面已结束。".into())
                        } else if hosting {
                            respond(&backend, &id, &peer).await?;
                            Ok("对方已结束连接。".into())
                        } else {
                            let (median, p95) = probe(&backend, &id, &peer).await?;
                            Ok(format!("连接测试成功 · 往返延迟中位数 {median:.1} ms，P95 {p95:.1} ms"))
                        }
                    } => result,
                    _ = stopped.wait_for(|value| *value) => Ok("连接已停止。".into()),
                };
                let _ = peer.close().await;
                result
                }
            };
            let _ = backend.change(Request::End { id }).await;
            result
        }, if access.is_some() { "正在共享主屏幕；点击「停止连接」可立即结束。" } else { "正在建立连接…" });
    }
}

impl Desktop {
    fn open_page(&mut self, page: Page) {
        if page == Page::Settings && self.page != page {
            self.draft = NetworkSettings {
                server: self.server.clone(),
                code: self.code.clone(),
            };
        }
        self.page = page;
    }

    fn leave_account(&mut self) {
        let guest = self.guest;
        match self.sign_out() {
            Ok(()) => {
                self.page = Page::Assist;
                self.message(
                    if guest {
                        "已退出访客模式。"
                    } else {
                        "已退出登录。"
                    },
                    false,
                );
            }
            Err(error) => self.message(format!("无法清除本机登录：{error}"), true),
        }
    }

    fn navigation(&mut self, ctx: &egui::Context) {
        egui::SidePanel::left("navigation")
            .show_separator_line(false)
            .exact_width((ctx.screen_rect().width() * 0.234).clamp(182.0, 255.0))
            .resizable(false)
            .frame(
                egui::Frame::new()
                    .fill(Color32::WHITE)
                    .stroke(egui::Stroke::new(1.0_f32, LINE))
                    .inner_margin(15),
            )
            .show(ctx, |ui| {
                ui.add_space(13.0);
                ui.horizontal(|ui| {
                    let (rect, _) =
                        ui.allocate_exact_size(egui::vec2(34.0, 36.0), egui::Sense::hover());
                    ui.painter().rect_filled(rect, 10.0, ACCENT);
                    let center = rect.center();
                    for arm in 0..3 {
                        let angle = arm as f32 * std::f32::consts::FRAC_PI_3;
                        let axis = egui::vec2(angle.cos(), angle.sin()) * 9.0;
                        ui.painter().line_segment(
                            [center - axis, center + axis],
                            egui::Stroke::new(1.6_f32, Color32::WHITE),
                        );
                    }
                    ui.painter().circle_stroke(
                        center,
                        4.0,
                        egui::Stroke::new(1.1_f32, Color32::WHITE),
                    );
                    ui.label(RichText::new("SnowRC").size(26.0).strong().color(INK));
                });
                ui.add_space(29.0);
                ui.horizontal(|ui| {
                    let (rect, _) =
                        ui.allocate_exact_size(egui::vec2(44.0, 44.0), egui::Sense::hover());
                    let center = rect.center();
                    let stroke = egui::Stroke::new(1.7_f32, MUTED);
                    ui.painter().circle_filled(center, 22.0, TINT);
                    ui.painter()
                        .circle_stroke(center - egui::vec2(0.0, 5.0), 6.0, stroke);
                    ui.painter()
                        .add(egui::epaint::QuadraticBezierShape::from_points_stroke(
                            [
                                center + egui::vec2(-9.0, 11.0),
                                center - egui::vec2(0.0, 4.0),
                                center + egui::vec2(9.0, 11.0),
                            ],
                            false,
                            Color32::TRANSPARENT,
                            stroke,
                        ));
                    ui.vertical(|ui| {
                        let signed_in = self.backend.is_some() && !self.guest;
                        ui.label(
                            RichText::new(if signed_in {
                                compact(&self.email, 17)
                            } else {
                                "未登录".into()
                            })
                            .size(17.0)
                            .strong(),
                        );
                        if signed_in {
                            ui.label(RichText::new("同账号设备").color(MUTED));
                        } else if ui
                            .add(
                                egui::Button::new(RichText::new("登录账号").color(ACCENT))
                                    .frame(false),
                            )
                            .clicked()
                        {
                            self.open_login();
                        }
                    });
                });
                ui.add_space(23.0);
                for (page, label) in [(Page::Assist, "远程协助"), (Page::Devices, "我的设备")]
                {
                    let selected = self.page == page;
                    if nav_row(ui, page, label, selected).clicked() {
                        self.open_page(page);
                    }
                }
                ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
                    ui.add_space(8.0);
                    if ui
                        .add(egui::Button::new(RichText::new("⚙   设置").size(16.0)).frame(false))
                        .clicked()
                    {
                        self.open_page(Page::Settings);
                    }
                    ui.separator();
                });
            });
    }

    fn topbar(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::top("workspace_header")
            .show_separator_line(false)
            .frame(
                egui::Frame::new()
                    .fill(BACKGROUND)
                    .stroke(egui::Stroke::new(1.0_f32, LINE))
                    .inner_margin(egui::Margin::symmetric(14, 12)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    let controls_width = 221.0;
                    let (_, drag) = ui.allocate_exact_size(
                        egui::vec2((ui.available_width() - controls_width).max(0.0), 32.0),
                        egui::Sense::click_and_drag(),
                    );
                    let maximized = ctx.input(|input| input.viewport().maximized.unwrap_or(false));
                    if drag.double_clicked() {
                        ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!maximized));
                    } else if drag.drag_started() {
                        ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 24.0;
                        for (symbol, hint, command) in [
                            ("×", "关闭", egui::ViewportCommand::Close),
                            (
                                "□",
                                "最大化 / 还原",
                                egui::ViewportCommand::Maximized(!maximized),
                            ),
                            ("—", "最小化", egui::ViewportCommand::Minimized(true)),
                        ] {
                            if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new(symbol).size(18.0).color(MUTED),
                                    )
                                    .frame(false)
                                    .min_size(egui::vec2(30.0, 30.0)),
                                )
                                .on_hover_text(hint)
                                .clicked()
                            {
                                ctx.send_viewport_cmd(command);
                            }
                        }
                        ui.menu_button("☰", |ui| {
                            if ui.button("设置").clicked() {
                                self.open_page(Page::Settings);
                                ui.close_menu();
                            }
                            if self.backend.is_some()
                                && ui
                                    .add_enabled(
                                        self.activity.is_none() && self.issuing.is_none(),
                                        egui::Button::new(if self.guest {
                                            "退出访客模式"
                                        } else {
                                            "退出登录"
                                        }),
                                    )
                                    .clicked()
                            {
                                self.leave_account();
                                ui.close_menu();
                            }
                            ui.separator();
                            ui.label(format!("SnowRC · v{}", env!("CARGO_PKG_VERSION")));
                        });
                    });
                });
            });
    }

    fn heading(ui: &mut egui::Ui, title: &str, subtitle: &str) {
        ui.label(
            RichText::new("S N O W   /   W O R K S P A C E")
                .size(10.0)
                .strong()
                .color(MUTED),
        );
        ui.horizontal(|ui| {
            ui.label(RichText::new(title).size(29.0).strong().color(INK));
            ui.label(RichText::new("·").size(29.0).strong().color(ACCENT));
        });
        ui.label(RichText::new(subtitle).color(MUTED));
        ui.add_space(17.0);
    }

    fn login_modal(&mut self, ctx: &egui::Context) {
        let Some(form) = self.account_form else {
            return;
        };
        let register = form == AccountForm::Register;
        let title = if register {
            "注册 SnowRC"
        } else {
            "登录 SnowRC"
        };
        let mut close = false;
        let id = egui::Id::new("snowrc_account");
        let viewport = ctx.screen_rect().size();
        let offset = egui::vec2(
            viewport.x * 0.094,
            (viewport.y * 0.133).min((viewport.y - 352.0) * 0.5 - 12.0),
        );
        let modal = egui::Modal::new(id)
            .area(egui::Modal::default_area(id).anchor(egui::Align2::CENTER_CENTER, offset))
            .frame(
                egui::Frame::new()
                    .fill(Color32::WHITE)
                    .corner_radius(12)
                    .inner_margin(egui::Margin::symmetric(28, 24))
                    .shadow(egui::epaint::Shadow {
                        offset: [0, 7],
                        blur: 25,
                        spread: 0,
                        color: Color32::from_black_alpha(37),
                    }),
            )
            .backdrop_color(Color32::from_rgba_unmultiplied(66, 90, 126, 91))
            .show(ctx, |ui| {
                ui.set_width(352.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new(title).size(25.0).strong());
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        close = ui
                            .add_enabled(
                                self.auth.is_none(),
                                egui::Button::new(RichText::new("×").size(21.0).color(INK))
                                    .frame(false),
                            )
                            .clicked();
                    });
                });
                ui.label(
                    RichText::new(if register {
                        "创建账号后可登录管理设备"
                    } else {
                        "登录后可管理同账号设备"
                    })
                    .size(16.0)
                    .color(MUTED),
                );
                ui.add_space(14.0);
                for (hint, value, secret) in [
                    ("邮箱", &mut self.email, false),
                    ("密码", &mut self.password, true),
                ] {
                    field(
                        ui,
                        value,
                        hint,
                        secret,
                        egui::vec2(ui.available_width(), 40.0),
                    );
                    ui.add_space(9.0);
                }
                let ready = self.auth.is_none()
                    && !self.email.trim().is_empty()
                    && !self.password.is_empty()
                    && !self.name.trim().is_empty();
                if ui
                    .add_enabled_ui(ready, |ui| {
                        action(
                            ui,
                            ready,
                            if register { "注册" } else { "登录" },
                            egui::vec2(ui.available_width(), 40.0),
                        )
                    })
                    .inner
                    .clicked()
                {
                    self.authenticate(register);
                }
                if !self.status.is_empty()
                    && (self.error || self.auth.is_some() || self.status.starts_with("注册成功"))
                {
                    ui.colored_label(
                        if self.error {
                            Color32::from_rgb(172, 46, 56)
                        } else {
                            MUTED
                        },
                        &self.status,
                    );
                }
                ui.add_space(13.0);
                ui.horizontal(|ui| {
                    ui.add_space(((ui.available_width() - 205.0) / 2.0).max(0.0));
                    if ui
                        .add_enabled(
                            self.auth.is_none(),
                            egui::Button::new(
                                RichText::new(if register {
                                    "返回登录"
                                } else {
                                    "注册账号"
                                })
                                .color(ACCENT)
                                .size(15.0),
                            )
                            .frame(false),
                        )
                        .clicked()
                    {
                        self.password.clear();
                        self.account_form = Some(if register {
                            AccountForm::Login
                        } else {
                            AccountForm::Register
                        });
                    }
                    ui.label(RichText::new("│").color(FIELD_LINE));
                    if ui
                        .add_enabled(
                            self.auth.is_none(),
                            egui::Button::new(RichText::new("继续免登录").color(ACCENT).size(15.0))
                                .frame(false),
                        )
                        .clicked()
                    {
                        close = true;
                        self.page = Page::Assist;
                    }
                });
            });
        if self.auth.is_none() && (close || modal.should_close()) {
            self.account_form = None;
            self.password.clear();
        }
    }

    fn settings(&mut self, ui: &mut egui::Ui) {
        Self::heading(ui, "设置", "查看应用版本和本机设置。");
        card().show(ui, |ui| {
            ui.set_width(ui.available_width().min(530.0));
            ui.heading("关于 SnowRC");
            ui.label("Windows 桌面版");
            if ui
                .add(
                    egui::Button::new(
                        RichText::new(format!("v{}", env!("CARGO_PKG_VERSION"))).color(MUTED),
                    )
                    .frame(false),
                )
                .clicked()
                && self.developer.tap(Instant::now())
            {
                self.message("已解锁开发者设置。", false);
            }
        });
        ui.add_space(14.0);
        card().show(ui, |ui| {
            ui.heading("软件更新");
            if ui
                .add_enabled(self.update_check.is_none(), egui::Button::new("检查更新"))
                .clicked()
            {
                self.update_version = None;
                self.update_notice = "正在检查 GitHub 版本…".into();
                self.update_check = Some(self.runtime.spawn(check_release()));
            }
            ui.label(&self.update_notice);
            if let Some(version) = &self.update_version {
                ui.hyperlink_to(
                    format!("下载 {version}"),
                    format!("{RELEASES}/tag/{version}"),
                );
            }
            ui.hyperlink_to("查看所有发行版（含预览版）", RELEASES);
        });
        if !self.developer.unlocked {
            return;
        }
        ui.add_space(14.0);
        card().show(ui, |ui| {
            ui.set_width(ui.available_width().min(530.0));
            ui.heading("开发者设置 · 网络");
            ui.add_space(10.0);
            ui.label("服务器地址");
            ui.add(
                egui::TextEdit::singleline(&mut self.draft.server)
                    .desired_width(f32::INFINITY)
                    .margin(egui::Margin::symmetric(10, 8)),
            );
            ui.add_space(8.0);
            ui.label("内测访问码");
            ui.add(
                egui::TextEdit::singleline(&mut self.draft.code)
                    .password(true)
                    .desired_width(f32::INFINITY)
                    .margin(egui::Margin::symmetric(10, 8)),
            );
            ui.add_space(8.0);
            ui.label(
                RichText::new("修改连接配置后需要重新登录。只有保存后，新配置才生效。")
                    .color(MUTED),
            );
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                let ready =
                    self.auth.is_none() && self.activity.is_none() && self.issuing.is_none();
                if ui.add_enabled(ready, primary("保存设置")).clicked() {
                    match self.save_network() {
                        Ok(()) => self.message("网络设置已保存。", false),
                        Err(error) => self.message(format!("无法保存设置：{error}"), true),
                    }
                }
                if ui.button("填入官方地址").clicked() {
                    self.draft.server = DEFAULT_SERVER.into();
                    self.draft.code = saved_access_code().unwrap_or_default();
                }
            });
        });
    }

    fn assist(&mut self, ui: &mut egui::Ui, backend: &Arc<Backend>) {
        Self::heading(ui, "远程协助", "在这里接收连接请求，或连接同账号下的设备。");
        let own = &backend
            .credentials
            .as_ref()
            .expect("logged-in backend")
            .device;
        let own_name = self
            .snapshot
            .devices
            .iter()
            .find(|device| &device.id == own)
            .map_or(self.name.as_str(), |device| device.name.as_str())
            .to_owned();
        let busy = self.activity.is_some();
        let choices: Vec<_> = self
            .snapshot
            .devices
            .iter()
            .filter(|device| &device.id != own)
            .map(|device| (device.id.clone(), device.name.clone(), device.online))
            .collect();
        if !self
            .target
            .as_ref()
            .is_some_and(|target| choices.iter().any(|(id, _, _)| id == target))
        {
            self.target = choices
                .iter()
                .find(|(_, _, online)| *online)
                .map(|(id, _, _)| id.clone());
        }
        card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new("01 / 本机").color(ACCENT).strong());
            ui.heading("允许连接本设备");
            ui.add_space(9.0);
            ui.label(RichText::new(compact(&own_name, 22)).size(19.0).strong())
                .on_hover_text(&own_name);
            ui.colored_label(
                if self.receive { GOOD } else { MUTED },
                if self.receive {
                    "● 正在接收请求"
                } else {
                    "○ 未开启接收"
                },
            );
            ui.add_space(12.0);
            if ui
                .add_enabled(
                    !busy,
                    egui::Checkbox::new(&mut self.receive, "允许接收请求"),
                )
                .changed()
            {
                self.next_refresh = Instant::now();
            }
            ui.add_enabled(
                self.receive && !busy,
                egui::Checkbox::new(&mut self.unattended, "允许已授权设备免确认"),
            );
        });
        ui.add_space(14.0);
        card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new("02 / 远端").color(ACCENT).strong());
            ui.heading("远程连接设备");
            ui.add_space(9.0);
            let selected = choices
                .iter()
                .find(|(id, _, _)| Some(id) == self.target.as_ref());
            egui::ComboBox::from_id_salt("assist-target")
                .width((ui.available_width() - 8.0).max(90.0))
                .selected_text(
                    selected
                        .map_or_else(|| "选择同账号设备".into(), |(_, name, _)| compact(name, 19)),
                )
                .show_ui(ui, |ui| {
                    for (id, name, online) in &choices {
                        ui.selectable_value(
                            &mut self.target,
                            Some(id.clone()),
                            format!(
                                "{} · {}",
                                compact(name, 20),
                                if *online { "在线" } else { "离线" }
                            ),
                        )
                        .on_hover_text(name);
                    }
                });
            ui.add_space(8.0);
            ui.add_enabled(
                !busy,
                egui::Checkbox::new(&mut self.outgoing_unattended, "无人值守测速"),
            );
            ui.add_space(10.0);
            let available = choices
                .iter()
                .any(|(id, _, online)| *online && Some(id) == self.target.as_ref());
            if ui
                .add_enabled(
                    !busy && available,
                    primary(if self.outgoing_unattended {
                        "连接测速"
                    } else {
                        "连接"
                    }),
                )
                .clicked()
                && let Some(target) = self.target.clone()
            {
                self.connection(backend.clone(), None, target, None);
            }
        });
        ui.add_space(14.0);
        ui.label(RichText::new("远程桌面需本机确认；无人值守仅支持连接测速。").color(MUTED));
    }

    fn devices(&mut self, ui: &mut egui::Ui, backend: &Arc<Backend>) {
        Self::heading(
            ui,
            "我的设备",
            "查看同账号设备的在线状态，管理哪些设备可以免确认连接本机。",
        );
        let own = &backend
            .credentials
            .as_ref()
            .expect("logged-in backend")
            .device;
        let busy = self.activity.is_some();
        let mut connect_to = None;
        let mut revoke = None;
        if self.snapshot.devices.is_empty() {
            ui.label(RichText::new("等待设备列表…").color(MUTED));
        }
        for device in &self.snapshot.devices {
            card().show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(compact(&device.name, 23)).size(17.0).strong())
                        .on_hover_text(&device.name);
                    if &device.id == own {
                        ui.colored_label(ACCENT, "本机");
                    } else {
                        ui.colored_label(
                            if device.online { GOOD } else { MUTED },
                            if device.online {
                                "● 在线"
                            } else {
                                "○ 离线"
                            },
                        );
                        if ui
                            .add_enabled(
                                !busy && device.online,
                                primary(if self.outgoing_unattended {
                                    "连接测速"
                                } else {
                                    "连接"
                                }),
                            )
                            .clicked()
                        {
                            connect_to = Some(device.id.clone());
                        }
                        if ui
                            .add_enabled(!busy, egui::Button::new("授权此设备"))
                            .clicked()
                        {
                            self.trust = Some((device.id.clone(), device.name.clone()));
                        }
                        if ui
                            .add_enabled(!busy, egui::Button::new("撤销授权"))
                            .clicked()
                        {
                            revoke = Some(device.id.clone());
                        }
                    }
                });
            });
            ui.add_space(8.0);
        }
        if let Some(target) = connect_to {
            self.connection(backend.clone(), None, target, None);
        }
        if let Some(device) = revoke {
            let backend = backend.clone();
            self.start(
                async move {
                    backend
                        .change(Request::Trust {
                            device,
                            enabled: false,
                        })
                        .await?;
                    Ok("已撤销无人值守授权。".into())
                },
                "正在撤销…",
            );
        }
    }

    fn incoming(&mut self, ui: &mut egui::Ui, backend: &Arc<Backend>) {
        if !self.receive || self.activity.is_some() || self.trust.is_some() {
            return;
        }
        if self.unattended
            && let Some(session) = self
                .snapshot
                .pending
                .iter()
                .find(|session| session.unattended)
        {
            let id = session.id.clone();
            self.snapshot.pending.retain(|session| session.id != id);
            self.connection(backend.clone(), Some(id), String::new(), None);
            return;
        }
        let mut choice = None;
        for session in self
            .snapshot
            .pending
            .iter()
            .filter(|session| !session.unattended)
        {
            let name = self
                .snapshot
                .devices
                .iter()
                .find(|device| device.id == session.caller)
                .map_or(&session.caller, |device| &device.name);
            card().show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(format!("{} 请求连接本机", compact(name, 27))).strong());
                    if ui.button("仅观看").clicked() {
                        choice = Some((session.id.clone(), Some(Access::View)));
                    }
                    if ui.button("允许键鼠").clicked() {
                        choice = Some((session.id.clone(), Some(Access::Control)));
                    }
                    if ui.button("拒绝").clicked() {
                        choice = Some((session.id.clone(), None));
                    }
                });
            });
            ui.add_space(9.0);
        }
        if let Some((id, accept)) = choice {
            self.snapshot.pending.retain(|session| session.id != id);
            if let Some(access) = accept {
                self.connection(backend.clone(), Some(id), String::new(), Some(access));
            } else {
                let backend = backend.clone();
                self.start(
                    async move {
                        backend
                            .change(Request::Decide { id, accept: false })
                            .await?;
                        Ok("已拒绝请求。".into())
                    },
                    "正在拒绝…",
                );
            }
        }
    }

    fn confirm_trust(&mut self, ctx: &egui::Context) {
        if let (Some((device, name)), Some(backend)) = (self.trust.clone(), self.backend.clone()) {
            egui::Window::new("确认无人值守授权")
                .collapsible(false)
                .resizable(false)
                .show(ctx, |ui| {
                    ui.label(format!(
                        "允许 {} 在本机开启无人值守时免确认连接？",
                        compact(&name, 27)
                    ));
                    ui.horizontal(|ui| {
                        if ui
                            .add_enabled(self.activity.is_none(), primary("确认授权"))
                            .clicked()
                        {
                            self.trust = None;
                            self.start(
                                async move {
                                    backend
                                        .change(Request::Trust {
                                            device,
                                            enabled: true,
                                        })
                                        .await?;
                                    Ok("已授权指定设备。".into())
                                },
                                "正在授权…",
                            );
                        }
                        if ui.button("取消").clicked() {
                            self.trust = None;
                        }
                    });
                });
        }
    }
}

impl eframe::App for Desktop {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        if let Some(result) = Self::collect(&self.runtime, &mut self.update_check) {
            self.update_notice = match result {
                Ok(Some(version)) => {
                    self.update_version = Some(version.clone());
                    format!("发现新版本 {version}。")
                }
                Ok(None) => "没有更新的正式版本。".into(),
                Err(_) => "无法检查更新，请稍后重试。".into(),
            };
        }
        if let Some(result) = Self::collect(&self.runtime, &mut self.auth) {
            match result {
                Ok(Some((email, backend))) => {
                    if let Some(task) = self.refresh.take() {
                        task.abort();
                    }
                    if !email.is_empty() {
                        if self.guest
                            && let Some(previous) = self.backend.clone()
                        {
                            self.runtime.spawn(async move {
                                let _ = previous.change(Request::CancelCode).await;
                            });
                        }
                        self.snapshot = Snapshot::default();
                        self.receive = false;
                        self.issued_code = None;
                        self.remote_code.clear();
                        self.account_form = None;
                    }
                    self.guest = email.is_empty();
                    self.email = email;
                    self.server = backend.url.origin().ascii_serialization();
                    if !self.guest {
                        self.code = backend.access_code.clone().unwrap_or_default();
                    }
                    self.draft = NetworkSettings {
                        server: self.server.clone(),
                        code: self.code.clone(),
                    };
                    self.backend = Some(backend);
                    self.next_refresh = Instant::now();
                    self.page = Page::Assist;
                    self.message(
                        if self.guest {
                            "已进入访客模式。"
                        } else {
                            "已登录。"
                        },
                        false,
                    );
                    if self.guest
                        && let Some(action) = self.guest_action.take()
                        && let Some(backend) = self.backend.clone()
                    {
                        self.perform_guest_action(backend, action);
                    }
                }
                Ok(None) => {
                    self.account_form = Some(AccountForm::Login);
                    self.message("注册成功，请重新输入密码登录。", false);
                }
                Err(error) => {
                    self.guest_action = None;
                    self.message(error.to_string(), true);
                }
            }
        }
        if let Some(result) = Self::collect(&self.runtime, &mut self.issuing) {
            match result {
                Ok(code) => {
                    self.issued_code = Some((
                        code.code,
                        Instant::now() + Duration::from_secs(code.valid_for),
                    ));
                    self.receive = true;
                    self.next_refresh = Instant::now();
                    self.message("协助码已生成，仅供一次连接。", false);
                }
                Err(error) => self.message(error.to_string(), true),
            }
        }
        if let Some(result) = Self::collect(&self.runtime, &mut self.activity) {
            self.viewer = None;
            self.stop = None;
            self.next_refresh = Instant::now();
            match result {
                Ok(status) => self.message(status, false),
                Err(error) => self.message(error.to_string(), true),
            }
        }
        if let Some(result) = Self::collect(&self.runtime, &mut self.refresh) {
            match result {
                Ok(snapshot) => {
                    if self.guest && !snapshot.pending.is_empty() {
                        self.issued_code = None;
                    }
                    self.snapshot = snapshot;
                }
                Err(error) => self.message(error.to_string(), true),
            }
        }
        if self.refresh.is_none()
            && Instant::now() >= self.next_refresh
            && let Some(backend) = self.backend.clone()
        {
            let receive = self.receive;
            self.next_refresh = Instant::now() + Duration::from_secs(2);
            self.refresh = Some(self.runtime.spawn(async move {
                let devices = backend.call(Request::Devices).await?;
                let pending = if receive {
                    backend.call(Request::Pending).await?
                } else {
                    Vec::new()
                };
                Ok(Snapshot { devices, pending })
            }));
        }

        self.navigation(ctx);
        self.topbar(ctx);
        if !self.status.is_empty() || self.stop.is_some() {
            egui::TopBottomPanel::bottom("status")
                .show_separator_line(false)
                .frame(
                    egui::Frame::new()
                        .fill(Color32::WHITE)
                        .stroke(egui::Stroke::new(1.0_f32, LINE))
                        .inner_margin(egui::Margin::symmetric(20, 9)),
                )
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        ui.colored_label(
                            if self.error {
                                Color32::from_rgb(172, 46, 56)
                            } else {
                                GOOD
                            },
                            if self.status.is_empty() {
                                "就绪"
                            } else {
                                &self.status
                            },
                        );
                        if let Some(stop) = &self.stop
                            && ui.button("停止连接").clicked()
                        {
                            let _ = stop.send(true);
                        }
                    });
                });
        }
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(BACKGROUND)
                    .inner_margin(egui::Margin::symmetric(43, 24)),
            )
            .show(ctx, |ui| {
                if let Some(viewer) = &mut self.viewer {
                    viewer.show(ui);
                    return;
                }
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        if let Some(backend) = self.backend.clone() {
                            self.incoming(ui, &backend);
                        }
                        if self.page == Page::Settings {
                            self.settings(ui);
                        } else if let Some(backend) = self.backend.clone().filter(|_| !self.guest) {
                            match self.page {
                                Page::Assist => self.assist(ui, &backend),
                                Page::Devices => self.devices(ui, &backend),
                                Page::Settings => unreachable!(),
                            }
                        } else if self.page == Page::Assist {
                            self.guest_assist(ui);
                        } else {
                            Self::heading(ui, "我的设备", "登录后可查看和管理同账号设备。");
                            if ui.button("登录账号").clicked() {
                                self.open_login();
                            }
                        }
                    });
            });
        self.confirm_trust(ctx);
        self.login_modal(ctx);
        ctx.request_repaint_after(Duration::from_millis(if self.viewer.is_some() {
            25
        } else {
            150
        }));
    }
}

pub fn run(runtime: tokio::runtime::Handle) -> Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_decorations(false)
            .with_inner_size([1040.0, 710.0])
            .with_min_inner_size([830.0, 525.0]),
        ..Default::default()
    };
    eframe::run_native(
        "SnowRC",
        options,
        Box::new(move |context| {
            let mut fonts = egui::FontDefinitions::default();
            if let Some(root) = std::env::var_os("WINDIR") {
                let font = PathBuf::from(root).join("Fonts/msyh.ttc");
                if let Ok(bytes) = fs::read(font) {
                    fonts.font_data.insert(
                        "windows-cjk".into(),
                        Arc::new(egui::FontData::from_owned(bytes)),
                    );
                    fonts
                        .families
                        .entry(egui::FontFamily::Proportional)
                        .or_default()
                        .push("windows-cjk".into());
                }
            }
            context.egui_ctx.set_fonts(fonts);
            let mut visuals = egui::Visuals::light();
            visuals.override_text_color = Some(INK);
            visuals.selection.bg_fill = Color32::from_rgb(203, 224, 254);
            visuals.extreme_bg_color = Color32::from_rgb(251, 252, 254);
            visuals.widgets.inactive.bg_stroke = egui::Stroke::new(1.0_f32, LINE);
            context.egui_ctx.set_visuals(visuals);
            context.egui_ctx.style_mut(|style| {
                style.spacing.item_spacing = egui::vec2(9.0, 7.0);
                style.spacing.button_padding = egui::vec2(10.0, 5.0);
            });
            Ok(Box::new(Desktop::new(runtime)))
        }),
    )
    .map_err(|error| anyhow!("{error}"))
}

#[cfg(test)]
mod developer_tests {
    use super::*;

    #[test]
    fn update_check_selects_only_newer_stable_versions_numerically() {
        let release = |tag: &str, draft, prerelease| GithubRelease {
            tag_name: tag.into(),
            draft,
            prerelease,
        };
        assert_eq!(
            newer_release(
                vec![
                    release("v0.0.9", false, false),
                    release("v0.0.10", false, false),
                    release("v1.0.0", true, false),
                    release("v2.0.0", false, true),
                    release("v3.0.0-rc.1", false, false),
                ],
                (0, 0, 4)
            ),
            Some("v0.0.10".into())
        );
        assert_eq!(
            newer_release(vec![release("v0.0.4", false, false)], (0, 0, 4)),
            None
        );
    }

    #[test]
    fn developer_settings_unlock_on_tenth_consecutive_tap() {
        let mut lock = DeveloperUnlock::default();
        let start = Instant::now();
        for step in 0..9 {
            assert!(!lock.tap(start + Duration::from_millis(step * 100)));
        }
        assert!(!lock.unlocked);
        assert!(lock.tap(start + Duration::from_millis(900)));
        assert!(lock.unlocked);
        assert!(!lock.tap(start + Duration::from_secs(5)));
    }

    #[test]
    fn developer_tap_sequence_resets_after_pause() {
        let mut lock = DeveloperUnlock::default();
        let start = Instant::now();
        for _ in 0..9 {
            assert!(!lock.tap(start));
        }
        assert!(!lock.tap(start + DEVELOPER_TAP_TIMEOUT));
        assert_eq!(lock.taps, 1);
    }
}
