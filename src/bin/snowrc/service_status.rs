//! Account-independent coordination-service reachability, with bounded idle polling.
use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum State {
    Checking,
    Connected,
    Reachable,
    Failed,
}

pub(super) struct Monitor {
    pub state: State,
    pub detail: String,
    origin: String,
    task: Option<Inbox<State>>,
    next: Instant,
    /// Consecutive probe failures. One slow handshake must not flip the badge.
    failures: u32,
}

impl Default for Monitor {
    fn default() -> Self {
        Self {
            state: State::Checking,
            detail: "正在连接 P2P 协调服务器。".into(),
            origin: String::new(),
            task: None,
            next: Instant::now(),
            failures: 0,
        }
    }
}

impl Monitor {
    pub fn tick(&mut self, runtime: &tokio::runtime::Handle, origin: &str) {
        if self.origin != origin {
            if let Some(task) = self.task.take() {
                task.abort();
            }
            self.origin = origin.into();
            self.state = State::Checking;
            self.detail = "正在连接 P2P 协调服务器。".into();
            self.failures = 0;
            self.next = Instant::now();
        }
        if self.task.as_ref().is_some_and(|task| task.is_finished()) {
            let task = self.task.take().unwrap();
            match runtime.block_on(task) {
                Ok(Ok(state)) => {
                    self.failures = 0;
                    self.state = state;
                    self.detail = if state == State::Connected {
                        "客户端与 P2P 协调服务通信正常。"
                    } else {
                        "已收到协调服务响应；当前服务端暂不支持健康检查。"
                    }
                    .into();
                }
                _ => {
                    self.failures += 1;
                    // Only report a failure after two consecutive misses, so a
                    // single slow TLS handshake keeps the previous state.
                    if self.failures >= 2 || self.state == State::Checking {
                        self.state = State::Failed;
                        self.detail = "暂时无法连接 P2P 协调服务器，请检查网络或稍后重试。".into();
                    }
                }
            }
            self.next = Instant::now()
                + Duration::from_secs(if self.state == State::Failed { 5 } else { 15 });
        }
        if self.task.is_none() && Instant::now() >= self.next {
            let origin = self.origin.clone();
            self.task = Some(runtime.spawn(probe(origin)));
        }
    }

    pub fn wake_after(&self) -> Duration {
        if self.task.is_some() {
            Duration::from_millis(100)
        } else {
            self.next.saturating_duration_since(Instant::now())
        }
    }

    pub fn label(&self) -> &'static str {
        match self.state {
            State::Checking => "服务状态 · 连接中",
            State::Connected => "服务状态 · 已连接",
            State::Reachable => "服务状态 · 可达",
            State::Failed => "服务状态 · 连接异常",
        }
    }
}

impl Drop for Monitor {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

async fn probe(origin: String) -> Result<State> {
    // Total deadline also includes fallback; never send account tokens or create sessions.
    // The budget has to cover a slow cross-province TLS handshake: a 5 s cap
    // reported "连接异常" on healthy links whose handshake alone took longer.
    timeout(Duration::from_secs(15), async {
        let base = Url::parse(&origin)?;
        ensure!(
            matches!(base.scheme(), "https" | "http"),
            "invalid service scheme"
        );
        let http = Client::builder()
            .connect_timeout(Duration::from_secs(6))
            .timeout(Duration::from_secs(12))
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        let response = http.get(base.join("/health")?).send().await?;
        if response.status().is_success() {
            ensure!(
                response.content_length().is_none_or(|size| size <= 1024),
                "invalid health response"
            );
            let mut response = response;
            let mut body = Vec::new();
            while let Some(chunk) = response.chunk().await? {
                ensure!(body.len() + chunk.len() <= 1024, "invalid health response");
                body.extend_from_slice(&chunk);
            }
            let health: serde_json::Value = serde_json::from_slice(&body)?;
            ensure!(
                health["service"] == "snowrc-coordination" && health["status"] == "ok",
                "service unhealthy"
            );
            return Ok(State::Connected);
        }
        ensure!(
            response.status() == reqwest::StatusCode::NOT_FOUND,
            "service unhealthy"
        );
        // Compatibility with released servers: a GET to the POST-only guest RPC
        // verifies transport reachability, without triggering an RPC or risk limits.
        let response = http.get(base.join("/v1/guest")?).send().await?;
        ensure!(
            response.status() == reqwest::StatusCode::METHOD_NOT_ALLOWED
                && response
                    .headers()
                    .get(reqwest::header::ALLOW)
                    .and_then(|v| v.to_str().ok())
                    .is_some_and(|v| v.split(',').any(|m| m.trim() == "POST")),
            "coordination service unavailable"
        );
        Ok(State::Reachable)
    })
    .await
    .context("service check timed out")?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn detects_health_and_legacy_routes_without_logging_in() {
        for (healthy, expected) in [(true, State::Connected), (false, State::Reachable)] {
            let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let rpc_calls = calls.clone();
            let mut app = axum::Router::new().route(
                "/v1/guest",
                axum::routing::post(move || async move {
                    rpc_calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    axum::http::StatusCode::OK
                }),
            );
            if healthy {
                app = app.route(
                    "/health",
                    axum::routing::get(|| async {
                        axum::Json(
                            serde_json::json!({"service":"snowrc-coordination","status":"ok"}),
                        )
                    }),
                );
            }
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let origin = format!("http://{}", listener.local_addr().unwrap());
            let task = tokio::spawn(async move {
                axum::serve(listener, app).await.unwrap();
            });
            assert_eq!(probe(origin).await.unwrap(), expected);
            assert_eq!(
                calls.load(std::sync::atomic::Ordering::Relaxed),
                0,
                "Probe must not invoke RPC"
            );
            task.abort();
        }
    }

    #[tokio::test]
    async fn rejects_wrong_service_and_unavailable_server() {
        let app = axum::Router::new().route(
            "/health",
            axum::routing::get(|| async { "a login page is not a healthy coordination service" }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        assert!(probe(origin.clone()).await.is_err());
        task.abort();
        let _ = task.await;
        assert!(probe(origin).await.is_err());
    }
}
