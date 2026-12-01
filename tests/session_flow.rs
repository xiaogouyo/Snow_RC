use std::{
    io::Write,
    path::Path,
    process::{Child, Command, Stdio},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use hmac::{Hmac, Mac};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use sha1::Sha1;
use snow_rc::protocol::{AssistanceCode, Credentials, Device, Request, Session, Status};
use tokio::time::{sleep, timeout};
use uuid::Uuid;
use webrtc::{
    turn::{
        auth::{AuthHandler, generate_auth_key},
        relay::relay_static::RelayAddressGeneratorStatic,
        server::{
            Server,
            config::{ConnConfig, ServerConfig},
        },
    },
    util::vnet::net::Net,
};

const TURN_SECRET: &str = "test-only-shared-secret-not-for-deployment";

struct TestTurnAuth;

impl AuthHandler for TestTurnAuth {
    fn auth_handle(
        &self,
        username: &str,
        realm: &str,
        _: std::net::SocketAddr,
    ) -> Result<Vec<u8>, webrtc::turn::Error> {
        let expiry = username
            .split_once(':')
            .ok_or_else(|| webrtc::turn::Error::Other("missing username suffix".into()))?
            .0
            .parse::<u64>()?;
        if expiry
            <= std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_secs()
        {
            return Err(webrtc::turn::Error::Other("expired credentials".into()));
        }
        let mut mac = Hmac::<Sha1>::new_from_slice(TURN_SECRET.as_bytes())
            .expect("HMAC accepts arbitrary key lengths");
        mac.update(username.as_bytes());
        Ok(generate_auth_key(
            username,
            realm,
            &STANDARD.encode(mac.finalize().into_bytes()),
        ))
    }
}

struct Process(Child);

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct TestDir(std::path::PathBuf);

impl Drop for TestDir {
    fn drop(&mut self) {
        if let Ok(entries) = std::fs::read_dir(&self.0) {
            for entry in entries.flatten() {
                let _ = std::fs::remove_file(entry.path());
            }
        }
        let _ = std::fs::remove_dir(&self.0);
    }
}

struct Api {
    client: Client,
    origin: String,
    path: &'static str,
}

impl Api {
    async fn request(
        &self,
        credentials: Option<&Credentials>,
        request: Request,
    ) -> Result<(StatusCode, Value)> {
        let mut builder = self
            .client
            .post(format!("{}{}", self.origin, self.path))
            .json(&request);
        if let Some(credentials) = credentials {
            builder = builder.bearer_auth(&credentials.token);
        }
        let response = builder.send().await?;
        Ok((response.status(), response.json().await?))
    }

    async fn expect(
        &self,
        credentials: Option<&Credentials>,
        request: Request,
        expected: StatusCode,
    ) -> Result<Value> {
        let (status, body) = self.request(credentials, request).await?;
        ensure!(
            status == expected,
            "expected {expected}, got {status}: {body}"
        );
        Ok(body)
    }

    async fn register(&self, email: &str) -> Result<()> {
        self.expect(
            None,
            Request::Register {
                email: email.into(),
                password: "test-password-2026".into(),
                code: "123456".into(),
            },
            StatusCode::OK,
        )
        .await?;
        Ok(())
    }

    async fn login(&self, email: &str, name: &str, profile: &Path) -> Result<Credentials> {
        let credentials: Credentials = serde_json::from_value(
            self.expect(
                None,
                Request::Login {
                    email: email.into(),
                    password: "test-password-2026".into(),
                    name: name.into(),
                },
                StatusCode::OK,
            )
            .await?,
        )?;
        std::fs::write(
            profile,
            serde_json::to_vec(
                &json!({"server":format!("{}/v1/rpc",self.origin),"credentials":&credentials}),
            )?,
        )?;
        Ok(credentials)
    }

    fn client(&self, profile: &Path) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_snowrc"));
        command
            .args(["--server", &self.origin, "--profile"])
            .arg(profile)
            .env_remove("SNOWRC_TEST_RELAY_ONLY");
        command
    }
}

async fn probe(
    api: &Api,
    source: &Path,
    target: &Credentials,
    unattended: bool,
    relay: bool,
) -> Result<()> {
    let mut command = api.client(source);
    command
        .args(["connect", &target.device])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if unattended {
        command.arg("--unattended");
    }
    if relay {
        command.env("SNOWRC_TEST_RELAY_ONLY", "1");
    }
    let mut child = Process(command.spawn()?);
    timeout(Duration::from_secs(40), async {
        while child.0.try_wait()?.is_none() {
            sleep(Duration::from_millis(100)).await;
        }
        Ok::<(), std::io::Error>(())
    })
    .await
    .context("probe process timed out")??;
    let status = child.0.wait()?;
    let output = std::io::read_to_string(child.0.stdout.take().context("no stdout")?)?;
    let errors = std::io::read_to_string(child.0.stderr.take().context("no stderr")?)?;
    ensure!(
        status.success() && output.contains("20 samples"),
        "probe failed: {output}\n{errors}"
    );
    ensure!(
        !output.contains("path="),
        "connection path leaked into client output"
    );
    let diagnostics = std::fs::read_to_string(source.with_extension("diagnostics.log"))?;
    let expected = if relay { "path=relay" } else { "path=direct" };
    ensure!(
        diagnostics
            .lines()
            .last()
            .is_some_and(|line| line.ends_with(expected)),
        "unexpected path: {diagnostics}"
    );
    Ok(())
}

#[tokio::test]
async fn bootstrap_identity_works_on_public_client_http_without_web_privileges() -> Result<()> {
    let folder =
        TestDir(std::env::temp_dir().join(format!("snowrc-identity-http-{}", Uuid::new_v4())));
    std::fs::create_dir(&folder.0)?;
    let db = folder.0.join("identity.sqlite3");
    let mut bootstrap = Command::new(env!("CARGO_BIN_EXE_snowrc-server"))
        .args(["bootstrap-admin", "admin@example.test", "--stdin"])
        .env("SNOWRC_DB", &db)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()?;
    bootstrap
        .stdin
        .take()
        .context("bootstrap stdin")?
        .write_all(b"admin\n")?;
    ensure!(bootstrap.wait()?.success(), "bootstrap failed");
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let address = listener.local_addr()?;
    drop(listener);
    let _server = Process(
        Command::new(env!("CARGO_BIN_EXE_snowrc-server"))
            .env("SNOWRC_LISTEN", address.to_string())
            .env("SNOWRC_DB", &db)
            .env("SNOWRC_ADMIN_ORIGIN", "https://admin.example.test")
            .env_remove("SNOWRC_ADMIN_USER")
            .env_remove("SNOWRC_ADMIN_HASH")
            .env_remove("SNOWRC_TURN_URLS")
            .env_remove("SNOWRC_TURN_SECRET")
            .env_remove("SNOWRC_STUN_URL")
            .env_remove("SNOWRC_QQ_APP_ID")
            .env_remove("SNOWRC_QQ_APP_KEY")
            .env_remove("SNOWRC_MAIL_API_KEY")
            .env_remove("SNOWRC_MAIL_FROM")
            .stdout(Stdio::null())
            .spawn()?,
    );
    timeout(Duration::from_secs(5), async {
        while tokio::net::TcpStream::connect(address).await.is_err() {
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await?;
    let origin = format!("http://{address}");
    let client = Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(10))
        .build()?;
    let api = Api {
        client: client.clone(),
        origin: origin.clone(),
        path: "/v1/auth/client",
    };
    let login = |password: &str| Request::Login {
        email: "admin@example.test".into(),
        password: password.into(),
        name: "ordinary application".into(),
    };
    let challenge = api.expect(None, login("admin"), StatusCode::OK).await?;
    ensure!(challenge["must_change_password"] == true && challenge.get("token").is_none());
    let ticket = challenge["ticket"]
        .as_str()
        .context("missing change ticket")?;
    let web = client
        .post(format!("{origin}/admin/login"))
        .header("Origin", "https://admin.example.test")
        .form(&[("username", "admin@example.test"), ("password", "admin")])
        .send()
        .await?;
    ensure!(web.status() == StatusCode::SEE_OTHER);
    let cookie = web
        .headers()
        .get("set-cookie")
        .context("missing browser cookie")?
        .to_str()?
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let restricted = client
        .get(format!("{origin}/admin"))
        .header("Cookie", &cookie)
        .send()
        .await?;
    ensure!(
        restricted
            .headers()
            .get("location")
            .is_some_and(|h| h == "/admin/password")
    );
    let invalid = client
        .post(format!("{origin}/v1/auth/password/change"))
        .json(&json!({"ticket":ticket,"new_password":"12345678"}))
        .send()
        .await?;
    ensure!(invalid.status() == StatusCode::BAD_REQUEST);
    let changed = client
        .post(format!("{origin}/v1/auth/password/change"))
        .json(&json!({"ticket":ticket,"new_password":"Or7!m2Qa"}))
        .send()
        .await?;
    ensure!(changed.status() == StatusCode::OK);
    let replay = client
        .post(format!("{origin}/v1/auth/password/change"))
        .json(&json!({"ticket":ticket,"new_password":"another-password-2026"}))
        .send()
        .await?;
    ensure!(replay.status() == StatusCode::UNAUTHORIZED);
    api.expect(None, login("admin"), StatusCode::UNAUTHORIZED)
        .await?;
    let value = api.expect(None, login("Or7!m2Qa"), StatusCode::OK).await?;
    ensure!(value.get("role").is_none() && value.get("web_admin").is_none());
    let credentials: Credentials = serde_json::from_value(value)?;
    api.expect(Some(&credentials), Request::Devices, StatusCode::OK)
        .await?;
    let attempt = client
        .get(format!("{origin}/admin"))
        .bearer_auth(&credentials.token)
        .header(
            "Cookie",
            format!("__Host-snowrc_admin={}", credentials.token),
        )
        .send()
        .await?
        .text()
        .await?;
    ensure!(!attempt.contains("服务概况"));
    let stale = client
        .get(format!("{origin}/admin"))
        .header("Cookie", cookie)
        .send()
        .await?
        .text()
        .await?;
    ensure!(!stale.contains("服务概况"));
    let web = client
        .post(format!("{origin}/admin/login"))
        .header("Origin", "https://admin.example.test")
        .form(&[("username", "admin@example.test"), ("password", "Or7!m2Qa")])
        .send()
        .await?;
    ensure!(web.status() == StatusCode::SEE_OTHER);
    let cookie = web
        .headers()
        .get("set-cookie")
        .context("missing browser cookie")?
        .to_str()?
        .split(';')
        .next()
        .unwrap();
    let page = client
        .get(format!("{origin}/admin"))
        .header("Cookie", cookie)
        .send()
        .await?
        .text()
        .await?;
    ensure!(page.contains("服务概况"));
    Ok(())
}

#[tokio::test]
async fn same_account_authorization_and_data_channel() -> Result<()> {
    let folder = TestDir(std::env::temp_dir().join(format!("snowrc-test-{}", Uuid::new_v4())));
    std::fs::create_dir(&folder.0)?;
    let source = folder.0.join("source.json");
    let target = folder.0.join("target.json");
    let stranger = folder.0.join("stranger.json");
    let outbound = std::net::UdpSocket::bind("0.0.0.0:0")?;
    outbound.connect("192.0.2.1:9")?;
    let relay_address = outbound.local_addr()?.ip();
    let turn_socket = std::sync::Arc::new(tokio::net::UdpSocket::bind((relay_address, 0)).await?);
    let turn_url = format!("turn:{}?transport=udp", turn_socket.local_addr()?);
    let turn = Server::new(ServerConfig {
        conn_configs: vec![ConnConfig {
            conn: turn_socket,
            relay_addr_generator: Box::new(RelayAddressGeneratorStatic {
                relay_address,
                address: relay_address.to_string(),
                net: std::sync::Arc::new(Net::new(None)),
            }),
        }],
        realm: "snowrc-test".into(),
        auth_handler: std::sync::Arc::new(TestTurnAuth),
        channel_bind_timeout: Duration::ZERO,
        alloc_close_notify: None,
    })
    .await?;
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let address = listener.local_addr()?.to_string();
    drop(listener);
    let _server = Process(
        Command::new(env!("CARGO_BIN_EXE_snowrc-server"))
            .env("SNOWRC_LISTEN", &address)
            .env("SNOWRC_DB", folder.0.join("server.sqlite3"))
            .env_remove("SNOWRC_QQ_APP_ID")
            .env_remove("SNOWRC_QQ_APP_KEY")
            .env_remove("SNOWRC_MAIL_API_KEY")
            .env_remove("SNOWRC_MAIL_FROM")
            .env("SNOWRC_TURN_SECRET", TURN_SECRET)
            .env("SNOWRC_TURN_URLS", turn_url)
            .env_remove("SNOWRC_STUN_URL")
            .stdout(Stdio::null())
            .spawn()?,
    );
    let api = Api {
        client: Client::builder().timeout(Duration::from_secs(5)).build()?,
        origin: format!("http://{address}"),
        path: "/v1/rpc",
    };
    timeout(Duration::from_secs(5), async {
        while tokio::net::TcpStream::connect(&address).await.is_err() {
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await?;
    // Seed real one-time verification challenges directly in the isolated fixture DB.
    // Production registration still requires the code; there is no test bypass flag.
    {
        use sha2::{Digest, Sha256};
        let db = rusqlite::Connection::open(folder.0.join("server.sqlite3"))?;
        let expires = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_secs() as i64
            + 600;
        for email in ["owner@example.test", "other@example.test"] {
            db.execute(
                "INSERT INTO email_codes VALUES (?, 'register', ?, ?, 'fixture-salt', ?, 0)",
                rusqlite::params![
                    email,
                    Vec::<u8>::new(),
                    Sha256::digest(b"fixture-salt:123456").to_vec(),
                    expires
                ],
            )?;
        }
    }
    api.register("owner@example.test").await?;
    api.register("other@example.test").await?;
    let caller = api.login("owner@example.test", "Caller", &source).await?;
    let guest_api = Api {
        client: api.client.clone(),
        origin: api.origin.clone(),
        path: "/v1/guest",
    };
    verify_guest_flow(&guest_api).await?;
    guest_api
        .expect(Some(&caller), Request::Devices, StatusCode::FORBIDDEN)
        .await?;
    for _ in 0..10 {
        guest_api
            .expect(
                None,
                Request::Guest {
                    name: "Quota test".into(),
                },
                StatusCode::OK,
            )
            .await?;
    }
    guest_api
        .expect(
            None,
            Request::Guest {
                name: "Over quota".into(),
            },
            StatusCode::TOO_MANY_REQUESTS,
        )
        .await?;
    guest_api
        .expect(
            None,
            Request::Register {
                email: "blocked@example.test".into(),
                password: "test-password-2026".into(),
                code: String::new(),
            },
            StatusCode::FORBIDDEN,
        )
        .await?;
    let host = api.login("owner@example.test", "Host", &target).await?;
    let other = api.login("other@example.test", "Other", &stranger).await?;
    let mine: Vec<Device> = serde_json::from_value(
        api.expect(Some(&caller), Request::Devices, StatusCode::OK)
            .await?,
    )?;
    ensure!(mine.len() == 2 && mine.iter().any(|device| device.id == host.device));
    api.expect(
        Some(&other),
        Request::Begin {
            prefer_grant: false,
            target: host.device.clone(),
            unattended: false,
            camera: false,
        },
        StatusCode::FORBIDDEN,
    )
    .await?;
    api.expect(
        Some(&caller),
        Request::Begin {
            prefer_grant: false,
            target: host.device.clone(),
            unattended: true,
            camera: false,
        },
        StatusCode::FORBIDDEN,
    )
    .await?;
    let pending: Session = serde_json::from_value(
        api.expect(
            Some(&caller),
            Request::Begin {
                prefer_grant: false,
                target: host.device.clone(),
                unattended: false,
                camera: false,
            },
            StatusCode::OK,
        )
        .await?,
    )?;
    ensure!(pending.status == Status::Pending);
    api.expect(
        Some(&caller),
        Request::Decide {
            id: pending.id.clone(),
            accept: true,
            h264: false,
        },
        StatusCode::FORBIDDEN,
    )
    .await?;
    api.expect(
        Some(&other),
        Request::Session {
            id: pending.id.clone(),
        },
        StatusCode::FORBIDDEN,
    )
    .await?;
    api.expect(
        Some(&caller),
        Request::Ice {
            id: pending.id.clone(),
        },
        StatusCode::FORBIDDEN,
    )
    .await?;
    api.expect(
        Some(&host),
        Request::Decide {
            id: pending.id,
            accept: false,
            h264: false,
        },
        StatusCode::OK,
    )
    .await?;
    let mut attendant = Process(
        api.client(&target)
            .arg("host")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()?,
    );
    attendant
        .0
        .stdin
        .take()
        .context("no host stdin")?
        .write_all(b"yes\n")?;
    probe(&api, &source, &host, false, false).await?;
    drop(attendant);
    api.expect(
        Some(&host),
        Request::Trust {
            camera: false,
            device: caller.device.clone(),
            enabled: true,
        },
        StatusCode::OK,
    )
    .await?;
    api.expect(
        Some(&host),
        Request::Pending {
            ready: Some(snow_rc::protocol::Receiver::Desktop),
        },
        StatusCode::OK,
    )
    .await?;
    let approved: Session = serde_json::from_value(
        api.expect(
            Some(&caller),
            Request::Begin {
                prefer_grant: false,
                target: host.device.clone(),
                unattended: true,
                camera: false,
            },
            StatusCode::OK,
        )
        .await?,
    )?;
    api.expect(
        Some(&host),
        Request::Decide {
            id: approved.id.clone(),
            accept: true,
            h264: false,
        },
        StatusCode::OK,
    )
    .await?;
    api.expect(
        Some(&host),
        Request::Trust {
            camera: false,
            device: caller.device.clone(),
            enabled: false,
        },
        StatusCode::OK,
    )
    .await?;
    let closed: Session = serde_json::from_value(
        api.expect(
            Some(&caller),
            Request::Session { id: approved.id },
            StatusCode::OK,
        )
        .await?,
    )?;
    ensure!(closed.status == Status::Closed);
    api.expect(
        Some(&host),
        Request::Trust {
            camera: false,
            device: caller.device,
            enabled: true,
        },
        StatusCode::OK,
    )
    .await?;
    let unattended = Process(
        api.client(&target)
            .args(["host", "--unattended"])
            .stdout(Stdio::null())
            .spawn()?,
    );
    probe(&api, &source, &host, true, false).await?;
    drop(unattended);
    let _relay_host = Process(
        api.client(&target)
            .args(["host", "--unattended"])
            .env("SNOWRC_TEST_RELAY_ONLY", "1")
            .stdout(Stdio::null())
            .spawn()?,
    );
    probe(&api, &source, &host, true, true).await?;
    turn.close().await?;
    Ok(())
}

async fn verify_guest_flow(api: &Api) -> Result<()> {
    let caller: Credentials = serde_json::from_value(
        api.expect(
            None,
            Request::Guest {
                name: "Guest caller".into(),
            },
            StatusCode::OK,
        )
        .await?,
    )?;
    let receiver: Credentials = serde_json::from_value(
        api.expect(
            None,
            Request::Guest {
                name: "Guest receiver".into(),
            },
            StatusCode::OK,
        )
        .await?,
    )?;
    let grant: AssistanceCode = serde_json::from_value(
        api.expect(Some(&receiver), Request::IssueCode, StatusCode::OK)
            .await?,
    )?;
    ensure!(grant.valid_for == 300);
    api.expect(
        Some(&receiver),
        Request::JoinCode {
            code: grant.code.clone(),
            camera: false,
        },
        StatusCode::FORBIDDEN,
    )
    .await?;
    api.expect(
        Some(&receiver),
        Request::Trust {
            camera: false,
            device: caller.device.clone(),
            enabled: true,
        },
        StatusCode::FORBIDDEN,
    )
    .await?;
    let joined: Session = serde_json::from_value(
        api.expect(
            Some(&caller),
            Request::JoinCode {
                code: grant.code.clone(),
                camera: true,
            },
            StatusCode::OK,
        )
        .await?,
    )?;
    ensure!(
        joined.status == Status::Pending
            && joined.camera
            && !joined.unattended
            && joined.target == receiver.device
    );
    api.expect(
        Some(&caller),
        Request::JoinCode {
            code: grant.code,
            camera: false,
        },
        StatusCode::FORBIDDEN,
    )
    .await?;
    api.expect(
        Some(&caller),
        Request::Ice {
            id: joined.id.clone(),
        },
        StatusCode::FORBIDDEN,
    )
    .await?;
    api.expect(
        Some(&caller),
        Request::Decide {
            id: joined.id.clone(),
            accept: true,
            h264: false,
        },
        StatusCode::FORBIDDEN,
    )
    .await?;
    let accepted: Session = serde_json::from_value(
        api.expect(
            Some(&receiver),
            Request::Decide {
                id: joined.id.clone(),
                accept: true,
                h264: true,
            },
            StatusCode::OK,
        )
        .await?,
    )?;
    ensure!(accepted.status == Status::Approved && accepted.h264);
    let extra: AssistanceCode = serde_json::from_value(
        api.expect(Some(&receiver), Request::IssueCode, StatusCode::OK)
            .await?,
    )?;
    let desktop: Session = serde_json::from_value(
        api.expect(
            Some(&caller),
            Request::JoinCode {
                code: extra.code,
                camera: false,
            },
            StatusCode::OK,
        )
        .await?,
    )?;
    ensure!(!desktop.camera && desktop.status == Status::Pending);
    api.expect(
        Some(&receiver),
        Request::Decide {
            id: desktop.id.clone(),
            accept: true,
            h264: false,
        },
        StatusCode::OK,
    )
    .await?;
    api.expect(
        Some(&caller),
        Request::End { id: desktop.id },
        StatusCode::OK,
    )
    .await?;
    let camera: Session = serde_json::from_value(
        api.expect(
            Some(&caller),
            Request::Session {
                id: joined.id.clone(),
            },
            StatusCode::OK,
        )
        .await?,
    )?;
    ensure!(
        camera.camera && camera.status == Status::Approved,
        "Ending desktop must not end camera"
    );
    api.expect(
        Some(&caller),
        Request::Ice {
            id: joined.id.clone(),
        },
        StatusCode::OK,
    )
    .await?;
    api.expect(
        Some(&receiver),
        Request::End { id: joined.id },
        StatusCode::OK,
    )
    .await?;
    let cancelled: AssistanceCode = serde_json::from_value(
        api.expect(Some(&receiver), Request::IssueCode, StatusCode::OK)
            .await?,
    )?;
    api.expect(Some(&receiver), Request::CancelCode, StatusCode::OK)
        .await?;
    api.expect(
        Some(&caller),
        Request::JoinCode {
            code: cancelled.code,
            camera: false,
        },
        StatusCode::FORBIDDEN,
    )
    .await?;
    Ok(())
}
