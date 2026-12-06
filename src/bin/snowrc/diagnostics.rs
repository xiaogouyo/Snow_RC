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
const TOTAL_LIMIT: u64 = 32 * 1024 * 1024;
const CRITICAL_COUNT: usize = 256;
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
        Some("--snowrc-input-agent") => "input-agent",
        Some("--snowrc-service-setup") => "setup",
        _ => "application",
    };
    let root = if matches!(role, "service" | "agent" | "input-agent") {
        std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|p| p.join("logs")))
            .unwrap_or_else(folder)
    } else {
        folder()
    };
    let _ = LOGGER.set(Mutex::new((root.clone(), role)));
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
    file.flush()?;
    if record["level"] == "ERROR" {
        preserve_error(root, record)?;
    }
    prune(root, TOTAL_LIMIT)
}

fn prune(root: &Path, budget: u64) -> std::io::Result<()> {
    let mut files: Vec<_> = fs::read_dir(root)?
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if !name.starts_with("snowrc-") || !name.ends_with(".log") {
                return None;
            }
            let metadata = entry.metadata().ok()?;
            if !entry.file_type().ok()?.is_file() {
                return None;
            }
            Some((metadata.modified().ok(), metadata.len(), entry.path()))
        })
        .collect();
    files.sort_by_key(|f| f.0);
    let mut total: u64 = files.iter().map(|f| f.1).sum();
    for (_, size, path) in files {
        if total <= budget {
            break;
        }
        if let Ok(text) = fs::read_to_string(&path) {
            for line in text.lines() {
                if let Ok(record) = serde_json::from_str::<serde_json::Value>(line) {
                    if record["level"] == "ERROR" {
                        preserve_error(root, &record)?;
                    }
                }
            }
        }
        if fs::remove_file(path).is_ok() {
            total = total.saturating_sub(size);
        }
    }
    Ok(())
}

fn preserve_error(root: &Path, record: &serde_json::Value) -> std::io::Result<()> {
    // A shared OS file lock serializes UI/service processes writing this directory.
    let lock = fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(root.join("snowrc-critical.lock"))?;
    lock.lock()?;
    let path = root.join("snowrc-critical.json");
    let mut summary: serde_json::Value = fs::read(&path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_else(|| serde_json::json!({"errors":[],"additional_distinct_errors":0}));
    let entries = summary["errors"]
        .as_array_mut()
        .ok_or_else(|| std::io::Error::other("Invalid critical log"))?;
    let key = |a: &serde_json::Value| {
        (
            a["component"].clone(),
            a["event"].clone(),
            a["details"].clone(),
        )
    };
    if let Some(existing) = entries.iter_mut().find(|e| key(&e["first"]) == key(record)) {
        existing["count"] = existing["count"]
            .as_u64()
            .unwrap_or(1)
            .saturating_add(1)
            .into();
        existing["last_seen"] = record["timestamp_unix_ms"].clone();
    } else if entries.len() < CRITICAL_COUNT {
        entries.push(
            serde_json::json!({"first":record,"count":1,"last_seen":record["timestamp_unix_ms"]}),
        );
    } else {
        summary["additional_distinct_errors"] = summary["additional_distinct_errors"]
            .as_u64()
            .unwrap_or(0)
            .saturating_add(1)
            .into();
    }
    // At most 256 redacted records (16 KiB each), separate from rotating logs.
    let bytes = serde_json::to_vec(&summary)?;
    let temporary = root.join("snowrc-critical.tmp");
    fs::write(&temporary, bytes)?;
    fs::rename(temporary, path)?;
    Ok(())
}

#[cfg(windows)]
pub(crate) fn export_zip(service: Option<&Path>) -> anyhow::Result<PathBuf> {
    export_zip_inner(service, true)
}

#[cfg(windows)]
pub(crate) fn export_zip_quiet(service: Option<&Path>) -> anyhow::Result<PathBuf> {
    export_zip_inner(service, false)
}

#[cfg(windows)]
fn export_zip_inner(service: Option<&Path>, reveal: bool) -> anyhow::Result<PathBuf> {
    use anyhow::{Context, ensure};
    use std::os::windows::process::CommandExt;
    let exports = folder()
        .parent()
        .context("无法定位日志目录")?
        .join("log-exports");
    fs::create_dir_all(&exports)?;
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let stage = exports.join(format!("snapshot-{stamp}-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&stage)?;
    let archive = exports.join(format!("SnowRC-logs-{stamp}-{}.zip", uuid::Uuid::new_v4()));
    let result = (|| -> anyhow::Result<()> {
        let mut unavailable = Vec::new();
        for (label, root) in [
            ("client", Some(folder())),
            ("service", service.map(Path::to_path_buf)),
        ] {
            let Some(root) = root else {
                unavailable.push(format!("{label}: unavailable"));
                continue;
            };
            let dest = stage.join(label);
            fs::create_dir(&dest)?;
            match fs::read_dir(&root) {
                Ok(entries) => {
                    for entry in entries.flatten() {
                        let name = entry.file_name();
                        let name = name.to_string_lossy();
                        if name.starts_with("snowrc-")
                            && (name.ends_with(".log") || name == "snowrc-critical.json")
                            && entry.file_type()?.is_file()
                        {
                            if let Err(error) = fs::copy(entry.path(), dest.join(name.as_ref())) {
                                unavailable.push(format!("{label}/{name}: {error}"));
                            }
                        }
                    }
                }
                Err(error) => unavailable.push(format!("{label}: {error}")),
            }
        }
        fs::write(
            stage.join("manifest.json"),
            serde_json::to_vec_pretty(
                &serde_json::json!({"version":env!("CARGO_PKG_VERSION"),"exported_unix":stamp,"unavailable":unavailable,"retention":"32 MiB ordinary per directory; first 256 distinct errors retained with occurrence counts"}),
            )?,
        )?;
        let powershell = PathBuf::from(std::env::var_os("SystemRoot").context("无法定位 Windows")?)
            .join("System32/WindowsPowerShell/v1.0/powershell.exe");
        let status = std::process::Command::new(powershell).creation_flags(0x08000000)
            .args(["-NoProfile", "-NonInteractive", "-Command", "Compress-Archive -LiteralPath $env:SNOWRC_LOG_STAGE -DestinationPath $env:SNOWRC_LOG_ZIP -ErrorAction Stop"])
            .env("SNOWRC_LOG_STAGE", &stage).env("SNOWRC_LOG_ZIP", &archive).status()?;
        ensure!(
            status.success() && archive.metadata()?.len() > 0,
            "日志压缩失败"
        );
        Ok(())
    })();
    let _ = fs::remove_dir_all(&stage);
    result?;
    if reveal {
        let _ = std::process::Command::new("explorer.exe")
            .arg("/select,").arg(&archive).creation_flags(0x08000000).spawn();
    }
    Ok(archive)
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
    #[cfg(windows)]
    #[ignore = "exports current user logs on explicit request"]
    fn export_current_logs_zip() {
        let archive = export_zip(None).unwrap();
        assert!(fs::read(&archive).unwrap().starts_with(b"PK"));
        println!("{}", archive.display());
    }
    #[test]
    fn pruning_keeps_critical_errors_and_deduplicates_repeats() {
        let root = std::env::temp_dir().join(format!("snowrc-retention-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let error = serde_json::json!({"level":"ERROR","component":"input","event":"failed","details":"Windows input denied","timestamp_unix_ms":1});
        fs::write(root.join("snowrc-old-1.log"), format!("{}\n", error)).unwrap();
        prune(&root, 0).unwrap();
        preserve_error(&root, &error).unwrap();
        let saved: serde_json::Value =
            serde_json::from_slice(&fs::read(root.join("snowrc-critical.json")).unwrap()).unwrap();
        assert_eq!(saved["errors"].as_array().unwrap().len(), 1);
        assert_eq!(saved["errors"][0]["count"], 2);
        assert!(!root.join("snowrc-old-1.log").exists());
        fs::remove_dir_all(root).unwrap();
    }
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
