#![cfg_attr(all(windows, feature = "desktop"), windows_subsystem = "windows")]

use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use clap::{Parser, Subcommand};
use reqwest::{Client, Url};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use snow_rc::protocol::{Credentials, Device, IceServer, Request, Session, Status};
use tokio::{
    sync::{mpsc, watch},
    time::{sleep, timeout},
};
use webrtc::{
    api::APIBuilder,
    data_channel::RTCDataChannel,
    ice_transport::ice_server::RTCIceServer,
    peer_connection::{
        RTCPeerConnection, configuration::RTCConfiguration,
        policy::ice_transport_policy::RTCIceTransportPolicy,
        sdp::session_description::RTCSessionDescription,
    },
};

const POLL: Duration = Duration::from_millis(500);
const PROBE: &str = "snowrc-latency-v1";

#[cfg(all(windows, feature = "desktop"))]
#[path = "snowrc/diagnostics.rs"]
mod diagnostics;

#[cfg(all(windows, feature = "desktop"))]
#[path = "snowrc/desktop.rs"]
mod desktop;

#[cfg(all(windows, feature = "desktop"))]
#[path = "snowrc/camera.rs"]
mod camera;
#[cfg(all(windows, feature = "desktop"))]
#[path = "snowrc/media_clock.rs"]
mod media_clock;
#[cfg(all(windows, feature = "desktop"))]
#[path = "snowrc/microphone.rs"]
mod microphone;
#[cfg(all(windows, feature = "desktop"))]
#[path = "snowrc/network.rs"]
mod network;
#[cfg(all(windows, feature = "desktop"))]
#[path = "snowrc/recording.rs"]
mod recording;
#[cfg(all(windows, feature = "desktop"))]
#[path = "snowrc/remote.rs"]
mod remote;

#[derive(Parser)]
#[command(version, about = "SnowRC remote assistance and local application control")]
struct Args {
    #[arg(long, default_value = "http://127.0.0.1:8380")]
    server: String,
    #[arg(long, default_value = "snowrc-device.json")]
    profile: PathBuf,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    #[cfg(all(windows, feature = "desktop"))]
    Control { #[command(subcommand)] action: desktop::cli_control::Action },
    #[cfg(all(windows, feature = "desktop"))]
    Update {
        #[arg(long, conflicts_with = "download_only")] check: bool,
        #[arg(long)] download_only: bool,
    },
    #[cfg(all(windows, feature = "desktop"))]
    Service { #[arg(value_enum)] action: desktop::cli_control::ServiceAction },
    #[cfg(all(windows, feature = "desktop"))]
    Logs { #[arg(long)] export: bool },
    #[cfg(all(windows, feature = "desktop"))]
    Desktop,
    Register {
        email: String,
    },
    Login {
        email: String,
        name: String,
    },
    Devices,
    Trust {
        device: String,
    },
    Revoke {
        device: String,
    },
    Host {
        #[arg(long)]
        unattended: bool,
    },
    Connect {
        target: String,
        #[arg(long)]
        unattended: bool,
    },
}

#[derive(Serialize, Deserialize)]
struct Profile {
    server: String,
    credentials: Credentials,
}

struct Backend {
    http: Client,
    url: Url,
    credentials: Option<Credentials>,
    diagnostics: PathBuf,
    access_code: Option<String>,
}

#[derive(Debug)]
struct AuthorizationDenied(&'static str);

impl std::fmt::Display for AuthorizationDenied {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}（403）", self.0)
    }
}

impl std::error::Error for AuthorizationDenied {}

impl Backend {
    async fn call<T: DeserializeOwned>(&self, request: Request) -> Result<T> {
        let mut call = self.http.post(self.url.clone()).json(&request);
        if let Some(code) = &self.access_code {
            let mut header = reqwest::header::HeaderValue::from_str(code)
                .context("invalid SNOWRC_ACCESS_CODE")?;
            header.set_sensitive(true);
            call = call.header("x-snowrc-access", header);
        }
        if let Some(credentials) = &self.credentials {
            call = call.bearer_auth(&credentials.token);
        }
        let response = call.send().await.context("cannot reach Snow_RC server")?;
        let status = response.status();
        if !status.is_success() {
            if matches!(request, Request::Login { .. }) {
                use reqwest::StatusCode;
                bail!(match status {
                    StatusCode::UNAUTHORIZED => "邮箱或密码不正确，请重新输入。",
                    StatusCode::TOO_MANY_REQUESTS => "登录请求过于频繁，请稍后再试。",
                    StatusCode::BAD_REQUEST => "登录信息格式有误，请检查设备名称和密码长度。",
                    StatusCode::FORBIDDEN => "服务器拒绝了登录请求，请联系管理员。",
                    _ => "登录服务暂不可用，请稍后重试。",
                });
            }
            if matches!(request, Request::Session { .. })
                && (status.is_server_error() || status.as_u16() == 429)
            {
                response
                    .error_for_status_ref()
                    .context("Snow_RC session service temporarily unavailable")?;
            }
            let payload = response.json::<Value>().await.unwrap_or_default();
            let detail = payload["error"].as_str().unwrap_or_default();
            if status == reqwest::StatusCode::FORBIDDEN {
                let message = if detail == "device or session not authorized" {
                    match request {
                        Request::JoinCode { .. } => {
                            "临时协助码不可用。请对方刷新后，重新复制识别码和验证码。"
                        }
                        Request::Begin {
                            unattended: true, ..
                        } => {
                            "无法发起无人值守连接。请确认两台设备已登录同一账号，且对方已授权本机。"
                        }
                        Request::Begin { .. } | Request::Trust { .. } => {
                            "无法访问目标设备。请确认两台设备已登录同一账号，并刷新设备列表。"
                        }
                        Request::Decide { .. }
                        | Request::Session { .. }
                        | Request::Offer { .. }
                        | Request::Answer { .. }
                        | Request::Ice { .. }
                        | Request::End { .. } => "无法访问此会话。请关闭连接窗口并重新发起连接。",
                        _ => "当前设备无权执行此操作，请检查登录状态。",
                    }
                } else {
                    "服务器拒绝了请求，请联系管理员检查访问设置。"
                };
                return Err(AuthorizationDenied(message).into());
            }
            bail!("Snow_RC server: {status} {detail}");
        }
        Ok(response.json().await?)
    }

    async fn change(&self, request: Request) -> Result<()> {
        self.call::<Value>(request).await.map(|_| ())
    }

    async fn session(&self, id: &str) -> Result<Session> {
        self.call(Request::Session { id: id.to_owned() }).await
    }

    async fn peer(&self, id: &str) -> Result<RTCPeerConnection> {
        let servers: Vec<IceServer> = self.call(Request::Ice { id: id.to_owned() }).await?;
        let relay_only = std::env::var("SNOWRC_TEST_RELAY_ONLY").as_deref() == Ok("1");
        ensure!(
            !relay_only || servers.iter().any(|server| !server.username.is_empty()),
            "relay test requires a configured TURN server"
        );
        let config = RTCConfiguration {
            ice_servers: servers
                .into_iter()
                .map(|server| RTCIceServer {
                    urls: server.urls,
                    username: server.username,
                    credential: server.credential,
                })
                .collect(),
            ice_transport_policy: if relay_only {
                RTCIceTransportPolicy::Relay
            } else {
                RTCIceTransportPolicy::All
            },
            ..Default::default()
        };
        let builder = APIBuilder::new();
        #[cfg(all(windows, feature = "desktop"))]
        let builder = remote::media_api(builder)?;
        Ok(builder.build().new_peer_connection(config).await?)
    }

    async fn record_path(
        &self,
        id: &str,
        peer: &RTCPeerConnection,
        previous: &mut Option<bool>,
    ) -> Result<()> {
        let transport = peer.dtls_transport();
        if let Some(pair) = transport
            .ice_transport()
            .get_selected_candidate_pair()
            .await
        {
            let description = pair.to_string();
            let Some((local, remote)) = description.split_once(" <-> ") else {
                return Ok(());
            };
            let candidate_type = |candidate: &str| match candidate.split_whitespace().nth(2) {
                Some("relay") => Some(true),
                Some("host" | "srflx" | "prflx") => Some(false),
                _ => None,
            };
            let (Some(local), Some(remote)) = (candidate_type(local), candidate_type(remote))
            else {
                return Ok(());
            };
            let relayed = local || remote;
            if *previous != Some(relayed) {
                let mut file = OpenOptions::new()
                    .append(true)
                    .create(true)
                    .open(&self.diagnostics)?;
                writeln!(
                    file,
                    "session={id} path={}",
                    if relayed { "relay" } else { "direct" }
                )?;
                #[cfg(all(windows, feature = "desktop"))]
                diagnostics::event(
                    "INFO",
                    "transport",
                    Some(id),
                    "ice_path",
                    if relayed { "relay" } else { "direct" },
                );
                *previous = Some(relayed);
            }
        }
        Ok(())
    }
}

fn endpoint(server: &str) -> Result<Url> {
    let mut url = Url::parse(server)?;
    ensure!(
        url.host_str().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
            && url.path() == "/",
        "use a server origin without a path or credentials"
    );
    ensure!(
        url.scheme() == "https"
            || (url.scheme() == "http" && matches!(url.host_str(), Some("127.0.0.1" | "[::1]"))),
        "use HTTPS outside loopback"
    );
    url.set_path("/v1/rpc");
    Ok(url)
}

fn load_profile(path: &Path, url: &Url) -> Result<Credentials> {
    let profile: Profile =
        serde_json::from_slice(&fs::read(path).context("no device profile; log in first")?)?;
    ensure!(
        profile.server == url.as_str(),
        "device profile belongs to a different server"
    );
    Ok(profile.credentials)
}

async fn local_sdp(peer: &RTCPeerConnection, description: RTCSessionDescription) -> Result<String> {
    let mut gathered = peer.gathering_complete_promise().await;
    peer.set_local_description(description).await?;
    timeout(Duration::from_secs(15), gathered.recv())
        .await
        .context("ICE candidate gathering timed out")?;
    Ok(peer
        .local_description()
        .await
        .context("missing local SDP")?
        .sdp)
}

async fn wait_for_signal(backend: &Backend, id: &str, answer: bool) -> Result<String> {
    loop {
        let session = backend.session(id).await?;
        if session.status == Status::Closed {
            bail!("session rejected, expired, or closed");
        }
        if let Some(sdp) = if answer {
            session.answer
        } else {
            session.offer
        } {
            return Ok(sdp);
        }
        sleep(POLL).await;
    }
}

async fn respond(backend: &Backend, id: &str, peer: &RTCPeerConnection) -> Result<()> {
    peer.on_data_channel(Box::new(|channel: Arc<RTCDataChannel>| {
        Box::pin(async move {
            if channel.label() != PROBE {
                let _ = channel.close().await;
                return;
            }
            let channel_ref = Arc::downgrade(&channel);
            channel.on_message(Box::new(move |message| {
                let channel_ref = channel_ref.clone();
                Box::pin(async move {
                    if message.is_string
                        && message.data.len() <= 8
                        && let (Some(channel), Ok(value)) =
                            (channel_ref.upgrade(), std::str::from_utf8(&message.data))
                        && value.parse::<u32>().is_ok()
                    {
                        let _ = channel.send_text(value).await;
                    }
                })
            }));
        })
    }));
    let offer = wait_for_signal(backend, id, false).await?;
    peer.set_remote_description(RTCSessionDescription::offer(offer)?)
        .await?;
    let sdp = local_sdp(peer, peer.create_answer(None).await?).await?;
    backend
        .change(Request::Answer {
            id: id.to_owned(),
            sdp,
        })
        .await?;
    let mut previous = None;
    loop {
        if backend.session(id).await?.status != Status::Approved {
            return Ok(());
        }
        backend.record_path(id, peer, &mut previous).await?;
        sleep(POLL).await;
    }
}

async fn probe(backend: &Backend, id: &str, peer: &RTCPeerConnection) -> Result<(f64, f64)> {
    let channel = peer.create_data_channel(PROBE, None).await?;
    let (open, mut opened) = watch::channel(false);
    let (replies, mut received) = mpsc::channel(8);
    channel.on_open(Box::new(move || {
        Box::pin(async move {
            let _ = open.send(true);
        })
    }));
    channel.on_message(Box::new(move |message| {
        let replies = replies.clone();
        Box::pin(async move {
            if message.is_string
                && message.data.len() <= 8
                && let Ok(value) = std::str::from_utf8(&message.data)
                && let Ok(index) = value.parse::<u32>()
            {
                let _ = replies.try_send(index);
            }
        })
    }));
    let sdp = local_sdp(peer, peer.create_offer(None).await?).await?;
    backend
        .change(Request::Offer {
            id: id.to_owned(),
            sdp,
        })
        .await?;
    let answer = wait_for_signal(backend, id, true).await?;
    peer.set_remote_description(RTCSessionDescription::answer(answer)?)
        .await?;
    timeout(Duration::from_secs(25), opened.wait_for(|open| *open))
        .await
        .context("connection timed out")??;
    sleep(POLL).await;
    let mut samples = Vec::new();
    let mut previous = None;
    for index in 0..20 {
        ensure!(
            backend.session(id).await?.status == Status::Approved,
            "session closed"
        );
        backend.record_path(id, peer, &mut previous).await?;
        let start = Instant::now();
        channel.send_text(index.to_string()).await?;
        let reply = timeout(Duration::from_secs(5), received.recv())
            .await
            .with_context(|| format!("probe {index} timed out"))?;
        ensure!(reply == Some(index), "unexpected probe reply");
        samples.push(start.elapsed().as_secs_f64() * 1000.0);
        sleep(Duration::from_millis(100)).await;
    }
    samples.sort_by(f64::total_cmp);
    Ok(((samples[9] + samples[10]) / 2.0, samples[18]))
}

async fn connect(backend: &Backend, target: String, unattended: bool) -> Result<(f64, f64)> {
    let session: Session = backend
        .call(Request::Begin {
            prefer_grant: false,
            target,
            unattended,
            camera: false,
        })
        .await?;
    let id = session.id;
    println!("Waiting for the other device...");
    let result = async {
        loop {
            match backend.session(&id).await?.status {
                Status::Approved => break,
                Status::Pending => sleep(POLL).await,
                Status::Closed => bail!("session rejected, expired, or closed"),
            }
        }
        let peer = backend.peer(&id).await?;
        let result = probe(backend, &id, &peer).await;
        let _ = peer.close().await;
        result
    }
    .await;
    let _ = backend.change(Request::End { id }).await;
    result
}

async fn host(backend: &Backend, unattended: bool) -> Result<()> {
    println!("Ready to receive connections. Press Ctrl+C to stop.");
    loop {
        let pending: Vec<Session> = backend
            .call(Request::Pending {
                ready: unattended.then_some(snow_rc::protocol::Receiver::Desktop),
            })
            .await?;
        for session in pending {
            let accept = if session.unattended {
                unattended
            } else {
                println!(
                    "Accept probe from device {}? Type yes to accept:",
                    session.caller
                );
                let response = tokio::task::spawn_blocking(|| {
                    let mut response = String::new();
                    std::io::stdin().read_line(&mut response).map(|_| response)
                })
                .await??;
                response.trim() == "yes"
            };
            let id = session.id;
            let result = async {
                backend
                    .change(Request::Decide {
                        id: id.clone(),
                        accept,
                        h264: false,
                    })
                    .await?;
                if accept {
                    let peer = backend.peer(&id).await?;
                    let result = respond(backend, &id, &peer).await;
                    let _ = peer.close().await;
                    result?;
                }
                Ok::<(), anyhow::Error>(())
            }
            .await;
            let _ = backend.change(Request::End { id }).await;
            if let Err(error) = result {
                eprintln!("Session ended: {error}");
            }
        }
        sleep(POLL).await;
    }
}

fn main() -> Result<()> {
    #[cfg(all(windows, feature = "desktop"))]
    diagnostics::initialize();
    let result = run();
    #[cfg(all(windows, feature = "desktop"))]
    if let Err(error) = &result {
        diagnostics::error("startup", None, error);
    }
    result
}

fn run() -> Result<()> {
    #[cfg(all(windows, feature = "desktop"))]
    if desktop::windows_service::entry()? {
        return Ok(());
    }
    #[cfg(all(windows, feature = "desktop", debug_assertions))]
    if std::env::args().nth(1).as_deref() == Some("--snowrc-window-qa") {
        return remote::run_window_qa();
    }
    #[cfg(all(windows, feature = "desktop"))]
    if desktop::updater::apply_if_requested()? {
        return Ok(());
    }
    let runtime = tokio::runtime::Runtime::new()?;
    #[cfg(all(windows, feature = "desktop"))]
    if desktop::windows_service::system_host::agent_entry(&runtime)? {
        return Ok(());
    }
    #[cfg(all(windows, feature = "desktop"))]
    if desktop::background::entry(&runtime)? {
        return Ok(());
    }
    #[cfg(all(windows, feature = "desktop"))]
    if desktop::device_identity::entry()? {
        return Ok(());
    }
    #[cfg(all(windows, feature = "desktop"))]
    if std::env::args_os().len() == 1 {
        if !desktop::windows_service::installed() && desktop::windows_service::elevate_desktop()? {
            return Ok(());
        }
        return desktop::run(runtime.handle().clone());
    }
    let args = Args::parse();
    #[cfg(all(windows, feature = "desktop"))]
    if matches!(args.command, Command::Desktop) {
        if !desktop::windows_service::installed() && desktop::windows_service::elevate_desktop()? {
            return Ok(());
        }
        return desktop::run(runtime.handle().clone());
    }
    runtime.block_on(cli(args))
}

async fn cli(args: Args) -> Result<()> {
    #[cfg(all(windows, feature = "desktop"))]
    if let Some(result) = desktop::cli_control::dispatch(&args.command).await { return result; }
    let url = endpoint(&args.server)?;
    let credentials = if matches!(
        args.command,
        Command::Register { .. } | Command::Login { .. }
    ) {
        None
    } else {
        Some(load_profile(&args.profile, &url)?)
    };
    let backend = Backend {
        http: Client::builder()
            .timeout(Duration::from_secs(5))
            .redirect(reqwest::redirect::Policy::none())
            .build()?,
        url,
        credentials,
        diagnostics: args.profile.with_extension("diagnostics.log"),
        access_code: std::env::var("SNOWRC_ACCESS_CODE").ok(),
    };
    match args.command {
        #[cfg(all(windows, feature = "desktop"))]
        Command::Desktop => unreachable!(),
        #[cfg(all(windows, feature = "desktop"))]
        Command::Control { .. } | Command::Update { .. } | Command::Service { .. } | Command::Logs { .. } => unreachable!(),
        Command::Register { email } => {
            let response = backend
                .http
                .post(backend.url.join("/v1/auth/email-code")?)
                .timeout(Duration::from_secs(15))
                .json(&serde_json::json!({"email":email,"purpose":"register"}))
                .send()
                .await?;
            ensure!(
                response.status().is_success(),
                "无法发送注册验证码，请检查服务端邮件配置"
            );
            println!("Verification code sent to your email.");
            let password = rpassword::prompt_password("密码（至少 8 个字符，强度中或高）: ")?;
            let strength = snow_rc::password::assess(&password);
            println!("密码强度：{}", strength.label());
            if let Some(message) = strength.error() {
                bail!(message);
            }
            ensure!(
                password == rpassword::prompt_password("Repeat password: ")?,
                "passwords do not match"
            );
            backend
                .change(Request::Register {
                    email,
                    password,
                    code: rpassword::prompt_password("Email verification code: ")?,
                })
                .await?;
            println!("Account created.");
        }
        Command::Login { email, name } => {
            ensure!(
                !args.profile.exists(),
                "profile already exists; choose a different --profile"
            );
            let password = rpassword::prompt_password("Password: ")?;
            let credentials: Credentials = backend
                .call(Request::Login {
                    email,
                    password,
                    name,
                    installation: None,
                    previous: None,
                })
                .await?;
            println!("Device ID: {}", credentials.device);
            let profile = Profile {
                server: backend.url.to_string(),
                credentials,
            };
            let file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&args.profile)?;
            serde_json::to_writer(file, &profile)?;
        }
        Command::Devices => {
            let devices: Vec<Device> = backend.call(Request::Devices).await?;
            let own = &backend
                .credentials
                .as_ref()
                .ok_or_else(|| anyhow!("missing device credentials"))?
                .device;
            for device in devices {
                println!(
                    "{}  {}  {}{}",
                    device.id,
                    device.name,
                    if device.online { "online" } else { "offline" },
                    if &device.id == own {
                        " (this device)"
                    } else {
                        ""
                    }
                );
            }
        }
        Command::Trust { device } => {
            backend
                .change(Request::Trust {
                    device,
                    enabled: true,
                    camera: false,
                })
                .await?
        }
        Command::Revoke { device } => {
            backend
                .change(Request::Trust {
                    device,
                    enabled: false,
                    camera: false,
                })
                .await?
        }
        Command::Host { unattended } => host(&backend, unattended).await?,
        Command::Connect { target, unattended } => {
            tokio::select! {
                result = connect(&backend,target,unattended) => {
                    let (median, p95) = result?;
                    println!("Connected. Data-channel RTT: median {median:.1} ms, P95 {p95:.1} ms (20 samples).");
                }
                signal = tokio::signal::ctrl_c() => signal?,
            }
        }
    }
    Ok(())
}
