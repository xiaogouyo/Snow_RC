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
CREATE TABLE IF NOT EXISTS password_challenges(digest BLOB PRIMARY KEY,email TEXT NOT NULL REFERENCES accounts(email),expires INTEGER NOT NULL,revision INTEGER NOT NULL);")?;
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
pub(super) fn verify(db: &Connection, email: &str, password: &str) -> Result<Security, Failure> {
    if password.is_empty() || password.len() > 128 {
        return Err(LOGIN);
    }
    let stored: String = db
        .query_row(
            "SELECT password FROM accounts WHERE email=?",
            [email],
            |r| r.get(0),
        )
        .optional()?
        .ok_or(LOGIN)?;
    Argon2::default()
        .verify_password(
            password.as_bytes(),
            &PasswordHash::new(&stored).map_err(|_| LOGIN)?,
        )
        .map_err(|_| LOGIN)?;
    security(db, email)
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
    password: &str,
) -> Result<(), Failure> {
    validate_new_password(password)?;
    let state = security(db, email)?;
    if state.revision != revision {
        return Err(LOGIN);
    }
    if verify(db, email, password).is_ok() {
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
    rotate(db, &email, revision, password)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bootstrap_is_idempotent_and_change_ticket_cannot_be_remote_credentials() -> Result<()> {
        let store = Store::new(
            Connection::open_in_memory()?,
            Config {
                stun: None,
                turn: None,
            },
        )?;
        let email = "admin@example.test";
        assert!(bootstrap(&store.db, email, "admin")?);
        assert!(!bootstrap(&store.db, email, "replacement")?);
        let before = security(&store.db, email).unwrap();
        assert!(before.web_admin && before.must_change);
        let reply = store
            .call(
                Request::Login {
                    email: email.into(),
                    password: "admin".into(),
                    name: "test".into(),
                },
                None,
                false,
                "127.0.0.1".parse()?,
            )
            .unwrap()
            .0;
        let ticket = reply["ticket"].as_str().unwrap();
        assert!(reply.get("token").is_none());
        assert!(reply.get("device").is_none());
        assert!(
            store
                .call(Request::Devices, Some(ticket), false, "127.0.0.1".parse()?)
                .is_err()
        );
        assert!(change(&store.db, ticket, "admin").is_err());
        assert!(change(&store.db, ticket, "密码密码密码密码").is_err());
        change(&store.db, ticket, "new-password-2026").unwrap();
        assert!(change(&store.db, ticket, "another-password-2026").is_err());
        let state = verify(&store.db, email, "new-password-2026").unwrap();
        assert!(state.web_admin && !state.must_change);
        assert!(verify(&store.db, email, "admin").is_err());
        let credentials: Credentials = serde_json::from_value(
            store
                .call(
                    Request::Login {
                        email: email.into(),
                        password: "new-password-2026".into(),
                        name: "app user".into(),
                    },
                    None,
                    false,
                    "127.0.0.1".parse()?,
                )
                .unwrap()
                .0,
        )?;
        assert!(
            store
                .call(
                    Request::Devices,
                    Some(&credentials.token),
                    false,
                    "127.0.0.1".parse()?
                )
                .is_ok()
        );
        let normal = hash("normal-password-2026").unwrap();
        store.db.execute(
            "INSERT INTO accounts VALUES ('normal@example.test',?)",
            [normal],
        )?;
        let other: Credentials = serde_json::from_value(
            store
                .call(
                    Request::Login {
                        email: "normal@example.test".into(),
                        password: "normal-password-2026".into(),
                        name: "other owner".into(),
                    },
                    None,
                    false,
                    "127.0.0.1".parse()?,
                )
                .unwrap()
                .0,
        )?;
        assert!(
            matches!(store.call(Request::Begin{target:other.device,unattended:false,camera:false},Some(&credentials.token),false,"127.0.0.1".parse()?),Err(Failure(code,_)) if code==StatusCode::FORBIDDEN),
            "Web admin role must never bypass same-account remote authorization"
        );
        assert!(!bootstrap(&store.db, email, "admin")?);
        assert!(verify(&store.db, email, "admin").is_err());
        Ok(())
    }
}
