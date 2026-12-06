use super::*;

pub(super) fn supersede_desktop(
    db: &Connection,
    target: &str,
    keep: &str,
    approved: bool,
) -> Result<(), Failure> {
    let mut statement = db.prepare("SELECT id FROM sessions WHERE target=?1 AND id<>?2 AND status<2 AND (?3 OR status=0) AND COALESCE((SELECT camera FROM session_media WHERE session=sessions.id),0)=0")?;
    let old = statement
        .query_map(params![target, keep, approved], |row| {
            row.get::<_, String>(0)
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for id in old {
        let root: Option<String> = db
            .query_row(
                "SELECT root FROM session_reconnect WHERE session=?",
                [&id],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(root) = root {
            db.execute("UPDATE sessions SET status=2,offer=NULL,answer=NULL WHERE id IN (SELECT session FROM session_reconnect WHERE root=?)", [&root])?;
            db.execute("DELETE FROM session_updates WHERE root=?", [&root])?;
            db.execute("DELETE FROM session_reconnect WHERE root=?", [&root])?;
        }
        db.execute(
            "UPDATE sessions SET status=2,offer=NULL,answer=NULL WHERE id=?",
            [&id],
        )?;
    }
    Ok(())
}

pub(super) fn schema(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS session_reconnect(
        session TEXT PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE,
        root TEXT NOT NULL, control INTEGER NOT NULL CHECK(control IN (0,1)),
        expires INTEGER NOT NULL, resumed INTEGER NOT NULL, successor TEXT);
        CREATE INDEX IF NOT EXISTS reconnect_root ON session_reconnect(root);
        CREATE TABLE IF NOT EXISTS session_updates(root TEXT PRIMARY KEY, expires INTEGER NOT NULL);",
    )
}

impl Store {
    pub(super) fn input_permission(&self, id: &str, device: &str, time: i64) -> Reply {
        let session = self.session(id, device, time)?;
        let allowed = session.target == device
            && session.status == Status::Approved && !session.camera
            && session.resume_control != Some(false)
            && self.db.query_row(
                "SELECT EXISTS(SELECT 1 FROM session_reconnect WHERE session=?1 AND control=1 AND expires>?2 AND successor IS NULL)",
                params![id, time], |row| row.get::<_, bool>(0))?;
        Ok(Json(json!(allowed)))
    }
    pub(super) fn prepare_update(&self, device: &str, time: i64) -> Reply {
        let tx = self.db.unchecked_transaction()?;
        tx.execute("DELETE FROM session_updates WHERE expires<=?", [time])?;
        tx.execute("INSERT INTO session_updates SELECT DISTINCT r.root,?1 FROM session_reconnect r JOIN sessions s ON s.id=r.session WHERE s.target=?2 AND s.status=1 AND s.expires>?3 AND r.expires>?3 ON CONFLICT(root) DO UPDATE SET expires=excluded.expires", params![time+120,device,time])?;
        tx.execute("UPDATE session_reconnect SET expires=MAX(expires,?1) WHERE root IN (SELECT root FROM session_updates WHERE expires>?2) AND session IN (SELECT id FROM sessions WHERE target=?3)", params![time+120,time,device])?;
        tx.commit()?;
        Ok(Json(json!({})))
    }

    pub(super) fn update_window(&self, id: &str, device: &str, time: i64) -> Reply {
        let session = self.session(id, device, time)?;
        if session.caller != device {
            return Err(DENIED);
        }
        let until: Option<i64> = self.db.query_row("SELECT u.expires FROM session_updates u JOIN session_reconnect r ON u.root=r.root WHERE r.session=? AND u.expires>?", params![id,time], |row| row.get(0)).optional()?;
        Ok(Json(json!(
            until.map_or(0, |until| (until - time).min(120))
        )))
    }
    pub(super) fn allow_reconnect(
        &self,
        id: &str,
        device: &str,
        control: bool,
        time: i64,
    ) -> Reply {
        let session = self.session(id, device, time)?;
        if session.target != device
            || session.status != Status::Approved
            || (session.resume_control == Some(false) && control)
            || (session.camera && control)
        {
            return Err(DENIED);
        }
        self.db.execute(
            "INSERT INTO session_reconnect VALUES (?1,?1,?2,?3,0,NULL)
            ON CONFLICT(session) DO UPDATE SET expires=excluded.expires
            WHERE session_reconnect.control=excluded.control AND successor IS NULL",
            params![id, control, time + 20],
        )?;
        Ok(Json(json!({})))
    }

    pub(super) fn suspend(&self, id: &str, device: &str, time: i64) -> Reply {
        self.session(id, device, time)?;
        self.db.execute(
            "UPDATE sessions SET status=2,offer=NULL,answer=NULL WHERE id=?",
            [id],
        )?;
        Ok(Json(json!({})))
    }

    pub(super) fn revoke_reconnect(&self, id: &str) -> Result<(), Failure> {
        let root: String = self
            .db
            .query_row(
                "SELECT root FROM session_reconnect WHERE session=?",
                [id],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or_else(|| id.into());
        let tx = self.db.unchecked_transaction()?;
        tx.execute("UPDATE sessions SET status=2,offer=NULL,answer=NULL WHERE id IN (SELECT session FROM session_reconnect WHERE root=?)", [&root])?;
        tx.execute("DELETE FROM session_reconnect WHERE root=?", [&root])?;
        tx.execute("DELETE FROM session_updates WHERE root=?", [&root])?;
        tx.commit()?;
        Ok(())
    }

    pub(super) fn reconnect(&self, id: &str, device: &str, time: i64) -> Reply {
        let original = self.session(id, device, time)?;
        if original.caller != device {
            return Err(DENIED);
        }
        let grant: Option<(String,bool,i64,Option<String>)> = self.db.query_row(
            "SELECT root,control,expires,successor FROM session_reconnect WHERE session=? AND expires>?",
            params![id,time], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).optional()?;
        let (root, control, deadline, next) = grant.ok_or(DENIED)?;
        if let Some(next) = next {
            return Ok(Json(json!(self.session(&next, device, time)?)));
        }
        let next = Uuid::new_v4().to_string();
        let tx = self.db.unchecked_transaction()?;
        tx.execute(
            "UPDATE sessions SET status=2,offer=NULL,answer=NULL WHERE id=?",
            [id],
        )?;
        tx.execute(
            "INSERT INTO sessions VALUES (?,?,?,?,0,?,NULL,NULL)",
            params![
                next,
                original.caller,
                original.target,
                original.unattended,
                deadline
            ],
        )?;
        tx.execute(
            "INSERT INTO session_media VALUES (?,?)",
            params![next, original.camera],
        )?;
        if original.invitation {
            tx.execute("INSERT INTO invitation_sessions VALUES (?)", [&next])?;
        }
        tx.execute(
            "INSERT INTO session_reconnect VALUES (?,?,?,?,1,NULL)",
            params![next, root, control, deadline],
        )?;
        tx.execute(
            "UPDATE session_reconnect SET successor=? WHERE session=?",
            params![next, id],
        )?;
        tx.execute("INSERT INTO guest_relay_leases SELECT ?1,expires FROM guest_relay_leases WHERE session=?2",params![next,id])?;
        tx.commit()?;
        Ok(Json(json!(self.session(&next, device, time)?)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn desktop_takeover_preserves_camera_and_revokes_old_reconnect() {
        let store = fixture(false);
        let _ = store
            .allow_reconnect("original", "host", true, 100)
            .unwrap();
        store
            .db
            .execute(
                "INSERT INTO sessions VALUES ('camera','caller','host',0,1,1000,NULL,NULL)",
                [],
            )
            .unwrap();
        store
            .db
            .execute("INSERT INTO session_media VALUES ('camera',1)", [])
            .unwrap();
        let tx = store.db.unchecked_transaction().unwrap();
        supersede_desktop(&tx, "host", "new-request", false).unwrap();
        tx.commit().unwrap();
        assert_eq!(
            store.session("original", "host", 101).unwrap().status,
            Status::Approved
        );
        let tx = store.db.unchecked_transaction().unwrap();
        supersede_desktop(&tx, "host", "new-request", true).unwrap();
        tx.commit().unwrap();
        assert_eq!(
            store.session("original", "host", 102).unwrap().status,
            Status::Closed
        );
        assert_eq!(
            store.session("camera", "host", 102).unwrap().status,
            Status::Approved
        );
        assert!(store.reconnect("original", "caller", 102).is_err());
    }
    #[test]
    fn update_wait_is_host_scoped_and_manual_end_revokes_it() {
        let store = fixture(false);
        let _ = store
            .allow_reconnect("original", "host", false, 100)
            .unwrap();
        let _ = store.prepare_update("other", 101).unwrap();
        assert_eq!(
            store.update_window("original", "caller", 101).unwrap().0,
            json!(0)
        );
        let _ = store.prepare_update("host", 102).unwrap();
        assert_eq!(
            store.update_window("original", "caller", 103).unwrap().0,
            json!(119)
        );
        assert!(store.update_window("original", "other", 103).is_err());
        let next: Session =
            serde_json::from_value(store.reconnect("original", "caller", 150).unwrap().0).unwrap();
        assert_eq!(next.resume_control, Some(false));
        assert_eq!(
            store.update_window(&next.id, "caller", 150).unwrap().0,
            json!(72)
        );
        store.revoke_reconnect(&next.id).unwrap();
        assert!(store.reconnect(&next.id, "caller", 151).is_err());
    }
    fn fixture(camera: bool) -> Store {
        let store = Store::new(
            Connection::open_in_memory().unwrap(),
            Config {
                stun: None,
                turn: None,
            },
        )
        .unwrap();
        store
            .db
            .execute("INSERT INTO accounts VALUES ('owner@test','!')", [])
            .unwrap();
        for device in ["host", "caller", "other"] {
            store
                .db
                .execute(
                    "INSERT INTO devices VALUES (?1,'owner@test',?1,?2,99999,100)",
                    params![device, token_hash(device)],
                )
                .unwrap();
        }
        store
            .db
            .execute(
                "INSERT INTO sessions VALUES ('original','caller','host',0,1,99999,NULL,NULL)",
                [],
            )
            .unwrap();
        store
            .db
            .execute("INSERT INTO session_media VALUES ('original',?)", [camera])
            .unwrap();
        store
    }
    #[test]
    fn privileged_input_permission_is_host_only_live_and_revocable() {
        let store = fixture(false);
        assert_eq!(store.input_permission("original", "host", 100).unwrap().0, json!(false));
        let _ = store.allow_reconnect("original", "host", true, 100).unwrap();
        assert_eq!(store.input_permission("original", "host", 101).unwrap().0, json!(true));
        assert_eq!(store.input_permission("original", "caller", 101).unwrap().0, json!(false));
        assert!(store.input_permission("original", "other", 101).is_err());
        assert_eq!(store.input_permission("original", "host", 120).unwrap().0, json!(false));
        store.revoke_reconnect("original").unwrap();
        assert_eq!(store.input_permission("original", "host", 102).unwrap().0, json!(false));
    }
    #[test]
    fn viewing_camera_pending_and_closed_sessions_never_gain_input() {
        let store = fixture(false);
        let _ = store.allow_reconnect("original", "host", false, 100).unwrap();
        let _ = store.allow_reconnect("original", "host", true, 101).unwrap();
        assert_eq!(store.input_permission("original", "host", 102).unwrap().0, json!(false));
        let camera = fixture(true);
        let _ = camera.allow_reconnect("original", "host", false, 100).unwrap();
        assert_eq!(camera.input_permission("original", "host", 101).unwrap().0, json!(false));
        let store = fixture(false);
        let _ = store.allow_reconnect("original", "host", true, 100).unwrap();
        for status in [0, 2] {
            store.db.execute("UPDATE sessions SET status=? WHERE id='original'", [status]).unwrap();
            assert_eq!(store.input_permission("original", "host", 101).unwrap().0, json!(false));
        }
    }
    #[test]
    fn continuation_is_host_issued_scoped_idempotent_and_expires() {
        let store = fixture(false);
        assert!(store.reconnect("original", "caller", 100).is_err());
        assert!(
            store
                .allow_reconnect("original", "caller", true, 100)
                .is_err()
        );
        let _ = store
            .allow_reconnect("original", "host", false, 100)
            .unwrap();
        assert!(store.reconnect("original", "other", 101).is_err());
        let resumed: Session =
            serde_json::from_value(store.reconnect("original", "caller", 101).unwrap().0).unwrap();
        assert_eq!(resumed.resume_control, Some(false));
        assert!(!resumed.camera);
        assert_eq!(resumed.status, Status::Pending);
        let again: Session =
            serde_json::from_value(store.reconnect("original", "caller", 102).unwrap().0).unwrap();
        assert_eq!(resumed.id, again.id);
        store
            .db
            .execute("UPDATE sessions SET status=1 WHERE id=?", [&resumed.id])
            .unwrap();
        assert!(
            store
                .allow_reconnect(&resumed.id, "host", true, 102)
                .is_err()
        );
        assert!(store.reconnect(&resumed.id, "caller", 120).is_err());
    }
    #[test]
    fn manual_end_revokes_entire_chain_and_camera_cannot_gain_input() {
        let store = fixture(true);
        assert!(
            store
                .allow_reconnect("original", "host", true, 100)
                .is_err()
        );
        let _ = store
            .allow_reconnect("original", "host", false, 100)
            .unwrap();
        let resumed: Session =
            serde_json::from_value(store.reconnect("original", "caller", 101).unwrap().0).unwrap();
        assert!(resumed.camera);
        store.revoke_reconnect("original").unwrap();
        assert!(store.reconnect(&resumed.id, "caller", 102).is_err());
        assert_eq!(
            store.session(&resumed.id, "caller", 102).unwrap().status,
            Status::Closed
        );
    }
}
