use super::remote::{self, Access};
use super::*;
use eframe::egui::{self, Color32, RichText};
use snow_rc::protocol::AssistanceCode;
use std::future::Future;

type Inbox<T> = tokio::task::JoinHandle<Result<T>>;
type DesktopLogin = (String, Arc<Backend>);

const DEFAULT_SERVER: &str = match option_env!("SNOWRC_BUILD_SERVER") {
    Some(server) => server,
    None => "http://127.0.0.1:8380",
};
const ACCENT: Color32 = Color32::from_rgb(51, 119, 237);
const INK: Color32 = Color32::from_rgb(38, 50, 70);
const MUTED: Color32 = Color32::from_rgb(92, 108, 132);
const LINE: Color32 = Color32::from_rgb(227, 234, 243);
const TINT: Color32 = Color32::from_rgb(234, 242, 255);
const BACKGROUND: Color32 = Color32::from_rgb(246, 248, 251);
const GOOD: Color32 = Color32::from_rgb(5, 123, 97);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Assist,
    Devices,
    Settings,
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
    runtime: tokio::runtime::Handle,
    server: String,
    email: String,
    password: String,
    name: String,
    code: String,
    draft: NetworkSettings,
    page: Page,
    target: Option<String>,
    guest: bool,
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
            .and_then(|folder| fs::read(folder.join("network.dpapi")).ok())
            .and_then(|bytes| dpapi(&bytes, false).ok())
            .and_then(|bytes| serde_json::from_slice::<NetworkSettings>(&bytes).ok());
        let server = saved_network.as_ref().map_or_else(
            || std::env::var("SNOWRC_SERVER").unwrap_or_else(|_| DEFAULT_SERVER.into()),
            |settings| settings.server.clone(),
        );
        let code = std::env::var("SNOWRC_ACCESS_CODE")
            .ok()
            .or_else(|| saved_network.map(|settings| settings.code))
            .or_else(saved_access_code)
            .unwrap_or_default();
        let mut desktop = Self {
            runtime,
            draft: NetworkSettings {
                server: server.clone(),
                code: code.clone(),
            },
            server,
            email: String::new(),
            password: String::new(),
            name: std::env::var("COMPUTERNAME").unwrap_or_else(|_| "Windows PC".into()),
            code,
            page: Page::Assist,
            target: None,
            guest: false,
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
            && path.is_file()
        {
            desktop.message("正在恢复设备登录…", false);
            desktop.auth = Some(desktop.runtime.spawn(async move {
                let saved: SavedDevice = serde_json::from_slice(&dpapi(&fs::read(path)?, false)?)?;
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
            "无法连接服务器。请检查网络，或到「设置 → 网络」核对服务器地址。".into()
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
            folder.join("network.dpapi"),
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

    fn enter_guest(&mut self) {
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

    fn guest_assist(&mut self, ui: &mut egui::Ui, backend: &Arc<Backend>) {
        Self::heading(
            ui,
            "免登录协助",
            "临时连接，无需注册。接收方必须在本机确认。",
        );
        let ready = self.activity.is_none() && self.issuing.is_none();
        card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new("01  /  接收协助")
                    .size(11.0)
                    .strong()
                    .color(ACCENT),
            );
            ui.heading("允许连接本设备");
            ui.label(
                RichText::new("将一次性协助码发给对方，收到请求后仍需在本机确认。").color(MUTED),
            );
            ui.add_space(8.0);
            let active = self
                .issued_code
                .as_ref()
                .filter(|(_, until)| *until > Instant::now());
            let code = active.map(|(code, _)| {
                code.as_bytes()
                    .chunks(4)
                    .map(|part| std::str::from_utf8(part).unwrap_or_default())
                    .collect::<Vec<_>>()
                    .join("-")
            });
            egui::Frame::new()
                .fill(TINT)
                .inner_margin(12)
                .corner_radius(8)
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            RichText::new(code.as_deref().unwrap_or("尚未生成协助码"))
                                .size(if code.is_some() { 23.0 } else { 15.0 })
                                .strong()
                                .color(INK),
                        );
                        if let Some((raw, until)) = active {
                            if ui.button("复制").clicked() {
                                ui.ctx().copy_text(raw.clone());
                            }
                            ui.label(
                                RichText::new(format!(
                                    "剩余 {} 秒",
                                    until.saturating_duration_since(Instant::now()).as_secs()
                                ))
                                .size(11.0)
                                .color(MUTED),
                            );
                        }
                    });
                });
            ui.add_space(7.0);
            if active.is_some() {
                if ui
                    .add_enabled(ready, egui::Button::new("取消接收"))
                    .clicked()
                {
                    let backend = backend.clone();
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
            } else if ui
                .add_enabled(
                    ready,
                    primary(if self.issuing.is_some() {
                        "正在生成…"
                    } else {
                        "生成协助码"
                    }),
                )
                .clicked()
            {
                let backend = backend.clone();
                self.issuing = Some(
                    self.runtime
                        .spawn(async move { backend.call(Request::IssueCode).await }),
                );
            }
        });
        ui.add_space(14.0);
        card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new("02  /  发起协助")
                    .size(11.0)
                    .strong()
                    .color(ACCENT),
            );
            ui.heading("远程连接设备");
            ui.add_space(5.0);
            ui.horizontal(|ui| {
                let input = ui.add(
                    egui::TextEdit::singleline(&mut self.remote_code)
                        .hint_text("粘贴对方的一次性协助码")
                        .margin(egui::Margin::symmetric(10, 8))
                        .desired_width((ui.available_width() - 120.0).max(120.0)),
                );
                let valid = ready && !self.remote_code.trim().is_empty();
                let clicked = ui.add_enabled(valid, primary("连接")).clicked();
                if valid
                    && (clicked
                        || (input.lost_focus()
                            && ui.input(|input| input.key_pressed(egui::Key::Enter))))
                {
                    let code = std::mem::take(&mut self.remote_code);
                    self.connection(backend.clone(), None, code, None);
                }
            });
            ui.label(
                RichText::new("远程桌面  ·  访客不保存设备，不支持无人值守")
                    .size(12.0)
                    .color(MUTED),
            );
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
            .exact_width(194.0)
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
                    ui.label(RichText::new("SnowLuma").size(21.0).strong().color(INK));
                });
                ui.add_space(29.0);
                ui.label(RichText::new("我的工作空间").size(11.0).color(MUTED));
                ui.add_space(6.0);
                for (page, label) in [(Page::Assist, "远程协助"), (Page::Devices, "我的设备")]
                {
                    let selected = self.page == page;
                    let text = RichText::new(label).color(if selected { ACCENT } else { MUTED });
                    if ui
                        .add_sized(
                            [ui.available_width(), 37.0],
                            egui::Button::new(text)
                                .fill(if selected { TINT } else { Color32::TRANSPARENT })
                                .stroke(egui::Stroke::NONE)
                                .corner_radius(8),
                        )
                        .clicked()
                    {
                        self.open_page(page);
                    }
                }
                ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
                    let identity = if self.guest {
                        "临时访客".into()
                    } else if self.backend.is_some() {
                        compact(&self.email, 19)
                    } else {
                        "未登录".into()
                    };
                    ui.label(RichText::new("Windows 桌面版").size(11.0).color(MUTED));
                    ui.label(RichText::new(identity).strong().color(INK));
                    ui.separator();
                    if ui.button("设置").clicked() {
                        self.open_page(Page::Settings);
                    }
                });
            });
    }

    fn topbar(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::top("workspace_header")
            .frame(
                egui::Frame::new()
                    .fill(Color32::WHITE)
                    .stroke(egui::Stroke::new(1.0_f32, LINE))
                    .inner_margin(egui::Margin::symmetric(28, 10)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    let page = if self.viewer.is_some() {
                        "远程桌面"
                    } else {
                        match self.page {
                            Page::Assist => "远程协助",
                            Page::Devices => "我的设备",
                            Page::Settings => "设置",
                        }
                    };
                    ui.label(
                        RichText::new(format!("工作空间  /  {page}"))
                            .color(MUTED)
                            .size(12.0),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.menu_button("菜单  ▾", |ui| {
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
                            ui.label(format!("SnowLuma · v{}", env!("CARGO_PKG_VERSION")));
                        });
                        ui.label(RichText::new("Windows 桌面版").size(11.0).color(MUTED));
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

    fn login(&mut self, ui: &mut egui::Ui) {
        Self::heading(
            ui,
            "远程协助",
            "无需登录即可临时协助，也可以登录管理自己的设备。",
        );
        if self.page == Page::Assist {
            card().show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.heading("临时协助");
                ui.label(RichText::new("用一次性协助码连接 · 接收方需在本机确认").color(MUTED));
                ui.add_space(6.0);
                if ui
                    .add_enabled(
                        self.auth.is_none() && !self.name.trim().is_empty(),
                        primary("免登录使用"),
                    )
                    .clicked()
                {
                    self.enter_guest();
                }
            });
            ui.add_space(14.0);
        }
        card().show(ui, |ui| {
            ui.set_width(ui.available_width().min(410.0));
            ui.heading("账号登录");
            ui.add_space(10.0);
            for (label, value, secret) in [
                ("邮箱", &mut self.email, false),
                ("密码", &mut self.password, true),
                ("设备名称", &mut self.name, false),
            ] {
                ui.label(label);
                ui.add(
                    egui::TextEdit::singleline(value)
                        .password(secret)
                        .desired_width(f32::INFINITY)
                        .margin(egui::Margin::symmetric(10, 8)),
                );
                ui.add_space(7.0);
            }
            ui.horizontal(|ui| {
                let ready = self.auth.is_none()
                    && !self.email.trim().is_empty()
                    && !self.password.is_empty()
                    && !self.name.trim().is_empty();
                if ui.add_enabled(ready, primary("登录")).clicked() {
                    self.authenticate(false);
                }
                if ui
                    .add_enabled(ready, egui::Button::new("注册账号"))
                    .clicked()
                {
                    self.authenticate(true);
                }
            });
            ui.add_space(7.0);
            ui.label(RichText::new("同账号设备需登录；临时协助可选择免登录使用。").color(MUTED));
        });
    }

    fn settings(&mut self, ui: &mut egui::Ui) {
        Self::heading(ui, "设置", "管理本机的网络连接配置。");
        card().show(ui, |ui| {
            ui.set_width(ui.available_width().min(530.0));
            ui.heading("网络");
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
                if ui.button("填入默认地址").clicked() {
                    self.draft.server = DEFAULT_SERVER.into();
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
        if let Some(result) = Self::collect(&self.runtime, &mut self.auth) {
            match result {
                Ok(Some((email, backend))) => {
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
                }
                Ok(None) => self.message("注册成功，请重新输入密码登录。", false),
                Err(error) => self.message(error.to_string(), true),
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
        egui::TopBottomPanel::bottom("status")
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
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(BACKGROUND).inner_margin(28))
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
                        } else if let Some(backend) = self.backend.clone() {
                            match self.page {
                                Page::Assist if self.guest => self.guest_assist(ui, &backend),
                                Page::Devices if self.guest => Self::heading(
                                    ui,
                                    "我的设备",
                                    "免登录模式不保存设备。退出访客模式后可登录账号。",
                                ),
                                Page::Assist => self.assist(ui, &backend),
                                Page::Devices => self.devices(ui, &backend),
                                Page::Settings => unreachable!(),
                            }
                        } else {
                            self.login(ui);
                        }
                    });
            });
        self.confirm_trust(ctx);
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
            .with_inner_size([1000.0, 655.0])
            .with_min_inner_size([790.0, 485.0]),
        ..Default::default()
    };
    eframe::run_native(
        "SnowLuma",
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
