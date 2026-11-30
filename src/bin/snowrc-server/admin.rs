use super::*;
use axum::{
    Form,
    extract::Path,
    http::{HeaderValue, header},
    response::{Html, IntoResponse, Redirect, Response},
    routing::get,
};
use std::{collections::HashMap, fmt::Write, time::Instant};

const COOKIE: &str = "__Host-snowrc_admin";
const SESSION_SECONDS: i64 = 1800;

struct Admin {
    store: Arc<Mutex<Store>>,
    origin: String,
    name: String,
    hash: String,
    attempts: Mutex<Vec<Instant>>,
    sessions: Mutex<HashMap<Vec<u8>, WebSession>>,
}

#[derive(Clone)]
struct WebSession {
    expires: i64,
    csrf: String,
    identity: Option<(String, i64)>,
}
struct Validated {
    digest: Vec<u8>,
    csrf: String,
    identity: Option<(String, i64)>,
    must_change: bool,
}

#[derive(serde::Deserialize)]
struct LoginForm {
    username: String,
    password: String,
}

#[derive(serde::Deserialize)]
struct Action {
    csrf: String,
}

pub(super) fn init(store: Arc<Mutex<Store>>) -> Result<Option<Router>> {
    let Some(origin) = std::env::var("SNOWRC_ADMIN_ORIGIN")
        .ok()
        .or_else(|| std::env::var("SNOWRC_PUBLIC_ORIGIN").ok())
    else {
        return Ok(None);
    };
    let (name, hash) = match (
        std::env::var("SNOWRC_ADMIN_USER").ok(),
        std::env::var("SNOWRC_ADMIN_HASH").ok(),
    ) {
        (None, None) => (String::new(), String::new()),
        (Some(name), Some(hash)) => (name, hash),
        _ => anyhow::bail!("incomplete administrator configuration"),
    };
    let url = reqwest::Url::parse(&origin)?;
    ensure!(
        url.scheme() == "https" && url.origin().ascii_serialization() == origin,
        "administrator origin must be an HTTPS origin"
    );
    ensure!(name.len() <= 254, "invalid administrator username");
    if !hash.is_empty() {
        let parsed = PasswordHash::new(&hash)
            .map_err(|_| anyhow::anyhow!("invalid administrator password hash"))?;
        ensure!(
            parsed.algorithm.as_str() == "argon2id"
                && parsed.hash.is_some()
                && parsed.salt.is_some(),
            "administrator password must use Argon2id"
        );
    }
    Ok(Some(
        Router::new()
            .route(
                "/assets/snowrc.png",
                get(|| async {
                    (
                        [(header::CONTENT_TYPE, "image/png")],
                        include_bytes!("../../../web/assets/snowrc.png").as_slice(),
                    )
                }),
            )
            .route(
                "/assets/password-strength.js",
                get(|| async {
                    (
                        [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
                        include_str!("../../../web/assets/password-strength.js"),
                    )
                }),
            )
            .route("/admin", get(index))
            .route("/admin/login", post(login))
            .route("/admin/logout", post(logout))
            .route("/admin/password", get(password_page).post(change_password))
            .route("/admin/sessions/{id}/end", post(end))
            .layer(DefaultBodyLimit::max(4096))
            .with_state(Arc::new(Admin {
                store,
                origin,
                name,
                hash,
                attempts: Default::default(),
                sessions: Default::default(),
            })),
    ))
}

fn safe(response: impl IntoResponse) -> Response {
    let mut response = response.into_response();
    let headers = response.headers_mut();
    for (name, value) in [
        ("cache-control", "no-store"),
        ("x-content-type-options", "nosniff"),
        // Same-origin form POSTs need a non-null Origin for CSRF validation.
        ("referrer-policy", "same-origin"),
        (
            "content-security-policy",
            "default-src 'none'; img-src 'self'; script-src 'self'; style-src 'unsafe-inline'; form-action 'self'; frame-ancestors 'none'; base-uri 'none'",
        ),
    ] {
        headers.insert(name, HeaderValue::from_static(value));
    }
    response
}

fn escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn random_token() -> String {
    format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

fn page(title: &str, body: &str) -> Html<String> {
    let site_style = include_str!("../../../web/assets/site.css");
    let admin_style = include_str!("../../../web/assets/admin.css");
    let title = escape(title);
    Html(format!(
        r##"<!doctype html><html lang="zh-CN"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>{title} · SnowRC</title><link rel="icon" href="/assets/snowrc.png" type="image/png"><style>{site_style}
{admin_style}</style></head><body class="admin-shell">
<a class="skip-link" href="#main">跳到主要内容</a>
<header class="nav wrap"><a class="brand" href="/" aria-label="SnowRC 首页"><img src="/assets/snowrc.png" alt="" width="36" height="36">SnowRC</a><nav aria-label="后台导航"><span class="console-label">管理控制台</span><a class="small-button" href="/">返回官网 ↗</a></nav></header>
<main class="wrap admin-content" id="main">{body}</main>
<footer class="footer wrap"><span>SnowRC · 轻盈连接，随时协助。</span><div><a href="/privacy">隐私说明</a><a href="/terms">使用说明</a></div></footer></body></html>"##
    ))
}

fn login_page(status: StatusCode, notice: &str) -> Response {
    safe((
        status,
        page(
            "管理员登录",
            &format!(
                r#"<section class="panel login"><header>SNOW_RC / 管理控制台</header>
<h1>管理员登录</h1><p class="muted">使用管理员邮箱和密码登录。管理员账号在客户端仅具有普通远控用户权限。</p>
<p class="bad" role="alert">{notice}</p><form method="post" action="/admin/login">
<label>账号<input name="username" required maxlength="254" autocomplete="username"></label>
<label>密码<input name="password" type="password" required maxlength="128" autocomplete="current-password"></label>
<button>安全登录</button></form></section>"#
            ),
        ),
    ))
}

fn origin_ok(admin: &Admin, headers: &HeaderMap) -> bool {
    headers
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok())
        == Some(admin.origin.as_str())
}

fn session(admin: &Admin, headers: &HeaderMap) -> Option<Validated> {
    let token = headers
        .get(header::COOKIE)?
        .to_str()
        .ok()?
        .split(';')
        .filter_map(|entry| entry.trim().split_once('='))
        .find(|(name, _)| *name == COOKIE)?
        .1;
    if token.len() != 64 {
        return None;
    }
    let digest = token_hash(token);
    let mut sessions = admin.sessions.lock().ok()?;
    sessions.retain(|_, value| value.expires > now());
    let saved = sessions.get(&digest)?.clone();
    drop(sessions);
    let must_change = if let Some((email, revision)) = &saved.identity {
        let store = admin.store.lock().ok()?;
        let security = identity::security(&store.db, email).ok()?;
        if !security.web_admin || security.revision != *revision {
            return None;
        }
        security.must_change
    } else {
        false
    };
    Some(Validated {
        digest,
        csrf: saved.csrf,
        identity: saved.identity,
        must_change,
    })
}

async fn login(
    State(admin): State<Arc<Admin>>,
    headers: HeaderMap,
    Form(form): Form<LoginForm>,
) -> Response {
    if !origin_ok(&admin, &headers) {
        return login_page(
            StatusCode::FORBIDDEN,
            "无法验证登录请求的来源。请从本站管理入口重新打开登录页后再试。",
        );
    }
    if form.username.len() > 254 || form.password.len() > 128 {
        return login_page(StatusCode::UNAUTHORIZED, "用户名或密码不正确。");
    }
    {
        let Ok(mut attempts) = admin.attempts.lock() else {
            return safe(StatusCode::INTERNAL_SERVER_ERROR);
        };
        attempts.retain(|time| time.elapsed().as_secs() < 60);
        if attempts.len() >= 8 {
            return login_page(StatusCode::TOO_MANY_REQUESTS, "尝试次数过多，请稍后再试。");
        }
        attempts.push(Instant::now());
    }
    let verifier = admin.clone();
    let accepted = identity::login_job(move || {
        let address = form.username.trim().to_ascii_lowercase();
        let stored =
            identity::stored_hash(&verifier.store.lock().map_err(|_| INTERNAL)?.db, &address)?;
        if let Some(hash) = stored {
            identity::verify_hash(&hash, &form.password)?;
            let store = verifier.store.lock().map_err(|_| INTERNAL)?;
            let security = identity::checked_security(&store.db, &address, &hash)?;
            return security
                .web_admin
                .then_some(Some((address, security.revision)))
                .ok_or(LOGIN);
        }
        identity::verify_hash(&verifier.hash, &form.password)?;
        if verifier.name.is_empty() || verifier.name != form.username {
            return Err(LOGIN);
        }
        let store = verifier.store.lock().map_err(|_| INTERNAL)?;
        if identity::stored_hash(&store.db, &address)?.is_some() {
            return Err(LOGIN);
        }
        Ok(None)
    })
    .await;
    let principal = match accepted {
        Ok(identity) => identity,
        Err(Failure(StatusCode::UNAUTHORIZED, _)) => {
            return login_page(StatusCode::UNAUTHORIZED, "用户名或密码不正确。");
        }
        Err(Failure(status, _)) if status == StatusCode::TOO_MANY_REQUESTS => {
            return login_page(status, "登录服务繁忙，请稍后重试。");
        }
        Err(_) => return safe(StatusCode::INTERNAL_SERVER_ERROR),
    };
    let token = random_token();
    let Ok(mut sessions) = admin.sessions.lock() else {
        return safe(StatusCode::INTERNAL_SERVER_ERROR);
    };
    sessions.retain(|_, value| value.expires > now());
    if let Some((previous, _)) = cookie_digest(&headers) {
        sessions.remove(&previous);
    }
    if sessions.len() >= 64 {
        return login_page(StatusCode::TOO_MANY_REQUESTS, "管理员会话已满。");
    }
    sessions.insert(
        token_hash(&token),
        WebSession {
            expires: now() + SESSION_SECONDS,
            csrf: random_token(),
            identity: principal,
        },
    );
    set_cookie(&token, SESSION_SECONDS)
}

fn cookie_digest(headers: &HeaderMap) -> Option<(Vec<u8>, &str)> {
    let token = headers
        .get(header::COOKIE)?
        .to_str()
        .ok()?
        .split(';')
        .filter_map(|entry| entry.trim().split_once('='))
        .find(|(name, _)| *name == COOKIE)?
        .1;
    (token.len() == 64).then(|| (token_hash(token), token))
}

fn set_cookie(token: &str, age: i64) -> Response {
    let mut response = safe(Redirect::to("/admin"));
    response.headers_mut().insert(
        header::SET_COOKIE,
        HeaderValue::from_str(&format!(
            "{COOKIE}={token}; Max-Age={age}; Path=/; Secure; HttpOnly; SameSite=Strict"
        ))
        .expect("generated cookie is ASCII"),
    );
    response
}

fn authorize_action(
    admin: &Admin,
    headers: &HeaderMap,
    form: Action,
    restricted: bool,
) -> Option<Vec<u8>> {
    if !origin_ok(admin, headers) {
        return None;
    }
    let session = session(admin, headers)?;
    (session.csrf == form.csrf && (restricted || !session.must_change)).then_some(session.digest)
}

async fn logout(
    State(admin): State<Arc<Admin>>,
    headers: HeaderMap,
    Form(form): Form<Action>,
) -> Response {
    let Some(digest) = authorize_action(&admin, &headers, form, true) else {
        return safe(StatusCode::FORBIDDEN);
    };
    let Ok(mut sessions) = admin.sessions.lock() else {
        return safe(StatusCode::INTERNAL_SERVER_ERROR);
    };
    sessions.remove(&digest);
    set_cookie("", 0)
}

async fn end(
    State(admin): State<Arc<Admin>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Form(form): Form<Action>,
) -> Response {
    if authorize_action(&admin, &headers, form, false).is_none() {
        return safe(StatusCode::FORBIDDEN);
    }
    if Uuid::parse_str(&id).is_err() {
        return safe(StatusCode::BAD_REQUEST);
    }
    match tokio::task::spawn_blocking(move || {
        let store = admin.store.lock().map_err(|_| INTERNAL)?;
        store.db.execute("UPDATE sessions SET status=2,offer=NULL,answer=NULL WHERE id=? AND status<2 AND expires>?", params![id,now()]).map_err(Failure::from)
    }).await {
        Ok(Ok(_)) => safe(Redirect::to("/admin")),
        _ => safe(StatusCode::INTERNAL_SERVER_ERROR),
    }
}

async fn index(State(admin): State<Arc<Admin>>, headers: HeaderMap) -> Response {
    let Some(session) = session(&admin, &headers) else {
        return login_page(StatusCode::OK, "");
    };
    if session.must_change {
        return safe(Redirect::to("/admin/password"));
    }
    match tokio::task::spawn_blocking(move || {
        let mut body = dashboard(&admin, &session.csrf)?;
        if session.identity.is_some() {
            body.push_str("<p><a href=\"/admin/password\">修改账号密码</a></p>");
        }
        Ok::<_, anyhow::Error>(body)
    })
    .await
    {
        Ok(Ok(body)) => safe(page("管理控制台", &body)),
        _ => safe(StatusCode::INTERNAL_SERVER_ERROR),
    }
}

fn dashboard(admin: &Admin, csrf: &str) -> Result<String> {
    let store = admin
        .store
        .lock()
        .map_err(|_| anyhow::anyhow!("store unavailable"))?;
    let db = &store.db;
    let time = now();
    let accounts: u64 = db.query_row(
        "SELECT COUNT(*) FROM accounts WHERE email NOT LIKE 'guest:%'",
        [],
        |row| row.get(0),
    )?;
    let devices: u64 = db.query_row(
        "SELECT COUNT(*) FROM devices WHERE expires>?",
        [time],
        |row| row.get(0),
    )?;
    let online: u64 = db.query_row(
        "SELECT COUNT(*) FROM devices WHERE expires>? AND seen>?",
        params![time, time - 10],
        |row| row.get(0),
    )?;
    let active: u64 = db.query_row(
        "SELECT COUNT(*) FROM sessions WHERE status<2 AND expires>?",
        [time],
        |row| row.get(0),
    )?;
    let hidden = format!(r#"<input type="hidden" name="csrf" value="{csrf}">"#);
    let mut body = format!(
        r#"<section class="dashboard-heading"><div><header>SNOWRC / 管理控制台</header><h1>服务概况</h1></div>
<form method="post" action="/admin/logout">{hidden}<button>退出登录</button></form></section>
<p class="muted">在线为最近 10 秒内与后台通信；刷新页面查看最新状态。</p>
<div class="stats"><div class="stat"><strong>{accounts}</strong>注册账号</div><div class="stat"><strong>{devices}</strong>有效设备</div>
<div class="stat"><strong>{online}</strong>在线设备</div><div class="stat"><strong>{active}</strong>进行中请求或会话</div></div>
<h2>活动会话</h2><div class="panel table"><table><tr><th>发起 → 接收</th><th>模式</th><th>状态</th><th>操作</th></tr>"#
    );
    let mut statement = db.prepare("SELECT s.id,a.name,b.name,s.unattended,s.status FROM sessions s JOIN devices a ON a.id=s.caller JOIN devices b ON b.id=s.target WHERE s.status<2 AND s.expires>? ORDER BY s.expires DESC LIMIT 100")?;
    let mut rows = statement.query([time])?;
    let mut has_sessions = false;
    while let Some(row) = rows.next()? {
        has_sessions = true;
        let id = escape(&row.get::<_, String>(0)?);
        let from = escape(&row.get::<_, String>(1)?);
        let to = escape(&row.get::<_, String>(2)?);
        let mode = if row.get::<_, bool>(3)? {
            "无人值守"
        } else {
            "有人值守"
        };
        let status = if row.get::<_, i64>(4)? == 0 {
            "等待确认"
        } else {
            "已授权"
        };
        write!(
            body,
            r#"<tr><td>{from} → {to}</td><td>{mode}</td><td>{status}</td><td><form method="post" action="/admin/sessions/{id}/end">{hidden}<button>结束</button></form></td></tr>"#
        )?;
    }
    if !has_sessions {
        body.push_str("<tr><td colspan=\"4\" class=\"muted\">暂无活动会话，新的远程请求会显示在这里。</td></tr>");
    }
    body.push_str("</table></div><h2>注册账号和设备</h2><div class=\"panel table\"><table><tr><th>邮箱</th><th>有效设备数</th><th>在线设备数</th></tr>");
    let mut statement = db.prepare("SELECT a.email,COUNT(d.id),COUNT(CASE WHEN d.seen>? THEN 1 END) FROM accounts a LEFT JOIN devices d ON a.email=d.email AND d.expires>? WHERE a.email NOT LIKE 'guest:%' GROUP BY a.email ORDER BY a.email LIMIT 100")?;
    let mut rows = statement.query(params![time - 10, time])?;
    while let Some(row) = rows.next()? {
        let email = escape(&row.get::<_, String>(0)?);
        let count: u64 = row.get(1)?;
        let online: u64 = row.get(2)?;
        write!(
            body,
            "<tr><td>{email}</td><td>{count}</td><td>{online}</td></tr>"
        )?;
    }
    body.push_str("</table></div><p class=\"muted\">每张表最多显示 100 条记录。</p>");
    Ok(body)
}

#[derive(serde::Deserialize)]
struct PasswordForm {
    csrf: String,
    #[serde(default)]
    current_password: String,
    new_password: String,
    confirm_password: String,
}
fn password_form(csrf: &str, forced: bool, notice: &str) -> Response {
    safe(page(
        "修改账号密码",
        &format!(
            r#"<section class="panel login"><header>SNOWRC / 账号安全</header><h1>{}</h1><p class="muted">完成修改后请使用新密码重新登录网页或客户端。新密码至少 8 个字符，强度达到中或高即可。</p><p class="bad">{}</p><form method="post" action="/admin/password"><input type="hidden" name="csrf" value="{}"><label>当前密码<input name="current_password" type="password" maxlength="128" autocomplete="current-password" {}></label><label>新密码<input name="new_password" data-new-password aria-describedby="password-strength" type="password" required minlength="8" maxlength="128" autocomplete="new-password"></label><output id="password-strength" aria-live="polite"></output><label>确认新密码<input name="confirm_password" type="password" required minlength="8" maxlength="128" autocomplete="new-password"></label><button>修改密码并重新登录</button></form><form method="post" action="/admin/logout"><input type="hidden" name="csrf" value="{}"><p><button>取消登录</button></p></form></section><script src="/assets/password-strength.js" defer></script>"#,
            if forced {
                "首次登录，必须修改密码"
            } else {
                "修改账号密码"
            },
            escape(notice),
            escape(csrf),
            if forced { "" } else { "required" },
            escape(csrf)
        ),
    ))
}
async fn password_page(State(admin): State<Arc<Admin>>, headers: HeaderMap) -> Response {
    let Some(session) = session(&admin, &headers) else {
        return safe(Redirect::to("/admin"));
    };
    if session.identity.is_none() {
        return safe(StatusCode::FORBIDDEN);
    }
    password_form(&session.csrf, session.must_change, "")
}
async fn change_password(
    State(admin): State<Arc<Admin>>,
    headers: HeaderMap,
    Form(form): Form<PasswordForm>,
) -> Response {
    let Some(session) = session(&admin, &headers) else {
        return safe(StatusCode::FORBIDDEN);
    };
    if !origin_ok(&admin, &headers) || session.csrf != form.csrf {
        return safe(StatusCode::FORBIDDEN);
    }
    let Some((email, revision)) = session.identity else {
        return safe(StatusCode::FORBIDDEN);
    };
    if form.new_password != form.confirm_password {
        return password_form(&session.csrf, session.must_change, "两次输入的新密码不一致");
    }
    let account = email.clone();
    let worker = admin.clone();
    let result = tokio::task::spawn_blocking(move || {
        let store = worker.store.lock().map_err(|_| INTERNAL)?;
        identity::rotate(
            &store.db,
            &account,
            revision,
            (!session.must_change).then_some(form.current_password.as_str()),
            &form.new_password,
        )
    })
    .await;
    match result {
        Ok(Ok(())) => {
            if let Ok(mut sessions) = admin.sessions.lock() {
                sessions.retain(|_, s| s.identity.as_ref().is_none_or(|(e, _)| e != &email));
            }
            set_cookie("", 0)
        }
        Ok(Err(error)) => password_form(&session.csrf, session.must_change, error.1),
        _ => safe(StatusCode::INTERNAL_SERVER_ERROR),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    #[ignore = "exports sanitized local HTML for visual inspection"]
    async fn export_admin_visual_previews() {
        let folder =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target/admin-ui-preview");
        std::fs::create_dir_all(&folder).unwrap();
        for (name, response) in [
            ("login", login_page(StatusCode::OK, "")),
            ("password", password_form("preview-only", true, "")),
        ] {
            let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
                .await
                .unwrap();
            std::fs::write(folder.join(format!("{name}.html")), bytes).unwrap();
        }
        let body = dashboard(&fixture(), "preview-only").unwrap();
        std::fs::write(folder.join("dashboard.html"), page("服务概况", &body).0).unwrap();
    }
    fn fixture() -> Arc<Admin> {
        let store = Store::new(
            Connection::open_in_memory().unwrap(),
            Config {
                stun: None,
                turn: None,
            },
        )
        .unwrap();
        identity::bootstrap(&store.db, "admin@example.test", "admin").unwrap();
        Arc::new(Admin {
            store: Arc::new(Mutex::new(store)),
            origin: "https://admin.example.test".into(),
            name: String::new(),
            hash: String::new(),
            attempts: Default::default(),
            sessions: Default::default(),
        })
    }
    fn origin() -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert(
            header::ORIGIN,
            HeaderValue::from_static("https://admin.example.test"),
        );
        h
    }
    async fn signed(admin: Arc<Admin>, password: &str) -> HeaderMap {
        let response = login(
            State(admin),
            origin(),
            Form(LoginForm {
                username: "admin@example.test".into(),
                password: password.into(),
            }),
        )
        .await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        let cookie = response.headers()[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_owned();
        let mut h = origin();
        h.insert(header::COOKIE, HeaderValue::from_str(&cookie).unwrap());
        h
    }
    #[tokio::test]
    async fn admin_forms_preserve_same_origin_and_reject_untrusted_submissions() {
        let admin = fixture();
        let response = index(State(admin.clone()), HeaderMap::new()).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::REFERRER_POLICY], "same-origin");
        for value in [None, Some("null"), Some("https://other.example.test")] {
            let mut headers = HeaderMap::new();
            if let Some(value) = value {
                headers.insert(header::ORIGIN, HeaderValue::from_static(value));
            }
            let response = login(
                State(admin.clone()),
                headers,
                Form(LoginForm {
                    username: "admin@example.test".into(),
                    password: "admin".into(),
                }),
            )
            .await;
            assert_eq!(response.status(), StatusCode::FORBIDDEN);
            assert!(!response.headers().contains_key(header::SET_COOKIE));
        }
        assert!(admin.attempts.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn first_web_login_has_no_admin_actions_until_password_rotation() {
        let admin = fixture();
        let headers = signed(admin.clone(), "admin").await;
        let s = session(&admin, &headers).unwrap();
        assert!(s.must_change);
        let response = index(State(admin.clone()), headers.clone()).await;
        assert_eq!(response.headers()[header::LOCATION], "/admin/password");
        assert_eq!(
            end(
                State(admin.clone()),
                headers.clone(),
                Path(Uuid::new_v4().to_string()),
                Form(Action {
                    csrf: s.csrf.clone()
                })
            )
            .await
            .status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            change_password(
                State(admin.clone()),
                headers.clone(),
                Form(PasswordForm {
                    csrf: "bad".into(),
                    current_password: String::new(),
                    new_password: "new-password-2026".into(),
                    confirm_password: "new-password-2026".into()
                })
            )
            .await
            .status(),
            StatusCode::FORBIDDEN
        );
        let changed = change_password(
            State(admin.clone()),
            headers.clone(),
            Form(PasswordForm {
                csrf: s.csrf,
                current_password: String::new(),
                new_password: "new-password-2026".into(),
                confirm_password: "new-password-2026".into(),
            }),
        )
        .await;
        assert_eq!(changed.status(), StatusCode::SEE_OTHER);
        assert!(session(&admin, &headers).is_none());
        let headers = signed(admin.clone(), "new-password-2026").await;
        assert!(!session(&admin, &headers).unwrap().must_change);
        assert_eq!(index(State(admin), headers).await.status(), StatusCode::OK);
    }
    #[tokio::test]
    async fn client_tokens_never_authenticate_the_admin_browser() {
        let admin = fixture();
        identity::rotate(
            &admin.store.lock().unwrap().db,
            "admin@example.test",
            1,
            None,
            "new-password-2026",
        )
        .unwrap();
        let credentials: Credentials = serde_json::from_value(
            identity::device_login(
                &admin.store,
                "admin@example.test",
                "new-password-2026",
                "ordinary remote app",
            )
            .unwrap()
            .0,
        )
        .unwrap();
        let token = credentials.token;
        let mut headers = origin();
        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_str(&format!("Bearer {token}")).unwrap(),
        );
        headers.insert(
            header::COOKIE,
            HeaderValue::from_str(&format!("{COOKIE}={token}")).unwrap(),
        );
        assert!(session(&admin, &headers).is_none());
        assert_eq!(
            end(
                State(admin.clone()),
                headers,
                Path(Uuid::new_v4().to_string()),
                Form(Action {
                    csrf: "forged".into()
                })
            )
            .await
            .status(),
            StatusCode::FORBIDDEN
        );
        let normal_hash = Argon2::default()
            .hash_password(b"normal-password-2026", &SaltString::generate(&mut OsRng))
            .unwrap()
            .to_string();
        admin
            .store
            .lock()
            .unwrap()
            .db
            .execute(
                "INSERT INTO accounts VALUES ('user@example.test',?)",
                [normal_hash],
            )
            .unwrap();
        let response = login(
            State(admin),
            origin(),
            Form(LoginForm {
                username: "user@example.test".into(),
                password: "normal-password-2026".into(),
            }),
        )
        .await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }
}
