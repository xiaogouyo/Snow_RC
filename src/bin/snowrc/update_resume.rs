use super::*;
const FILE: &str = "update-resume.dpapi";
#[derive(Serialize, Deserialize)]
pub(super) struct Resume {
    pub profile: SavedDevice,
    pub unattended: bool,
    pub sessions: Vec<(String, bool)>,
    #[serde(default)]
    pub view_only_sessions: Vec<String>,
    expires: u64,
    executable: PathBuf,
}
fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
impl Resume {
    fn valid(&self, time: u64, executable: &Path) -> bool {
        self.expires > time
            && self.expires <= time + 120
            && self.executable == executable
            && endpoint(&self.profile.origin).is_ok()
    }
}
pub(super) fn clear() {
    if let Ok(dir) = data_folder() {
        let _ = fs::remove_file(dir.join(FILE));
    }
}
pub(super) fn save(app: &Desktop) -> Result<()> {
    clear();
    let Some(backend) = &app.backend else {
        return Ok(());
    };
    let Some(credentials) = &backend.credentials else {
        return Ok(());
    };
    let resume = Resume {
        profile: SavedDevice {
            origin: app.server.clone(),
            email: app.email.clone(),
            access_code: backend.access_code.clone(),
            credentials: Credentials {
                device: credentials.device.clone(),
                token: credentials.token.clone(),
            },
        },
        unattended: app.unattended,
        view_only_sessions: app
            .viewer
            .as_ref()
            .filter(|viewer| viewer.is_view_only())
            .and_then(|viewer| viewer.resumable_session())
            .into_iter()
            .collect(),
        sessions: [(&app.viewer, false), (&app.camera_viewer, true)]
            .into_iter()
            .filter_map(|(viewer, camera)| {
                viewer.as_ref()?.resumable_session().map(|id| (id, camera))
            })
            .collect(),
        expires: now() + 120,
        executable: std::env::current_exe()?.canonicalize()?,
    };
    fs::write(
        data_folder()?.join(FILE),
        dpapi(&serde_json::to_vec(&resume)?, true)?,
    )?;
    Ok(())
}
pub(super) fn take() -> Option<Resume> {
    let path = data_folder().ok()?.join(FILE);
    let bytes = fs::read(&path).ok()?;
    let _ = fs::remove_file(path);
    let state: Resume = serde_json::from_slice(&dpapi(&bytes, false).ok()?).ok()?;
    state
        .valid(now(), &std::env::current_exe().ok()?.canonicalize().ok()?)
        .then_some(state)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn handoff_expires_and_is_bound_to_executable() {
        let state = Resume {
            profile: SavedDevice {
                origin: "https://example.com".into(),
                email: String::new(),
                credentials: Credentials {
                    device: "guest".into(),
                    token: "test-only".into(),
                },
                access_code: None,
            },
            unattended: false,
            sessions: vec![("approved-session".into(), false)],
            view_only_sessions: vec!["approved-session".into()],
            expires: 120,
            executable: PathBuf::from("C:/SnowRC/SnowRC.exe"),
        };
        assert!(state.valid(100, &state.executable));
        assert!(!state.valid(120, &state.executable));
        assert!(!state.valid(0, &PathBuf::from("other")));
        assert!(!state.valid(100, Path::new("C:/Other/SnowRC.exe")));
        let bytes = serde_json::to_vec(&state).unwrap();
        let sealed = dpapi(&bytes, true).unwrap();
        assert!(
            !sealed
                .windows(b"test-only".len())
                .any(|v| v == b"test-only")
        );
        let restored: Resume = serde_json::from_slice(&dpapi(&sealed, false).unwrap()).unwrap();
        assert!(restored.valid(100, &state.executable));
        assert_eq!(restored.view_only_sessions, state.view_only_sessions);
    }
}

impl Desktop {
    pub(super) fn start_update_install(&mut self) {
        if self.update_install.is_some() {
            return;
        }
        let Some(prepared) = self.prepared_update.clone() else {
            return;
        };
        if let Err(error) = save(self) {
            self.message(format!("无法准备更新恢复信息：{error:#}"), true);
            return;
        }
        let backend = self.backend.clone();
        self.update_notice =
            "校验通过，正在更新并重启；保留控制窗口可自动重连（升级等待最多 120 秒）。".into();
        self.update_install = Some(self.runtime.spawn(async move {
            if let Some(backend) = backend {
                if let Err(error) = backend.change(Request::PrepareUpdate).await {
                    crate::diagnostics::error("update_reconnect_prepare", None, &error);
                }
            }
            tokio::task::spawn_blocking(move || updater::install(&prepared)).await??;
            Ok(())
        }));
    }
}
