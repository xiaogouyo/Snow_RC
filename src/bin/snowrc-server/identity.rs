//! Shared password identity; only browser cookie authorization reads web_admin.
use super::*;

#[derive(Clone, Copy, Default)]
pub(super) struct Security {
    pub web_admin: bool,
    pub must_change: bool,
    pub revision: i64,
}
pub(super) fn schema(db: &Connection) -> Result<()> {
    db.execute_batch("CREATE TABLE IF NOT EXISTS account_security(email TEXT PRIMARY KEY REFERENCES accounts(email),web_admin INTEGER NOT NULL DEFAULT 0 CHECK(web_admin IN (0,1)),must_change INTEGER NOT NULL DEFAULT 0 CHECK(must_change IN (0,1)),revision INTEGER NOT NULL DEFAULT 0);
CREATE TABLE IF NOT EXISTS password_challenges(digest BLOB PRIMARY KEY,email TEXT NOT NULL REFERENCES accounts(email),expires INTEGER NOT NULL,revision INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS device_installations(email TEXT NOT NULL REFERENCES accounts(email),installation BLOB NOT NULL,device TEXT NOT NULL REFERENCES devices(id) ON DELETE CASCADE,PRIMARY KEY(email,installation));")?;
    Ok(())
}
pub(super) fn security(db: &Connection, email: &str) -> Result<Security, Failure> {
    Ok(db
        .query_row(
            "SELECT web_admin,must_change,revision FROM account_security WHERE email=?",
            [email],
            |r| {
                Ok(Security {
                    web_admin: r.get(0)?,
                    must_change: r.get(1)?,
                    revision: r.get(2)?,
                })
            },
        )
        .optional()?
        .unwrap_or_default())
}
pub(super) fn stored_hash(db: &Connection, email: &str) -> Result<Option<String>, Failure> {
    Ok(db
        .query_row(
            "SELECT password FROM accounts WHERE email=?",
            [email],
            |r| r.get(0),
        )
        .optional()?)
}

pub(super) fn verify_hash(stored: &str, password: &str) -> Result<(), Failure> {
    if password.is_empty() || password.len() > 128 {
        return Err(LOGIN);
    }
    Argon2::default()
        .verify_password(
            password.as_bytes(),
            &PasswordHash::new(stored).map_err(|_| LOGIN)?,
        )
        .map_err(|_| LOGIN)
}

pub(super) fn verify(db: &Connection, email: &str, password: &str) -> Result<Security, Failure> {
    verify_hash(&stored_hash(db, email)?.ok_or(LOGIN)?, password)?;
    security(db, email)
}

// The caller holds the store lock from this check through credential issuance.
pub(super) fn checked_security(
    db: &Connection,
    email: &str,
    verified: &str,
) -> Result<Security, Failure> {
    db.query_row(
        "SELECT coalesce(s.web_admin,0),coalesce(s.must_change,0),coalesce(s.revision,0)
         FROM accounts a LEFT JOIN account_security s ON s.email=a.email
         WHERE a.email=?1 AND a.password=?2",
        params![email, verified],
        |r| {
            Ok(Security {
                web_admin: r.get(0)?,
                must_change: r.get(1)?,
                revision: r.get(2)?,
            })
        },
    )
    .optional()?
    .ok_or(LOGIN)
}

pub(super) async fn login_job<T: Send + 'static>(
    job: impl FnOnce() -> Result<T, Failure> + Send + 'static,
) -> Result<T, Failure> {
    use std::sync::LazyLock;
    use tokio::sync::Semaphore;
    // Reserve capacity for non-login RPCs and bound hash memory on small hosts.
    static QUEUE: Semaphore = Semaphore::const_new(16);
    static WORKERS: LazyLock<Semaphore> = LazyLock::new(|| {
        Semaphore::new(std::thread::available_parallelism().map_or(1, |n| n.get().min(2)))
    });
    let admitted = QUEUE
        .try_acquire()
        .map_err(|_| Failure(StatusCode::TOO_MANY_REQUESTS, "登录服务繁忙，请稍后重试。"))?;
    let worker = WORKERS.acquire().await.map_err(|_| INTERNAL)?;
    tokio::task::spawn_blocking(move || {
        let _permits = (admitted, worker);
        job()
    })
    .await
    .map_err(|_| INTERNAL)?
}

pub(super) fn device_login(store: &Mutex<Store>, email: &str, password: &str, name: &str) -> Reply {
    device_login_reuse(store, email, password, name, None, None)
}

pub(super) fn device_login_reuse(store: &Mutex<Store>, email: &str, password: &str, name: &str, installation: Option<&str>, previous: Option<&Credentials>) -> Reply {
    let email = email.trim().to_ascii_lowercase();
    let name = name.trim();
    if email.starts_with(GUEST_PREFIX) {
        return Err(LOGIN);
    }
    if name.is_empty()
        || name.len() > 80
        || name.chars().any(char::is_control)
        || password.len() > 128
    {
        return Err(BAD);
    }
    let stored = stored_hash(&store.lock().map_err(|_| INTERNAL)?.db, &email)?.ok_or(LOGIN)?;
    verify_hash(&stored, password)?;
    let store = store.lock().map_err(|_| INTERNAL)?;
    let security = checked_security(&store.db, &email, &stored)?;
    if security.must_change {
        return Ok(Json(challenge(&store.db, &email, security.revision)?));
    }
    let tx = store.db.unchecked_transaction()?;
    let credentials = issue_device(&tx, &email, name, installation, previous)?;
    tx.commit()?;
    Ok(Json(json!(credentials)))
}

// Called only after password / QQ identity verification. The installation ID
// alone is never an authentication credential. Always rotate the bearer token.
pub(super) fn issue_device(db: &Connection, email: &str, name: &str, installation: Option<&str>, previous: Option<&Credentials>) -> Result<Credentials, Failure> {
    if installation.is_some_and(|v| v.len()!=32 || !v.bytes().all(|b| b.is_ascii_hexdigit())) { return Err(BAD); }
    let tx = db;
    let known: Option<String> = if let Some(key) = installation {
        tx.query_row("SELECT d.id FROM device_installations i JOIN devices d ON d.id=i.device WHERE i.email=?1 AND i.installation=?2 AND d.email=?1", params![email,token_hash(key)], |r| r.get(0)).optional()?
    } else { None };
    let migrated: Option<String> = if known.is_none() && installation.is_some() {
        if let Some(old) = previous.filter(|c| c.token.len()==64) {
            tx.query_row("SELECT id FROM devices WHERE id=? AND email=? AND token=?", params![old.device,email,token_hash(&old.token)], |r| r.get(0)).optional()?
        } else { None }
    } else { None };
    let device = known.or(migrated).unwrap_or_else(|| Uuid::new_v4().to_string());
    let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let time = now();
    tx.execute(
        "INSERT INTO devices VALUES (?,?,?,?,?,?) ON CONFLICT(id) DO UPDATE SET name=excluded.name,token=excluded.token,expires=excluded.expires,seen=excluded.seen",
        params![
            device,
            email,
            name,
            token_hash(&token),
            time + 30 * 86400,
            time
        ],
    )?;
    if let Some(key) = installation {
        tx.execute("INSERT INTO device_installations VALUES (?,?,?) ON CONFLICT(email,installation) DO UPDATE SET device=excluded.device",params![email,token_hash(key),device])?;
    }
    Ok(Credentials { device, token })
}
fn hash(password: &str) -> Result<String, Failure> {
    Ok(Argon2::default()
        .hash_password(password.as_bytes(), &SaltString::generate(&mut OsRng))
        .map_err(|_| INTERNAL)?
        .to_string())
}
pub(super) fn bootstrap(db: &Connection, email: &str, password: &str) -> Result<bool> {
    let email = auth::email(email).context("invalid bootstrap account address")?;
    ensure!(
        !password.is_empty() && password.len() <= 128,
        "invalid bootstrap password length"
    );
    if db.query_row(
        "SELECT EXISTS(SELECT 1 FROM accounts WHERE email=?)",
        [&email],
        |r| r.get::<_, bool>(0),
    )? {
        ensure!(
            security(db, &email)
                .map_err(|_| anyhow::anyhow!("account state unavailable"))?
                .web_admin,
            "Refusing to replace an existing ordinary account"
        );
        return Ok(false);
    }
    let encoded = hash(password).map_err(|_| anyhow::anyhow!("password hashing failed"))?;
    let tx = db.unchecked_transaction()?;
    tx.execute("INSERT INTO accounts VALUES (?,?)", params![email, encoded])?;
    tx.execute("INSERT INTO account_security VALUES (?,1,1,1)", [email])?;
    tx.commit()?;
    Ok(true)
}
pub(super) fn challenge(db: &Connection, email: &str, revision: i64) -> Result<Value, Failure> {
    db.execute("DELETE FROM password_challenges WHERE expires<=?", [now()])?;
    let count: i64 = db.query_row(
        "SELECT COUNT(*) FROM password_challenges WHERE email=?",
        [email],
        |r| r.get(0),
    )?;
    if count >= 16 {
        return Err(BUSY);
    }
    let ticket = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    db.execute(
        "INSERT INTO password_challenges VALUES (?,?,?,?)",
        params![token_hash(&ticket), email, now() + 600, revision],
    )?;
    Ok(json!({"must_change_password":true,"ticket":ticket,"expires_in":600}))
}
pub(super) fn validate_new_password(password: &str) -> Result<(), Failure> {
    match snow_rc::password::assess(password).error() {
        Some(message) => Err(Failure(StatusCode::BAD_REQUEST, message)),
        None => Ok(()),
    }
}

pub(super) fn rotate(
    db: &Connection,
    email: &str,
    revision: i64,
    current_password: Option<&str>,
    password: &str,
) -> Result<(), Failure> {
    if let Some(current) = current_password {
        verify(db, email, current)?;
    }
    validate_new_password(password)?;
    let state = security(db, email)?;
    if state.revision != revision {
        return Err(LOGIN);
    }
    let reused = match current_password {
        Some(current) => current == password,
        None => verify(db, email, password).is_ok(),
    };
    if reused {
        return Err(Failure(StatusCode::BAD_REQUEST, "新密码不能与原密码相同"));
    }
    let encoded = hash(password)?;
    let tx = db.unchecked_transaction()?;
    if tx.execute("UPDATE account_security SET must_change=0,revision=revision+1 WHERE email=? AND revision=?",params![email,revision])?!=1{return Err(LOGIN);}
    tx.execute(
        "UPDATE accounts SET password=? WHERE email=?",
        params![encoded, email],
    )?;
    tx.execute("DELETE FROM password_challenges WHERE email=?", [email])?;
    tx.execute("UPDATE sessions SET status=2,offer=NULL,answer=NULL WHERE caller IN (SELECT id FROM devices WHERE email=?1) OR target IN (SELECT id FROM devices WHERE email=?1)",[email])?;
    tx.execute(
        "UPDATE devices SET expires=? WHERE email=?",
        params![now(), email],
    )?;
    tx.commit()?;
    Ok(())
}
pub(super) fn change(db: &Connection, ticket: &str, password: &str) -> Result<(), Failure> {
    if ticket.len() != 64 || !ticket.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err(LOGIN);
    }
    let (email, revision): (String, i64) = db
        .query_row(
            "SELECT email,revision FROM password_challenges WHERE digest=? AND expires>?",
            params![token_hash(ticket), now()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .ok_or(LOGIN)?;
    if !security(db, &email)?.must_change {
        return Err(LOGIN);
    }
    rotate(db, &email, revision, None, password)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rotation_invalidates_an_inflight_password_verification() -> Result<()> {
        let store = Store::new(
            Connection::open_in_memory()?,
            Config {
                stun: None,
                turn: None,
            },
        )?;
        let db = &store.db;
        let email = "race@example.test";
        let previous = "Previous9!Password";
        let next = "Changed4!Password";
        bootstrap(db, email, previous)?;
        let snapshot = stored_hash(db, email).unwrap().unwrap();
        verify_hash(&snapshot, previous).unwrap();
        assert!(rotate(db, email, 1, Some("incorrect"), next).is_err());
        assert!(rotate(db, email, 1, Some(previous), previous).is_err());
        assert!(checked_security(db, email, &snapshot).unwrap().must_change);
        rotate(db, email, 1, Some(previous), next).unwrap();
        assert!(matches!(
            checked_security(db, email, &snapshot),
            Err(Failure(StatusCode::UNAUTHORIZED, _))
        ));
        assert!(verify(db, email, next).unwrap().web_admin);
        Ok(())
    }
    #[test]
    fn installation_reuses_identity_but_never_merges_names_or_accounts() -> Result<()> {
        let store = Store::new(Connection::open_in_memory()?, Config { stun: None, turn: None })?;
        let db = &store.db;
        db.execute("INSERT INTO accounts VALUES ('one@test','!'),('two@test','!')", [])?;
        let a = "a".repeat(32);
        let b = "b".repeat(32);
        let legacy = issue_device(db, "one@test", "same-name", None, None).unwrap();
        let migrated = issue_device(db, "one@test", "same-name", Some(&a), Some(&legacy)).unwrap();
        assert_eq!(legacy.device, migrated.device);
        assert_ne!(legacy.token, migrated.token);
        db.execute("UPDATE devices SET expires=0 WHERE id=?", [&migrated.device])?;
        let again = issue_device(db, "one@test", "renamed", Some(&a), None).unwrap();
        assert_eq!(migrated.device, again.device);
        assert_ne!(migrated.token, again.token);
        let another_pc = issue_device(db, "one@test", "renamed", Some(&b), Some(&legacy)).unwrap();
        assert_ne!(again.device, another_pc.device, "stale bearer proof must not migrate an old identity");
        let another_account = issue_device(db, "two@test", "renamed", Some(&a), Some(&again)).unwrap();
        assert_ne!(again.device, another_account.device);
        assert_eq!(db.query_row("SELECT COUNT(*) FROM devices", [], |r| r.get::<_, i64>(0))?, 3);
        assert!(issue_device(db, "one@test", "x", Some("invalid"), None).is_err());
        let key = "c".repeat(32);
        let ip = "127.0.0.1".parse()?;
        assert!(store.call(Request::BindInstallation { installation: key.clone() }, None, false, ip).is_err());
        let _ = store.call(Request::BindInstallation { installation: key.clone() }, Some(&again.token), false, ip).unwrap();
        let restored = issue_device(&store.db, "one@test", "renamed", Some(&key), None).unwrap();
        assert_eq!(again.device, restored.device);
        let store = Mutex::new(store);
        assert!(device_login_reuse(&store, "one@test", "wrong-password", "x", Some(&a), Some(&again)).is_err());
        Ok(())
    }

    #[test]
    fn bootstrap_is_idempotent_and_change_ticket_cannot_be_remote_credentials() -> Result<()> {
        let store = Store::new(
            Connection::open_in_memory()?,
            Config {
                stun: None,
                turn: None,
            },
        )?;
        let store = Mutex::new(store);
        let email = "admin@example.test";
        assert!(bootstrap(&store.lock().unwrap().db, email, "admin")?);
        assert!(!bootstrap(&store.lock().unwrap().db, email, "replacement")?);
        let before = security(&store.lock().unwrap().db, email).unwrap();
        assert!(before.web_admin && before.must_change);
        let reply = device_login(&store, email, "admin", "test").unwrap().0;
        let ticket = reply["ticket"].as_str().unwrap();
        assert!(reply.get("token").is_none());
        assert!(reply.get("device").is_none());
        assert!(
            store
                .lock()
                .unwrap()
                .call(Request::Devices, Some(ticket), false, "127.0.0.1".parse()?)
                .is_err()
        );
        assert!(change(&store.lock().unwrap().db, ticket, "admin").is_err());
        assert!(change(&store.lock().unwrap().db, ticket, "密码密码密码密码").is_err());
        change(&store.lock().unwrap().db, ticket, "new-password-2026").unwrap();
        assert!(change(&store.lock().unwrap().db, ticket, "another-password-2026").is_err());
        let state = verify(&store.lock().unwrap().db, email, "new-password-2026").unwrap();
        assert!(state.web_admin && !state.must_change);
        assert!(verify(&store.lock().unwrap().db, email, "admin").is_err());
        let credentials: Credentials = serde_json::from_value(
            device_login(&store, email, "new-password-2026", "app user")
                .unwrap()
                .0,
        )?;
        assert!(
            store
                .lock()
                .unwrap()
                .call(
                    Request::Devices,
                    Some(&credentials.token),
                    false,
                    "127.0.0.1".parse()?
                )
                .is_ok()
        );
        let normal = hash("normal-password-2026").unwrap();
        store.lock().unwrap().db.execute(
            "INSERT INTO accounts VALUES ('normal@example.test',?)",
            [normal],
        )?;
        let other: Credentials = serde_json::from_value(
            device_login(
                &store,
                "normal@example.test",
                "normal-password-2026",
                "other owner",
            )
            .unwrap()
            .0,
        )?;
        assert!(
            matches!(store.lock().unwrap().call(Request::Begin{target:other.device,prefer_grant:false,unattended:false,camera:false},Some(&credentials.token),false,"127.0.0.1".parse()?),Err(Failure(code,_)) if code==StatusCode::FORBIDDEN),
            "Web admin role must never bypass same-account remote authorization"
        );
        assert!(!bootstrap(&store.lock().unwrap().db, email, "admin")?);
        assert!(verify(&store.lock().unwrap().db, email, "admin").is_err());
        Ok(())
    }
}
