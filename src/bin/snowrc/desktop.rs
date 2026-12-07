use super::remote::{self, Access};
use super::*;
use eframe::egui::{self, Color32, RichText};
use snow_rc::protocol::AssistanceCode;
use std::future::Future;

#[path = "account_auth.rs"]
mod account_auth;
#[path = "account_password.rs"]
mod account_password;
#[path = "background.rs"]
pub(super) mod background;
#[path = "branding.rs"]
pub(super) mod branding;
#[path = "close_behavior.rs"]
mod close_behavior;
use close_behavior::{CloseBehavior, ClosePrompt};
#[path = "ui.rs"]
pub(super) mod design;
#[path = "device_identity.rs"]
pub(super) mod device_identity;
#[path = "screens.rs"]
mod screens;
#[path = "service_status.rs"]
mod service_status;
#[path = "tray.rs"]
mod tray;
#[path = "update_feed.rs"]
mod update_feed;
#[path = "update_mirrors.rs"]
mod update_mirrors;
#[path = "update_resume.rs"]
mod update_resume;
#[path = "updater.rs"]
pub(super) mod updater;
#[path = "verification.rs"]
mod verification;
#[path = "windows_service.rs"]
pub(super) mod windows_service;
use design::{ACCENT, BACKGROUND, FIELD_LINE, GOOD, INK, LINE, MUTED, TINT};
#[path = "cli_control.rs"]
pub(crate) mod cli_control;

type Inbox<T> = tokio::task::JoinHandle<Result<T>>;
type DesktopLogin = (String, Arc<Backend>);

const RELEASES: &str = "https://github.com/xiaogouyo/Snow_RC/releases";
const DESKTOP_LOG: &str = "desktop.diagnostics.log";

#[derive(Deserialize)]
struct GithubRelease {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    #[serde(default)]
    assets: Vec<updater::Asset>,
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

async fn check_release() -> Result<Option<updater::Available>> {
    let http = Client::builder()
        .timeout(Duration::from_secs(10))
        .user_agent(concat!("SnowRC/", env!("CARGO_PKG_VERSION")))
        .build()?;
    let current = release_version(env!("CARGO_PKG_VERSION")).context("invalid current version")?;
    match update_feed::check(&http, current).await {
        Ok(result) => return Ok(result),
        Err(error) if error.is::<update_feed::ManualUpgradeRequired>() => return Err(error),
        Err(_) => {},
    }
    let releases: Vec<GithubRelease> = http
        .get("https://api.github.com/repos/xiaogouyo/Snow_RC/releases?per_page=30")
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let current = release_version(env!("CARGO_PKG_VERSION")).context("invalid current version")?;
    let version = newer_release(
        releases
            .iter()
            .map(|release| GithubRelease {
                tag_name: release.tag_name.clone(),
                draft: release.draft,
                prerelease: release.prerelease,
                assets: Vec::new(),
            })
            .collect(),
        current,
    );
    let Some(version) = version else {
        return Ok(None);
    };
    let release = releases
        .into_iter()
        .find(|r| release_version(&r.tag_name) == release_version(&version))
        .context("版本信息已变化")?;
    Ok(Some(
        updater::select_assets(version, release.assets)
            .context("此版本未提供应用内更新附件，请等待新版本")?,
    ))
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
const DEVELOPER_TAPS: u8 = 8;
const DEVELOPER_TAP_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Default)]
struct DeveloperUnlock {
    taps: u8,
    last_tap: Option<Instant>,
    unlocked: bool,
    notice: Option<(String, Instant)>,
}

impl DeveloperUnlock {
    fn tap(&mut self, now: Instant) -> bool {
        if self.unlocked {
            self.notice = Some(("开发者模式已开启，可在开发者设置中退出。".into(), now));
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
        self.notice = Some((if self.unlocked {
            "已开启开发者模式".into()
        } else {
            format!("开发者模式：已点击 {}/{} 次，还需点击 {} 次", self.taps, DEVELOPER_TAPS, DEVELOPER_TAPS - self.taps)
        }, now));
        self.unlocked
    }

    fn exit(&mut self, now: Instant) {
        *self = Self::default();
        self.notice = Some(("已退出开发者模式".into(), now));
    }

    fn notice(&self, now: Instant) -> Option<&str> {
        self.notice.as_ref().filter(|(_, shown)| now.saturating_duration_since(*shown) < Duration::from_secs(3))
            .map(|(message, _)| message.as_str())
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Assist,
    Devices,
    Settings,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SettingsTab {
    General,
    Account,
    Access,
    About,
}

enum GuestAction {
    Generate,
    Connect(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AccountForm {
    Login,
    Register,
    BindQQ,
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
        .inner_margin(22)
}

fn primary(label: &str) -> impl egui::Widget + '_ {
    move |ui: &mut egui::Ui| {
        let width = (label.chars().count() as f32 * 14.0 + 26.0).max(100.0);
        action(ui, ui.is_enabled(), label, egui::vec2(width, 36.0))
    }
}

fn action(ui: &mut egui::Ui, enabled: bool, label: &str, size: egui::Vec2) -> egui::Response {
    action_round(ui, enabled, label, size, 8.0)
}

fn action_round(
    ui: &mut egui::Ui,
    enabled: bool,
    label: &str,
    size: egui::Vec2,
    radius: f32,
) -> egui::Response {
    let enabled = enabled && ui.is_enabled();
    let (rect, response) = ui.allocate_exact_size(
        size,
        if enabled {
            egui::Sense::click()
        } else {
            egui::Sense::hover()
        },
    );
    let hover = design::interaction(ui, &response, "hover", enabled && response.hovered());
    let press = design::interaction(
        ui,
        &response,
        "press",
        enabled && response.is_pointer_button_down_on(),
    );
    let fill = if enabled {
        design::mix(ACCENT, Color32::from_rgb(36, 104, 223), hover)
    } else {
        Color32::from_rgb(166, 196, 245)
    };
    let rect = rect.shrink(press);
    ui.painter().rect_filled(rect, radius, fill);
    if response.has_focus() {
        ui.painter().rect_stroke(
            rect.expand(3.0),
            radius + 2.0,
            egui::Stroke::new(2.0_f32, Color32::from_rgb(138, 183, 255)),
            egui::StrokeKind::Outside,
        );
    }
    ui.painter().text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        label,
        egui::FontId::proportional(14.0),
        Color32::WHITE,
    );
    if enabled {
        response.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        response
    }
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
    let response = response.inner;
    let focus = design::interaction(ui, &response, "focus", response.has_focus());
    if focus > 0.0 {
        ui.painter().rect_stroke(
            response.rect.expand(2.0),
            10,
            egui::Stroke::new(2.0_f32, ACCENT.gamma_multiply(0.18 * focus)),
            egui::StrokeKind::Outside,
        );
    }
    response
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
pub(crate) struct SavedDevice {
    origin: String,
    email: String,
    credentials: Credentials,
    access_code: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
struct RecentDevice {
    origin: String,
    email: String,
    device: String,
    name: String,
}

fn load_recent() -> Vec<RecentDevice> {
    data_folder()
        .ok()
        .and_then(|folder| fs::read(folder.join("recent.dpapi")).ok())
        .and_then(|bytes| dpapi(&bytes, false).ok())
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn save_recent(recent: &[RecentDevice]) -> Result<()> {
    let folder = data_folder()?;
    fs::create_dir_all(&folder)?;
    fs::write(
        folder.join("recent.dpapi"),
        dpapi(&serde_json::to_vec(recent)?, true)?,
    )?;
    Ok(())
}

/// Preserve the deployed 80-bit assistance code, with a 12/8 display split.
/// Pasting the full old code (including spaces/hyphens) remains supported.
fn join_identifier(identifier: &str, verification: &str) -> Result<String> {
    ensure!(
        uuid::Uuid::parse_str(identifier.trim()).is_err(),
        "这是账号设备识别码，请先登录同一账号后连接。"
    );
    let normalized: String = identifier
        .chars()
        .chain(verification.chars())
        .filter(|c| !c.is_ascii_whitespace() && *c != '-')
        .collect::<String>()
        .to_ascii_uppercase();
    ensure!(
        normalized.len() == 20 && normalized.bytes().all(|b| b.is_ascii_hexdigit()),
        "请输入完整识别码与验证码，或粘贴完整协助码。"
    );
    Ok(normalized)
}

fn account_target(identifier: &str, verification: &str) -> Result<String> {
    let identifier = identifier.trim();
    ensure!(!identifier.is_empty(), "请输入对方的设备识别码。");
    if let Ok(id) = uuid::Uuid::parse_str(identifier) {
        ensure!(
            verification.trim().is_empty(),
            "同账号连接只需设备识别码，请清空临时验证码。"
        );
        return Ok(id.to_string());
    }
    bail!("请输入完整的识别码和验证码，或在「我的设备」选择同账号设备。");
}

/// Parse only explicit fields or a complete code, never hex fragments from URLs.
fn pasted_assistance(value: &str) -> Option<(String, String)> {
    if value.len() > 16 * 1024 {
        return None;
    }
    let normalize = |text: &str| {
        text.chars()
            .filter(|c| !c.is_ascii_whitespace() && *c != '-')
            .collect::<String>()
            .to_ascii_uppercase()
    };
    let plain = normalize(value);
    if plain.len() == 20 && plain.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Some((plain[..12].into(), plain[12..].into()));
    }
    if let Ok(id) = uuid::Uuid::parse_str(value.trim()) {
        return Some((id.to_string(), String::new()));
    }
    let (mut identifier, mut verification) = (None, None);
    for line in value.lines() {
        let Some((key, content)) = line.split_once(['：', ':']) else {
            continue;
        };
        match key.trim() {
            "我的识别码" | "识别码" | "本机识别码" => {
                if identifier.is_some() {
                    return None;
                }
                let code = normalize(content);
                if code.len() == 12 && code.bytes().all(|b| b.is_ascii_hexdigit()) {
                    identifier = Some(code);
                } else if let Ok(id) = uuid::Uuid::parse_str(content.trim()) {
                    identifier = Some(id.to_string());
                } else {
                    return None;
                }
            }
            "临时验证码" | "验证码" => {
                if verification.is_some() {
                    return None;
                }
                let code = normalize(content);
                if code.len() != 8 || !code.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return None;
                }
                verification = Some(code);
            }
            _ => {}
        }
    }
    let identifier = identifier?;
    if identifier.len() != 12 && verification.is_some() {
        return None;
    }
    Some((identifier, verification.unwrap_or_default()))
}

// Not a bearer credential: this identifier can only be used after account login.
fn device_registration(origin: &str) -> Result<(String, Option<Credentials>)> {
    let folder = data_folder()?;
    device_registration_at(&folder, origin)
}

fn device_registration_at(folder: &std::path::Path, origin: &str) -> Result<(String, Option<Credentials>)> {
    // Machine identity first: it survives reinstall, is shared by every user
    // account on this PC, and only its HMAC ever reaches the server.
    device_registration_with(folder, origin, device_identity::installation(origin))
}

/// `machine` is the machine-level installation value when this PC has an
/// identity; the user-profile identifier is only the fallback for installs that
/// never ran the elevated step.
fn device_registration_with(
    folder: &std::path::Path,
    origin: &str,
    machine: Option<String>,
) -> Result<(String, Option<Credentials>)> {
    fs::create_dir_all(folder)?;
    let path = folder.join("installation-id.dpapi");
    if machine.is_none() && !path.exists() {
        use std::io::Write;
        let bytes = dpapi(uuid::Uuid::new_v4().simple().to_string().as_bytes(), true)?;
        match fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut file) => { file.write_all(&bytes)?; file.sync_all()?; }
            Err(e) if e.kind()==std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
    }
    let installation = match machine {
        Some(value) => value,
        None => {
            let stored = String::from_utf8(dpapi(&fs::read(&path)?, false)?)?;
            ensure!(stored.len()==32 && stored.bytes().all(|b| b.is_ascii_hexdigit()), "安装标识损坏，请联系支持");
            stored
        }
    };
    let previous = fs::read(folder.join("desktop-device.dpapi")).ok()
        .and_then(|b| dpapi(&b, false).ok())
        .and_then(|b| serde_json::from_slice::<SavedDevice>(&b).ok())
        .filter(|saved| saved.origin==origin).map(|saved| saved.credentials);
    Ok((installation, previous))
}

#[cfg(test)]
mod registration_tests {
    use super::*;
    #[test]
    fn installation_survives_sign_out_without_retaining_login_credentials() -> Result<()> {
        let root = std::env::temp_dir().join(format!("snowrc-install-id-{}", uuid::Uuid::new_v4()));
        // No machine identity here: this covers the user-profile fallback that a
        // portable (never-installed) copy still depends on.
        let (first, previous) = device_registration_with(&root, "https://example.test", None)?;
        assert!(previous.is_none());
        assert!(!String::from_utf8_lossy(&fs::read(root.join("installation-id.dpapi"))?).contains(&first));
        let (next, previous) = device_registration_with(&root, "https://other.test", None)?;
        assert_eq!(first, next);
        assert!(previous.is_none());
        assert!(!root.join("desktop-device.dpapi").exists());
        fs::remove_file(root.join("installation-id.dpapi"))?;
        fs::remove_dir(root)?;
        Ok(())
    }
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
    let mut url = endpoint(origin)?;
    url.set_path("/v1/auth/client");
    Ok(Backend {
        http: Client::builder()
            // Cross-province TLS handshakes can take several seconds on a poor
            // path; a tight cap here silently logs the user out on startup.
            .timeout(Duration::from_secs(15))
            .redirect(reqwest::redirect::Policy::none())
            .build()?,
        url,
        credentials,
        diagnostics: folder.join(DESKTOP_LOG),
        access_code,
    })
}

#[derive(Default)]
struct Snapshot {
    devices: Vec<Device>,
    pending: Vec<Session>,
}

struct Desktop {
    cli: Option<cli_control::Server>,
    cli_update_after_check: Option<bool>,
    cli_download_only: bool,
    tray: Option<tray::Tray>,
    quitting: bool,
    close_behavior: CloseBehavior,
    close_prompt: Option<ClosePrompt>,
    service_status: String,
    transition_timeout: bool,
    service_stable: bool,
    scroll_to_background: bool,
    startup_enabled: bool,
    startup_init: Option<std::sync::mpsc::Receiver<Result<()>>>,
    startup_issue: Option<String>,
    startup_change: Option<Inbox<bool>>,
    background_change: Option<Inbox<bool>>,
    background_state: background::State,
    next_background_state: Instant,
    password_change: Option<account_password::Form>,
    password_update: Option<Inbox<()>>,
    actions: Option<Inbox<String>>,
    camera_activity: Option<Inbox<String>>,
    camera_stop: Option<watch::Sender<bool>>,
    authorized_camera_peer: Option<String>,
    camera_viewer: Option<remote::Viewer>,
    camera_pending_recent: Option<RecentDevice>,
    network_policy: watch::Sender<crate::network::Policy>,
    network_saved: crate::network::Policy,
    network_scheduler: Arc<crate::network::Scheduler>,
    recording_directory: PathBuf,
    recording_draft: String,
    recording_picker: Option<Inbox<Option<PathBuf>>>,
    recording_save: Option<Inbox<PathBuf>>,
    microphone: Option<remote::HostAudio>,
    outgoing_camera: bool,
    camera_devices: Vec<crate::camera::DeviceInfo>,
    camera_selected: usize,
    camera_scanned: bool,
    camera_enumeration: Option<Inbox<Vec<crate::camera::DeviceInfo>>>,
    camera_stop_action: Option<Inbox<String>>,
    account: account_auth::Jobs,
    service: service_status::Monitor,
    reduce_motion: bool,
    transition_page: Page,
    page_started: Instant,
    modal_visible: bool,
    modal_started: Instant,
    update_check: Option<Inbox<Option<updater::Available>>>,
    update_notice: String,
    update_version: Option<String>,
    available_update: Option<updater::Available>,
    update_download: Option<Inbox<updater::Prepared>>,
    update_progress: Arc<updater::Progress>,
    prepared_update: Option<updater::Prepared>,
    update_install: Option<Inbox<()>>,
    resume_outgoing: Vec<(String, bool, bool)>,
    mirror_panel: bool,
    runtime: tokio::runtime::Handle,
    server: String,
    email: String,
    password: String,
    name: String,
    code: String,
    draft: NetworkSettings,
    developer: DeveloperUnlock,
    page: Page,
    guest: bool,
    guest_action: Option<GuestAction>,
    account_form: Option<AccountForm>,
    remote_code: String,
    remote_verification: String,
    show_code: bool,
    show_password: bool,
    device_search: String,
    device_filter: usize,
    details_device: Option<String>,
    settings_tab: SettingsTab,
    recent: Vec<RecentDevice>,
    pending_recent: Option<RecentDevice>,
    incoming_takeover: Option<(Arc<Backend>, String, Access)>,
    notice_since: Instant,
    fixed_verification: Option<String>,
    verification_draft: String,
    changing_verification: Option<Option<String>>,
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
    trust: Option<(String, String)>,
    status: String,
    error: bool,
}

impl Desktop {
    fn microphone_permission(&mut self, ctx: &egui::Context) {
        let Some(microphone) = &self.microphone else {
            return;
        };
        let state = microphone.state.borrow().clone();
        match state {
            remote::HostState::Pending(id) => {
                egui::Modal::new(egui::Id::new("microphone_recording_permission"))
                    .frame(design::modal_frame(24))
                    .backdrop_color(design::backdrop(1.0))
                    .show(ctx, |ui| {
                        ui.set_width(390.0);
                        ui.heading("对方申请有声摄像头录像");
                        ui.add_space(8.0);
                        ui.label("允许后将启用本机默认麦克风，声音通过加密连接传给对方，并保存在对方电脑的录像文件中。");
                        ui.colored_label(MUTED, "仅对本次录像有效；你可以随时停止麦克风共享。");
                        ui.add_space(12.0);
                        ui.horizontal_wrapped(|ui| {
                            if ui.button("拒绝").clicked() {
                                microphone.decide(id.clone(), false);
                            }
                            if ui.button("允许本次录像使用麦克风").clicked() {
                                microphone.decide(id.clone(), true);
                            }
                        });
                    });
            }
            remote::HostState::Active(id) => {
                egui::TopBottomPanel::bottom("microphone_sharing_active")
                    .show_separator_line(false)
                    .show(ctx, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.colored_label(design::ERROR, "● 麦克风正在共享，用于对方本地录像");
                            if ui.button("停止麦克风").clicked() {
                                microphone.decide(id, false);
                            }
                        });
                    });
            }
            remote::HostState::Failed(message) => {
                egui::TopBottomPanel::bottom("microphone_error")
                    .show_separator_line(false)
                    .show(ctx, |ui| {
                        ui.small(format!("麦克风已停止：{message}"));
                    });
            }
            remote::HostState::Off => {}
        }
    }

    fn new(runtime: tokio::runtime::Handle) -> Self {
        let network_saved = data_folder()
            .ok()
            .and_then(|p| fs::read(p.join("network-performance.json")).ok())
            .and_then(|b| serde_json::from_slice::<crate::network::Policy>(&b).ok())
            .filter(|p| p.valid())
            .unwrap_or_default();
        let (network_policy, _) = watch::channel(network_saved);
        let recording_directory = data_folder()
            .map(|p| crate::recording::load_directory(&p.join("recording.json")))
            .unwrap_or_else(|_| crate::recording::default_directory());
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
            cli: None,
            cli_update_after_check: None,
            cli_download_only: false,
            tray: None,
            quitting: false,
            close_behavior: data_folder()
                .map(|dir| CloseBehavior::load(&dir))
                .unwrap_or_default(),
            close_prompt: None,
            service_status: String::new(),
            transition_timeout: false,
            service_stable: false,
            scroll_to_background: false,
            startup_enabled: windows_service::enabled(),
            startup_init: None,
            startup_issue: None,
            startup_change: None,
            background_change: None,
            background_state: background::State::default(),
            next_background_state: Instant::now(),
            password_change: None,
            password_update: None,
            actions: None,
            camera_activity: None,
            camera_stop: None,
            authorized_camera_peer: None,
            camera_viewer: None,
            camera_pending_recent: None,
            network_policy,
            network_saved,
            network_scheduler: Arc::new(crate::network::Scheduler::default()),
            recording_draft: recording_directory.to_string_lossy().into_owned(),
            recording_directory,
            recording_picker: None,
            recording_save: None,
            microphone: None,
            outgoing_camera: false,
            camera_devices: Vec::new(),
            camera_selected: 0,
            camera_scanned: false,
            camera_enumeration: None,
            camera_stop_action: None,
            account: account_auth::Jobs::default(),
            service: service_status::Monitor::default(),
            reduce_motion: data_folder()
                .ok()
                .and_then(|folder| fs::read(folder.join("appearance.json")).ok())
                .and_then(|bytes| serde_json::from_slice::<bool>(&bytes).ok())
                .unwrap_or_else(design::system_reduces_motion),
            transition_page: Page::Assist,
            page_started: Instant::now(),
            modal_visible: false,
            modal_started: Instant::now(),
            update_check: None,
            update_notice: String::new(),
            update_version: None,
            available_update: None,
            update_download: None,
            update_progress: Arc::new(updater::Progress::default()),
            prepared_update: None,
            update_install: None,
            resume_outgoing: Vec::new(),
            mirror_panel: false,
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
            guest: false,
            guest_action: None,
            account_form: None,
            remote_code: String::new(),
            remote_verification: String::new(),
            show_code: false,
            show_password: false,
            device_search: String::new(),
            device_filter: 0,
            details_device: None,
            settings_tab: SettingsTab::General,
            recent: load_recent(),
            pending_recent: None,
            incoming_takeover: None,
            notice_since: Instant::now(),
            fixed_verification: None,
            verification_draft: String::new(),
            changing_verification: None,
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
            desktop.unattended = background::enabled_for(&saved.origin, &saved.credentials.device);
            desktop.message("正在恢复设备登录…", false);
            desktop.auth = Some(desktop.runtime.spawn(async move {
                let backend = client(&saved.origin, Some(saved.credentials), saved.access_code)?;
                // One retry: a single slow handshake must not look like a
                // signed-out device.
                let mut last = None;
                for attempt in 0..2 {
                    match backend.call::<Vec<Device>>(Request::Devices).await {
                        Ok(_) => {
                            last = None;
                            break;
                        }
                        Err(error) => {
                            last = Some(error);
                            if attempt == 0 {
                                sleep(Duration::from_millis(1500)).await;
                            }
                        }
                    }
                }
                if let Some(error) = last {
                    return Err(error.context("无法恢复设备登录，请重新登录"));
                }
                // Bind the existing signed-in device before sign-out removes
                // credentials, so the first re-login also preserves its ID.
                let (installation, _) = device_registration(&saved.origin)?;
                let _ = backend.change(Request::BindInstallation { installation }).await;
                Ok(Some((saved.email, Arc::new(backend))))
            }));
        }
        desktop.load_verification();
        if let Some(resume) = update_resume::take() {
            desktop.server = resume.profile.origin.clone();
            desktop.unattended = resume.unattended;
            desktop.resume_outgoing = resume
                .sessions
                .into_iter()
                .map(|(id, camera)| {
                    let view_only = resume.view_only_sessions.contains(&id);
                    (id, camera, view_only)
                })
                .collect();
            desktop.auth = Some(desktop.runtime.spawn(async move {
                let backend = client(
                    &resume.profile.origin,
                    Some(resume.profile.credentials),
                    resume.profile.access_code,
                )?;
                Ok(Some((resume.profile.email, Arc::new(backend))))
            }));
        }
        #[cfg(not(test))]
        if desktop.auth.is_none() {
            desktop.guest_action(GuestAction::Generate);
        }
        desktop
    }

    fn message(&mut self, status: impl Into<String>, error: bool) {
        let status = status.into();
        if error {
            crate::diagnostics::event("ERROR", "application", None, "ui_error", &status);
        }
        self.status = if error && status == "cannot reach Snow_RC server" {
            "无法连接服务器。请检查网络后重试。".into()
        } else {
            status.replace(&self.server, "服务器")
        };
        self.error = error;
    }

    fn sign_out(&mut self) -> Result<()> {
        ensure!(!self.any_activity(), "请先停止桌面和摄像头连接再退出账号");
        ensure!(self.background_change.is_none(), "请等待后台设置完成");
        ensure!(self.startup_change.is_none(), "请等待开机自启设置完成");
        // SYSTEM owns an independent grant; always revoke it on application
        // sign-out even if the per-user DPAPI marker was lost or corrupted.
        background::disable()?;
        self.unattended = false;
        if let Some(backend) = self.backend.clone() {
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
        if let Some(task) = self.issuing.take() {
            task.abort();
        }
        self.guest_action = None;
        self.changing_verification = None;
        self.verification_draft.clear();
        self.backend = None;
        self.incoming_takeover = None;
        self.snapshot = Snapshot::default();
        self.receive = false;
        self.unattended = false;
        self.trust = None;
        self.guest = false;
        self.issued_code = None;
        self.remote_code.clear();
        self.remote_verification.clear();
        self.show_code = false;
        self.show_password = false;
        self.details_device = None;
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
        self.load_verification();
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
        let verification = std::mem::take(&mut self.account.code);
        let server = self.server.trim().to_owned();
        let email = self.email.trim().to_owned();
        let password = std::mem::take(&mut self.password);
        let name = self.name.clone();
        let access_code = (!self.code.trim().is_empty()).then(|| self.code.trim().to_owned());
        self.message("正在联系服务器…", false);
        self.auth = Some(self.runtime.spawn(async move {
            let mut backend = client(&server, None, access_code.clone())?;
            if register {
                account_auth::post(
                    &server,
                    "/v1/auth/register",
                    serde_json::json!({"email":email,"password":password,"code":verification}),
                )
                .await?;
                Ok(None)
            } else {
                let (installation, previous) = device_registration(&server)?;
                let reply: Value = backend
                    .call(Request::Login {
                        email: email.clone(),
                        password,
                        name,
                        installation: Some(installation),
                        previous,
                    })
                    .await?;
                if reply["must_change_password"].as_bool() == Some(true) {
                    return Err(account_password::Required::from_reply(&reply, email)?.into());
                }
                let credentials: Credentials = serde_json::from_value(reply)?;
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
        if self.actions.is_some() {
            return;
        }
        self.message(status, false);
        self.actions = Some(self.runtime.spawn(task));
    }

    fn any_activity(&self) -> bool {
        self.activity.is_some() || self.camera_activity.is_some() || self.actions.is_some()
    }
    fn kind_busy(&self, camera: bool) -> bool {
        if camera {
            self.camera_activity.is_some()
        } else {
            self.activity.is_some()
        }
    }
    fn stop_all(&self) {
        for stop in [&self.stop, &self.camera_stop].into_iter().flatten() {
            stop.send_replace(true);
        }
    }

    fn guest_action(&mut self, action: GuestAction) {
        if let Some(backend) = self.backend.clone() {
            if !self.guest {
                self.message("临时协助码仅在免登录模式中使用。", true);
                return;
            }
            self.perform_guest_action(backend, action);
            return;
        }
        if matches!(&action, GuestAction::Connect(_)) {
            let (stop, _) = watch::channel(false);
            let (viewer, _) = remote::Viewer::with_network(
                stop,
                self.outgoing_camera,
                self.network_policy.clone(),
            );
            if self.outgoing_camera {
                self.camera_viewer = Some(viewer);
            } else {
                self.viewer = Some(viewer);
            }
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

    fn load_verification(&mut self) {
        self.verification_draft.clear();
        match verification::load(&self.server) {
            Ok(value) => self.fixed_verification = value,
            Err(_) => {
                self.fixed_verification = None;
                self.message("无法读取已保存的验证码，请在设置中重新设置。", true);
            }
        }
    }

    fn issue_invitation(&mut self, backend: Arc<Backend>, change: Option<Option<String>>) {
        if self.issuing.is_some() {
            return;
        }
        let verification = change
            .clone()
            .unwrap_or_else(|| self.fixed_verification.clone());
        let request = Request::CreateInvitation {
            verification,
            replace_pending: change.is_some(),
        };
        self.changing_verification = change;
        self.issuing = Some(
            self.runtime
                .spawn(async move { backend.call(request).await }),
        );
        self.message("正在更新协助邀请…", false);
    }

    fn refresh_invitation(&mut self) {
        if let Some(backend) = self.backend.clone() {
            self.issue_invitation(backend, None);
        } else if self.auth.is_none() {
            self.guest_action(GuestAction::Generate);
        }
    }

    fn perform_guest_action(&mut self, backend: Arc<Backend>, action: GuestAction) {
        match action {
            GuestAction::Generate => self.issue_invitation(backend, None),
            GuestAction::Connect(code) => self.connection(backend, None, code, None),
        }
    }

    fn open_login(&mut self) {
        if self.auth.is_none() && !self.any_activity() && self.issuing.is_none() {
            self.message("", false);
            self.account_form = Some(AccountForm::Login);
        }
    }

    fn guest_assist(&mut self, ui: &mut egui::Ui) {
        self.reference_assistance(ui, None);
    }

    fn connection(
        &mut self,
        backend: Arc<Backend>,
        session: Option<String>,
        target: String,
        access: Option<Access>,
    ) {
        self.connection_mode(backend, session, target, access, false);
    }

    fn connection_mode(
        &mut self,
        backend: Arc<Backend>,
        session: Option<String>,
        target: String,
        access: Option<Access>,
        view_only: bool,
    ) {
        let camera = access == Some(Access::Camera) || (session.is_none() && self.outgoing_camera);
        if self.kind_busy(camera) {
            self.message(
                if camera {
                    "摄像头连接正在运行，请先断开该路。"
                } else {
                    "远控连接正在运行，请先断开该路。"
                },
                true,
            );
            return;
        }
        let camera_device = if access == Some(Access::Camera) {
            let Some(device) = self.camera_devices.get(self.camera_selected) else {
                self.message("未检测到所选摄像头，请刷新设备列表。", true);
                return;
            };
            Some(device.id.clone())
        } else {
            None
        };
        let invitation = session.is_none()
            && (self.guest
                || (target.len() == 20 && target.bytes().all(|b| b.is_ascii_hexdigit())));
        let pending_recent = if session.is_none() && !invitation && !target.starts_with("resume:") {
            Some(RecentDevice {
                device: target.clone(),
                name: self
                    .snapshot
                    .devices
                    .iter()
                    .find(|d| d.id == target)
                    .map_or_else(|| compact(&target, 12), |d| d.name.clone()),
                origin: self.server.clone(),
                email: self.email.clone(),
            })
        } else {
            None
        };
        if camera {
            self.camera_pending_recent = pending_recent;
        } else {
            self.pending_recent = pending_recent;
        }
        let (stop, mut stopped) = watch::channel(false);
        let mut connection_status = None;
        let viewer = if session.is_none() {
            let (mut viewer, io) =
                remote::Viewer::with_network(stop.clone(), camera, self.network_policy.clone());
            viewer.set_view_only(view_only);
            viewer.set_title(
                self.snapshot
                    .devices
                    .iter()
                    .find(|d| d.id == target)
                    .map_or_else(|| "远程设备".into(), |d| d.name.clone()),
            );
            connection_status = Some(viewer.status_sender());
            if camera {
                self.camera_viewer = Some(viewer);
            } else {
                self.viewer = Some(viewer);
            }
            Some(io)
        } else {
            None
        };
        if camera {
            self.camera_stop = Some(stop);
        } else {
            self.stop = Some(stop);
        }
        let microphone_io = if access == Some(Access::Camera) {
            let (microphone, io) = remote::host_audio_pair();
            self.microphone = Some(microphone);
            Some(io)
        } else {
            None
        };
        let network = self.network_scheduler.clone();
        let camera_window = self
            .authorized_camera_peer
            .as_ref()
            .filter(|_| access == Some(Access::Camera))
            .and_then(|_| self.tray.as_ref().map(tray::Tray::camera_window));
        let task = async move {
            // Hidden/minimized windows can stop repainting. Observe the indicator
            // independently throughout both negotiation and capture.
            let indicator_closed = async {
                if let Some(window) = camera_window {
                    while window.visible() && remote::interactive_camera_desktop() {
                        sleep(Duration::from_millis(200)).await;
                    }
                } else {
                    std::future::pending::<()>().await;
                }
            };
            tokio::pin!(indicator_closed);
            let hosting = session.is_some();
            if !hosting {
                return remote::reconnect_view(
                    backend,
                    if let Some(id) = target.strip_prefix("resume:") {
                        Request::Reconnect { id: id.into() }
                    } else if invitation {
                        Request::JoinCode {
                            code: target,
                            camera,
                        }
                    } else {
                        Request::Begin {
                            prefer_grant: true,
                            target,
                            unattended: false,
                            camera,
                        }
                    },
                    viewer.context("控制窗口未初始化")?,
                    stopped,
                )
                .await;
            }
            let (id, preauthorized) = match session {
                Some(id) => (id, false),
                None => {
                    let created = backend
                        .call::<Session>(if invitation {
                            Request::JoinCode {
                                code: target,
                                camera,
                            }
                        } else {
                            Request::Begin {
                                prefer_grant: true,
                                target,
                                unattended: false,
                                camera,
                            }
                        })
                        .await?;
                    if created.camera != camera {
                        let _ = backend
                            .change(Request::End {
                                id: created.id.clone(),
                            })
                            .await;
                        bail!("服务端不支持摄像头请求，请升级服务端");
                    }
                    (created.id, created.unattended)
                }
            };
            let result = async {
                if hosting {
                    backend
                        .change(Request::Decide {
                            id: id.clone(),
                            accept: true,
                            h264: true,
                        })
                        .await?;
                } else {
                    if let Some(status) = &connection_status {
                        status.send_replace(remote::ConnectionStatus::phase(if preauthorized {
                            remote::ConnectionStage::AuthorizedHost
                        } else {
                            remote::ConnectionStage::Approval
                        }));
                    }
                    timeout(Duration::from_secs(90), async {
                        loop {
                            let current = backend.session(&id).await?;
                            if current.unattended
                                && let Some(status) = &connection_status
                            {
                                status.send_replace(remote::ConnectionStatus::phase(
                                    remote::ConnectionStage::AuthorizedHost,
                                ));
                            }
                            match current.status {
                                Status::Approved => break,
                                Status::Pending => sleep(POLL).await,
                                Status::Closed => bail!("对方拒绝了请求，或请求已过期"),
                            }
                        }
                        Ok::<(), anyhow::Error>(())
                    })
                    .await
                    .context(if preauthorized {
                        "已授权设备响应超时"
                    } else {
                        "等待确认超时"
                    })??;
                }
                if let Some(status) = &connection_status {
                    status.send_replace(remote::ConnectionStatus::phase(
                        remote::ConnectionStage::Negotiating,
                    ));
                }
                backend.peer(&id).await
            };
            let ready = tokio::select! {
                _ = &mut indicator_closed => None,
                _ = stopped.wait_for(|value| *value) => None,
                result = timeout(Duration::from_secs(120),result) => Some(result.context("连接协商超时").and_then(|result|result)),
            };
            let result = match ready {
                None => Ok("连接已停止。".into()),
                Some(Err(error)) => Err(error),
                Some(Ok(peer)) => {
                    let result = tokio::select! {
                        _ = &mut indicator_closed => Ok("本机窗口已隐藏或锁屏，摄像头共享已停止。".into()),
                        result = async {
                            if let Some(access) = access {
                                if access==Access::Camera {
                                    remote::share_camera(&backend,&id,&peer,camera_device.context("未选择摄像头")?,microphone_io.context("麦克风权限状态未初始化")?,network.clone()).await?;
                                    Ok("摄像头共享已结束。".into())
                                } else {
                                    remote::share(&backend, &id, &peer, access,network.clone()).await?;
                                    Ok("屏幕共享已结束。".into())
                                }
                            } else if let Some(io) = viewer {
                                remote::view(&backend, &id, &peer, io).await?;
                                Ok(if camera {"摄像头观看已结束。"}else{"远程桌面已结束。"}.into())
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
            let request = if *stopped.borrow() && !updater::is_updating() {
                Request::End { id }
            } else {
                Request::Suspend { id }
            };
            let _ = backend.change(request).await;
            result
        };
        if camera {
            self.camera_activity = Some(self.runtime.spawn(task));
        } else {
            self.activity = Some(self.runtime.spawn(task));
        }
        self.message(
            if access == Some(Access::Camera) {
                "摄像头正在共享；麦克风需另行授权。"
            } else if access.is_some() {
                "正在共享主屏幕。"
            } else {
                "正在建立连接…"
            },
            false,
        );
    }
}

impl Desktop {
    fn begin_service_setup(&mut self) {
        if self.startup_init.is_some() {
            return;
        }
        let (sender, receiver) = std::sync::mpsc::channel();
        // ShellExecuteEx can wait for the user. Closing the UI must not wait on
        // this task during Tokio runtime shutdown.
        match std::thread::Builder::new()
            .name("snowrc-service-init".into())
            .spawn(move || {
                let _ = sender.send(windows_service::initialize());
            }) {
            Ok(_) => self.startup_init = Some(receiver),
            Err(error) => self.startup_issue = Some(format!("无法开始后台初始化：{error}")),
        }
    }

    fn poll_service_setup(&mut self) {
        use std::sync::mpsc::TryRecvError;
        let Some(receiver) = &self.startup_init else {
            return;
        };
        let result = match receiver.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err(anyhow!("后台初始化任务已中断。")),
        };
        self.startup_init = None;
        if let Err(error) = &result {
            crate::diagnostics::error("service_initialization", None, error);
        }
        self.startup_enabled = windows_service::enabled();
        self.transition_timeout = result
            .as_ref()
            .err()
            .is_some_and(|e| e.is::<windows_service::TransitionTimeout>());
        if self.transition_timeout {
            self.service_stable = false;
            self.next_background_state = Instant::now();
        }
        self.startup_issue = result.err().map(|error| format!("{error:#}"));
        if self.auth.is_none() {
            self.restore_background_if_ready();
        }
    }

    fn restore_background_if_ready(&mut self) {
        if self.unattended
            && self.startup_init.is_none()
            && self.startup_issue.is_none()
            && self.background_change.is_none()
        {
            self.background_change = Some(self.runtime.spawn(async {
                tokio::task::spawn_blocking(background::restore).await??;
                Ok(true)
            }));
        }
    }

    fn quit(&mut self, ctx: &egui::Context) {
        self.quitting = true;
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    fn tick_tray(&mut self, ctx: &egui::Context) {
        self.tick_cli(ctx);
        while let Some(action) = self.tray.as_ref().and_then(tray::Tray::action) {
            let result = match action {
                tray::Action::Open | tray::Action::Settings => {
                    if action == tray::Action::Settings {
                        self.open_page(Page::Settings);
                    }
                    if let Some(tray) = &self.tray {
                        tray.show();
                    }
                    Ok(())
                }
                tray::Action::Logs => (|| -> Result<()> {
                    let dir = crate::diagnostics::folder();
                    fs::create_dir_all(&dir)?;
                    // Collect the protected service's readable logs into the user folder.
                    // SYSTEM keeps writing its own files, even when no user is logged on.
                    if let Ok(exe) = windows_service::worker_executable()
                        && let Some(parent) = exe.parent()
                        && let Ok(entries) = fs::read_dir(parent.join("logs"))
                    {
                        for entry in entries.flatten() {
                            let name = entry.file_name();
                            if name.to_string_lossy().starts_with("snowrc-")
                                && entry.path().extension().is_some_and(|v| v == "log")
                                && entry.file_type().is_ok_and(|v| v.is_file())
                                && let Err(error) = fs::copy(entry.path(), dir.join(name))
                            {
                                crate::diagnostics::error("logs_export", None, &error.into());
                            }
                        }
                    }
                    let system = std::env::var_os("SystemRoot").context("无法定位 Windows 目录")?;
                    std::process::Command::new(PathBuf::from(system).join("explorer.exe"))
                        .arg(dir)
                        .spawn()?;
                    Ok(())
                })(),
                tray::Action::Lock => {
                    if unsafe { windows_sys::Win32::System::Shutdown::LockWorkStation() } == 0 {
                        Err(std::io::Error::last_os_error().into())
                    } else {
                        Ok(())
                    }
                }
                tray::Action::Exit => {
                    self.quit(ctx);
                    return;
                }
            };
            if let Err(error) = result {
                if let Some(tray) = &self.tray {
                    tray.show();
                }
                self.message(format!("托盘操作失败：{error}"), true);
            }
        }
        if ctx.input(|i| i.viewport().close_requested()) && !self.allow_main_close() {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        }
    }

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
        self.reference_navigation(ctx);
    }

    fn topbar(&mut self, ctx: &egui::Context) {
        self.reference_header(ctx);
    }

    fn login_modal(&mut self, ctx: &egui::Context) {
        self.reference_account(ctx);
    }

    fn settings(&mut self, ui: &mut egui::Ui) {
        self.reference_settings(ui);
    }

    fn assist(&mut self, ui: &mut egui::Ui, backend: &Arc<Backend>) {
        self.reference_assistance(ui, Some(backend));
    }

    fn devices(&mut self, ui: &mut egui::Ui, backend: &Arc<Backend>) {
        self.reference_devices(ui, Some(backend));
    }

    fn incoming(&mut self, ui: &mut egui::Ui, backend: &Arc<Backend>) {
        if !self.receive || self.trust.is_some() {
            return;
        }
        // 无人值守的桌面与摄像头请求由后台宿主自动处理；界面只保留需要
        // 本机确认的邀请请求，因此点击控制不会再弹出应用。
        if self.snapshot.pending.iter().any(|session| session.camera)
            && !self.camera_scanned
            && self.camera_enumeration.is_none()
        {
            self.camera_enumeration = Some(
                self.runtime
                    .spawn(async { tokio::task::spawn_blocking(crate::camera::devices).await? }),
            );
        }
        let mut choice = None;
        let busy = [
            self.kind_busy(false) || self.background_state.sharing,
            self.kind_busy(true) || self.background_state.camera,
        ];
        for session in self
            .snapshot
            .pending
            .iter()
            .filter(|session| !session.unattended)
            .filter(|session| !session.camera || !busy[1])
        {
            let name = self
                .snapshot
                .devices
                .iter()
                .find(|device| device.id == session.caller)
                .map_or(&session.caller, |device| &device.name);
            if let Some(control) = session.resume_control {
                if session.camera && self.camera_devices.get(self.camera_selected).is_none() {
                    continue;
                }
                if session.camera {
                    self.authorized_camera_peer = Some(compact(name, 40));
                }
                choice = Some((
                    session.id.clone(),
                    Some(if session.camera {
                        Access::Camera
                    } else if control {
                        Access::Control
                    } else {
                        Access::View
                    }),
                ));
                break;
            }
            card().show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new(format!(
                            "{} 请求{}",
                            compact(name, 27),
                            if session.camera {
                                "共享本机摄像头（麦克风需另行授权）"
                            } else {
                                "连接本机"
                            }
                        ))
                        .strong(),
                    );
                    if session.camera {
                        egui::ComboBox::from_id_salt(("camera_device", &session.id))
                            .selected_text(
                                self.camera_devices
                                    .get(self.camera_selected)
                                    .map_or("请选择摄像头", |d| d.name.as_str()),
                            )
                            .show_ui(ui, |ui| {
                                for (index, device) in self.camera_devices.iter().enumerate() {
                                    ui.selectable_value(
                                        &mut self.camera_selected,
                                        index,
                                        &device.name,
                                    );
                                }
                            });
                        if ui
                            .add_enabled(
                                self.camera_devices.get(self.camera_selected).is_some(),
                                egui::Button::new("允许摄像头"),
                            )
                            .clicked()
                        {
                            self.authorized_camera_peer = Some(compact(name, 40));
                            choice = Some((session.id.clone(), Some(Access::Camera)));
                        }
                        if ui
                            .add_enabled(
                                self.camera_enumeration.is_none(),
                                egui::Button::new("刷新设备"),
                            )
                            .clicked()
                        {
                            self.camera_scanned = false;
                        }
                        if self.camera_scanned && self.camera_devices.is_empty() {
                            ui.label("未检测到摄像头，请检查设备及 Windows 权限。");
                        }
                    }
                    if !session.camera && ui.button("仅观看").clicked() {
                        choice = Some((session.id.clone(), Some(Access::View)));
                    }
                    if !session.camera && ui.button("允许键鼠").clicked() {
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
                if access != Access::Camera && self.kind_busy(false) {
                    if let Some(stop) = &self.stop {
                        stop.send_replace(true);
                    }
                    self.incoming_takeover = Some((backend.clone(), id, access));
                    self.message("正在结束旧桌面会话，随后接入新控制端。", false);
                } else {
                    self.connection(backend.clone(), Some(id), String::new(), Some(access));
                }
            } else {
                let backend = backend.clone();
                self.start(
                    async move {
                        backend
                            .change(Request::Decide {
                                id,
                                accept: false,
                                h264: false,
                            })
                            .await?;
                        Ok("已拒绝请求。".into())
                    },
                    "正在拒绝…",
                );
            }
        }
    }

    /// 后台宿主共享摄像头时，提示条显示控制端名称。
    fn background_camera_peer(&self) -> String {
        let id = self.background_state.camera_viewer.as_str();
        self.snapshot
            .devices
            .iter()
            .find(|device| device.id == id)
            .map_or_else(|| compact(id, 8), |device| compact(&device.name, 40))
    }

    /// 本机停止入口：界面只写停止请求，采集与连接由后台宿主结束。
    fn stop_background_camera(&mut self) {
        if self.camera_stop_action.is_some() {
            return;
        }
        self.camera_stop_action = Some(self.runtime.spawn(async {
            tokio::task::spawn_blocking(background::stop_camera).await??;
            Ok("已停止后台摄像头共享。".into())
        }));
    }

    fn confirm_trust(&mut self, ctx: &egui::Context) {
        if let (Some((device, name)), Some(backend)) = (self.trust.clone(), self.backend.clone()) {
            let modal = egui::Modal::new(egui::Id::new("confirm_device_trust"))
                .frame(design::modal_frame(24))
                .backdrop_color(design::backdrop(1.0))
                .show(ctx, |ui| {
                    ui.set_width(350.0);
                    ui.heading("确认无人值守授权");
                    ui.add_space(8.0);
                    ui.label(format!(
                        "允许 {} 在无人值守时操作本机桌面和查看摄像头？",
                        compact(&name, 27)
                    ));
                    ui.label(
                        "摄像头在无人值守时由 Windows 后台服务共享，无需对方确认；主界面会显示使用提示和本机停止入口，麦克风仍需单独同意。",
                    );
                    ui.horizontal(|ui| {
                        if ui
                            .add_enabled(self.activity.is_none(), primary("授权桌面和摄像头"))
                            .clicked()
                        {
                            self.trust = None;
                            self.start(
                                async move {
                                    let grant: Value = backend
                                        .call(Request::Trust {
                                            device,
                                            enabled: true,
                                            camera: true,
                                        })
                                        .await?;
                                    ensure!(
                                        grant["camera"] == true,
                                        "服务器仅支持桌面授权，请先更新服务器。"
                                    );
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
            if modal.should_close() {
                self.trust = None;
            }
        }
    }
}

impl Drop for Desktop {
    fn drop(&mut self) {
        self.stop_all();
        // Signal both recorders before either worker is joined during field drop.
        // Otherwise the second stream can time out while the first drains.
        if let Some(viewer) = &mut self.viewer {
            viewer.prepare_shutdown();
        }
        if let Some(camera) = &mut self.camera_viewer {
            camera.prepare_shutdown();
        }
    }
}

impl eframe::App for Desktop {
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        if raw.viewport_id != egui::ViewportId::ROOT {
            return;
        }
        let focus = ctx.memory(|m| m.focused());
        let account_field = self.account_form.is_some()
            && ["account_email", "account_password", "account_verification"]
                .iter()
                .any(|name| focus == Some(egui::Id::new(("snowrc_account_input", *name))));
        let change_field = self.password_change.is_some()
            && ["forced_new_password", "forced_confirm_password"]
                .iter()
                .any(|name| focus == Some(egui::Id::new(*name)));
        let key = egui::Id::new("snowrc_ime_composing_field");
        if !account_field && !change_field || !raw.focused {
            ctx.data_mut(|data| data.remove::<egui::Id>(key));
            return;
        }
        use egui::{Event, ImeEvent};
        let mut composing = ctx.data(|data| data.get_temp::<egui::Id>(key)) == focus;
        let candidate_keys = composing
            || raw.events.iter().any(|event| {
                matches!(
                    event,
                    Event::Ime(ImeEvent::Enabled | ImeEvent::Preedit(_) | ImeEvent::Commit(_))
                )
            });
        if !candidate_keys {
            return;
        }
        let mut events = Vec::with_capacity(raw.events.len() + 1);
        for event in raw.events.drain(..) {
            match &event {
                Event::Ime(ImeEvent::Enabled | ImeEvent::Preedit(_)) => composing = true,
                Event::Ime(ImeEvent::Disabled) => composing = false,
                Event::Ime(ImeEvent::Commit(_)) => {
                    // Some Windows IMEs commit directly, or end composition just
                    // before committing. Anchor egui's replacement at the current selection.
                    events.push(Event::Ime(ImeEvent::Enabled));
                    composing = false;
                }
                Event::Key {
                    key: egui::Key::Enter | egui::Key::Escape,
                    ..
                } => continue,
                _ => {}
            }
            events.push(event);
        }
        raw.events = events;
        ctx.data_mut(|data| {
            if let Some(focus) = focus.filter(|_| composing) {
                data.insert_temp(key, focus);
            } else {
                data.remove::<egui::Id>(key);
            }
        });
    }

    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        self.tick_tray(ctx);
        self.poll_service_setup();
        if let Some(result) = Self::collect(&self.runtime, &mut self.startup_change) {
            let error = result.is_err();
            if !error {
                self.startup_issue = None;
            }
            self.startup_enabled = windows_service::enabled();
            self.unattended = self
                .backend
                .as_ref()
                .and_then(|b| b.credentials.as_ref())
                .is_some_and(|c| background::enabled_for(&self.server, &c.device));
            self.message(
                match result {
                    Ok(true) => "开机自启已开启：仅启动后台服务，不打开主界面。".into(),
                    Ok(false) => "开机自启和无人值守已关闭。".into(),
                    Err(error) => format!("无法设置开机自启：{error}"),
                },
                error,
            );
        }
        if let Some(result) = Self::collect(&self.runtime, &mut self.background_change) {
            match result {
                Ok(enabled) => {
                    self.unattended = enabled;
                    if !enabled && let Some(backend) = self.backend.clone() {
                        self.runtime.spawn(async move {
                            let _ = backend
                                .change(Request::Pending {
                                    ready: Some(snow_rc::protocol::Receiver::Disabled),
                                })
                                .await;
                        });
                    }
                    if enabled {
                        self.startup_issue = None;
                    }
                    self.startup_enabled = windows_service::enabled();
                    self.next_background_state = Instant::now();
                    self.message(
                        if enabled {
                            "无人值守已开启，关闭主界面后后台继续运行。"
                        } else {
                            "无人值守已关闭，后台远控已停止。"
                        },
                        false,
                    );
                }
                Err(error) => {
                    self.startup_enabled = windows_service::enabled();
                    self.unattended = self
                        .backend
                        .as_ref()
                        .and_then(|b| b.credentials.as_ref())
                        .is_some_and(|c| background::enabled_for(&self.server, &c.device));
                    self.message(format!("无法设置无人值守：{error}"), true);
                }
            }
        }
        if let Some(result) = Self::collect(&self.runtime, &mut self.camera_stop_action) {
            self.next_background_state = Instant::now();
            match result {
                Ok(message) => self.message(message, false),
                Err(error) => self.message(format!("无法停止摄像头共享：{error:#}"), true),
            }
        }
        if Instant::now() >= self.next_background_state {
            self.background_state = background::state();
            if self.page == Page::Settings {
                let (label, stable) = windows_service::display_status();
                self.service_stable = stable;
                self.service_status = format!("Windows 服务 · {label}");
                if stable && self.transition_timeout {
                    if windows_service::initialized() && windows_service::running() {
                        self.transition_timeout = false;
                        self.startup_issue = None;
                    } else {
                        self.startup_issue = Some("服务已结束状态切换，可以重试初始化。".into());
                    }
                }
                self.startup_enabled = windows_service::enabled();
            }
            self.next_background_state = Instant::now() + Duration::from_secs(2);
        }
        let policy = self.network_policy.borrow().preferences();
        if policy != self.network_saved && policy.valid() {
            let saved = (|| -> Result<()> {
                let folder = data_folder()?;
                fs::create_dir_all(&folder)?;
                fs::write(
                    folder.join("network-performance.json"),
                    serde_json::to_vec(&policy)?,
                )?;
                Ok(())
            })();
            self.network_saved = policy;
            if let Err(error) = saved {
                self.message(format!("无法保存网络偏好：{error}"), true);
            }
        }
        if let Some(result) = Self::collect(&self.runtime, &mut self.recording_picker) {
            match result {
                Ok(Some(path)) => self.recording_draft = path.to_string_lossy().into_owned(),
                Ok(None) => {}
                Err(error) => self.message(format!("无法选择录像目录：{error:#}"), true),
            }
        }
        if let Some(result) = Self::collect(&self.runtime, &mut self.recording_save) {
            match result {
                Ok(path) => {
                    self.recording_directory = path;
                    self.message("录像目录已保存，下一段录像生效。", false);
                }
                Err(error) => self.message(format!("无法保存录像目录：{error:#}"), true),
            }
        }
        if let Some(result) = Self::collect(&self.runtime, &mut self.camera_enumeration) {
            self.camera_scanned = true;
            match result {
                Ok(devices) => {
                    self.camera_devices = devices;
                    self.camera_selected = 0;
                }
                Err(error) => {
                    self.camera_devices.clear();
                    self.message(format!("摄像头枚举失败：{error}"), true);
                }
            }
        }
        self.tick_account(ctx);
        self.service.tick(&self.runtime, &self.server);
        if let Some(tray) = &self.tray {
            tray.update(self.unattended, self.service.state);
        }
        ctx.request_repaint_after(self.service.wake_after());
        ctx.style_mut(|style| style.animation_time = if self.reduce_motion { 0.0 } else { 0.15 });
        if let Some(result) = Self::collect(&self.runtime, &mut self.update_check) {
            let cli_update = self.cli_update_after_check.take();
            self.update_notice = match result {
                Ok(Some(available)) => {
                    let version = available.version.clone();
                    self.available_update = Some(available);
                    self.update_version = Some(version.clone());
                    if let Some(download_only) = cli_update {
                        self.cli_download_only = download_only;
                        self.update_download = Some(self.runtime.spawn(updater::download(
                            self.available_update.clone().unwrap(), self.update_progress.clone())));
                    }
                    format!("发现新版本 {version}。")
                }
                Ok(None) => "没有更新的正式版本。".into(),
                Err(error) if error.is::<update_feed::ManualUpgradeRequired>() => {
                    self.available_update = None;
                    self.update_version = None;
                    self.prepared_update = None;
                    "请去官网下载完整版（安装版或完整 ZIP）。".into()
                },
                Err(_) => "暂时无法获取更新信息，请稍后重试。".into(),
            };
        }
        if let Some(result) = Self::collect(&self.runtime, &mut self.update_download) {
            match result {
                Ok(prepared) => {
                    self.prepared_update = Some(prepared);
                    self.update_notice = "下载完成，SHA256 校验通过。".into();
                    if !self.cli_download_only { self.start_update_install(); }
                }
                Err(error) => self.update_notice = format!("{error}；可重新下载。"),
            }
        }
        if let Some(result) = Self::collect(&self.runtime, &mut self.update_install) {
            match result {
                Ok(()) => self.quit(ctx),
                Err(error) => {
                    update_resume::clear();
                    self.update_notice = format!("自动更新未完成：{error:#}；可重试安装。");
                    self.message(self.update_notice.clone(), true);
                }
            }
        }
        if let Some(result) = Self::collect(&self.runtime, &mut self.auth) {
            match result {
                Ok(Some((email, backend))) => {
                    if let Some(task) = self.refresh.take() {
                        task.abort();
                    }
                    if !email.is_empty() {
                        self.cancel_qq();
                        if let Some(task) = self.issuing.take() {
                            task.abort();
                        }
                        self.guest_action = None;
                        self.changing_verification = None;
                        if self.guest
                            && let Some(previous) = self.backend.clone()
                        {
                            self.runtime.spawn(async move {
                                let _ = previous.change(Request::CancelCode).await;
                            });
                        }
                        self.snapshot = Snapshot::default();
                        self.receive = true;
                        self.issued_code = None;
                        self.remote_code.clear();
                        self.remote_verification.clear();
                        self.show_code = false;
                        self.show_password = false;
                        self.details_device = None;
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
                    if !self.guest {
                        let device = &self
                            .backend
                            .as_ref()
                            .unwrap()
                            .credentials
                            .as_ref()
                            .unwrap()
                            .device;
                        self.unattended = background::enabled_for(&self.server, device);
                        self.restore_background_if_ready();
                    }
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
                    if let Some(backend) = self.backend.clone() {
                        for (id, camera, view_only) in std::mem::take(&mut self.resume_outgoing) {
                            self.outgoing_camera = camera;
                            self.connection_mode(
                                backend.clone(),
                                None,
                                format!("resume:{id}"),
                                None,
                                view_only,
                            );
                        }
                    }
                    if self.guest
                        && let Some(action) = self.guest_action.take()
                    {
                        self.guest_action(action);
                    } else if !self.guest {
                        self.refresh_invitation();
                    }
                }
                Ok(None) => {
                    self.account_form = Some(AccountForm::Login);
                    self.message("注册成功，请重新输入密码登录。", false);
                }
                Err(error) => {
                    if let Some(required) = error.downcast_ref::<account_password::Required>() {
                        self.password_change = Some(account_password::Form::new(required));
                        self.account_form = None;
                        self.cancel_qq();
                        self.password.clear();
                    }
                    let preview = if self.outgoing_camera {
                        &mut self.camera_viewer
                    } else {
                        &mut self.viewer
                    };
                    if matches!(&self.guest_action, Some(GuestAction::Connect(_)))
                        && let Some(viewer) = preview
                    {
                        viewer.finish(&Err(anyhow!("{error:#}")));
                    }
                    self.guest_action = None;
                    self.message(error.to_string(), true);
                }
            }
        }
        if self
            .issued_code
            .as_ref()
            .is_some_and(|(_, until)| Instant::now() >= *until)
            && self.issuing.is_none()
            && self.auth.is_none()
            && self.actions.is_none()
        {
            self.issued_code = None;
            self.refresh_invitation();
        }
        if let Some(result) = Self::collect(&self.runtime, &mut self.issuing) {
            let change = self.changing_verification.take();
            match result {
                Ok(code)
                    if (1..=300).contains(&code.valid_for)
                        && code.code.len() == 20
                        && code.code.bytes().all(|b| b.is_ascii_hexdigit()) =>
                {
                    self.issued_code = Some((
                        code.code,
                        Instant::now() + Duration::from_secs(code.valid_for),
                    ));
                    self.receive = true;
                    self.next_refresh = Instant::now();
                    if let Some(task) = self.refresh.take() {
                        task.abort();
                    }
                    if let Some(value) = change {
                        self.fixed_verification = value;
                        self.verification_draft.clear();
                        match verification::save(&self.server, self.fixed_verification.as_deref()) {
                            Ok(()) => self.message("验证码设置已保存，旧邀请已失效。", false),
                            Err(_) => {
                                self.message("本次邀请已更新，但验证码设置未能保存到本机。", true)
                            }
                        }
                    } else {
                        self.message("协助邀请已生成，连接前需本机确认。", false);
                    }
                }
                Ok(_) => self.message("服务器返回了无效的协助码。", true),
                Err(error) => self.message(error.to_string(), true),
            }
        }
        if let Some(result) = Self::collect(&self.runtime, &mut self.activity) {
            if let Some(viewer) = &mut self.viewer
                && viewer.is_active()
            {
                viewer.finish(&result);
            }
            self.stop = None;
            self.next_refresh = Instant::now();
            match result {
                Ok(status) => {
                    if status != "连接已停止。"
                        && let Some(entry) = self.pending_recent.take()
                    {
                        self.recent.retain(|r| {
                            !(r.device == entry.device
                                && r.email == entry.email
                                && r.origin == entry.origin)
                        });
                        self.recent.insert(0, entry);
                        self.recent.truncate(10);
                        if let Err(error) = save_recent(&self.recent) {
                            self.message(format!("无法保存连接历史：{error}"), true);
                        }
                    }
                    self.message(status, false);
                }
                Err(error) => self.message(error.to_string(), true),
            }
        }
        if let Some(result) = Self::collect(&self.runtime, &mut self.actions) {
            match result {
                Ok(message) => self.message(message, false),
                Err(error) => self.message(error.to_string(), true),
            }
        }
        if let Some(result) = Self::collect(&self.runtime, &mut self.camera_activity) {
            if let Some(viewer) = &mut self.camera_viewer
                && viewer.is_active()
            {
                viewer.finish(&result);
            }
            self.camera_stop = None;
            self.authorized_camera_peer = None;
            self.microphone = None;
            self.next_refresh = Instant::now();
            match result {
                Ok(status) => {
                    if status != "连接已停止。"
                        && let Some(entry) = self.camera_pending_recent.take()
                    {
                        self.recent.retain(|r| {
                            !(r.device == entry.device
                                && r.email == entry.email
                                && r.origin == entry.origin)
                        });
                        self.recent.insert(0, entry);
                        self.recent.truncate(10);
                        let _ = save_recent(&self.recent);
                    }
                    self.message(status, false);
                }
                Err(error) => self.message(error.to_string(), true),
            }
        }
        if !self.kind_busy(false)
            && let Some((backend, id, access)) = self.incoming_takeover.take()
        {
            self.connection(backend, Some(id), String::new(), Some(access));
        }
        if let Some(result) = Self::collect(&self.runtime, &mut self.refresh) {
            match result {
                Ok(snapshot) => {
                    if self.receive
                        && let Some(tray) = &self.tray
                        && tray.hidden()
                        && snapshot.pending.iter().any(|s| {
                            // 无人值守摄像头不再拉起主界面：只有邀请请求需要
                            // 人在场确认。
                            !s.unattended
                                && (!s.camera || s.invitation)
                                && !self.snapshot.pending.iter().any(|old| old.id == s.id)
                        })
                    {
                        tray.show();
                        self.open_page(Page::Assist);
                    }
                    if snapshot.pending.iter().any(|s| {
                        s.invitation
                            && !self
                                .snapshot
                                .pending
                                .iter()
                                .any(|previous| previous.id == s.id)
                    }) {
                        self.issued_code = None;
                        self.refresh_invitation();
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
            // 无人值守的摄像头就绪心跳与自动确认在后台宿主里，界面只收邀请。
            let receive = self.receive;
            self.next_refresh = Instant::now() + Duration::from_secs(2);
            self.refresh = Some(self.runtime.spawn(async move {
                let devices = backend.call(Request::Devices).await?;
                let pending = if receive {
                    backend.call(Request::Pending { ready: None }).await?
                } else {
                    Vec::new()
                };
                Ok(Snapshot { devices, pending })
            }));
        }
        self.navigation(ctx);
        self.topbar(ctx);
        self.reference_notice(ctx);
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(BACKGROUND).inner_margin(0))
            .show(ctx, |ui| {
                if self.transition_page != self.page {
                    self.transition_page = self.page;
                    self.page_started = Instant::now();
                }
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        // Keep padding inside the scrolling content, so the bar belongs
                        // to the full workspace instead of the inset text column.
                        egui::Frame::new()
                            .inner_margin(egui::Margin {
                                left: 74,
                                right: 74,
                                top: 56,
                                bottom: 16,
                            })
                            .show(ui, |ui| {
                                let progress =
                                    design::entrance(ctx, self.page_started, self.reduce_motion);
                                ui.multiply_opacity(0.5 + progress * 0.5);
                                ui.add_space(8.0 * (1.0 - progress));
                                if let Some(backend) = self.backend.clone() {
                                    self.incoming(ui, &backend);
                                }
                                if self.page == Page::Settings {
                                    self.settings(ui);
                                } else if let Some(backend) =
                                    self.backend.clone().filter(|_| !self.guest)
                                {
                                    match self.page {
                                        Page::Assist => self.assist(ui, &backend),
                                        Page::Devices => self.devices(ui, &backend),
                                        Page::Settings => unreachable!(),
                                    }
                                } else if self.page == Page::Assist {
                                    self.guest_assist(ui);
                                } else {
                                    self.reference_devices(ui, None);
                                }
                            });
                    });
            });
        if let Some(viewer) = &mut self.viewer {
            viewer.set_recording_directory(self.recording_directory.clone());
            viewer.show_window(ctx);
        }
        if let Some(viewer) = &mut self.camera_viewer {
            viewer.set_recording_directory(self.recording_directory.clone());
            viewer.show_window(ctx);
        }
        let preview = if self.outgoing_camera {
            self.camera_viewer.as_ref()
        } else {
            self.viewer.as_ref()
        };
        if matches!(&self.guest_action, Some(GuestAction::Connect(_)))
            && preview.is_some_and(|viewer| viewer.stop_requested() || viewer.is_closed())
        {
            self.guest_action = None;
            if let Some(task) = self.auth.take() {
                task.abort();
            }
            let preview = if self.outgoing_camera {
                &mut self.camera_viewer
            } else {
                &mut self.viewer
            };
            if let Some(viewer) = preview
                && viewer.is_active()
            {
                viewer.finish(&Ok("连接已停止。".into()));
            }
        }
        if self
            .viewer
            .as_ref()
            .is_some_and(|viewer| viewer.is_closed())
        {
            self.viewer = None;
            self.network_policy
                .send_modify(|p| *p = p.focus(false, false));
        }
        if self.camera_viewer.as_ref().is_some_and(|v| v.is_closed()) {
            self.camera_viewer = None;
            self.network_policy
                .send_modify(|p| *p = p.focus(true, false));
        }
        if self.close_prompt.is_some() {
            self.close_dialog(ctx);
        } else {
            self.confirm_trust(ctx);
            self.microphone_permission(ctx);
            self.login_modal(ctx);
            self.password_change_modal(ctx);
        }
        // Network jobs are polled promptly; a disconnected idle window has no timer.
        let interval = if self.camera_viewer.as_ref().is_some_and(|v| v.is_active())
            || self
                .viewer
                .as_ref()
                .is_some_and(|viewer| viewer.is_active())
        {
            Some(Duration::from_millis(8))
        } else if self.auth.is_some()
            || self.issuing.is_some()
            || self.activity.is_some()
            || self.actions.is_some()
            || self.camera_activity.is_some()
            || self.update_check.is_some()
            || self.update_download.is_some()
            || self.update_install.is_some()
            || self.refresh.is_some()
            || self.camera_enumeration.is_some()
            || self.recording_picker.is_some()
            || self.recording_save.is_some()
            || self.password_update.is_some()
            || self.startup_init.is_some()
            || self.background_change.is_some()
            || self.startup_change.is_some()
        {
            Some(Duration::from_millis(80))
        } else if self.backend.is_some() || self.issued_code.is_some() {
            Some(Duration::from_secs(1))
        } else {
            None
        };
        if let Some(interval) = interval {
            ctx.request_repaint_after(interval);
        }
    }
}

pub(super) fn configure_context(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    if let Some(root) = std::env::var_os("WINDIR") {
        let folder = PathBuf::from(root).join("Fonts");
        for (key, filename, family) in [
            ("windows-ui", "segoeui.ttf", egui::FontFamily::Proportional),
            ("windows-cjk", "msyh.ttc", egui::FontFamily::Proportional),
            (
                "windows-semibold",
                "seguisb.ttf",
                egui::FontFamily::Name("snowrc-semibold".into()),
            ),
            (
                "windows-cjk-semibold",
                "msyhbd.ttc",
                egui::FontFamily::Name("snowrc-semibold".into()),
            ),
        ] {
            if let Ok(bytes) = fs::read(folder.join(filename)) {
                fonts
                    .font_data
                    .insert(key.into(), Arc::new(egui::FontData::from_owned(bytes)));
                fonts.families.entry(family).or_default().push(key.into());
            }
        }
        for family in [
            egui::FontFamily::Proportional,
            egui::FontFamily::Name("snowrc-semibold".into()),
        ] {
            if let Some(names) = fonts.families.get_mut(&family) {
                names.sort_by_key(|name| !name.starts_with("windows"));
            }
        }
    }
    let fallback = fonts.families[&egui::FontFamily::Proportional].clone();
    fonts
        .families
        .entry(egui::FontFamily::Name("snowrc-semibold".into()))
        .or_default()
        .extend(fallback);
    ctx.set_fonts(fonts);
    design::setup(ctx);
}

pub fn run(runtime: tokio::runtime::Handle) -> Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_icon(branding::window_icon())
            .with_decorations(false)
            .with_inner_size([1152.0, 768.0])
            .with_min_inner_size([980.0, 680.0]),
        ..Default::default()
    };
    eframe::run_native(
        "SnowRC",
        options,
        Box::new(move |context| {
            branding::set_taskbar_icon(context);
            configure_context(&context.egui_ctx);
            let mut desktop = Desktop::new(runtime);
            match cli_control::Server::new(context.egui_ctx.clone()) {
                Ok(server) => desktop.cli = Some(server),
                Err(error) => crate::diagnostics::error("cli_control", None, &error),
            }
            desktop.begin_service_setup();
            match tray::Tray::attach(context) {
                Ok(tray) => desktop.tray = Some(tray),
                Err(error) => desktop.message(format!("无法创建通知区域图标：{error}"), true),
            }
            Ok(Box::new(desktop))
        }),
    )
    .map_err(|error| anyhow!("{error}"))
}

#[cfg(test)]
mod developer_tests {
    use super::*;

    #[test]
    fn switching_from_guest_to_account_advertises_an_attended_invitation() {
        use axum::{Json, Router, http::StatusCode, routing::post};
        use eframe::App;
        use serde_json::{Value, json};

        let runtime = tokio::runtime::Runtime::new().unwrap();
        let (requests, received) = std::sync::mpsc::channel();
        let guest = post(|Json(request): Json<Value>| async move {
            Json(match request["op"].as_str().unwrap() {
                "guest" => json!({"device":"guest-device","token":"guest-test"}),
                "create_invitation" => json!({"code":"ABCDEF1234567890ABCD","valid_for":300}),
                "devices" | "pending" => json!([]),
                "cancel_code" => json!({}),
                other => panic!("unexpected guest operation: {other}"),
            })
        });
        let account = post(move |Json(request): Json<Value>| {
            let op = request["op"].as_str().unwrap().to_owned();
            requests.send(op.clone()).unwrap();
            async move {
                if op == "create_invitation" {
                    let value = request["verification"].as_str().unwrap_or("12345678");
                    (
                        StatusCode::OK,
                        Json(json!({"code":format!("123456ABCDEF{value}"),"valid_for":300})),
                    )
                } else if op == "pending" {
                    (StatusCode::OK, Json(json!([])))
                } else if op == "devices" {
                    (
                        StatusCode::OK,
                        Json(json!([{"id":"own-device","name":"Test","online":true}])),
                    )
                } else {
                    (
                        StatusCode::FORBIDDEN,
                        Json(json!({"error":"device or session not authorized"})),
                    )
                }
            }
        });
        let router = Router::new()
            .route("/v1/guest", guest)
            .route("/v1/auth/client", account);
        let listener = runtime
            .block_on(tokio::net::TcpListener::bind(("127.0.0.1", 0)))
            .unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        runtime.spawn(async move { axum::serve(listener, router).await.unwrap() });
        let ctx = egui::Context::default();
        configure_context(&ctx);
        let mut frame = eframe::Frame::_new_kittest();
        let mut app = Desktop::new(runtime.handle().clone());
        app.server = origin.clone();
        let mut render_until = |app: &mut Desktop, ready: fn(&Desktop) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !ready(app) {
                assert!(Instant::now() < deadline, "{}", app.status);
                let _ = ctx.run(Default::default(), |ctx| app.update(ctx, &mut frame));
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        app.guest_action(GuestAction::Generate);
        render_until(&mut app, |app| app.issued_code.is_some());
        assert!(app.guest && app.receive);

        let credentials = Credentials {
            device: "own-device".into(),
            token: "account-test".into(),
        };
        let backend = Arc::new(client(&origin, Some(credentials), None).unwrap());
        app.auth =
            Some(runtime.spawn(async move { Ok(Some(("user@example.test".into(), backend))) }));
        render_until(&mut app, |app| {
            !app.guest && app.issuing.is_none() && !app.snapshot.devices.is_empty()
        });
        let requests: Vec<_> = received.try_iter().collect();
        assert!(
            requests.iter().any(|op| op == "create_invitation")
                && requests.iter().any(|op| op == "pending")
        );
        assert!(
            requests
                .iter()
                .all(|op| matches!(op.as_str(), "create_invitation" | "devices" | "pending"))
        );
        assert_eq!(app.issued_code.as_ref().unwrap().0, "123456ABCDEF12345678");
        assert!(app.receive && !app.error);
        app.refresh = Some(runtime.spawn(async {
            Ok(Snapshot {
                devices: vec![],
                pending: vec![Session {
                    resume_control: None,
                    h264: false,
                    id: "consumed-invitation".into(),
                    caller: "guest-peer".into(),
                    target: "own-device".into(),
                    unattended: false,
                    camera: false,
                    invitation: true,
                    status: Status::Pending,
                    offer: None,
                    answer: None,
                }],
            })
        }));
        render_until(&mut app, |app| {
            app.snapshot
                .pending
                .iter()
                .any(|s| s.id == "consumed-invitation")
                && app.issued_code.is_some()
                && app.issuing.is_none()
        });
        assert!(
            received.try_iter().any(|op| op == "create_invitation"),
            "consuming an invitation must automatically issue the next one"
        );
        let backend = app.backend.clone().unwrap();
        app.issue_invitation(backend.clone(), Some(Some("FACE2026".into())));
        render_until(&mut app, |app| app.issuing.is_none());
        assert_eq!(app.issued_code.as_ref().unwrap().0, "123456ABCDEFFACE2026");
        assert_eq!(
            verification::load(&origin).unwrap().as_deref(),
            Some("FACE2026")
        );
        app.issue_invitation(backend, Some(None));
        render_until(&mut app, |app| app.issuing.is_none());
        assert!(verification::load(&origin).unwrap().is_none());

        let denied = runtime
            .block_on(app.backend.as_ref().unwrap().session("test-session"))
            .err()
            .unwrap();
        assert_eq!(
            denied.to_string(),
            "无法访问此会话。请关闭连接窗口并重新发起连接。（403）"
        );
    }

    #[test]
    fn validate_identifier_for_current_login_mode() {
        let id = "c735c221-0713-4546-a9f5-dc50da531ede";
        assert_eq!(account_target(&id.to_uppercase(), "").unwrap(), id);
        assert!(account_target(id, "12345678").is_err());
        assert!(account_target("1234 ABCD 5678", "9ABCDEF0").is_err());
        assert!(account_target("invalid", "").is_err());
        assert!(
            join_identifier(id, "")
                .unwrap_err()
                .to_string()
                .contains("登录同一账号")
        );
    }
    #[test]
    fn initialization_failure_leaves_the_window_usable_and_waits_for_retry() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mut app = Desktop::new(runtime.handle().clone());
        app.unattended = true;
        let (sender, receiver) = std::sync::mpsc::channel();
        app.startup_init = Some(receiver);
        app.restore_background_if_ready();
        assert!(app.background_change.is_none());
        app.poll_service_setup();
        assert!(app.startup_init.is_some());
        sender
            .send(Err(anyhow!("已取消 Windows 管理员授权。")))
            .unwrap();
        app.poll_service_setup();
        assert!(app.startup_init.is_none());
        assert_eq!(
            app.startup_issue.as_deref(),
            Some("已取消 Windows 管理员授权。")
        );
        app.restore_background_if_ready();
        assert!(app.background_change.is_none());
        app.open_page(Page::Settings);
        assert!(app.page == Page::Settings && !app.quitting);
        let ctx = egui::Context::default();
        configure_context(&ctx);
        let output = ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(800.0, 1400.0),
                )),
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| app.reference_settings(ui));
            },
        );
        for label in ["已取消 Windows 管理员授权。", "重试初始化"] {
            assert!(
                output.shapes.iter().any(|shape| matches!(&shape.shape,
                egui::Shape::Text(text) if text.galley.job.text == label)),
                "missing {label}"
            );
        }

        app.unattended = false;
        let (sender, receiver) = std::sync::mpsc::channel();
        app.startup_init = Some(receiver);
        sender.send(Ok(())).unwrap();
        app.poll_service_setup();
        assert!(app.startup_issue.is_none() && app.startup_init.is_none());
    }

    #[test]
    fn parallel_connections_have_separate_stops_and_actions_do_not_replace_them() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mut app = Desktop::new(runtime.handle().clone());
        let (stop, mut desktop_stopped) = watch::channel(false);
        let (camera_stop, mut camera_stopped) = watch::channel(false);
        app.stop = Some(stop.clone());
        app.camera_stop = Some(camera_stop.clone());
        app.activity = Some(runtime.spawn(async move {
            let _ = desktop_stopped.wait_for(|v| *v).await;
            Ok("desktop ended".into())
        }));
        app.camera_activity = Some(runtime.spawn(async move {
            let _ = camera_stopped.wait_for(|v| *v).await;
            Ok("camera ended".into())
        }));
        let desktop_id = app.activity.as_ref().unwrap().id();
        let camera_id = app.camera_activity.as_ref().unwrap().id();
        app.start(async { Ok("request declined".into()) }, "test action");
        assert_eq!(app.activity.as_ref().unwrap().id(), desktop_id);
        assert_eq!(app.camera_activity.as_ref().unwrap().id(), camera_id);
        stop.send_replace(true);
        assert!(!*camera_stop.borrow());
        assert!(app.kind_busy(false) && app.kind_busy(true));
        app.stop_all();
        assert!(*camera_stop.borrow());
    }

    #[test]
    fn pasted_invitation_extracts_both_fields_and_ignores_download_url() {
        let invitation = "我的识别码：BFD8 D804 862A\r\n临时验证码：a1b2c3d4\r\n使用 SnowRC 即可对我发起远程协助，无需登录账号。\r\n验证码剩余有效时间：03:15\r\nSnowRC 下载地址：https://github.com/xiaogouyo/Snow_RC/releases/latest";
        let (id, secret) = pasted_assistance(invitation).unwrap();
        assert_eq!(
            join_identifier(&id, &secret).unwrap(),
            "BFD8D804862AA1B2C3D4"
        );
        assert_eq!(
            pasted_assistance("bfd8-d804-862a-a1b2-c3d4"),
            Some((id, secret))
        );
    }

    #[test]
    fn pasted_invitation_rejects_ambiguous_or_malformed_values() {
        for value in [
            "https://example.test/BFD8D804862AA1B2C3D4",
            "我的识别码：BFD8D804862A\n验证码：bad",
            "我的识别码：BFD8D804862A\n识别码：000000000000\n验证码：A1B2C3D4",
            "验证码：A1B2C3D4",
            "我的识别码：éééééé",
        ] {
            assert!(pasted_assistance(value).is_none(), "{value}");
        }
        let id = "6d652f11-a72c-41d5-94c8-7eb83e174624";
        assert_eq!(
            pasted_assistance(&format!(
                "我的识别码:{id}\n使用 SnowRC 登录同一账号，即可协助。"
            )),
            Some((id.into(), String::new()))
        );
    }

    #[test]
    fn split_assistance_input_preserves_full_code_compatibility() {
        assert_eq!(
            join_identifier("1234 ABCD 5678", "9abcdef0").unwrap(),
            "1234ABCD56789ABCDEF0"
        );
        assert_eq!(
            join_identifier("1234-ABCD-5678-9ABC-DEF0", "").unwrap(),
            "1234ABCD56789ABCDEF0"
        );
        assert!(join_identifier("1234ABCD5678", "").is_err());
        assert!(join_identifier("1234ABCD5678", "9ABCDEG0").is_err());
        assert!(join_identifier("éééééééééé", "").is_err());
    }

    #[test]
    fn update_check_selects_only_newer_stable_versions_numerically() {
        let release = |tag: &str, draft, prerelease| GithubRelease {
            tag_name: tag.into(),
            draft,
            prerelease,
            assets: Vec::new(),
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
    fn developer_settings_unlock_on_eighth_consecutive_tap() {
        let mut lock = DeveloperUnlock::default();
        let start = Instant::now();
        for step in 0..7 {
            assert!(!lock.tap(start + Duration::from_millis(step * 100)));
        }
        assert!(!lock.unlocked);
        assert!(lock.tap(start + Duration::from_millis(700)));
        assert!(lock.unlocked);
        assert!(!lock.tap(start + Duration::from_secs(5)));
    }

    #[test]
    fn developer_tap_sequence_resets_after_pause() {
        let mut lock = DeveloperUnlock::default();
        let start = Instant::now();
        for _ in 0..7 {
            assert!(!lock.tap(start));
        }
        assert!(!lock.tap(start + DEVELOPER_TAP_TIMEOUT));
        assert_eq!(lock.taps, 1);
    }

    #[test]
    fn developer_toast_counts_expires_and_exit_requires_eight_fresh_taps() {
        let mut lock = DeveloperUnlock::default();
        let start = Instant::now();
        for step in 1..=8 {
            let now = start + Duration::from_millis(step * 100);
            lock.tap(now);
            let notice = lock.notice(now).unwrap();
            if step < 8 {
                assert!(notice.contains(&format!("{step}/8")));
                assert!(notice.contains(&format!("还需点击 {} 次", 8 - step)));
            } else { assert_eq!(notice, "已开启开发者模式"); }
        }
        assert!(lock.notice(start + Duration::from_secs(4)).is_none());
        lock.exit(start + Duration::from_secs(5));
        assert!(!lock.unlocked);
        assert_eq!(lock.taps, 0);
        assert!(lock.last_tap.is_none());
        assert_eq!(lock.notice(start + Duration::from_secs(5)), Some("已退出开发者模式"));
        for step in 1..=8 {
            assert_eq!(lock.tap(start + Duration::from_secs(6) + Duration::from_millis(step * 100)), step == 8);
        }
    }
}
