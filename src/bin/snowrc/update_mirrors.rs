//! Mirror host catalog follows SnowDown; no library or runtime dependency added.
use super::*;
use std::sync::Mutex;

#[derive(Clone)]
pub struct Node {
    pub host: String,
    pub status: String,
    pub latency: Option<u64>,
}

#[derive(Default)]
pub struct Scan {
    pub nodes: Vec<Node>,
    pub source: String,
    pub scanning: bool,
}

pub type Shared = Mutex<Scan>;

pub fn allowed(url: &reqwest::Url) -> bool {
    url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && url.port().is_none()
        && url.host_str().is_some_and(|h| {
            HOSTS.contains(&h)
                || matches!(
                    h,
                    "github.com"
                        | "api.github.com"
                        | "release-assets.githubusercontent.com"
                        | "objects.githubusercontent.com"
                )
        })
}

pub fn proxy_url(host: &str, original: &str) -> String {
    format!("https://{host}/{original}")
}

fn valid_range(value: Option<&str>, size: u64) -> bool {
    let Some(value) = value.and_then(|v| v.strip_prefix("bytes ")) else {
        return false;
    };
    let Some((range, total)) = value.split_once('/') else {
        return false;
    };
    let Some((start, end)) = range.split_once('-') else {
        return false;
    };
    start == "0"
        && total.parse::<u64>().ok() == Some(size)
        && end
            .parse::<u64>()
            .ok()
            .is_some_and(|e| (1..4096).contains(&e) && e < size)
}

async fn probe(http: &Client, url: &str, size: u64) -> Result<u64> {
    let began = Instant::now();
    let mut response = http
        .get(url)
        .header("Range", "bytes=0-4095")
        .header("Accept-Encoding", "identity")
        .send()
        .await?;
    let valid = if response.status() == reqwest::StatusCode::PARTIAL_CONTENT {
        valid_range(
            response
                .headers()
                .get("content-range")
                .and_then(|v| v.to_str().ok()),
            size,
        )
    } else {
        response.status() == reqwest::StatusCode::OK && response.content_length() == Some(size)
    };
    ensure!(valid, "附件大小或分段响应不匹配");
    let mut prefix = Vec::with_capacity(2);
    while let Some(chunk) = response.chunk().await? {
        prefix.extend(chunk.iter().copied().take(2 - prefix.len()));
        if prefix.len() == 2 {
            ensure!(prefix == b"MZ", "返回的不是 Windows 程序");
            return Ok(began.elapsed().as_millis() as u64);
        }
    }
    bail!("附件内容为空")
}

pub async fn scan(
    http: &Client,
    asset: &updater::Asset,
    progress: &Arc<updater::Progress>,
) -> Result<Vec<(usize, String)>> {
    {
        let mut state = progress.scan.lock().unwrap_or_else(|e| e.into_inner());
        state.scanning = true;
        state.nodes = HOSTS
            .iter()
            .map(|h| Node {
                host: (*h).into(),
                status: "等待检测".into(),
                latency: None,
            })
            .collect();
    }
    let mut jobs = tokio::task::JoinSet::new();
    let mut next = 0;
    while next < HOSTS.len() || !jobs.is_empty() {
        ensure!(
            !progress.cancel.load(std::sync::atomic::Ordering::Relaxed),
            "已取消下载"
        );
        while next < HOSTS.len() && jobs.len() < 8 {
            let index = next;
            next += 1;
            progress
                .scan
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .nodes[index]
                .status = "检测中".into();
            let http = http.clone();
            let url = proxy_url(HOSTS[index], &asset.browser_download_url);
            let size = asset.size;
            jobs.spawn(async move {
                (
                    index,
                    tokio::time::timeout(Duration::from_secs(5), probe(&http, &url, size)).await,
                )
            });
        }
        if let Some(job) = jobs.join_next().await {
            let (index, result) = job.context("镜像检测任务失败")?;
            let mut state = progress.scan.lock().unwrap_or_else(|e| e.into_inner());
            let node = &mut state.nodes[index];
            match result {
                Ok(Ok(latency)) => {
                    node.latency = Some(latency);
                    node.status = "可用".into();
                }
                Ok(Err(error)) => node.status = compact(&error.to_string(), 32),
                Err(_) => node.status = "超时".into(),
            }
        }
    }
    let mut state = progress.scan.lock().unwrap_or_else(|e| e.into_inner());
    state.scanning = false;
    let mut available: Vec<_> = state
        .nodes
        .iter()
        .enumerate()
        .filter_map(|(i, n)| {
            n.latency
                .map(|ms| (ms, i, proxy_url(&n.host, &asset.browser_download_url)))
        })
        .collect();
    available.sort_by_key(|(ms, i, _)| (*ms, *i));
    Ok(available.into_iter().map(|(_, i, url)| (i, url)).collect())
}

pub const HOSTS: [&str; 66] = [
    "down.mxw.qzz.io",
    "tvv.tw",
    "xsadwsd.kdns.fr",
    "fastgit.cc",
    "gh.monlor.com",
    "ghproxy.imciel.com",
    "gh.acmsz.top",
    "gh.07150721.xyz",
    "cdn.akaere.online",
    "git.yylx.win",
    "down.mxw.xx.kg",
    "ghfast.top",
    "gh.my-website.ccwu.cc",
    "github.mxw.qzz.io",
    "gh-proxy.com",
    "ghproxy.felicity.land",
    "github.tbap.top",
    "gh.noki.icu",
    "cdn.gh-proxy.com",
    "gh.sixyin.com",
    "free.cn.eu.org",
    "git.669966.xyz",
    "gh.b52m.cn",
    "github.chenc.dev",
    "gh.dpik.top",
    "ghproxy.net",
    "g.blfrp.cn",
    "github.dpik.top",
    "ghfile.geekertao.top",
    "gh.bugdey.us.kg",
    "github-proxy.memory-echoes.cn",
    "gh.927223.xyz",
    "gh.inkchills.cn",
    "jiashu.1win.eu.org",
    "gh.felicity.ac.cn",
    "gitproxy.mrhjx.cn",
    "gh.ddlc.top",
    "ghf.xn--eqrr82bzpe.top",
    "gh.catmak.name",
    "gitproxy.127731.xyz",
    "ghpxy.hwinzniej.top",
    "ghm.078465.xyz",
    "gh.jasonzeng.dev",
    "gp.zkitefly.eu.org",
    "github.geekery.cn",
    "github.ednovas.xyz",
    "ghproxy.1888866.xyz",
    "ghproxy.cxkpro.top",
    "gh.idayer.com",
    "gh.chjina.com",
    "ghp.keleyaa.com",
    "ghp.arslantu.xyz",
    "githubdog.com",
    "gh.meali.top",
    "777.z321.cc.cd",
    "g.z321.cc.cd",
    "gg.z321.cc.cd",
    "js.jiangss.shop",
    "github.ikgy.top",
    "cfgh.ikgy.top",
    "ghproxy.monkeyray.net",
    "gh.qfmc0721.cc.cd",
    "github.xxlab.tech",
    "proxy.yaoyaoling.net",
    "gh.ruan.dpdns.org",
    "github.nswrz.cn",
];

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn probe_checks_executable_prefix_and_current_size() -> Result<()> {
        use axum::{
            Router,
            http::{Response, StatusCode},
            routing::get,
        };
        let app = Router::new()
            .route(
                "/valid",
                get(|| async {
                    Response::builder()
                        .status(StatusCode::PARTIAL_CONTENT)
                        .header("content-range", "bytes 0-3/100")
                        .body(axum::body::Body::from("MZqa"))
                        .unwrap()
                }),
            )
            .route(
                "/html",
                get(|| async {
                    Response::builder()
                        .status(StatusCode::PARTIAL_CONTENT)
                        .header("content-range", "bytes 0-3/100")
                        .body(axum::body::Body::from("<htm"))
                        .unwrap()
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let http = Client::builder().no_proxy().build()?;
        assert!(
            probe(&http, &format!("http://{address}/valid"), 100)
                .await
                .is_ok()
        );
        assert!(
            probe(&http, &format!("http://{address}/html"), 100)
                .await
                .is_err()
        );
        assert!(
            probe(&http, &format!("http://{address}/valid"), 101)
                .await
                .is_err()
        );
        server.abort();
        Ok(())
    }
    #[test]
    fn range_requires_current_binary_size_and_bounded_prefix() {
        assert!(valid_range(Some("bytes 0-4095/20000"), 20000));
        assert!(!valid_range(Some("bytes 0-4095/20001"), 20000));
        assert!(!valid_range(Some("bytes 5-4095/20000"), 20000));
        assert!(!valid_range(Some("bytes 0-8191/20000"), 20000));
        assert!(!valid_range(None, 20000));
    }
    #[test]
    fn redirects_reject_unknown_hosts_and_non_https() {
        assert!(allowed(
            &reqwest::Url::parse("https://ghfast.top/file").unwrap()
        ));
        assert!(!allowed(
            &reqwest::Url::parse("https://ghfast.top.attacker.test/file").unwrap()
        ));
        assert!(!allowed(
            &reqwest::Url::parse("http://ghfast.top/file").unwrap()
        ));
        assert!(!allowed(
            &reqwest::Url::parse("https://user@ghfast.top/file").unwrap()
        ));
    }
}
