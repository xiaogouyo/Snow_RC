use super::*;
use axum::{Json, Router, extract::State, routing::post};

pub(super) struct Pair {
    pub host: Arc<Backend>,
    pub viewer: Arc<Backend>,
    pub id: String,
    router: Option<tokio::task::JoinHandle<std::io::Result<()>>>,
}

impl Pair {
    pub async fn new(camera: bool) -> Result<Self> {
        Self::with_codec(camera, false).await
    }
    pub async fn with_codec(camera: bool, h264: bool) -> Result<Self> {
        let backend = |url, credentials| -> Result<Arc<Backend>> {
            Ok(Arc::new(Backend {
                url,
                credentials,
                http: Client::builder().no_proxy().build()?,
                access_code: None,
                diagnostics: std::env::temp_dir()
                    .join(format!("snowrc-qa-{}.log", uuid::Uuid::new_v4())),
            }))
        };
        if let Ok(value) = std::env::var("SNOWRC_QA_PAIR") {
            #[derive(Deserialize)]
            struct Fixture {
                address: std::net::SocketAddr,
                host: Credentials,
                viewer: Credentials,
            }
            let fixture: Fixture = serde_json::from_str(&value)?;
            ensure!(
                fixture.address.ip().is_loopback(),
                "QA requires a local signaling server"
            );
            let url: Url = format!("http://{}/v1/auth/client", fixture.address).parse()?;
            let target = fixture.host.device.clone();
            let host = backend(url.clone(), Some(fixture.host))?;
            let viewer = backend(url, Some(fixture.viewer))?;
            use snow_rc::protocol::Receiver;
            let _: Vec<Session> = host
                .call(Request::Pending {
                    ready: Some(if camera {
                        Receiver::Camera
                    } else {
                        Receiver::Desktop
                    }),
                })
                .await?;
            let s: Session = viewer
                .call(Request::Begin {
                    target: target.clone(),
                    prefer_grant: true,
                    unattended: false,
                    camera,
                })
                .await?;
            let pending: Vec<Session> = host.call(Request::Pending { ready: None }).await?;
            let request = pending
                .iter()
                .find(|p| p.id == s.id)
                .context("request missing from host inbox")?;
            ensure!(
                if camera {
                    request.pending_camera_grant_for(&target)
                } else {
                    crate::desktop::background::permitted(request, &target)
                },
                "host requires manual approval"
            );
            host.change(Request::Decide {
                id: s.id.clone(),
                accept: true,
                h264,
            })
            .await?;
            ensure!(viewer.session(&s.id).await?.status == Status::Approved);
            return Ok(Self {
                host,
                viewer,
                id: s.id,
                router: None,
            });
        }
        let id = "media-test".to_owned();
        let state = Arc::new(std::sync::Mutex::new(Session {
            resume_control: None,
            h264,
            invitation: false,
            id: id.clone(),
            caller: "viewer".into(),
            target: "host".into(),
            unattended: false,
            camera,
            status: Status::Approved,
            offer: None,
            answer: None,
        }));
        let router = Router::new()
            .route(
                "/v1/rpc",
                post(
                    |State(state): State<Arc<std::sync::Mutex<Session>>>,
                     Json(request): Json<Request>| async move {
                        let mut s = state.lock().unwrap();
                        Json(match request {
                            Request::Offer { sdp, .. } => {
                                s.offer = Some(sdp);
                                Value::Null
                            }
                            Request::Answer { sdp, .. } => {
                                s.answer = Some(sdp);
                                Value::Null
                            }
                            Request::Session { .. } => serde_json::to_value(&*s).unwrap(),
                            _ => Value::Null,
                        })
                    },
                ),
            )
            .with_state(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let host = backend(
            format!("http://{}/v1/rpc", listener.local_addr()?).parse()?,
            None,
        )?;
        let router = tokio::spawn(async move { axum::serve(listener, router).await });
        Ok(Self {
            viewer: host.clone(),
            host,
            id,
            router: Some(router),
        })
    }
}
impl Drop for Pair {
    fn drop(&mut self) {
        if let Some(router) = &self.router {
            router.abort();
        }
        for backend in [&self.host, &self.viewer] {
            let _ = fs::remove_file(&backend.diagnostics);
        }
    }
}
