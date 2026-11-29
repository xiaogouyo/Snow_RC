//! Public release metadata lives in the repository, outside GitHub REST quotas.
use super::*;

const FEEDS: [&str; 2] = [
    "https://raw.githubusercontent.com/xiaogouyo/Snow_RC/main/updates/latest.json",
    "https://github.com/xiaogouyo/Snow_RC/raw/refs/heads/main/updates/latest.json",
];

#[derive(Deserialize)]
struct Feed {
    schema: u32,
    version: String,
    windows_x64: Binary,
}

#[derive(Deserialize)]
struct Binary {
    url: String,
    size: u64,
    sha256: String,
    #[serde(default)]
    asset_id: u64,
}

fn parse(bytes: &[u8], current: (u32, u32, u32)) -> Result<Option<updater::Available>> {
    let feed: Feed = serde_json::from_slice(bytes)?;
    ensure!(feed.schema == 1, "不支持的更新信息版本");
    let version = release_version(&feed.version).context("更新版本格式无效")?;
    ensure!(
        feed.version == format!("v{}.{}.{}", version.0, version.1, version.2),
        "更新版本格式无效"
    );
    let hash = feed.windows_x64.sha256.to_ascii_lowercase();
    ensure!(
        hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()),
        "更新校验信息无效"
    );
    let filename = format!("SnowRC-{}-windows-x64.exe", feed.version);
    let root = format!(
        "https://github.com/xiaogouyo/Snow_RC/releases/download/{}/",
        feed.version
    );
    let assets = vec![
        updater::Asset {
            id: feed.windows_x64.asset_id,
            name: filename,
            browser_download_url: feed.windows_x64.url,
            size: feed.windows_x64.size,
        },
        updater::Asset {
            id: 0,
            name: "SHA256SUMS.txt".into(),
            browser_download_url: format!("{root}SHA256SUMS.txt"),
            size: 0,
        },
    ];
    let mut available =
        updater::select_assets(feed.version, assets).context("更新附件地址或大小无效")?;
    available.expected_hash = Some(hash);
    if version > current {
        Ok(Some(available))
    } else {
        Ok(None)
    }
}

pub async fn check(http: &Client, current: (u32, u32, u32)) -> Result<Option<updater::Available>> {
    for url in FEEDS {
        let attempt = async {
            let mut response = http
                .get(url)
                .header("Cache-Control", "no-cache")
                .send()
                .await?
                .error_for_status()?;
            ensure!(
                response.content_length().is_none_or(|n| n <= 32 * 1024),
                "更新信息过大"
            );
            let mut bytes = Vec::new();
            while let Some(chunk) = response.chunk().await? {
                ensure!(bytes.len() + chunk.len() <= 32 * 1024, "更新信息过大");
                bytes.extend_from_slice(&chunk);
            }
            parse(&bytes, current)
        };
        if let Ok(result) = attempt.await {
            return Ok(result);
        }
    }
    bail!("更新信息通道暂时不可用")
}

#[cfg(test)]
mod tests {
    use super::*;
    fn feed() -> serde_json::Value {
        serde_json::json!({"schema":1,"version":"v0.0.9","windows_x64":{"url":"https://github.com/xiaogouyo/Snow_RC/releases/download/v0.0.9/SnowRC-v0.0.9-windows-x64.exe","size":20000,"sha256":"ab".repeat(32)}})
    }
    #[test]
    fn feed_validates_version_origin_hash_and_size() -> Result<()> {
        let value = feed();
        let available = parse(&serde_json::to_vec(&value)?, (0, 0, 8))?.unwrap();
        assert_eq!(available.version, "v0.0.9");
        assert!(available.expected_hash.is_some());
        assert!(parse(&serde_json::to_vec(&value)?, (0, 0, 9))?.is_none());
        let mut changed = feed();
        changed["windows_x64"]["url"] = "https://attacker.test/file.exe".into();
        assert!(parse(&serde_json::to_vec(&changed)?, (0, 0, 8)).is_err());
        let mut changed = feed();
        changed["windows_x64"]["sha256"] = "invalid".into();
        assert!(parse(&serde_json::to_vec(&changed)?, (0, 0, 8)).is_err());
        let mut changed = feed();
        changed["windows_x64"]["size"] = 0.into();
        assert!(parse(&serde_json::to_vec(&changed)?, (0, 0, 8)).is_err());
        Ok(())
    }
    #[tokio::test]
    #[ignore = "requires the public repository release feed"]
    async fn public_feed_downloads_without_rest_api() -> Result<()> {
        let http = Client::builder()
            .timeout(Duration::from_secs(15))
            .user_agent("SnowRC-feed-QA")
            .build()?;
        let available = check(&http, (0, 0, 0)).await?.context("missing release")?;
        ensure!(available.expected_hash.is_some());
        eprintln!("REST-independent release feed: {} PASS", available.version);
        let progress = Arc::new(updater::Progress::default());
        let prepared = updater::download(available, progress.clone()).await?;
        {
            let scan = progress.scan.lock().unwrap_or_else(|e| e.into_inner());
            eprintln!(
                "Static feed download verified: {} mirrors checked, selected {}",
                scan.nodes.len(),
                scan.source
            );
        }
        fs::remove_file(&prepared.staged)?;
        if let Some(folder) = prepared.staged.parent() {
            fs::remove_dir(folder)?;
        }
        Ok(())
    }
}
