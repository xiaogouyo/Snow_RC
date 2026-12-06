use super::*;

const WINDOW: Duration = Duration::from_secs(20);
async fn recovery_window(backend: &Backend, id: &str) -> Duration {
    backend
        .call::<u64>(Request::UpdateWindow { id: id.into() })
        .await
        .ok()
        .filter(|seconds| *seconds > 0)
        .map_or(WINDOW, |seconds| Duration::from_secs(seconds.min(120)))
}
async fn cancelled(stop: &mut watch::Receiver<bool>) {
    let _ = stop.wait_for(|v| *v).await;
}

async fn attempt(
    backend: &Backend,
    session: &Session,
    io: ViewerIo,
    peer: &mut Option<RTCPeerConnection>,
) -> Result<String> {
    let id = &session.id;
    io.status.send_replace(ConnectionStatus::phase(
        if session.unattended || session.resume_control.is_some() {
            ConnectionStage::AuthorizedHost
        } else {
            ConnectionStage::Approval
        },
    ));
    timeout(Duration::from_secs(90), async {
        loop {
            match backend.session(id).await?.status {
                Status::Approved => return Ok::<(), anyhow::Error>(()),
                Status::Closed => bail!("会话已结束或重连授权已失效"),
                Status::Pending => sleep(POLL).await,
            }
        }
    })
    .await
    .context("等待确认超时")??;
    io.status
        .send_replace(ConnectionStatus::phase(ConnectionStage::Negotiating));
    *peer = Some(backend.peer(id).await?);
    let result = super::view(backend, id, peer.as_ref().unwrap(), io).await;
    result?;
    Ok("远程会话已结束。".into())
}

pub(crate) async fn view(
    backend: Arc<Backend>,
    request: Request,
    io: ViewerIo,
    mut stop: watch::Receiver<bool>,
) -> Result<String> {
    let created = tokio::select! {
        biased;
        _=cancelled(&mut stop)=>return Ok("连接已停止。".into()),
        result=backend.call::<Session>(request)=>result?,
    };
    let camera = io.camera;
    ensure!(created.camera == camera, "服务端返回了不同类型的会话");
    let mut wait = if created.resume_control.is_some() {
        recovery_window(&backend, &created.id).await
    } else {
        WINDOW
    };
    let mut deadline = created.resume_control.map(|_| Instant::now() + wait);
    let mut session = created;
    loop {
        *io.session_id.lock().unwrap_or_else(|e| e.into_inner()) = Some(session.id.clone());
        io.frames.send_replace(None);
        io.input_warning.send_replace(None);
        io.audio_cancel.send_replace(None);
        io.network_frames.h264.store(false, Ordering::Release);
        io.capabilities.send_replace(false);
        io.audio_state
            .send_replace(audio_transport::AudioState::Off);
        let mut status = io.status.subscribe();
        let guard = async {
            if let Some(until) = deadline {
                loop {
                    if io.network_frames.h264.load(Ordering::Acquire) {
                        std::future::pending::<()>().await;
                    }
                    tokio::select! {
                        _=tokio::time::sleep_until(tokio::time::Instant::from_std(until))=>return,
                        changed=status.changed()=>{if changed.is_err(){return;}}
                    }
                }
            } else {
                std::future::pending::<()>().await;
            }
        };
        let mut peer = None;
        let result = tokio::select! {
            biased;
            _=cancelled(&mut stop)=>Ok("连接已停止。".into()),
            _=guard=>Err(anyhow!("断线重连等待 {} 秒超时", wait.as_secs())),
            result=attempt(&backend,&session,io.clone(),&mut peer)=>result,
        };
        if let Some(peer) = peer {
            let _ = timeout(Duration::from_secs(1), peer.close()).await;
        }
        if *stop.borrow() {
            let request = if crate::desktop::updater::is_updating() {
                Request::Suspend {
                    id: session.id.clone(),
                }
            } else {
                Request::End {
                    id: session.id.clone(),
                }
            };
            let _ = backend.change(request).await;
            return result;
        }
        let connected = io.network_frames.h264.load(Ordering::Acquire);
        if !connected && deadline.is_none() {
            let _ = backend.change(Request::End { id: session.id }).await;
            return result;
        }
        if connected {
            wait = recovery_window(&backend, &session.id).await;
            deadline = Some(Instant::now() + wait);
        }
        let until = deadline.unwrap();
        if tokio::time::timeout_at(
            until.into(),
            backend.change(Request::Suspend {
                id: session.id.clone(),
            }),
        )
        .await
        .is_err()
        {
            return Err(anyhow!("断线重连等待 {} 秒超时", wait.as_secs()));
        }
        crate::diagnostics::event(
            "WARN",
            "reconnect",
            Some(&session.id),
            "waiting",
            &format!("up to {} seconds", wait.as_secs()),
        );
        loop {
            io.status
                .send_replace(ConnectionStatus::phase(ConnectionStage::Reconnecting));
            let resumed = tokio::select! {
                biased;
                _=cancelled(&mut stop)=>{
                    let request=if crate::desktop::updater::is_updating(){Request::Suspend{id:session.id.clone()}}else{Request::End{id:session.id.clone()}};
                    let _=backend.change(request).await;
                    return Ok("连接已停止。".into());
                },
                _=tokio::time::sleep_until(until.into())=>return Err(anyhow!("断线重连等待 {} 秒超时", wait.as_secs())),
                result=tokio::time::timeout_at(until.into(),async {
                    sleep(Duration::from_secs(1)).await;
                    backend.call::<Session>(Request::Reconnect{id:session.id.clone()}).await
                })=>result,
            };
            match resumed {
                Ok(Ok(next)) => {
                    ensure!(next.camera == camera, "重连会话类型不匹配");
                    session = next;
                    break;
                }
                Ok(Err(error)) if error.is::<crate::AuthorizationDenied>() => return result,
                Err(_) => return Err(anyhow!("断线重连等待 {} 秒超时", wait.as_secs())),
                Ok(Err(error)) => crate::diagnostics::error("reconnect", Some(&session.id), &error),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Json, Router, extract::State, routing::post};
    use std::sync::atomic::AtomicUsize;
    #[derive(Default)]
    struct Calls {
        resume: AtomicUsize,
        end: AtomicUsize,
    }
    async fn fixture() -> (Arc<Backend>, Arc<Calls>, tokio::task::JoinHandle<()>) {
        async fn handler(
            State(calls): State<Arc<Calls>>,
            Json(request): Json<Request>,
        ) -> Json<Value> {
            match request {
                Request::Reconnect { .. } => {
                    calls.resume.fetch_add(1, Ordering::SeqCst);
                }
                Request::End { .. } => {
                    calls.end.fetch_add(1, Ordering::SeqCst);
                    return Json(serde_json::json!({}));
                }
                Request::Suspend { .. } => return Json(serde_json::json!({})),
                _ => {}
            }
            Json(
                serde_json::json!({"id":"resumed","caller":"caller","target":"host","unattended":false,"camera":false,"invitation":true,"h264":false,"resume_control":false,"status":"pending","offer":null,"answer":null}),
            )
        }
        let calls = Arc::new(Calls::default());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1/auth/client", listener.local_addr().unwrap())
            .parse()
            .unwrap();
        let app = Router::new()
            .route("/v1/auth/client", post(handler))
            .with_state(calls.clone());
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let backend = Arc::new(Backend {
            http: Client::new(),
            url,
            credentials: Some(Credentials {
                device: "caller".into(),
                token: "fixture".into(),
            }),
            diagnostics: std::env::temp_dir()
                .join(format!("reconnect-{}.log", uuid::Uuid::new_v4())),
            access_code: None,
        });
        (backend, calls, task)
    }
    #[tokio::test]
    async fn closed_window_cancels_without_another_reconnect() {
        let (backend, calls, server) = fixture().await;
        let (stop, receiver) = watch::channel(false);
        let (_viewer, io) = Viewer::new(stop.clone());
        let task = tokio::spawn(view(
            backend,
            Request::Reconnect {
                id: "original".into(),
            },
            io,
            receiver,
        ));
        while _viewer
            .session_id
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_none()
        {
            sleep(Duration::from_millis(5)).await;
        }
        stop.send_replace(true);
        assert_eq!(
            timeout(Duration::from_secs(1), task)
                .await
                .unwrap()
                .unwrap()
                .unwrap(),
            "连接已停止。"
        );
        assert_eq!(calls.resume.load(Ordering::SeqCst), 1);
        assert_eq!(calls.end.load(Ordering::SeqCst), 1);
        server.abort();
    }
    #[tokio::test]
    async fn pending_resume_stops_after_twenty_seconds() {
        let (backend, calls, server) = fixture().await;
        let (stop, receiver) = watch::channel(false);
        let (_viewer, io) = Viewer::new(stop);
        let started = Instant::now();
        let error = timeout(
            Duration::from_secs(22),
            view(
                backend,
                Request::Reconnect {
                    id: "original".into(),
                },
                io,
                receiver,
            ),
        )
        .await
        .unwrap()
        .unwrap_err();
        assert!(error.to_string().contains("20 秒超时"));
        assert!(started.elapsed() >= WINDOW && started.elapsed() < Duration::from_secs(22));
        assert_eq!(calls.resume.load(Ordering::SeqCst), 1);
        server.abort();
    }
}
