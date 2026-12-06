//! Server-owned email verification and QQ browser authorization. No secrets reach the desktop.
use super::*;
use argon2::password_hash::rand_core::RngCore;
use axum::{
    extract::Query,
    http::{HeaderValue, header},
    response::{Html, IntoResponse, Response},
    routing::get,
};
use serde::Deserialize;

const UNAVAILABLE: Failure = Failure(
    StatusCode::SERVICE_UNAVAILABLE,
    "账号服务尚未配置，请联系管理员",
);
const INVALID_CODE: Failure = Failure(StatusCode::BAD_REQUEST, "验证码错误或已过期，请重新获取");

#[derive(Clone)]
struct Auth {
    store: Arc<Mutex<Store>>,
    http: reqwest::Client,
    origin: String,
    qq: Option<(String, String)>,
    mail: Option<mail::Mailer>,
    trust_proxy: bool,
}

pub(super) fn schema(db: &Connection) -> Result<()> {
    db.execute_batch("CREATE TABLE IF NOT EXISTS email_codes(email TEXT NOT NULL,purpose TEXT NOT NULL,context BLOB NOT NULL,digest BLOB NOT NULL,salt TEXT NOT NULL,expires INTEGER NOT NULL,attempts INTEGER NOT NULL DEFAULT 0,PRIMARY KEY(email,purpose,context));
        CREATE TABLE IF NOT EXISTS qq_identities(openid TEXT PRIMARY KEY,email TEXT NOT NULL UNIQUE REFERENCES accounts(email));
        CREATE TABLE IF NOT EXISTS qq_flows(ticket BLOB PRIMARY KEY,state BLOB NOT NULL UNIQUE,launch BLOB NOT NULL UNIQUE,browser BLOB,expires INTEGER NOT NULL,name TEXT NOT NULL,openid TEXT,claimed INTEGER NOT NULL DEFAULT 0);
        CREATE TABLE IF NOT EXISTS auth_limits(key TEXT PRIMARY KEY,used INTEGER NOT NULL,expires INTEGER NOT NULL);")?;
    Ok(())
}

pub(super) fn email(value: &str) -> Option<String> {
    let email = value.trim().to_ascii_lowercase();
    let (local, domain) = email.split_once('@')?;
    if email.len() > 254
        || local.is_empty()
        || local.len() > 64
        || local.starts_with('.')
        || local.ends_with('.')
        || local.contains("..")
        || !local
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".!#$%&'*+-/=?^_`{|}~".contains(&b))
        || !domain.contains('.')
        || !domain.split('.').all(|part| {
            !part.is_empty()
                && !part.starts_with('-')
                && !part.ends_with('-')
                && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
    {
        return None;
    }
    Some(email)
}

fn limit(db: &Connection, key: &str, max: i64, seconds: i64) -> Result<(), Failure> {
    db.execute("DELETE FROM auth_limits WHERE expires<=?", [now()])?;
    let count: i64 = db.query_row("SELECT COUNT(*) FROM auth_limits", [], |r| r.get(0))?;
    if count >= 8192 {
        return Err(BUSY);
    }
    db.execute(
        "INSERT INTO auth_limits VALUES (?,1,?) ON CONFLICT(key) DO UPDATE SET used=used+1",
        params![key, now() + seconds],
    )?;
    let used: i64 = db.query_row("SELECT used FROM auth_limits WHERE key=?", [key], |r| {
        r.get(0)
    })?;
    if used > max {
        return Err(Failure(
            StatusCode::TOO_MANY_REQUESTS,
            "操作过于频繁，请稍后重试",
        ));
    }
    Ok(())
}

pub(super) fn limit_account(db: &Connection, address: std::net::IpAddr) -> Result<(), Failure> {
    limit(db, &format!("account:{}", risk::network(address)), 30, 60)
}

fn code_digest(salt: &str, code: &str) -> Vec<u8> {
    token_hash(&format!("{salt}:{code}"))
}

pub(super) fn verify_code(
    db: &Connection,
    address: &str,
    purpose: &str,
    context: &[u8],
    code: &str,
) -> Result<(), Failure> {
    if code.len() != 6 || !code.bytes().all(|b| b.is_ascii_digit()) {
        return Err(INVALID_CODE);
    }
    let row: Option<(Vec<u8>, String, i64, i64)> = db.query_row("SELECT digest,salt,expires,attempts FROM email_codes WHERE email=? AND purpose=? AND context=?", params![address,purpose,context], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).optional()?;
    let (digest, salt, expires, attempts) = row.ok_or(INVALID_CODE)?;
    if expires <= now() || attempts >= 5 {
        return Err(INVALID_CODE);
    }
    db.execute(
        "UPDATE email_codes SET attempts=attempts+1 WHERE email=? AND purpose=? AND context=?",
        params![address, purpose, context],
    )?;
    // Constant-time comparison through HMAC verification.
    let mut mac = Hmac::<Sha256>::new_from_slice(&digest).map_err(|_| INTERNAL)?;
    mac.update(b"snowrc-email-code");
    let expected = mac.finalize().into_bytes();
    let mut candidate =
        Hmac::<Sha256>::new_from_slice(&code_digest(&salt, code)).map_err(|_| INTERNAL)?;
    candidate.update(b"snowrc-email-code");
    candidate.verify_slice(&expected).map_err(|_| INVALID_CODE)
}

pub(super) fn consume_code(
    db: &Connection,
    address: &str,
    purpose: &str,
    context: &[u8],
) -> Result<(), Failure> {
    db.execute(
        "DELETE FROM email_codes WHERE email=? AND purpose=? AND context=?",
        params![address, purpose, context],
    )?;
    Ok(())
}

pub(super) fn init(store: Arc<Mutex<Store>>, trust_proxy: bool) -> Result<Router> {
    let env = |key: &str| std::env::var(key).ok().filter(|v| !v.is_empty());
    let origin = env("SNOWRC_PUBLIC_ORIGIN").unwrap_or_else(|| "https://rc.snoweven.com".into());
    let url = reqwest::Url::parse(&origin)?;
    ensure!(
        url.scheme() == "https"
            && url.path() == "/"
            && url.query().is_none()
            && url.fragment().is_none()
            && url.username().is_empty()
            && url.password().is_none(),
        "invalid public auth origin"
    );
    let pair = |a, b| -> Result<Option<(String, String)>> {
        match (env(a), env(b)) {
            (Some(a), Some(b)) => Ok(Some((a, b))),
            (None, None) => Ok(None),
            _ => anyhow::bail!("configure both {a} and {b}"),
        }
    };
    let state = Auth {
        store,
        origin: origin.trim_end_matches('/').into(),
        http: reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(12))
            .redirect(reqwest::redirect::Policy::none())
            .build()?,
        qq: pair("SNOWRC_QQ_APP_ID", "SNOWRC_QQ_APP_KEY")?,
        mail: mail::Mailer::configured(env)?,
        trust_proxy,
    };
    Ok(Router::new()
        .route("/v1/auth/config", get(capabilities))
        .route("/v1/auth/register", post(register))
        .route("/v1/auth/password/change", post(change_password))
        .route("/v1/auth/email-code", post(send_code))
        .route("/v1/auth/qq/start", post(start))
        .route("/auth/qq/authorize", get(authorize))
        .route("/auth/qq/callback", get(callback))
        .route("/v1/auth/qq/poll", post(poll))
        .route("/v1/auth/qq/skip", post(skip))
        .route("/v1/auth/qq/bind", post(bind))
        .layer(DefaultBodyLimit::max(4096))
        .with_state(state))
}

async fn capabilities(State(a): State<Auth>) -> impl IntoResponse {
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({"email_registration":a.mail.is_some(),"qq_login":a.qq.is_some()})),
    )
}

#[derive(Deserialize)]
struct Registration {
    email: String,
    password: String,
    code: String,
}

async fn register(
    State(a): State<Auth>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(r): Json<Registration>,
) -> Reply {
    let address = risk::client_ip(peer.ip(), &headers, a.trust_proxy);
    tokio::task::spawn_blocking(move || {
        let store = a.store.lock().map_err(|_| INTERNAL)?;
        limit_account(&store.db, address)?;
        store.call(
            Request::Register {
                email: r.email,
                password: r.password,
                code: r.code,
            },
            None,
            false,
            address,
        )
    })
    .await
    .map_err(|_| INTERNAL)?
}

#[derive(Deserialize)]
struct CodeRequest {
    email: String,
    purpose: String,
    #[serde(default)]
    ticket: String,
}

async fn send_code(
    State(a): State<Auth>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(r): Json<CodeRequest>,
) -> Reply {
    let mailer = a.mail.as_ref().ok_or(UNAVAILABLE)?;
    let address = email(&r.email).ok_or(BAD)?;
    let context = if r.purpose == "qq_bind" {
        token_hash(&r.ticket)
    } else if r.purpose == "register" && r.ticket.is_empty() {
        Vec::new()
    } else {
        return Err(BAD);
    };
    let mut rng = OsRng;
    let code = loop {
        let n = rng.next_u32();
        if n < 4_294_000_000 {
            break format!("{:06}", n % 1_000_000);
        }
    };
    let salt = Uuid::new_v4().to_string();
    {
        let store = a.store.lock().map_err(|_| INTERNAL)?;
        let db = &store.db;
        db.execute("DELETE FROM email_codes WHERE expires<=?", [now()])?;
        if r.purpose == "qq_bind" {
            flow(db, &r.ticket)?.0.ok_or(DENIED)?;
        }
        limit(
            db,
            &format!(
                "mail-ip:{}",
                risk::network(risk::client_ip(peer.ip(), &headers, a.trust_proxy))
            ),
            10,
            3600,
        )?;
        limit(db, &format!("mail-address:{address}"), 1, 60)?;
        limit(db, "mail-global", 100, 3600)?;
        db.execute(
            "INSERT OR REPLACE INTO email_codes VALUES (?,?,?,?,?,?,0)",
            params![
                address,
                r.purpose,
                context,
                code_digest(&salt, &code),
                salt,
                now() + 600
            ],
        )?;
    }
    if !mailer.send(&a.http, &address, &code).await {
        let store = a.store.lock().map_err(|_| INTERNAL)?;
        store.db.execute(
            "DELETE FROM email_codes WHERE email=? AND purpose=? AND context=? AND salt=?",
            params![address, r.purpose, context, salt],
        )?;
        return Err(Failure(
            StatusCode::BAD_GATEWAY,
            "验证码邮件发送失败，请稍后重试",
        ));
    }
    Ok(Json(json!({"retry_after":60,"expires_in":600})))
}

#[derive(Deserialize)]
struct Start {
    name: String,
}

async fn start(
    State(a): State<Auth>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(r): Json<Start>,
) -> Reply {
    a.qq.as_ref().ok_or(UNAVAILABLE)?;
    if r.name.trim().is_empty() || r.name.len() > 80 || r.name.chars().any(char::is_control) {
        return Err(BAD);
    }
    let ticket = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let state = Uuid::new_v4().simple().to_string();
    let launch = Uuid::new_v4().simple().to_string();
    let store = a.store.lock().map_err(|_| INTERNAL)?;
    store
        .db
        .execute("DELETE FROM qq_flows WHERE expires<=?", [now()])?;
    limit(
        &store.db,
        &format!(
            "qq-start:{}",
            risk::network(risk::client_ip(peer.ip(), &headers, a.trust_proxy))
        ),
        10,
        60,
    )?;
    limit(&store.db, "qq-global", 300, 60)?;
    store.db.execute(
        "INSERT INTO qq_flows(ticket,state,launch,expires,name) VALUES (?,?,?,?,?)",
        params![
            token_hash(&ticket),
            token_hash(&state),
            token_hash(&launch),
            now() + 600,
            r.name.trim()
        ],
    )?;
    // State is exchanged only on the browser launch route, never a desktop polling secret.
    Ok(Json(
        json!({"ticket":ticket,"url":format!("{}/auth/qq/authorize?launch={launch}&state={state}",a.origin)}),
    ))
}

#[derive(Deserialize)]
struct Launch {
    launch: String,
    state: String,
}

async fn authorize(State(a): State<Auth>, Query(r): Query<Launch>) -> Result<Response, Failure> {
    if r.launch.len() != 32 || r.state.len() != 32 {
        return Err(BAD);
    }
    let (id, _) = a.qq.as_ref().ok_or(UNAVAILABLE)?;
    let browser = Uuid::new_v4().simple().to_string();
    let changed = a.store.lock().map_err(|_| INTERNAL)?.db.execute("UPDATE qq_flows SET browser=? WHERE launch=? AND state=? AND expires>? AND browser IS NULL AND claimed=0",params![token_hash(&browser),token_hash(&r.launch),token_hash(&r.state),now()])?;
    if changed != 1 {
        return Err(BAD);
    }
    let mut url =
        reqwest::Url::parse("https://graph.qq.com/oauth2.0/authorize").map_err(|_| INTERNAL)?;
    url.query_pairs_mut().extend_pairs([
        ("response_type", "code"),
        ("client_id", id),
        ("redirect_uri", &format!("{}/auth/qq/callback", a.origin)),
        ("state", &r.state),
        ("scope", "get_user_info"),
    ]);
    let mut response = axum::response::Redirect::to(url.as_str()).into_response();
    response.headers_mut().insert(
        header::SET_COOKIE,
        HeaderValue::from_str(&format!(
            "__Host-snowrc_qq={browser}; Path=/; Secure; HttpOnly; SameSite=Lax; Max-Age=600"
        ))
        .map_err(|_| INTERNAL)?,
    );
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response.headers_mut().insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    Ok(response)
}

#[derive(Deserialize)]
struct Callback {
    state: String,
    code: String,
}

async fn callback(
    State(a): State<Auth>,
    headers: HeaderMap,
    Query(r): Query<Callback>,
) -> Result<Response, Failure> {
    if r.state.len() != 32 || r.code.is_empty() || r.code.len() > 512 {
        return Err(BAD);
    }
    let browser = headers
        .get(header::COOKIE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| {
            v.split(';')
                .find_map(|v| v.trim().strip_prefix("__Host-snowrc_qq="))
        })
        .filter(|v| v.len() == 32)
        .ok_or(DENIED)?;
    // One callback per browser-bound flow, including failed token exchanges.
    let changed=a.store.lock().map_err(|_|INTERNAL)?.db.execute("UPDATE qq_flows SET browser=NULL WHERE state=? AND browser=? AND expires>? AND claimed=0 AND openid IS NULL",params![token_hash(&r.state),token_hash(browser),now()])?;
    if changed != 1 {
        return Err(DENIED);
    }
    let (id, key) = a.qq.as_ref().ok_or(UNAVAILABLE)?;
    let token: Value = a
        .http
        .get("https://graph.qq.com/oauth2.0/token")
        .query(&[
            ("grant_type", "authorization_code"),
            ("client_id", id),
            ("client_secret", key),
            ("code", &r.code),
            ("redirect_uri", &format!("{}/auth/qq/callback", a.origin)),
            ("fmt", "json"),
        ])
        .send()
        .await
        .map_err(|_| INTERNAL)?
        .error_for_status()
        .map_err(|_| INTERNAL)?
        .json()
        .await
        .map_err(|_| INTERNAL)?;
    let token = token["access_token"]
        .as_str()
        .filter(|v| v.len() <= 512)
        .ok_or(DENIED)?;
    let identity: Value = a
        .http
        .get("https://graph.qq.com/oauth2.0/me")
        .query(&[("access_token", token), ("fmt", "json")])
        .send()
        .await
        .map_err(|_| INTERNAL)?
        .error_for_status()
        .map_err(|_| INTERNAL)?
        .json()
        .await
        .map_err(|_| INTERNAL)?;
    let openid = identity["openid"]
        .as_str()
        .filter(|v| v.len() == 32 && v.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or(DENIED)?;
    if identity["client_id"].as_str() != Some(id) {
        return Err(DENIED);
    }
    a.store.lock().map_err(|_| INTERNAL)?.db.execute(
        "UPDATE qq_flows SET openid=? WHERE state=? AND expires>? AND claimed=0",
        params![openid, token_hash(&r.state), now()],
    )?;
    let mut response=Html("<!doctype html><meta charset=utf-8><title>SnowRC QQ 登录</title><body style='font:18px system-ui;padding:64px;color:#263246'><h1>QQ 授权成功</h1><p>请返回 SnowRC 完成登录或邮箱绑定，可以关闭此页面。</p></body>").into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response.headers_mut().insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    Ok(response)
}

fn flow(db: &Connection, ticket: &str) -> Result<(Option<String>, String), Failure> {
    if ticket.len() != 64 || !ticket.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(BAD);
    }
    db.query_row(
        "SELECT openid,name FROM qq_flows WHERE ticket=? AND expires>? AND claimed=0",
        params![token_hash(ticket), now()],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .optional()?
    .ok_or(LOGIN)
}

fn device(db: &Connection, address: &str, name: &str, installation: Option<&str>, previous: Option<&Credentials>) -> Result<Credentials, Failure> {
    if identity::security(db, address)?.must_change {
        return Err(Failure(
            StatusCode::PRECONDITION_REQUIRED,
            "首次登录必须修改密码",
        ));
    }
    identity::issue_device(db, address, name, installation, previous)
}

#[derive(Deserialize)]
struct PasswordChange {
    ticket: String,
    new_password: String,
}
async fn change_password(
    State(a): State<Auth>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(body): Json<PasswordChange>,
) -> Reply {
    let address = risk::client_ip(peer.ip(), &headers, a.trust_proxy);
    tokio::task::spawn_blocking(move || {
        let store = a.store.lock().map_err(|_| INTERNAL)?;
        limit_account(&store.db, address)?;
        identity::change(&store.db, &body.ticket, &body.new_password)?;
        Ok(Json(json!({"changed":true})))
    })
    .await
    .map_err(|_| INTERNAL)?
}

#[derive(Deserialize)]
struct Ticket {
    ticket: String,
    #[serde(default)]
    installation: Option<String>,
    #[serde(default)]
    previous: Option<Credentials>,
}

async fn poll(
    State(a): State<Auth>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(r): Json<Ticket>,
) -> Reply {
    let store = a.store.lock().map_err(|_| INTERNAL)?;
    limit(
        &store.db,
        &format!(
            "qq-poll:{}",
            risk::network(risk::client_ip(peer.ip(), &headers, a.trust_proxy))
        ),
        600,
        60,
    )?;
    let (openid, name) = flow(&store.db, &r.ticket)?;
    let Some(openid) = openid else {
        return Ok(Json(json!({"status":"waiting"})));
    };
    let address: Option<String> = store
        .db
        .query_row(
            "SELECT email FROM qq_identities WHERE openid=?",
            [openid],
            |r| r.get(0),
        )
        .optional()?;
    let Some(address) = address.filter(|address| !address.starts_with("qq:")) else {
        return Ok(Json(json!({"status":"bind_required"})));
    };
    let tx = store.db.unchecked_transaction()?;
    let credentials = device(&tx, &address, &name, r.installation.as_deref(), r.previous.as_ref())?;
    tx.execute(
        "UPDATE qq_flows SET claimed=1 WHERE ticket=?",
        [token_hash(&r.ticket)],
    )?;
    tx.commit()?;
    Ok(Json(
        json!({"status":"complete","email":address,"credentials":credentials}),
    ))
}

#[derive(Deserialize)]
struct Bind {
    ticket: String,
    #[serde(default)]
    installation: Option<String>,
    #[serde(default)]
    previous: Option<Credentials>,
    email: String,
    code: String,
    password: String,
}

async fn bind(
    State(a): State<Auth>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(r): Json<Bind>,
) -> Reply {
    let address = email(&r.email).ok_or(BAD)?;
    if r.password.len() > 128 {
        return Err(BAD);
    }
    let store = a.store.lock().map_err(|_| INTERNAL)?;
    limit(
        &store.db,
        &format!(
            "qq-bind:{}",
            risk::network(risk::client_ip(peer.ip(), &headers, a.trust_proxy))
        ),
        10,
        60,
    )?;
    let (openid, name) = flow(&store.db, &r.ticket)?;
    let openid = openid.ok_or(DENIED)?;
    verify_code(
        &store.db,
        &address,
        "qq_bind",
        &token_hash(&r.ticket),
        &r.code,
    )?;
    let stored: Option<String> = store
        .db
        .query_row(
            "SELECT password FROM accounts WHERE email=?",
            [&address],
            |r| r.get(0),
        )
        .optional()?;
    let password = match stored {
        Some(stored) => {
            Argon2::default()
                .verify_password(
                    r.password.as_bytes(),
                    &PasswordHash::new(&stored).map_err(|_| LOGIN)?,
                )
                .map_err(|_| LOGIN)?;
            stored
        }
        None if r.password.is_empty() => "!".into(),
        None => {
            identity::validate_new_password(&r.password)?;
            Argon2::default()
                .hash_password(r.password.as_bytes(), &SaltString::generate(&mut OsRng))
                .map_err(|_| INTERNAL)?
                .to_string()
        }
    };
    let tx = store.db.unchecked_transaction()?;
    tx.execute(
        "INSERT OR IGNORE INTO accounts VALUES (?,?)",
        params![address, password],
    )?;
    let old: Option<String> = tx
        .query_row(
            "SELECT email FROM qq_identities WHERE openid=?",
            [&openid],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(old) = old {
        if !old.starts_with("qq:") {
            return Err(CONFLICT);
        }
        tx.execute(
            "UPDATE qq_identities SET email=? WHERE openid=?",
            params![address, openid],
        )
        .map_err(|_| CONFLICT)?;
        tx.execute(
            "UPDATE devices SET email=? WHERE email=?",
            params![address, old],
        )?;
        tx.execute("DELETE FROM device_installations WHERE email=?", [&old])?;
        tx.execute("DELETE FROM accounts WHERE email=?", [old])?;
    } else {
        tx.execute(
            "INSERT INTO qq_identities VALUES (?,?)",
            params![openid, address],
        )
        .map_err(|_| CONFLICT)?;
    }
    consume_code(&tx, &address, "qq_bind", &token_hash(&r.ticket))?;
    let credentials = device(&tx, &address, &name, r.installation.as_deref(), r.previous.as_ref())?;
    tx.execute(
        "UPDATE qq_flows SET claimed=1 WHERE ticket=?",
        [token_hash(&r.ticket)],
    )?;
    tx.commit()?;
    Ok(Json(
        json!({"status":"complete","email":address,"credentials":credentials}),
    ))
}

async fn skip(
    State(a): State<Auth>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(r): Json<Ticket>,
) -> Reply {
    let store = a.store.lock().map_err(|_| INTERNAL)?;
    limit(
        &store.db,
        &format!(
            "qq-skip:{}",
            risk::network(risk::client_ip(peer.ip(), &headers, a.trust_proxy))
        ),
        30,
        60,
    )?;
    let (openid, name) = flow(&store.db, &r.ticket)?;
    let openid = openid.ok_or(DENIED)?;
    let address: Option<String> = store
        .db
        .query_row(
            "SELECT email FROM qq_identities WHERE openid=?",
            [&openid],
            |r| r.get(0),
        )
        .optional()?;
    let tx = store.db.unchecked_transaction()?;
    let address = if let Some(address) = address {
        address
    } else {
        let address = format!("qq:{openid}");
        tx.execute("INSERT INTO accounts VALUES (?,'!')", [&address])?;
        tx.execute(
            "INSERT INTO qq_identities VALUES (?,?)",
            params![openid, address],
        )?;
        address
    };
    let credentials = device(&tx, &address, &name, r.installation.as_deref(), r.previous.as_ref())?;
    tx.execute(
        "UPDATE qq_flows SET claimed=1 WHERE ticket=?",
        [token_hash(&r.ticket)],
    )?;
    tx.commit()?;
    Ok(Json(
        json!({"status":"complete","email":address,"credentials":credentials}),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn qq_login_can_skip_mail_and_later_bind_without_losing_devices() {
        let store = Arc::new(Mutex::new(
            Store::new(
                Connection::open_in_memory().unwrap(),
                Config {
                    stun: None,
                    turn: None,
                },
            )
            .unwrap(),
        ));
        let first = "a".repeat(64);
        let second = "b".repeat(64);
        let openid = "c".repeat(32);
        {
            let s = store.lock().unwrap();
            for (index, ticket) in [&first, &second].into_iter().enumerate() {
                s.db.execute("INSERT INTO qq_flows(ticket,state,launch,expires,name,openid) VALUES (?,?,?,?,?,?)",params![token_hash(ticket),token_hash(&format!("state{index}")),token_hash(&format!("launch{index}")),now()+600,"Desktop",openid]).unwrap();
            }
        }
        let a = Auth {
            store: store.clone(),
            http: reqwest::Client::new(),
            origin: "https://example.test".into(),
            qq: None,
            mail: None,
            trust_proxy: false,
        };
        let peer = "127.0.0.1:1234".parse::<SocketAddr>().unwrap();
        let reply = skip(
            State(a.clone()),
            ConnectInfo(peer),
            HeaderMap::new(),
            Json(Ticket { installation: None, previous: None,
                ticket: first.clone(),
            }),
        )
        .await
        .unwrap()
        .0;
        assert!(reply["email"].as_str().unwrap().starts_with("qq:"));
        let old_device = reply["credentials"]["device"].as_str().unwrap().to_owned();
        assert!(
            skip(
                State(a.clone()),
                ConnectInfo(peer),
                HeaderMap::new(),
                Json(Ticket { installation: None, previous: None, ticket: first })
            )
            .await
            .is_err()
        );
        {
            let s = store.lock().unwrap();
            s.db.execute(
                "INSERT INTO email_codes VALUES (?,?,?,?,?,?,0)",
                params![
                    "2@qq.com",
                    "qq_bind",
                    token_hash(&second),
                    code_digest("salt", "123456"),
                    "salt",
                    now() + 600
                ],
            )
            .unwrap();
        }
        let reply = bind(
            State(a),
            ConnectInfo(peer),
            HeaderMap::new(),
            Json(Bind { installation: None, previous: None,
                ticket: second,
                email: "2@qq.com".into(),
                code: "123456".into(),
                password: String::new(),
            }),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(reply["email"], "2@qq.com");
        let s = store.lock().unwrap();
        let address: String =
            s.db.query_row("SELECT email FROM devices WHERE id=?", [old_device], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(address, "2@qq.com");
        let count: i64 =
            s.db.query_row(
                "SELECT COUNT(*) FROM accounts WHERE email LIKE 'qq:%'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(count, 0);
    }
    #[test]
    fn accepts_qq_mail_and_rejects_ambiguous_addresses() {
        assert_eq!(
            email(" 123456789@qq.com ").as_deref(),
            Some("123456789@qq.com")
        );
        for value in [
            "a@@qq.com",
            "@qq.com",
            "a@qq..com",
            "a b@qq.com",
            "guest:x@qq.com",
            "a@-qq.com",
        ] {
            assert!(email(value).is_none());
        }
    }
    #[test]
    fn codes_expire_are_purpose_bound_and_limit_guesses() {
        let db = Connection::open_in_memory().unwrap();
        schema(&db).unwrap();
        db.execute(
            "INSERT INTO email_codes VALUES (?,?,?,?,?,?,0)",
            params![
                "1@qq.com",
                "register",
                Vec::<u8>::new(),
                code_digest("salt", "123456"),
                "salt",
                now() + 600
            ],
        )
        .unwrap();
        assert!(verify_code(&db, "1@qq.com", "qq_bind", &[], "123456").is_err());
        assert!(verify_code(&db, "1@qq.com", "register", &[], "123456").is_ok());
        for _ in 0..4 {
            assert!(verify_code(&db, "1@qq.com", "register", &[], "111111").is_err());
        }
        assert!(verify_code(&db, "1@qq.com", "register", &[], "123456").is_err());
        consume_code(&db, "1@qq.com", "register", &[]).unwrap();
        assert!(verify_code(&db, "1@qq.com", "register", &[], "123456").is_err());
    }

    #[tokio::test]
    async fn qq_binding_requires_mail_and_existing_password_and_cannot_replay() {
        let store = Arc::new(Mutex::new(
            Store::new(
                Connection::open_in_memory().unwrap(),
                Config {
                    stun: None,
                    turn: None,
                },
            )
            .unwrap(),
        ));
        let ticket = "a".repeat(64);
        let password = "existing-password-2026";
        {
            let s = store.lock().unwrap();
            let hash = Argon2::default()
                .hash_password(password.as_bytes(), &SaltString::generate(&mut OsRng))
                .unwrap()
                .to_string();
            s.db.execute("INSERT INTO accounts VALUES ('1@qq.com',?)", [hash])
                .unwrap();
            s.db.execute("INSERT INTO qq_flows(ticket,state,launch,expires,name,openid) VALUES (?,?,?,?,?,?)",params![token_hash(&ticket),token_hash("state"),token_hash("launch"),now()+600,"Desktop","b".repeat(32)]).unwrap();
            s.db.execute(
                "INSERT INTO email_codes VALUES (?,?,?,?,?,?,0)",
                params![
                    "1@qq.com",
                    "qq_bind",
                    token_hash(&ticket),
                    code_digest("salt", "123456"),
                    "salt",
                    now() + 600
                ],
            )
            .unwrap();
        }
        let a = Auth {
            store: store.clone(),
            http: reqwest::Client::new(),
            origin: "https://example.test".into(),
            qq: None,
            mail: None,
            trust_proxy: false,
        };
        let peer = "127.0.0.1:1234".parse::<SocketAddr>().unwrap();
        let request = |code: &str, password: &str| Bind { installation: None, previous: None,
            ticket: ticket.clone(),
            email: "1@qq.com".into(),
            code: code.into(),
            password: password.into(),
        };
        assert!(
            bind(
                State(a.clone()),
                ConnectInfo(peer),
                HeaderMap::new(),
                Json(request("000000", password))
            )
            .await
            .is_err()
        );
        assert!(
            bind(
                State(a.clone()),
                ConnectInfo(peer),
                HeaderMap::new(),
                Json(request("123456", "wrong-password-2026"))
            )
            .await
            .is_err()
        );
        let reply = bind(
            State(a.clone()),
            ConnectInfo(peer),
            HeaderMap::new(),
            Json(request("123456", password)),
        )
        .await
        .unwrap();
        assert_eq!(reply.0["email"], "1@qq.com");
        let credentials: Credentials =
            serde_json::from_value(reply.0["credentials"].clone()).unwrap();
        assert_eq!(credentials.token.len(), 64);
        assert!(
            bind(
                State(a.clone()),
                ConnectInfo(peer),
                HeaderMap::new(),
                Json(request("123456", password))
            )
            .await
            .is_err()
        );
        assert!(
            poll(
                State(a),
                ConnectInfo(peer),
                HeaderMap::new(),
                Json(Ticket { installation: None, previous: None, ticket })
            )
            .await
            .is_err()
        );
        let s = store.lock().unwrap();
        let count: i64 =
            s.db.query_row("SELECT COUNT(*) FROM qq_identities", [], |r| r.get(0))
                .unwrap();
        assert_eq!(count, 1);
    }

    #[tokio::test]
    async fn authorization_launch_is_one_time_and_poll_never_exposes_tokens_in_urls() {
        let store = Arc::new(Mutex::new(
            Store::new(
                Connection::open_in_memory().unwrap(),
                Config {
                    stun: None,
                    turn: None,
                },
            )
            .unwrap(),
        ));
        let a = Auth {
            store: store.clone(),
            http: reqwest::Client::new(),
            origin: "https://example.test".into(),
            qq: Some(("1234".into(), "server-only-secret".into())),
            mail: None,
            trust_proxy: false,
        };
        let peer = "127.0.0.1:1234".parse::<SocketAddr>().unwrap();
        let reply = start(
            State(a.clone()),
            ConnectInfo(peer),
            HeaderMap::new(),
            Json(Start {
                name: "Desktop".into(),
            }),
        )
        .await
        .unwrap()
        .0;
        let ticket = reply["ticket"].as_str().unwrap();
        assert!(!reply["url"].as_str().unwrap().contains(ticket));
        let url = reqwest::Url::parse(reply["url"].as_str().unwrap()).unwrap();
        let values: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
        let launch = || Launch {
            launch: values["launch"].clone(),
            state: values["state"].clone(),
        };
        let response = authorize(State(a.clone()), Query(launch())).await.unwrap();
        assert!(
            response
                .headers()
                .get(header::SET_COOKIE)
                .unwrap()
                .to_str()
                .unwrap()
                .contains("HttpOnly; SameSite=Lax")
        );
        assert!(
            !response
                .headers()
                .get(header::LOCATION)
                .unwrap()
                .to_str()
                .unwrap()
                .contains("server-only-secret")
        );
        assert!(authorize(State(a.clone()), Query(launch())).await.is_err());
        assert!(
            callback(
                State(a.clone()),
                HeaderMap::new(),
                Query(Callback {
                    state: values["state"].clone(),
                    code: "attacker-code".into()
                })
            )
            .await
            .is_err()
        );
        assert_eq!(
            poll(
                State(a),
                ConnectInfo(peer),
                HeaderMap::new(),
                Json(Ticket { installation: None, previous: None,
                    ticket: ticket.into()
                })
            )
            .await
            .unwrap()
            .0["status"],
            "waiting"
        );
    }
}
