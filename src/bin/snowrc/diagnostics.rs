//! Bounded, per-process diagnostic files. No media, SDP or credentials are logged.
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::{SystemTime, UNIX_EPOCH},
};

const LIMIT: u64 = 2 * 1024 * 1024;
const BACKUPS: usize = 3;
static LOGGER: OnceLock<Mutex<(PathBuf, &'static str)>> = OnceLock::new();

pub(crate) fn folder() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("Snow_RC/logs")
}

pub(crate) fn initialize() {
    let role = match std::env::args().nth(1).as_deref() {
        Some("--snowrc-windows-service") => "service",
        Some("--snowrc-system-agent") => "agent",
        Some("--snowrc-service-setup") => "setup",
        _ => "application",
    };
    let root = if matches!(role, "service" | "agent") {
        std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|p| p.join("logs")))
            .unwrap_or_else(folder)
    } else {
        folder()
    };
    let _ = LOGGER.set(Mutex::new((root.clone(), role)));
    // Expire only old diagnostic files; never inspect profile or credential files.
    if let Ok(entries) = fs::read_dir(&root) {
        for entry in entries.flatten() {
            if entry.file_name().to_string_lossy().starts_with("snowrc-")
                && entry.path().extension().is_some_and(|v| v == "log")
                && entry
                    .metadata()
                    .ok()
                    .and_then(|m| m.modified().ok())
                    .and_then(|t| t.elapsed().ok())
                    .is_some_and(|age| age.as_secs() > 14 * 86400)
            {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
    event("INFO", "process", None, "started", "");
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let message = info
            .payload()
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| info.payload().downcast_ref::<String>().map(String::as_str))
            .unwrap_or("non-text panic");
        event(
            "ERROR",
            "panic",
            None,
            "rust_panic",
            &format!(
                "{info_location}: {message}\n{trace}",
                info_location = info.location().map(ToString::to_string).unwrap_or_default(),
                trace = std::backtrace::Backtrace::force_capture()
            ),
        );
        previous(info);
    }));
}

// Defensive filtering for errors that contain a URL or an authentication header.
fn redact(text: &str) -> String {
    let mut text = text.chars().take(16384).collect::<String>();
    for key in [
        "authorization",
        "password",
        "access_token",
        "refresh_token",
        "access_code",
        "token",
        "secret",
        "cookie",
    ] {
        let mut offset = 0;
        loop {
            let lower = text.to_ascii_lowercase();
            let Some(found) = lower[offset..].find(key) else {
                break;
            };
            let start = offset + found + key.len();
            let rest = &text[start..];
            let value = rest.trim_start_matches(['"', '\'', ' ', ':', '=']);
            if value.len() == rest.len() {
                offset = start;
                continue;
            }
            let begin = text.len() - value.len();
            let end = begin
                + value
                    .find(['\r', '\n', ',', '}', '"', '\''])
                    .unwrap_or(value.len());
            text.replace_range(begin..end, "[REDACTED]");
            offset = begin + "[REDACTED]".len();
        }
    }
    // OAuth codes and tokens may be query parameters. Keep the URL path only.
    let mut offset = 0;
    while let Some(found) = text[offset..].find("http") {
        let begin = offset + found;
        let end = begin
            + text[begin..]
                .find([' ', '\r', '\n', '"', '\'', ')'])
                .unwrap_or(text.len() - begin);
        if let Some(query) = text[begin..end].find('?') {
            let query = begin + query;
            text.replace_range(query..end, "?[REDACTED]");
            offset = query + "?[REDACTED]".len();
        } else {
            offset = end;
        }
    }
    text
}

fn write_record(
    root: &Path,
    role: &str,
    pid: u32,
    record: &serde_json::Value,
    limit: u64,
) -> std::io::Result<()> {
    fs::create_dir_all(root)?;
    let path = root.join(format!("snowrc-{role}-{pid}.log"));
    if fs::metadata(&path).is_ok_and(|m| m.len() >= limit) {
        let backup = |index| root.join(format!("snowrc-{role}-{pid}.{index}.log"));
        let _ = fs::remove_file(backup(BACKUPS));
        for index in (1..BACKUPS).rev() {
            if backup(index).exists() {
                fs::rename(backup(index), backup(index + 1))?;
            }
        }
        fs::rename(&path, backup(1))?;
    }
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    serde_json::to_writer(&mut file, record)?;
    file.write_all(b"\n")?;
    file.flush()
}

pub(crate) fn event(
    level: &str,
    component: &str,
    session: Option<&str>,
    event: &str,
    details: &str,
) {
    let logger = LOGGER.get_or_init(|| {
        Mutex::new((
            if cfg!(test) {
                std::env::temp_dir().join(format!("snowrc-log-tests-{}", std::process::id()))
            } else {
                folder()
            },
            "application",
        ))
    });
    let config = logger.lock().unwrap_or_else(|e| e.into_inner());
    let record = serde_json::json!({
        "timestamp_unix_ms": SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64,
        "version": env!("CARGO_PKG_VERSION"), "pid": std::process::id(),
        "role": config.1, "thread": format!("{:?}", std::thread::current().id()),
        "level": level, "component": component, "session": session,
        "event": event, "details": redact(details),
    });
    // Logging failure must not terminate a session or recurse into the panic hook.
    let _ = write_record(&config.0, config.1, std::process::id(), &record, LIMIT);
}

pub(crate) fn error(component: &str, session: Option<&str>, error: &anyhow::Error) {
    event("ERROR", component, session, "failed", &format!("{error:#}"));
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rotation_keeps_complete_records_and_bounded_backups() {
        let root = std::env::temp_dir().join(format!("snowrc-rotation-{}", uuid::Uuid::new_v4()));
        for index in 0..8 {
            write_record(
                &root,
                "test",
                1,
                &serde_json::json!({"index":index,"message":"中文\nerror"}),
                1,
            )
            .unwrap();
        }
        let mut indices = Vec::new();
        for entry in fs::read_dir(&root).unwrap().flatten() {
            let text = fs::read_to_string(entry.path()).unwrap();
            indices.push(
                serde_json::from_str::<serde_json::Value>(text.trim()).unwrap()["index"]
                    .as_u64()
                    .unwrap(),
            );
        }
        indices.sort();
        assert_eq!(indices, [4, 5, 6, 7]);
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn errors_keep_hresult_but_remove_credentials() {
        let text = redact(
            "H.264 MF 91 HRESULT 0x80004005 password=abc, token=def\nAuthorization: Bearer xyz\nhttps://example.com/callback?code=private",
        );
        for secret in ["abc", "def", "xyz", "private"] {
            assert!(!text.contains(secret));
        }
        assert!(text.contains("0x80004005"));
    }
}
