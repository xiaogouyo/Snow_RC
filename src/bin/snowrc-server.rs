use std::{
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, ensure};
use argon2::{
    Argon2, PasswordHash, PasswordHasher, PasswordVerifier,
    password_hash::{SaltString, rand_core::OsRng},
};
use axum::{
    Json, Router,
    extract::{ConnectInfo, DefaultBodyLimit, State},
    http::{HeaderMap, StatusCode},
    routing::post,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use hmac::{Hmac, Mac};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use sha1::Sha1;
use sha2::{Digest, Sha256};
use snow_rc::protocol::{AssistanceCode, Credentials, Device, IceServer, Request, Session, Status};
use std::net::SocketAddr;
use uuid::Uuid;

#[path = "snowrc-server/admin.rs"]
mod admin;
#[path = "snowrc-server/auth.rs"]
mod auth;
#[path = "snowrc-server/identity.rs"]
mod identity;
#[path = "snowrc-server/mail.rs"]
mod mail;
#[path = "snowrc-server/reconnect.rs"]
mod reconnect;
#[path = "snowrc-server/risk.rs"]
mod risk;

type Reply = Result<Json<Value>, Failure>;

#[derive(Debug)]
struct Failure(StatusCode, &'static str);

impl From<rusqlite::Error> for Failure {
    fn from(error: rusqlite::Error) -> Self {
        eprintln!("Database error: {error}");
        Self(StatusCode::INTERNAL_SERVER_ERROR, "database error")
    }
}

impl axum::response::IntoResponse for Failure {
    fn into_response(self) -> axum::response::Response {
        (self.0, Json(json!({"error": self.1}))).into_response()
    }
}

const DENIED: Failure = Failure(StatusCode::FORBIDDEN, "device or session not authorized");
const BAD: Failure = Failure(StatusCode::BAD_REQUEST, "invalid request");
const LOGIN: Failure = Failure(
    StatusCode::UNAUTHORIZED,
    "invalid login or expired device credentials",
);
const CONFLICT: Failure = Failure(StatusCode::CONFLICT, "request conflicts with current state");
const INTERNAL: Failure = Failure(StatusCode::INTERNAL_SERVER_ERROR, "internal error");
const BUSY: Failure = Failure(StatusCode::TOO_MANY_REQUESTS, "guest capacity reached");
const GUEST_PREFIX: &str = "guest:";

struct Config {
    stun: Option<String>,
    turn: Option<(Vec<String>, String)>,
}

struct Store {
    db: Connection,
    config: Config,
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

fn token_hash(token: &str) -> Vec<u8> {
    Sha256::digest(token.as_bytes()).to_vec()
}

fn read_session(row: &rusqlite::Row<'_>) -> rusqlite::Result<Session> {
    Ok(Session {
        resume_control: row.get(10)?,
        h264: row.get(9)?,
        id: row.get(0)?,
        caller: row.get(1)?,
        target: row.get(2)?,
        unattended: row.get(3)?,
        camera: row.get(7)?,
        invitation: row.get(8)?,
        status: match row.get::<_, i64>(4)? {
            0 => Status::Pending,
            1 => Status::Approved,
            _ => Status::Closed,
        },
        offer: row.get(5)?,
        answer: row.get(6)?,
    })
}

impl Store {
    fn new(db: Connection, config: Config) -> Result<Self> {
        db.execute_batch("PRAGMA foreign_keys = ON;
            CREATE TABLE IF NOT EXISTS accounts(email TEXT PRIMARY KEY, password TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS devices(id TEXT PRIMARY KEY, email TEXT NOT NULL REFERENCES accounts(email),
                name TEXT NOT NULL, token BLOB NOT NULL UNIQUE, expires INTEGER NOT NULL, seen INTEGER NOT NULL);
            CREATE INDEX IF NOT EXISTS devices_email ON devices(email);
            CREATE TABLE IF NOT EXISTS trust(target TEXT NOT NULL REFERENCES devices(id), caller TEXT NOT NULL REFERENCES devices(id), PRIMARY KEY(target,caller));
            CREATE TABLE IF NOT EXISTS camera_trust(target TEXT NOT NULL, caller TEXT NOT NULL, PRIMARY KEY(target,caller),
                FOREIGN KEY(target,caller) REFERENCES trust(target,caller) ON DELETE CASCADE);
            CREATE TEMP TABLE receiver_presence(device TEXT NOT NULL, camera INTEGER NOT NULL, seen INTEGER NOT NULL, PRIMARY KEY(device,camera));
            CREATE TABLE IF NOT EXISTS sessions(id TEXT PRIMARY KEY, caller TEXT NOT NULL REFERENCES devices(id),
                target TEXT NOT NULL REFERENCES devices(id), unattended INTEGER NOT NULL, status INTEGER NOT NULL,
                expires INTEGER NOT NULL, offer TEXT, answer TEXT);
            CREATE INDEX IF NOT EXISTS sessions_target ON sessions(target,status,expires);
            CREATE TABLE IF NOT EXISTS h264_sessions(session TEXT PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE);
            CREATE TABLE IF NOT EXISTS grant_requests(session TEXT PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE);
            CREATE TABLE IF NOT EXISTS assistance_codes(device TEXT PRIMARY KEY REFERENCES devices(id) ON DELETE CASCADE,
                digest BLOB NOT NULL UNIQUE, expires INTEGER NOT NULL);
            CREATE TABLE IF NOT EXISTS guest_relay_leases(session TEXT PRIMARY KEY, expires INTEGER NOT NULL);
            CREATE TABLE IF NOT EXISTS guest_origins(device TEXT PRIMARY KEY REFERENCES devices(id) ON DELETE CASCADE, network BLOB NOT NULL);
            CREATE INDEX IF NOT EXISTS guest_origins_network ON guest_origins(network);")?;
        db.execute_batch("CREATE TABLE IF NOT EXISTS session_media(session TEXT PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE,camera INTEGER NOT NULL CHECK(camera IN (0,1)));")?;
        auth::schema(&db)?;
        db.execute_batch("CREATE TABLE IF NOT EXISTS invitation_sessions(session TEXT PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE);")?;
        identity::schema(&db)?;
        reconnect::schema(&db)?;
        Ok(Self { db, config })
    }

    fn call(
        &self,
        request: Request,
        bearer: Option<&str>,
        public_guest: bool,
        address: std::net::IpAddr,
    ) -> Reply {
        let time = now();
        if public_guest && !risk::guest_operation(&request) {
            return Err(DENIED);
        }
        match request {
            Request::Guest { name } => self.guest(&name, time, address),
            Request::Register {
                email,
                password,
                code,
            } => {
                let email = email.trim().to_ascii_lowercase();
                if !email.split_once('@').is_some_and(|(local, domain)| {
                    !local.is_empty() && domain.contains('.') && !domain.contains('@')
                }) || email.starts_with(GUEST_PREFIX)
                    || email.len() > 254
                    || email.chars().any(char::is_whitespace)
                {
                    return Err(BAD);
                }
                identity::validate_new_password(&password)?;
                auth::verify_code(&self.db, &email, "register", &[], &code)?;
                let password = Argon2::default()
                    .hash_password(password.as_bytes(), &SaltString::generate(&mut OsRng))
                    .map_err(|_| INTERNAL)?
                    .to_string();
                let tx = self.db.unchecked_transaction()?;
                if tx.execute(
                    "INSERT OR IGNORE INTO accounts VALUES (?,?)",
                    params![email, password],
                )? == 0
                {
                    return Err(CONFLICT);
                }
                auth::consume_code(&tx, &email, "register", &[])?;
                tx.commit()?;
                Ok(Json(json!({})))
            }
            Request::Login { .. } => Err(BAD), // Dispatched outside the store lock by handle.
            request => {
                let bearer = bearer.filter(|value| value.len() == 64).ok_or(LOGIN)?;
                let (device, email): (String, String) = self
                    .db
                    .query_row(
                        "SELECT id,email FROM devices WHERE token=? AND expires>?",
                        params![token_hash(bearer), time],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                    .optional()?
                    .ok_or(LOGIN)?;
                if public_guest && !email.starts_with(GUEST_PREFIX) {
                    return Err(DENIED);
                }
                if identity::security(&self.db, &email)?.must_change {
                    return Err(Failure(
                        StatusCode::PRECONDITION_REQUIRED,
                        "首次登录必须修改密码",
                    ));
                }
                self.db.execute(
                    "UPDATE devices SET seen=? WHERE id=?",
                    params![time, device],
                )?;
                self.authorized(request, &device, &email, time)
            }
        }
    }

    fn guest(&self, name: &str, time: i64, address: std::net::IpAddr) -> Reply {
        let name = name.trim();
        if name.is_empty() || name.len() > 80 || name.chars().any(char::is_control) {
            return Err(BAD);
        }
        let tx = self.db.unchecked_transaction()?;
        tx.execute("DELETE FROM sessions WHERE caller IN (SELECT id FROM devices WHERE email LIKE 'guest:%' AND expires<=?1)
            OR target IN (SELECT id FROM devices WHERE email LIKE 'guest:%' AND expires<=?1)", [time])?;
        tx.execute(
            "DELETE FROM devices WHERE email LIKE 'guest:%' AND expires<=?",
            [time],
        )?;
        tx.execute("DELETE FROM accounts WHERE email LIKE 'guest:%' AND NOT EXISTS (SELECT 1 FROM devices WHERE devices.email=accounts.email)", [])?;
        let count: u32 = tx.query_row(
            "SELECT COUNT(*) FROM devices WHERE email LIKE 'guest:%'",
            [],
            |row| row.get(0),
        )?;
        let network = token_hash(&risk::network(address).to_string());
        let from_network: u32 = tx.query_row(
            "SELECT COUNT(*) FROM guest_origins WHERE network=?",
            [&network],
            |row| row.get(0),
        )?;
        if count >= 128 || from_network >= 12 {
            tx.commit()?;
            return Err(BUSY);
        }
        let device = Uuid::new_v4().to_string();
        let email = format!("{GUEST_PREFIX}{device}");
        let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
        tx.execute("INSERT INTO accounts VALUES (?,'!')", [&email])?;
        tx.execute(
            "INSERT INTO devices VALUES (?,?,?,?,?,?)",
            params![device, email, name, token_hash(&token), time + 3600, time],
        )?;
        tx.execute(
            "INSERT INTO guest_origins VALUES (?,?)",
            params![device, network],
        )?;
        tx.commit()?;
        Ok(Json(json!(Credentials { device, token })))
    }

    fn session(&self, id: &str, device: &str, time: i64) -> Result<Session, Failure> {
        self.db.query_row("SELECT id,caller,target,unattended,CASE WHEN expires<=? THEN 2 ELSE status END,
            CASE WHEN expires>? AND status=1 THEN offer END, CASE WHEN expires>? AND status=1 THEN answer END,
            COALESCE((SELECT camera FROM session_media WHERE session=sessions.id),0),
            EXISTS(SELECT 1 FROM invitation_sessions WHERE session=sessions.id),
            EXISTS(SELECT 1 FROM h264_sessions WHERE session=sessions.id),
            (SELECT control FROM session_reconnect WHERE session=sessions.id AND resumed=1 AND expires>?1)
            FROM sessions WHERE id=? AND (caller=? OR target=?)", params![time,time,time,id,device,device], read_session)
            .optional()?.ok_or(DENIED)
    }

    fn same_account(&self, id: &str, email: &str, time: i64) -> Result<(), Failure> {
        if self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM devices WHERE id=? AND email=? AND expires>?)",
            params![id, email, time],
            |row| row.get(0),
        )? {
            Ok(())
        } else {
            Err(DENIED)
        }
    }

    fn authorized(&self, request: Request, device: &str, email: &str, time: i64) -> Reply {
        let guest = email.starts_with(GUEST_PREFIX);
        match request {
            Request::PrepareUpdate => self.prepare_update(device, time),
            Request::UpdateWindow { id } => self.update_window(&id, device, time),
            Request::AllowReconnect { id, control } => {
                self.allow_reconnect(&id, device, control, time)
            }
            Request::Reconnect { id } => self.reconnect(&id, device, time),
            Request::Suspend { id } => self.suspend(&id, device, time),
            Request::IssueCode if !guest => Err(DENIED),
            Request::IssueCode | Request::CreateInvitation { .. } => {
                let mut code = Uuid::new_v4().simple().to_string()[..20].to_uppercase();
                let replace_pending = matches!(
                    &request,
                    Request::CreateInvitation {
                        replace_pending: true,
                        ..
                    }
                );
                if let Request::CreateInvitation {
                    verification: Some(value),
                    ..
                } = request
                {
                    if !snow_rc::protocol::valid_verification(&value) {
                        return Err(BAD);
                    }
                    code.replace_range(12.., &value.to_ascii_uppercase());
                }
                let tx = self.db.unchecked_transaction()?;
                tx.execute(
                    "INSERT INTO assistance_codes VALUES (?,?,?) ON CONFLICT(device)
                    DO UPDATE SET digest=excluded.digest, expires=excluded.expires",
                    params![device, token_hash(&code), time + 300],
                )?;
                if replace_pending {
                    tx.execute("UPDATE sessions SET status=2 WHERE target=? AND status=0 AND (? OR id IN (SELECT session FROM invitation_sessions))", params![device, guest])?;
                }
                tx.commit()?;
                Ok(Json(json!(AssistanceCode {
                    code,
                    valid_for: 300
                })))
            }
            Request::CancelCode => {
                let tx = self.db.unchecked_transaction()?;
                tx.execute("DELETE FROM assistance_codes WHERE device=?", [device])?;
                tx.execute(
                    "UPDATE sessions SET status=2 WHERE target=? AND status=0 AND (? OR id IN (SELECT session FROM invitation_sessions))",
                    params![device, guest],
                )?;
                tx.commit()?;
                Ok(Json(json!({})))
            }
            Request::JoinCode { code, camera } => {
                let code: String = code
                    .chars()
                    .filter(|value| !value.is_ascii_whitespace() && *value != '-')
                    .collect::<String>()
                    .to_ascii_uppercase();
                if code.len() != 20 || !code.bytes().all(|value| value.is_ascii_hexdigit()) {
                    return Err(BAD);
                }
                let tx = self.db.unchecked_transaction()?;
                let target: String = tx
                    .query_row(
                        "SELECT c.device FROM assistance_codes c JOIN devices d ON d.id=c.device
                    WHERE c.digest=? AND c.expires>?2 AND d.expires>?2 AND c.device<>?3",
                        params![token_hash(&code), time, device],
                        |row| row.get(0),
                    )
                    .optional()?
                    .ok_or(DENIED)?;
                let busy: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM sessions WHERE status<2 AND expires>?1
                    AND (caller IN (?2,?3) OR target IN (?2,?3))
                    AND (COALESCE((SELECT camera FROM session_media WHERE session=sessions.id),0)=?4
                         OR NOT(caller=?2 AND target=?3)))",
                    params![time, device, target, camera],
                    |row| row.get(0),
                )?;
                if busy && camera {
                    return Err(CONFLICT);
                }
                tx.execute("DELETE FROM assistance_codes WHERE device=?", [&target])?;
                let id = Uuid::new_v4().to_string();
                if !camera {
                    reconnect::supersede_desktop(&tx, &target, &id, false)?;
                }
                tx.execute(
                    "INSERT INTO sessions VALUES (?,?,?,0,0,?,NULL,NULL)",
                    params![id, device, target, time + 90],
                )?;
                tx.execute("INSERT INTO invitation_sessions VALUES (?)", [&id])?;
                tx.execute(
                    "INSERT INTO session_media VALUES (?,?)",
                    params![id, camera],
                )?;
                tx.commit()?;
                Ok(Json(json!(self.session(&id, device, time)?)))
            }
            Request::Trust { .. } | Request::Begin { .. } if guest => Err(DENIED),
            Request::Devices => {
                let mut statement = self.db.prepare("SELECT id,name,seen>? FROM devices WHERE email=? AND expires>? ORDER BY name,id")?;
                let devices = statement
                    .query_map(params![time - 10, email, time], |row| {
                        Ok(Device {
                            id: row.get(0)?,
                            name: row.get(1)?,
                            online: row.get(2)?,
                        })
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(Json(json!(devices)))
            }
            Request::BindInstallation { installation } => {
                if guest || installation.len()!=32 || !installation.bytes().all(|b| b.is_ascii_hexdigit()) { return Err(BAD); }
                self.db.execute("INSERT INTO device_installations VALUES (?,?,?) ON CONFLICT(email,installation) DO NOTHING", params![email,token_hash(&installation),device])?;
                Ok(Json(json!({})))
            }
            Request::RevokeDevice { device: target } => {
                if guest { return Err(DENIED); }
                if target.len() != 36 || Uuid::parse_str(&target).is_err() { return Err(BAD); }
                // Idempotent: a repeat call after the row is gone is still success,
                // so an offline uninstall can retry once the device is back online.
                if self.db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM devices WHERE id=? AND email=?)",
                    params![target, email],
                    |row| row.get::<_, bool>(0),
                )? {
                    let tx = self.db.unchecked_transaction()?;
                    // These tables do not cascade from sessions/devices.
                    tx.execute(
                        "DELETE FROM guest_relay_leases WHERE session IN (SELECT id FROM sessions WHERE caller=?1 OR target=?1)",
                        [&target],
                    )?;
                    tx.execute("DELETE FROM receiver_presence WHERE device=?", [&target])?;
                    tx.execute(
                        "DELETE FROM camera_trust WHERE target=?1 OR caller=?1",
                        [&target],
                    )?;
                    tx.execute("DELETE FROM trust WHERE target=?1 OR caller=?1", [&target])?;
                    tx.execute("DELETE FROM sessions WHERE caller=?1 OR target=?1", [&target])?;
                    tx.execute("DELETE FROM device_installations WHERE device=?", [&target])?;
                    tx.execute(
                        "DELETE FROM devices WHERE id=? AND email=?",
                        params![target, email],
                    )?;
                    tx.commit()?;
                }
                Ok(Json(json!({})))
            }
            Request::Trust {
                device: caller,
                enabled,
                camera,
            } => {
                if device == caller {
                    return Err(BAD);
                }
                let tx = self.db.unchecked_transaction()?;
                if enabled {
                    self.same_account(&caller, email, time)?;
                    tx.execute(
                        "INSERT OR IGNORE INTO trust VALUES (?,?)",
                        params![device, caller],
                    )?;
                } else {
                    tx.execute(
                        "DELETE FROM trust WHERE target=? AND caller=?",
                        params![device, caller],
                    )?;
                }
                if enabled && camera {
                    tx.execute(
                        "INSERT OR IGNORE INTO camera_trust VALUES (?,?)",
                        params![device, caller],
                    )?;
                } else {
                    tx.execute(
                        "DELETE FROM camera_trust WHERE target=? AND caller=?",
                        params![device, caller],
                    )?;
                    tx.execute("UPDATE sessions SET status=2,offer=NULL,answer=NULL WHERE target=?1 AND caller=?2 AND unattended=1
                        AND (?3=0 OR EXISTS(SELECT 1 FROM session_media WHERE session=sessions.id AND camera=1))", params![device,caller,enabled])?;
                }
                tx.commit()?;
                Ok(Json(json!({"camera": enabled && camera})))
            }
            Request::Begin {
                prefer_grant: _,
                target,
                unattended,
                camera,
            } => {
                if target == device || (camera && unattended) {
                    return Err(BAD);
                }
                self.same_account(&target, email, time)?;
                let ready: bool = self.db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM receiver_presence WHERE device=?1 AND camera=?2 AND seen>?3)",
                    params![target, camera, time-10], |row| row.get(0))?;
                if unattended && !ready {
                    return Err(DENIED);
                }
                let unattended = ready;
                if camera && self.db.query_row("SELECT EXISTS(SELECT 1 FROM sessions WHERE target=?1 AND caller=?2 AND status<2 AND expires>?3 AND COALESCE((SELECT camera FROM session_media WHERE session=sessions.id),0)=?4)", params![target,device,time,camera], |row| row.get(0))? { return Err(CONFLICT); }
                self.db
                    .execute("DELETE FROM sessions WHERE expires<?", [time - 86400])?;
                let id = Uuid::new_v4().to_string();
                let tx = self.db.unchecked_transaction()?;
                if !camera {
                    reconnect::supersede_desktop(&tx, &target, &id, unattended)?;
                }
                tx.execute(
                    "INSERT INTO sessions VALUES (?,?,?,?,0,?,NULL,NULL)",
                    params![id, device, target, unattended, time + 90],
                )?;
                tx.execute(
                    "INSERT INTO session_media VALUES (?,?)",
                    params![id, camera],
                )?;
                if !unattended {
                    // The authorized receiver may send its first heartbeat just
                    // after Begin, especially after a service/server restart.
                    // Retain the caller's preference while permission is pending.
                    // Pending still verifies the authenticated target's readiness
                    // and the current per-device grants before promotion.
                    tx.execute("INSERT INTO grant_requests VALUES (?)", [&id])?;
                }
                tx.commit()?;
                Ok(Json(json!(self.session(&id, device, time)?)))
            }
            Request::Pending { ready } => {
                if matches!(ready, Some(snow_rc::protocol::Receiver::Disabled)) {
                    if guest {
                        return Err(DENIED);
                    }
                    let tx = self.db.unchecked_transaction()?;
                    tx.execute("DELETE FROM receiver_presence WHERE device=?", [device])?;
                    tx.execute("DELETE FROM session_reconnect WHERE session IN (SELECT id FROM sessions WHERE target=?)",[device])?;
                    tx.execute("UPDATE sessions SET status=2,offer=NULL,answer=NULL WHERE target=? AND unattended=1 AND status<2", [device])?;
                    tx.commit()?;
                    return Ok(Json(json!([])));
                }
                if let Some(receiver) = ready {
                    if guest {
                        return Err(DENIED);
                    }
                    let camera = matches!(receiver, snow_rc::protocol::Receiver::Camera);
                    let tx = self.db.unchecked_transaction()?;
                    tx.execute("INSERT INTO receiver_presence VALUES (?,?,?) ON CONFLICT(device,camera) DO UPDATE SET seen=excluded.seen",
                        params![device, camera, time])?;
                    tx.execute("UPDATE sessions SET unattended=1 WHERE target=?1 AND status=0
                        AND expires>?2 AND unattended=0 AND id IN (SELECT session FROM grant_requests)
                        AND EXISTS(SELECT 1 FROM session_media WHERE session=sessions.id AND camera=?3)
                        AND EXISTS(SELECT 1 FROM devices c JOIN devices h ON c.email=h.email WHERE c.id=sessions.caller AND h.id=?1 AND c.expires>?2 AND h.expires>?2)",
                        params![device,time,camera])?;
                    tx.commit()?;
                }
                let mut statement = self.db.prepare("SELECT id,caller,target,unattended,status,NULL,NULL,COALESCE((SELECT camera FROM session_media WHERE session=sessions.id),0),EXISTS(SELECT 1 FROM invitation_sessions WHERE session=sessions.id),0,(SELECT control FROM session_reconnect WHERE session=sessions.id AND resumed=1 AND expires>?2) FROM sessions WHERE target=?1 AND status=0 AND expires>?2 ORDER BY expires LIMIT 20")?;
                let sessions = statement
                    .query_map(params![device, time], read_session)?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(Json(json!(sessions)))
            }
            Request::Decide { id, accept, h264 } => {
                let session = self.session(&id, device, time)?;
                if session.target != device {
                    return Err(DENIED);
                }
                if session.status != Status::Pending {
                    return Err(CONFLICT);
                }
                if !accept {
                    self.revoke_reconnect(&id)?;
                }
                let tx = self.db.unchecked_transaction()?;
                if accept && !session.camera {
                    reconnect::supersede_desktop(&tx, &session.target, &id, true)?;
                }
                if accept && h264 {
                    tx.execute("INSERT INTO h264_sessions(session) VALUES (?)", [&id])?;
                }
                tx.execute(
                    "UPDATE sessions SET status=?,expires=? WHERE id=?",
                    params![if accept { 1 } else { 2 }, time + 180, id],
                )?;
                tx.commit()?;
                Ok(Json(json!(self.session(&id, device, time)?)))
            }
            Request::InputPermission { id } => {
                self.input_permission(&id, device, time)
            }
            Request::Session { id } => {
                let session = self.session(&id, device, time)?;
                // Only the live, explicitly approved sharing device can renew a media
                // lease after negotiation. The viewer cannot keep a missing host alive.
                if session.target == device
                    && session.status == Status::Approved
                    && session.offer.is_some()
                    && session.answer.is_some()
                {
                    self.db.execute("UPDATE sessions SET expires=? WHERE id=? AND status=1 AND expires>? AND expires<?",params![time+180,id,time,time+120])?;
                    self.db.execute("UPDATE session_reconnect SET expires=MAX(expires,?1) WHERE session=?2 AND successor IS NULL", params![time+20,id])?;
                }
                Ok(Json(json!(session)))
            }
            Request::Offer { id, sdp } => self.signal(id, sdp, device, time, true),
            Request::Answer { id, sdp } => self.signal(id, sdp, device, time, false),
            Request::End { id } => {
                self.session(&id, device, time)?;
                self.revoke_reconnect(&id)?;
                self.db.execute(
                    "UPDATE sessions SET status=2,offer=NULL,answer=NULL WHERE id=?",
                    [&id],
                )?;
                Ok(Json(json!({})))
            }
            Request::Ice { id } => {
                let session = self.session(&id, device, time)?;
                if session.status != Status::Approved {
                    return Err(DENIED);
                }
                let mut servers = Vec::new();
                if let Some(stun) = &self.config.stun {
                    servers.push(IceServer {
                        urls: vec![stun.clone()],
                        username: String::new(),
                        credential: String::new(),
                    });
                }
                if let Some((urls, secret)) = &self.config.turn {
                    let expires = if guest || session.invitation {
                        self.db
                            .execute("DELETE FROM guest_relay_leases WHERE expires<=?", [time])?;
                        let lease: Option<i64> = self
                            .db
                            .query_row(
                                "SELECT expires FROM guest_relay_leases WHERE session=?",
                                [&id],
                                |row| row.get(0),
                            )
                            .optional()?;
                        match lease {
                            Some(expires) => expires,
                            None => {
                                let active: u32 = self.db.query_row(
                                    "SELECT COUNT(*) FROM guest_relay_leases",
                                    [],
                                    |row| row.get(0),
                                )?;
                                if active >= 4 {
                                    return Ok(Json(json!(servers)));
                                }
                                let expires = time + 300;
                                self.db.execute(
                                    "INSERT INTO guest_relay_leases VALUES (?,?)",
                                    params![id, expires],
                                )?;
                                expires
                            }
                        }
                    } else {
                        time + 300
                    };
                    let username = format!("{expires}:{device}");
                    let mut mac =
                        Hmac::<Sha1>::new_from_slice(secret.as_bytes()).map_err(|_| INTERNAL)?;
                    mac.update(username.as_bytes());
                    servers.push(IceServer {
                        urls: urls.clone(),
                        username,
                        credential: STANDARD.encode(mac.finalize().into_bytes()),
                    });
                }
                Ok(Json(json!(servers)))
            }
            _ => Err(BAD),
        }
    }

    fn signal(&self, id: String, sdp: String, device: &str, time: i64, offer: bool) -> Reply {
        let session = self.session(&id, device, time)?;
        if session.status != Status::Approved
            || if offer {
                session.caller != device
            } else {
                session.target != device
            }
        {
            return Err(DENIED);
        }
        if sdp.len() > 48 * 1024 || !sdp.starts_with("v=0") {
            return Err(BAD);
        }
        let sql = if offer {
            "UPDATE sessions SET offer=? WHERE id=? AND offer IS NULL"
        } else {
            "UPDATE sessions SET answer=? WHERE id=? AND answer IS NULL AND offer IS NOT NULL"
        };
        if self.db.execute(sql, params![sdp, id])? == 0 {
            return Err(CONFLICT);
        }
        Ok(Json(json!({})))
    }
}

#[derive(Clone)]
struct RpcState {
    store: Arc<Mutex<Store>>,
    risk: Arc<Mutex<risk::Limiter>>,
    slots: Arc<tokio::sync::Semaphore>,
    guest_slots: Arc<tokio::sync::Semaphore>,
    trust_local_proxy: bool,
}

async fn handle(
    State(state): State<RpcState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    uri: axum::http::Uri,
    headers: HeaderMap,
    Json(request): Json<Request>,
) -> Reply {
    let public_guest = uri.path() == "/v1/guest";
    let public_account = uri.path() == "/v1/auth/client";
    if public_account
        && matches!(
            request,
            Request::Guest { .. } | Request::Register { .. } | Request::IssueCode
        )
    {
        return Err(DENIED);
    }
    if public_guest && !risk::guest_operation(&request) {
        return Err(DENIED);
    }
    let bearer = headers
        .get("authorization")
        .and_then(|header| header.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .map(str::to_owned);
    let address = risk::client_ip(peer.ip(), &headers, state.trust_local_proxy);
    if matches!(request, Request::Register { .. } | Request::Login { .. }) {
        auth::limit_account(&state.store.lock().map_err(|_| INTERNAL)?.db, address)?;
    }
    if (public_guest
        || public_account
        || matches!(
            request,
            Request::Guest { .. }
                | Request::IssueCode
                | Request::CreateInvitation { .. }
                | Request::JoinCode { .. }
        ))
        && !state
            .risk
            .lock()
            .map_err(|_| INTERNAL)?
            .allow(address, &request, bearer.as_deref())
    {
        return Err(Failure(
            StatusCode::TOO_MANY_REQUESTS,
            "too many guest requests; try again later",
        ));
    }
    let guest_permit = if public_guest {
        Some(
            state
                .guest_slots
                .clone()
                .try_acquire_owned()
                .map_err(|_| BUSY)?,
        )
    } else {
        None
    };
    let permit = state.slots.try_acquire_owned().map_err(|_| BUSY)?;
    if let Request::Login {
        email,
        password,
        name,
        installation,
        previous,
    } = request
    {
        return identity::login_job(move || {
            let _permit = permit;
            identity::device_login_reuse(&state.store, &email, &password, &name, installation.as_deref(), previous.as_ref())
        })
        .await;
    }
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let _guest_permit = guest_permit;
        let store=state.store.lock().map_err(|_| INTERNAL)?;
        if public_account {
            let token=bearer.as_deref().ok_or(LOGIN)?;
            let allowed:bool=store.db.query_row("SELECT EXISTS(SELECT 1 FROM devices WHERE token=? AND expires>? AND email NOT LIKE 'guest:%')",params![token_hash(token),now()],|r|r.get(0))?;if !allowed{return Err(LOGIN);}
        }
        store.call(
            request,
            bearer.as_deref(),
            public_guest,
            address,
        )
    })
    .await
    .map_err(|_| INTERNAL)?
}

#[tokio::main]
async fn main() -> Result<()> {
    if std::env::args().nth(1).as_deref() == Some("hash-admin-password") {
        let password = if std::env::args().nth(2).as_deref() == Some("--stdin") {
            std::io::stdin()
                .lines()
                .next()
                .context("missing password")??
        } else {
            rpassword::prompt_password("Administrator password (at least 16 bytes): ")?
        };
        ensure!(
            password.len() >= 16 && password.len() <= 128,
            "invalid administrator password length"
        );
        println!(
            "{}",
            Argon2::default()
                .hash_password(password.as_bytes(), &SaltString::generate(&mut OsRng))
                .map_err(|_| anyhow::anyhow!("could not hash administrator password"))?
        );
        return Ok(());
    }
    let value = |name| std::env::var(name).ok().filter(|value| !value.is_empty());
    if std::env::args().nth(1).as_deref() == Some("bootstrap-admin") {
        let email = std::env::args()
            .nth(2)
            .context("bootstrap-admin requires an email")?;
        let password = if std::env::args().nth(3).as_deref() == Some("--stdin") {
            std::io::stdin()
                .lines()
                .next()
                .context("missing initial password")??
        } else {
            rpassword::prompt_password("Initial password (first login must change it): ")?
        };
        let db = Connection::open(value("SNOWRC_DB").unwrap_or_else(|| "snowrc.sqlite3".into()))?;
        let store = Store::new(
            db,
            Config {
                stun: None,
                turn: None,
            },
        )?;
        let created = identity::bootstrap(&store.db, &email, &password)?;
        println!(
            "Administrator identity {}",
            if created {
                "created; password change required"
            } else {
                "already exists; password unchanged"
            }
        );
        return Ok(());
    }
    let turn = match (value("SNOWRC_TURN_URLS"), value("SNOWRC_TURN_SECRET")) {
        (Some(urls), Some(secret)) => {
            ensure!(
                secret.len() >= 32,
                "TURN shared secret must have at least 32 bytes"
            );
            let urls: Vec<_> = urls.split(',').map(str::trim).map(str::to_owned).collect();
            ensure!(
                urls.iter()
                    .all(|url| url.starts_with("turn:") || url.starts_with("turns:")),
                "invalid TURN URL"
            );
            Some((urls, secret))
        }
        (None, None) => None,
        _ => anyhow::bail!("configure both TURN URLs and TURN secret"),
    };
    let stun = value("SNOWRC_STUN_URL");
    ensure!(
        stun.as_ref().is_none_or(|url| url.starts_with("stun:")),
        "invalid STUN URL"
    );
    let database = Connection::open(value("SNOWRC_DB").unwrap_or_else(|| "snowrc.sqlite3".into()))?;
    let store = Arc::new(Mutex::new(Store::new(database, Config { stun, turn })?));
    let listen: SocketAddr = value("SNOWRC_LISTEN")
        .unwrap_or_else(|| "127.0.0.1:8380".into())
        .parse()?;
    let trust_local_proxy = value("SNOWRC_TRUST_LOCAL_PROXY").as_deref() == Some("1");
    ensure!(
        !trust_local_proxy || listen.ip().is_loopback(),
        "trusted local proxy requires a loopback listener"
    );
    let state = RpcState {
        store: store.clone(),
        risk: Default::default(),
        slots: Arc::new(tokio::sync::Semaphore::new(32)),
        guest_slots: Arc::new(tokio::sync::Semaphore::new(8)),
        trust_local_proxy,
    };
    let app = Router::new()
        .route(
            "/health",
            axum::routing::get(|| async {
                axum::Json(serde_json::json!({
                    "service": "snowrc-coordination",
                    "status": "ok",
                    "version": env!("CARGO_PKG_VERSION")
                }))
            }),
        )
        .route("/v1/rpc", post(handle))
        .route("/v1/guest", post(handle))
        .route("/v1/auth/client", post(handle))
        .layer(DefaultBodyLimit::max(64 * 1024))
        .with_state(state);
    let app = app.merge(auth::init(store.clone(), trust_local_proxy)?);
    let app = match admin::init(store)? {
        Some(admin) => app.merge(admin),
        None => app,
    };
    let listener = tokio::net::TcpListener::bind(listen)
        .await
        .context("failed to bind Snow_RC server")?;
    println!("Snow_RC server listening on {}", listener.local_addr()?);
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await?;
    Ok(())
}

#[cfg(test)]
mod camera_session_tests {
    use super::*;

    #[test]
    fn guest_can_request_signed_in_desktop_only_with_current_invitation_and_host_approval()
    -> Result<()> {
        let store = Store::new(
            Connection::open_in_memory()?,
            Config {
                stun: None,
                turn: None,
            },
        )?;
        let ip = "127.0.0.1".parse()?;
        let token = "b".repeat(64);
        store
            .db
            .execute("INSERT INTO accounts VALUES ('host@example.test','!')", [])?;
        store.db.execute(
            "INSERT INTO devices VALUES ('host','host@example.test','host',?,?,?)",
            params![token_hash(&token), now() + 3600, now()],
        )?;
        let guest: Credentials = serde_json::from_value(
            store
                .call(
                    Request::Guest {
                        name: "viewer".into(),
                    },
                    None,
                    true,
                    ip,
                )
                .unwrap()
                .0,
        )?;
        let host = |request| store.call(request, Some(&token), false, ip);
        let visitor = |request| store.call(request, Some(&guest.token), true, ip);
        let issue = |value: &str| -> Result<AssistanceCode> {
            Ok(serde_json::from_value(
                host(Request::CreateInvitation {
                    verification: Some(value.into()),
                    replace_pending: true,
                })
                .unwrap()
                .0,
            )?)
        };
        let join = |code: &str| {
            visitor(Request::JoinCode {
                code: code.into(),
                camera: false,
            })
        };
        let old = issue("1234abcd")?;
        assert!(old.code.ends_with("1234ABCD"));
        assert!(join(&format!("{}00000000", &old.code[..12])).is_err());
        let pending: Session = serde_json::from_value(join(&old.code).unwrap().0)?;
        assert!(pending.invitation && !pending.unattended && pending.status == Status::Pending);
        assert!(
            visitor(Request::Decide {
                id: pending.id.clone(),
                accept: true,
                h264: false
            })
            .is_err()
        );
        assert!(
            visitor(Request::Ice {
                id: pending.id.clone()
            })
            .is_err()
        );
        let new = issue("FEDC9876")?;
        assert!(join(&old.code).is_err());
        assert!(
            host(Request::Decide {
                id: pending.id,
                accept: true,
                h264: false
            })
            .is_err()
        );
        let pending: Session = serde_json::from_value(join(&new.code).unwrap().0)?;
        assert!(join(&new.code).is_err());
        let accepted: Session = serde_json::from_value(
            host(Request::Decide {
                id: pending.id.clone(),
                accept: true,
                h264: false,
            })
            .unwrap()
            .0,
        )?;
        assert_eq!(accepted.status, Status::Approved);
        assert!(visitor(Request::Ice { id: pending.id }).is_ok());
        let last = issue("FEDC9876")?;
        let _ = host(Request::CancelCode).unwrap();
        assert!(join(&last.code).is_err());
        Ok(())
    }
    #[test]
    fn guest_allows_one_desktop_and_one_camera_only_for_same_pair() -> Result<()> {
        let store = Store::new(
            Connection::open_in_memory()?,
            Config {
                stun: None,
                turn: None,
            },
        )?;
        let ip = "127.0.0.1".parse()?;
        let make = |name: &str| -> Result<Credentials> {
            Ok(serde_json::from_value(
                store
                    .call(Request::Guest { name: name.into() }, None, true, ip)
                    .unwrap()
                    .0,
            )?)
        };
        let caller = make("parallel caller")?;
        let host = make("parallel host")?;
        let stranger = make("parallel stranger")?;
        let issue = || -> Result<AssistanceCode> {
            Ok(serde_json::from_value(
                store
                    .call(Request::IssueCode, Some(&host.token), true, ip)
                    .unwrap()
                    .0,
            )?)
        };
        let first = issue()?;
        let desktop: Session = serde_json::from_value(
            store
                .call(
                    Request::JoinCode {
                        code: first.code,
                        camera: false,
                    },
                    Some(&caller.token),
                    true,
                    ip,
                )
                .unwrap()
                .0,
        )?;
        let second = issue()?;
        let camera: Session = serde_json::from_value(
            store
                .call(
                    Request::JoinCode {
                        code: second.code,
                        camera: true,
                    },
                    Some(&caller.token),
                    true,
                    ip,
                )
                .unwrap()
                .0,
        )?;
        assert!(!desktop.camera && camera.camera);
        let third = issue()?;
        let replacement: Session = serde_json::from_value(
            store
                .call(
                    Request::JoinCode {
                        code: third.code.clone(),
                        camera: false,
                    },
                    Some(&caller.token),
                    true,
                    ip,
                )
                .unwrap()
                .0,
        )?;
        assert_eq!(
            store
                .session(&desktop.id, &host.device, now())
                .unwrap()
                .status,
            Status::Closed
        );
        assert!(!replacement.camera);
        let fourth = issue()?;
        assert!(matches!(
            store.call(
                Request::JoinCode {
                    code: fourth.code,
                    camera: true
                },
                Some(&stranger.token),
                true,
                ip
            ),
            Err(Failure(code,_)) if code==StatusCode::CONFLICT
        ));
        let _ = store
            .call(
                Request::End { id: desktop.id },
                Some(&caller.token),
                true,
                ip,
            )
            .unwrap();
        let remaining: Session = serde_json::from_value(
            store
                .call(
                    Request::Session { id: camera.id },
                    Some(&host.token),
                    true,
                    ip,
                )
                .unwrap()
                .0,
        )?;
        assert_eq!(remaining.status, Status::Pending);
        Ok(())
    }
    #[test]
    fn camera_is_explicitly_approved_and_never_unattended() -> Result<()> {
        let store = Store::new(
            Connection::open_in_memory()?,
            Config {
                stun: None,
                turn: None,
            },
        )?;
        store.db.execute(
            "INSERT INTO accounts VALUES ('camera@example.test','!')",
            [],
        )?;
        let caller = "a".repeat(64);
        let host = "b".repeat(64);
        for (id, token) in [("caller", &caller), ("host", &host)] {
            store.db.execute(
                "INSERT INTO devices VALUES (?, 'camera@example.test', ?, ?, ?, ?)",
                params![id, id, token_hash(token), now() + 3600, now()],
            )?;
        }
        store
            .db
            .execute("INSERT INTO trust VALUES ('host','caller')", [])?;
        let ip = "127.0.0.1".parse()?;
        let denied = store.call(
            Request::Begin {
                prefer_grant: false,
                target: "host".into(),
                unattended: true,
                camera: true,
            },
            Some(&caller),
            false,
            ip,
        );
        assert_eq!(
            denied.unwrap_err().0,
            StatusCode::BAD_REQUEST,
            "Even trusted devices cannot request an unattended camera"
        );
        let pending = store
            .call(
                Request::Begin {
                    prefer_grant: false,
                    target: "host".into(),
                    unattended: false,
                    camera: true,
                },
                Some(&caller),
                false,
                ip,
            )
            .unwrap()
            .0;
        let pending: Session = serde_json::from_value(pending)?;
        assert!(pending.camera);
        assert_eq!(pending.status, Status::Pending);
        let inbox = store
            .call(Request::Pending { ready: None }, Some(&host), false, ip)
            .unwrap()
            .0;
        assert_eq!(inbox[0]["camera"], true);
        assert_eq!(
            store
                .call(
                    Request::Decide {
                        id: pending.id.clone(),
                        accept: true,
                        h264: false
                    },
                    Some(&caller),
                    false,
                    ip
                )
                .unwrap_err()
                .0,
            StatusCode::FORBIDDEN
        );
        let _ = store
            .call(
                Request::Decide {
                    id: pending.id.clone(),
                    accept: true,
                    h264: false,
                },
                Some(&host),
                false,
                ip,
            )
            .unwrap();
        let session = store.session(&pending.id, "caller", now()).unwrap();
        assert!(session.camera);
        assert_eq!(session.status, Status::Approved);
        store.db.execute(
            "UPDATE sessions SET offer='v=0',answer='v=0',expires=? WHERE id=?",
            params![now() + 20, pending.id],
        )?;
        let _ = store
            .call(
                Request::Session {
                    id: pending.id.clone(),
                },
                Some(&caller),
                false,
                ip,
            )
            .unwrap();
        let expires: i64 = store.db.query_row(
            "SELECT expires FROM sessions WHERE id=?",
            [&pending.id],
            |r| r.get(0),
        )?;
        assert!(
            expires < now() + 30,
            "The viewer must not renew camera permission"
        );
        let _ = store
            .call(
                Request::Session {
                    id: pending.id.clone(),
                },
                Some(&host),
                false,
                ip,
            )
            .unwrap();
        let expires: i64 = store.db.query_row(
            "SELECT expires FROM sessions WHERE id=?",
            [&pending.id],
            |r| r.get(0),
        )?;
        assert!(
            expires >= now() + 170,
            "An active sharing device renews its negotiated camera lease"
        );
        let legacy: Request =
            serde_json::from_value(json!({"op":"begin","target":"host","unattended":false}))?;
        assert!(matches!(legacy, Request::Begin { camera: false, .. }));
        let desktop: Session = serde_json::from_value(
            store
                .call(
                    Request::Begin {
                        prefer_grant: false,
                        target: "host".into(),
                        unattended: false,
                        camera: false,
                    },
                    Some(&caller),
                    false,
                    ip,
                )
                .unwrap()
                .0,
        )?;
        assert!(!desktop.camera && desktop.status == Status::Pending);
        let replacement: Session = serde_json::from_value(
            store
                .call(
                    Request::Begin {
                        prefer_grant: false,
                        target: "host".into(),
                        unattended: false,
                        camera: false,
                    },
                    Some(&caller),
                    false,
                    ip,
                )
                .unwrap()
                .0,
        )?;
        assert_eq!(
            store.session(&desktop.id, "caller", now()).unwrap().status,
            Status::Closed
        );
        let desktop = replacement;
        let _ = store
            .call(
                Request::Decide {
                    id: desktop.id.clone(),
                    accept: true,
                    h264: false,
                },
                Some(&host),
                false,
                ip,
            )
            .unwrap();
        store.db.execute(
            "UPDATE sessions SET offer='v=0',answer='v=0',expires=? WHERE id=?",
            params![now() + 20, desktop.id],
        )?;
        let _ = store
            .call(
                Request::Session {
                    id: desktop.id.clone(),
                },
                Some(&host),
                false,
                ip,
            )
            .unwrap();
        let expires: i64 = store.db.query_row(
            "SELECT expires FROM sessions WHERE id=?",
            [desktop.id],
            |row| row.get(0),
        )?;
        assert!(
            expires >= now() + 170,
            "Desktop sharing heartbeat renews only its approved session"
        );
        Ok(())
    }

    #[test]
    fn same_account_unattended_needs_receiver_opt_in_and_disable_ends_access() -> Result<()> {
        let store = Store::new(
            Connection::open_in_memory()?,
            Config {
                stun: None,
                turn: None,
            },
        )?;
        store
            .db
            .execute("INSERT INTO accounts VALUES ('owner@example.test','!')", [])?;
        let caller = "c".repeat(64);
        let host = "d".repeat(64);
        for (id, token) in [("controller", &caller), ("host", &host)] {
            store.db.execute(
                "INSERT INTO devices VALUES (?, 'owner@example.test', ?, ?, ?, ?)",
                params![id, id, token_hash(token), now() + 3600, now()],
            )?;
        }
        let ip = "127.0.0.1".parse()?;
        let begin = || Request::Begin {
            prefer_grant: false,
            target: "host".into(),
            unattended: true,
            camera: false,
        };
        assert_eq!(
            store.call(begin(), Some(&caller), false, ip).unwrap_err().0,
            StatusCode::FORBIDDEN
        );
        let waiting: Session = serde_json::from_value(
            store
                .call(
                    Request::Begin {
                        prefer_grant: true,
                        target: "host".into(),
                        unattended: false,
                        camera: false,
                    },
                    Some(&caller),
                    false,
                    ip,
                )
                .unwrap()
                .0,
        )?;
        let ready = || Request::Pending {
            ready: Some(snow_rc::protocol::Receiver::Desktop),
        };
        store.call(ready(), Some(&host), false, ip).unwrap();
        assert!(
            store
                .session(&waiting.id, "host", now())
                .unwrap()
                .unattended
        );
        let _ = store
            .call(
                Request::Trust {
                    device: "controller".into(),
                    enabled: true,
                    camera: false,
                },
                Some(&host),
                false,
                ip,
            )
            .unwrap();
        store.call(ready(), Some(&host), false, ip).unwrap();
        assert!(
            store
                .session(&waiting.id, "host", now())
                .unwrap()
                .unattended,
            "grant added after Begin must promote the existing request"
        );
        store
            .call(Request::End { id: waiting.id }, Some(&caller), false, ip)
            .unwrap();
        store
            .call(
                Request::Pending {
                    ready: Some(snow_rc::protocol::Receiver::Camera),
                },
                Some(&host),
                false,
                ip,
            )
            .unwrap();
        let camera: Session = serde_json::from_value(
            store
                .call(
                    Request::Begin {
                        prefer_grant: true,
                        target: "host".into(),
                        unattended: false,
                        camera: true,
                    },
                    Some(&caller),
                    false,
                    ip,
                )
                .unwrap()
                .0,
        )?;
        assert!(
            camera.unattended,
            "same-account camera must not require per-device camera trust"
        );
        store
            .call(Request::End { id: camera.id }, Some(&caller), false, ip)
            .unwrap();
        store
            .db
            .execute("INSERT INTO accounts VALUES ('other@example.test','!')", [])?;
        let outsider = "z".repeat(64);
        store.db.execute(
            "INSERT INTO devices VALUES ('outsider','other@example.test','Outsider',?,?,?)",
            params![token_hash(&outsider), now() + 3600, now()],
        )?;
        assert_eq!(
            store
                .call(begin(), Some(&outsider), false, ip)
                .unwrap_err()
                .0,
            StatusCode::FORBIDDEN
        );
        let session: Session =
            serde_json::from_value(store.call(begin(), Some(&caller), false, ip).unwrap().0)?;
        assert_eq!(
            store
                .call(
                    Request::Decide {
                        id: session.id.clone(),
                        accept: true,
                        h264: false
                    },
                    Some(&caller),
                    false,
                    ip
                )
                .unwrap_err()
                .0,
            StatusCode::FORBIDDEN
        );
        let _ = store
            .call(
                Request::Decide {
                    id: session.id.clone(),
                    accept: true,
                    h264: false,
                },
                Some(&host),
                false,
                ip,
            )
            .unwrap();
        assert_eq!(
            store.session(&session.id, "host", now()).unwrap().status,
            Status::Approved
        );
        let _ = store
            .call(
                Request::Pending {
                    ready: Some(snow_rc::protocol::Receiver::Disabled),
                },
                Some(&host),
                false,
                ip,
            )
            .unwrap();
        assert_eq!(
            store.session(&session.id, "host", now()).unwrap().status,
            Status::Closed
        );
        assert_eq!(
            store.call(begin(), Some(&caller), false, ip).unwrap_err().0,
            StatusCode::FORBIDDEN
        );
        Ok(())
    }
}
