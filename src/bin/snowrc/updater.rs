//! Native, bounded download and a separate copy of this executable for replacement.
use super::*;
use sha2::{Digest, Sha256};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use uuid::Uuid;

const MAX_BINARY: u64 = 128 * 1024 * 1024;
const REPO_DOWNLOAD: &str = "https://github.com/xiaogouyo/Snow_RC/releases/download/";
static UPDATING: AtomicBool = AtomicBool::new(false);
pub(crate) fn is_updating() -> bool {
    UPDATING.load(Ordering::Acquire)
}

#[derive(Clone, Deserialize)]
pub struct Asset {
    #[serde(default)]
    pub id: u64,
    pub name: String,
    pub browser_download_url: String,
    pub size: u64,
}

#[derive(Clone)]
pub struct Available {
    pub version: String,
    pub binary: Asset,
    pub checksums: Asset,
    pub expected_hash: Option<String>,
}

#[derive(Default)]
pub struct Progress {
    pub received: AtomicU64,
    pub total: AtomicU64,
    pub cancel: AtomicBool,
    pub scan: update_mirrors::Shared,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Prepared {
    pub(super) staged: PathBuf,
    target: PathBuf,
    hash: String,
    process: u32,
}

pub fn select_assets(version: String, assets: Vec<Asset>) -> Option<Available> {
    let binary_name = format!("SnowRC-{version}-windows-x64.exe");
    let binary = assets.iter().find(|a| a.name == binary_name)?.clone();
    let checksums = assets.iter().find(|a| a.name == "SHA256SUMS.txt")?.clone();
    for asset in [&binary, &checksums] {
        let expected = format!("{REPO_DOWNLOAD}{version}/{}", asset.name);
        if asset.browser_download_url != expected {
            return None;
        }
    }
    if binary.size == 0 || binary.size > MAX_BINARY || checksums.size > 64 * 1024 {
        return None;
    }
    Some(Available {
        version,
        binary,
        checksums,
        expected_hash: None,
    })
}

fn checksum(manifest: &str, filename: &str) -> Result<String> {
    let matches: Vec<_> = manifest
        .lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            let hash = words.next()?;
            let name = words.next()?.trim_start_matches('*');
            (name == filename && words.next().is_none()).then_some(hash)
        })
        .collect();
    ensure!(matches.len() == 1, "更新校验文件缺少唯一的程序校验值");
    let hash = matches[0];
    ensure!(
        hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()),
        "更新校验值格式错误"
    );
    Ok(hash.to_ascii_lowercase())
}

fn file_hash(path: &Path) -> Result<String> {
    use std::io::Read;
    let mut file = fs::File::open(path)?;
    let mut digest = Sha256::new();
    let mut buffer = [0; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        digest.update(&buffer[..read]);
    }
    Ok(format!("{:x}", digest.finalize()))
}

async fn download_bytes(
    http: &Client,
    url: &str,
    limit: u64,
    progress: Option<&Progress>,
) -> Result<Vec<u8>> {
    let mut response = http
        .get(url)
        .header("Accept", "application/octet-stream")
        .send()
        .await?
        .error_for_status()?;
    ensure!(
        !response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.contains("application/json")),
        "附件 API 返回了元数据，改用备用下载路径"
    );
    ensure!(
        response.content_length().is_none_or(|n| n <= limit),
        "更新文件超出大小限制"
    );
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if let Some(progress) = progress {
            ensure!(!progress.cancel.load(Ordering::Relaxed), "已取消下载");
        }
        ensure!(
            (bytes.len() as u64).saturating_add(chunk.len() as u64) <= limit,
            "更新文件超出大小限制"
        );
        bytes.extend_from_slice(&chunk);
        if let Some(progress) = progress {
            progress
                .received
                .store(bytes.len() as u64, Ordering::Relaxed);
        }
    }
    Ok(bytes)
}

async fn download_asset(
    http: &Client,
    asset: &Asset,
    limit: u64,
    progress: Option<&Progress>,
) -> Result<Vec<u8>> {
    if asset.id > 0 {
        let api = format!(
            "https://api.github.com/repos/xiaogouyo/Snow_RC/releases/assets/{}",
            asset.id
        );
        match download_bytes(http, &api, limit, progress).await {
            Ok(bytes) => return Ok(bytes),
            Err(error) => {
                #[cfg(test)]
                eprintln!("Official asset API failed: {error:#}");
                #[cfg(not(test))]
                let _ = error;
            }
        }
        if let Some(progress) = progress {
            ensure!(!progress.cancel.load(Ordering::Relaxed), "已取消下载");
            progress.received.store(0, Ordering::Relaxed);
        }
    }
    download_bytes(http, &asset.browser_download_url, limit, progress).await
}

pub async fn download(available: Available, progress: Arc<Progress>) -> Result<Prepared> {
    let result = tokio::select! {
        result=download_inner(available,progress.clone())=>result,
        _=async {while !progress.cancel.load(Ordering::Relaxed){tokio::time::sleep(Duration::from_millis(100)).await;}}=>Err(anyhow!("已取消下载")),
    };
    if result.is_err() {
        let mut scan = progress.scan.lock().unwrap_or_else(|e| e.into_inner());
        scan.scanning = false;
        for node in &mut scan.nodes {
            if matches!(node.status.as_str(), "等待检测" | "检测中") {
                node.status = "已停止".into();
            }
        }
    }
    result
}

async fn download_inner(available: Available, progress: Arc<Progress>) -> Result<Prepared> {
    let http = Client::builder()
        .https_only(true)
        .connect_timeout(Duration::from_secs(15))
        .read_timeout(Duration::from_secs(20))
        .timeout(Duration::from_secs(300))
        .user_agent(concat!("SnowRC/", env!("CARGO_PKG_VERSION")))
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            let url = attempt.url();
            if attempt.previous().len() < 5 && update_mirrors::allowed(url) {
                attempt.follow()
            } else {
                attempt.stop()
            }
        }))
        .build()?;
    progress
        .total
        .store(available.binary.size, Ordering::Relaxed);
    let sources = update_mirrors::scan(&http, &available.binary, &progress).await?;
    progress
        .scan
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .source = "核对官方校验信息".into();
    let expected = if let Some(hash) = &available.expected_hash {
        hash.clone()
    } else if let Ok(manifest) = download_asset(&http, &available.checksums, 64 * 1024, None).await
    {
        checksum(std::str::from_utf8(&manifest)?, &available.binary.name)?
    } else {
        let release = update_feed::check(&http, (0, 0, 0))
            .await?
            .context("无法获取官方校验信息")?;
        ensure!(
            release.version == available.version && release.binary.size == available.binary.size,
            "更新信息已变化，请重新检查更新"
        );
        release.expected_hash.context("官方校验信息缺失")?
    };
    let mut selected = None;
    for (index, url) in sources.into_iter().take(5) {
        ensure!(!progress.cancel.load(Ordering::Relaxed), "已取消下载");
        progress.received.store(0, Ordering::Relaxed);
        {
            let mut scan = progress.scan.lock().unwrap_or_else(|e| e.into_inner());
            scan.source = scan.nodes[index].host.clone();
            scan.nodes[index].status = "下载中".into();
        }
        let result = tokio::time::timeout(
            Duration::from_secs(60),
            download_bytes(&http, &url, MAX_BINARY, Some(&progress)),
        )
        .await
        .map_err(|_| anyhow!("镜像下载超时"))
        .and_then(|r| r);
        match result.and_then(|bytes| {
            verify_binary(&bytes, available.binary.size, &expected)?;
            Ok(bytes)
        }) {
            Ok(bytes) => {
                progress
                    .scan
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .nodes[index]
                    .status = "下载完成，校验通过".into();
                selected = Some(bytes);
                break;
            }
            Err(error) => {
                progress
                    .scan
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .nodes[index]
                    .status = format!("失败：{}", compact(&error.to_string(), 24));
            }
        }
    }
    let bytes = if let Some(bytes) = selected {
        bytes
    } else {
        progress.received.store(0, Ordering::Relaxed);
        progress
            .scan
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .source = "GitHub 官方通道".into();
        download_asset(&http, &available.binary, MAX_BINARY, Some(&progress)).await?
    };
    ensure!(!progress.cancel.load(Ordering::Relaxed), "已取消下载");
    verify_binary(&bytes, available.binary.size, &expected)?;
    let folder = data_folder()?
        .join("updates")
        .join(Uuid::new_v4().to_string());
    fs::create_dir_all(&folder)?;
    let staged = folder.join("SnowRC-new.exe");
    fs::write(&staged, bytes)?;
    let target = std::env::current_exe()?.canonicalize()?;
    Ok(Prepared {
        staged,
        target,
        hash: expected,
        process: std::process::id(),
    })
}

fn verify_binary(bytes: &[u8], size: u64, expected: &str) -> Result<()> {
    ensure!(bytes.len() as u64 == size, "更新文件不完整");
    ensure!(
        format!("{:x}", Sha256::digest(bytes)) == expected,
        "SHA256 校验失败"
    );
    ensure!(bytes.starts_with(b"MZ"), "更新包不是 Windows 程序");
    Ok(())
}

pub fn install(prepared: &Prepared) -> Result<()> {
    let result = install_inner(prepared);
    if let Err(error) = &result {
        let paused = UPDATING.swap(false, Ordering::AcqRel);
        crate::diagnostics::error("update_install", None, error);
        if paused {
            let _ = background::resume();
        }
    }
    result
}
fn install_inner(prepared: &Prepared) -> Result<()> {
    use std::os::windows::process::CommandExt;
    ensure!(
        file_hash(&prepared.staged)? == prepared.hash,
        "下载文件已变化，请重新下载"
    );
    ensure!(
        prepared.target == std::env::current_exe()?.canonicalize()?,
        "更新目标不匹配"
    );
    let folder = prepared.staged.parent().context("更新目录无效")?;
    let helper = folder.join("SnowRC-update-helper.exe");
    fs::copy(std::env::current_exe()?, &helper)?;
    let manifest = folder.join("install.json");
    fs::write(&manifest, serde_json::to_vec(prepared)?)?;
    UPDATING.store(true, Ordering::Release);
    background::pause()?;
    let launched = std::process::Command::new(helper)
        .arg("--snowrc-apply-update")
        .arg(manifest)
        .creation_flags(0x08000000)
        .spawn()
        .context("无法启动更新程序；请检查程序目录写入权限");
    if let Err(error) = launched {
        let _ = background::resume();
        return Err(error);
    }
    Ok(())
}

/// Runs before the desktop/runtime is initialized. Never executes shell text.
pub fn apply_if_requested() -> Result<bool> {
    let args: Vec<_> = std::env::args_os().collect();
    if args.get(1).is_none_or(|arg| arg != "--snowrc-apply-update") {
        return Ok(false);
    }
    ensure!(args.len() == 3, "invalid updater arguments");
    let manifest = PathBuf::from(&args[2]).canonicalize()?;
    let folder = manifest.parent().context("missing update directory")?;
    let root = data_folder()?.join("updates").canonicalize()?;
    ensure!(
        folder.starts_with(&root) && folder != root,
        "invalid update staging directory"
    );
    ensure!(
        std::env::current_exe()?.canonicalize()?
            == folder.join("SnowRC-update-helper.exe").canonicalize()?,
        "invalid updater executable"
    );
    let result = (|| -> Result<()> {
        ensure!(
            fs::metadata(&manifest)?.len() < 16 * 1024,
            "invalid update manifest"
        );
        let prepared: Prepared = serde_json::from_slice(&fs::read(&manifest)?)?;
        use windows_sys::Win32::{
            Foundation::CloseHandle,
            System::Threading::{OpenProcess, WaitForSingleObject},
        };
        // A process handle also avoids PID reuse while waiting for the old UI.
        let process = unsafe { OpenProcess(0x00100000, 0, prepared.process) };
        if !process.is_null() {
            let waited = unsafe { WaitForSingleObject(process, 60_000) };
            unsafe {
                CloseHandle(process);
            }
            ensure!(
                waited == 0,
                "等待原程序退出超时；请先结束连接并关闭其他实例"
            );
        }
        ensure!(
            prepared.staged.canonicalize()? == folder.join("SnowRC-new.exe").canonicalize()?,
            "invalid staged executable"
        );
        ensure!(
            prepared.target.is_absolute()
                && prepared
                    .target
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("exe")),
            "invalid replacement target"
        );
        ensure!(
            file_hash(&prepared.staged)? == prepared.hash,
            "SHA256 校验失败，原程序未替换"
        );
        let backup = prepared
            .target
            .with_file_name(format!("SnowRC-backup-{}.exe", Uuid::new_v4()));
        // Windows holds an executing image open. Wait for the desktop to close,
        // bounded to 60 seconds, without terminating any user process.
        let mut moved = false;
        for _ in 0..120 {
            if fs::rename(&prepared.target, &backup).is_ok() {
                moved = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(500));
        }
        ensure!(
            moved,
            "原程序仍在使用或目录不可写；请关闭其他 SnowRC 实例后重试"
        );
        let replaced = (|| -> Result<()> {
            fs::copy(&prepared.staged, &prepared.target)?;
            ensure!(
                file_hash(&prepared.target)? == prepared.hash,
                "替换后校验失败"
            );
            std::process::Command::new(&prepared.target).spawn()?;
            Ok(())
        })();
        if let Err(error) = replaced {
            let _ = fs::remove_file(&prepared.target);
            fs::rename(&backup, &prepared.target).context("无法恢复原程序，备份保留在程序目录")?;
            let _ = std::process::Command::new(&prepared.target).spawn();
            return Err(error);
        }
        let _ = fs::remove_file(backup);
        let _ = fs::remove_file(&prepared.staged);
        let _ = fs::remove_file(&manifest);
        Ok(())
    })();
    if let Err(error) = &result {
        let message = format!("SnowRC 更新失败：{error:#}\n原程序或备份保留，请重新运行后重试。");
        let _ = fs::write(folder.join("update-error.txt"), &message);
        use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
        let title: Vec<u16> = "SnowRC 更新".encode_utf16().chain(Some(0)).collect();
        let message: Vec<u16> = message.encode_utf16().chain(Some(0)).collect();
        unsafe {
            MessageBoxW(
                std::ptr::null_mut(),
                message.as_ptr(),
                title.as_ptr(),
                MB_OK | MB_ICONERROR,
            );
        }
    }
    result?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn corrupt_mirror_payload_is_rejected_before_install() {
        let valid = b"MZvalid-executable";
        let hash = format!("{:x}", Sha256::digest(valid));
        assert!(verify_binary(valid, valid.len() as u64, &hash).is_ok());
        assert!(verify_binary(b"MZevil-executable!", valid.len() as u64, &hash).is_err());
        assert!(verify_binary(valid, valid.len() as u64 + 1, &hash).is_err());
    }

    #[tokio::test]
    #[ignore = "requires the matching published GitHub release and downloads its executable"]
    async fn downloads_published_release_and_verifies_sha256() -> Result<()> {
        let test_version = std::env::var("SNOWRC_QA_RELEASE_TAG")
            .unwrap_or_else(|_| concat!("v", env!("CARGO_PKG_VERSION")).into());
        let version = test_version.as_str();
        let release: GithubRelease = Client::builder()
            .timeout(Duration::from_secs(20))
            .user_agent("SnowRC-update-QA")
            .build()?
            .get(format!(
                "https://api.github.com/repos/xiaogouyo/Snow_RC/releases/tags/{version}"
            ))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        let available = select_assets(version.into(), release.assets)
            .context("missing native update assets")?;
        let progress = Arc::new(Progress::default());
        let download = download(available, progress.clone());
        tokio::pin!(download);
        let prepared = loop {
            tokio::select! {
                result=&mut download=>break result?,
                _=tokio::time::sleep(Duration::from_secs(5))=>eprintln!("Update download: {}/{} bytes",progress.received.load(Ordering::Relaxed),progress.total.load(Ordering::Relaxed)),
            }
        };
        ensure!(file_hash(&prepared.staged)? == prepared.hash);
        {
            let scan = progress.scan.lock().unwrap_or_else(|e| e.into_inner());
            ensure!(scan.nodes.len() == update_mirrors::HOSTS.len());
            ensure!(!scan.scanning);
            eprintln!(
                "Mirror scan: {} checked, {} available; selected source: {}",
                scan.nodes.len(),
                scan.nodes.iter().filter(|n| n.latency.is_some()).count(),
                scan.source
            );
        }
        ensure!(
            progress.received.load(Ordering::Relaxed) == progress.total.load(Ordering::Relaxed)
        );
        fs::remove_file(&prepared.staged)?;
        if let Some(folder) = prepared.staged.parent() {
            fs::remove_dir(folder)?;
        }
        Ok(())
    }
    #[test]
    fn checksum_requires_exact_unique_asset() {
        let hash = "ab".repeat(32);
        assert_eq!(
            checksum(&format!("{hash}  SnowRC.exe\n"), "SnowRC.exe").unwrap(),
            hash
        );
        assert!(checksum(&format!("{hash}  other.exe"), "SnowRC.exe").is_err());
        assert!(checksum("invalid SnowRC.exe", "SnowRC.exe").is_err());
        assert!(
            checksum(
                &format!("{hash} SnowRC.exe\n{hash} SnowRC.exe"),
                "SnowRC.exe"
            )
            .is_err()
        );
    }
    #[test]
    fn assets_reject_foreign_hosts_and_oversize_binaries() {
        let version = "v0.0.6".to_string();
        let assets = vec![
            Asset {
                id: 0,
                name: "SnowRC-v0.0.6-windows-x64.exe".into(),
                browser_download_url: format!(
                    "{REPO_DOWNLOAD}v0.0.6/SnowRC-v0.0.6-windows-x64.exe"
                ),
                size: 100,
            },
            Asset {
                id: 0,
                name: "SHA256SUMS.txt".into(),
                browser_download_url: format!("{REPO_DOWNLOAD}v0.0.6/SHA256SUMS.txt"),
                size: 173,
            },
        ];
        assert!(select_assets(version.clone(), assets.clone()).is_some());
        let mut altered = assets.clone();
        altered[0].browser_download_url = "https://example.com/SnowRC.exe".into();
        assert!(select_assets(version.clone(), altered).is_none());
        let mut altered = assets;
        altered[0].size = MAX_BINARY + 1;
        assert!(select_assets(version, altered).is_none());
    }
}
