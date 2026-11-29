//! Camera-only data channel. Desktop video and input channels are never accepted here.
use super::*;
use crate::camera;

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Message {
    Info {
        name: String,
        width: u32,
        height: u32,
        quality: u8,
    },
    Error {
        message: String,
    },
}

pub(super) async fn view(
    backend: &Backend,
    id: &str,
    peer: &RTCPeerConnection,
    io: ViewerIo,
) -> Result<()> {
    let video = peer.create_data_channel(CAMERA, None).await?;
    let assembly = Arc::new(std::sync::Mutex::new(Assembly {
        camera: true,
        ..Default::default()
    }));
    let clock = Arc::new(std::sync::Mutex::new(Instant::now()));
    let busy = Arc::new(AtomicBool::new(false));
    let weak = Arc::downgrade(&video);
    let frames = io.frames;
    let status = io.status.clone();
    let picture_clock = clock.clone();
    video.on_message(Box::new(move |message| {
        let assembly = assembly.clone();
        let clock = picture_clock.clone();
        let frames = frames.clone();
        let status = status.clone();
        let weak = weak.clone();
        let busy = busy.clone();
        Box::pin(async move {
            if message.is_string {
                if message.data.len() > 1024 {
                    return;
                }
                if let Ok(Message::Error { message }) = serde_json::from_slice(&message.data) {
                    let error =
                        anyhow!("摄像头：{}", message.chars().take(240).collect::<String>());
                    status
                        .send_replace(ConnectionStatus::failure(&error, ConnectionStage::Picture));
                }
                return;
            }
            let frame = assembly.lock().ok().and_then(|mut a| a.push(&message.data));
            if let Some((jpeg, _)) = frame {
                if busy.swap(true, Ordering::AcqRel) {
                    return;
                }
                if let Ok(Ok(frame)) =
                    tokio::task::spawn_blocking(move || decode_mode(jpeg, false, true)).await
                {
                    frames.send_replace(Some(frame));
                    *clock.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
                    if !matches!(
                        status.borrow().stage,
                        ConnectionStage::Failed | ConnectionStage::Ended
                    ) {
                        status.send_replace(ConnectionStatus::phase(ConnectionStage::Connected));
                    }
                }
                busy.store(false, Ordering::Release);
                if let Some(video) = weak.upgrade() {
                    let _ = video.send_text("ack").await;
                }
            }
        })
    }));
    let sdp = local_sdp(peer, peer.create_offer(None).await?).await?;
    backend
        .change(Request::Offer { id: id.into(), sdp })
        .await?;
    peer.set_remote_description(RTCSessionDescription::answer(
        timeout(Duration::from_secs(30), wait_for_signal(backend, id, true))
            .await
            .context("摄像头连接协商超时")??,
    )?)
    .await?;
    io.status
        .send_replace(ConnectionStatus::phase(ConnectionStage::Picture));
    tokio::select! {
        result=monitor(backend,id,peer)=>result,
        result=async {
            timeout(Duration::from_secs(25),wait_open(&video)).await.context("对方版本不支持摄像头，请升级")??;
            *clock.lock().unwrap_or_else(|e|e.into_inner())=Instant::now();
            let mut interval=tokio::time::interval(Duration::from_millis(250));
            loop {
                interval.tick().await;
                if io.status.borrow().stage==ConnectionStage::Failed{return Ok(());}
                ensure!(clock.lock().unwrap_or_else(|e|e.into_inner()).elapsed()<Duration::from_secs(60),"摄像头画面接收超时");
                ensure!(video.ready_state()==RTCDataChannelState::Open,"摄像头通道已关闭");
            }
        }=>result,
    }
}

pub async fn share(
    backend: &Backend,
    id: &str,
    peer: &RTCPeerConnection,
    device: String,
) -> Result<()> {
    ensure!(backend.session(id).await?.camera, "摄像头会话类型未授权");
    ensure!(
        windows::default_desktop(),
        "摄像头共享需要本机处于已解锁桌面"
    );
    let (channels, mut received) = mpsc::channel(1);
    peer.on_data_channel(Box::new(move |channel| {
        let channels = channels.clone();
        Box::pin(async move {
            if channel.label() != CAMERA || channels.try_send(channel.clone()).is_err() {
                let _ = channel.close().await;
            }
        })
    }));
    peer.set_remote_description(RTCSessionDescription::offer(
        wait_for_signal(backend, id, false).await?,
    )?)
    .await?;
    let sdp = local_sdp(peer, peer.create_answer(None).await?).await?;
    backend
        .change(Request::Answer { id: id.into(), sdp })
        .await?;
    let video = timeout(Duration::from_secs(25), received.recv())
        .await
        .context("对方版本不支持摄像头，请升级")?
        .context("摄像头通道不可用")?;
    wait_open(&video).await?;
    let (acks, mut ack) = mpsc::channel(1);
    video.on_message(Box::new(move |message| {
        let acks = acks.clone();
        Box::pin(async move {
            if message.is_string && message.data.as_ref() == b"ack" {
                let _ = acks.try_send(());
            }
        })
    }));
    // Only this function, reached after explicit camera consent, starts capture.
    let mut capture = camera::Capture::start(device)?;
    let upload = async {
        let mut announced = false;
        loop {
            capture.request()?;
            let frame = timeout(Duration::from_secs(15), capture.frames.recv())
                .await
                .context("摄像头采集超时")?
                .context("摄像头采集已结束")?
                .map_err(anyhow::Error::msg)?;
            if !announced {
                let info = Message::Info {
                    name: frame.name.chars().take(100).collect(),
                    width: frame.mode.width,
                    height: frame.mode.height,
                    quality: 100,
                };
                video.send_text(serde_json::to_string(&info)?).await?;
                announced = true;
            }
            send_frame(&video, &frame.jpeg, &mut ack).await?;
        }
        #[allow(unreachable_code)]
        Ok::<(), anyhow::Error>(())
    };
    let result = tokio::select! {
        result=upload=>result,
        result=monitor(backend,id,peer)=>result,
        result=async {
            let mut interval=tokio::time::interval(Duration::from_millis(200));
            loop {interval.tick().await;ensure!(windows::default_desktop(),"摄像头共享已停止：本机桌面已锁定");}
            #[allow(unreachable_code)] Ok::<(),anyhow::Error>(())
        }=>result,
    };
    drop(capture);
    if let Err(error) = &result {
        let message = Message::Error {
            message: format!("{error:#}").chars().take(240).collect(),
        };
        let _ = video.send_text(serde_json::to_string(&message)?).await;
        sleep(Duration::from_millis(150)).await;
    }
    result
}

pub(super) async fn send_frame(
    video: &Arc<RTCDataChannel>,
    jpeg: &[u8],
    ack: &mut mpsc::Receiver<()>,
) -> Result<()> {
    ensure!(
        !jpeg.is_empty() && jpeg.len() <= camera::MAX_FRAME,
        "摄像头帧大小异常"
    );
    while ack.try_recv().is_ok() {}
    let began = Instant::now();
    let count = jpeg.len().div_ceil(CHUNK);
    for (index, piece) in jpeg.chunks(CHUNK).enumerate() {
        while video.buffered_amount().await > 512 * 1024 {
            ensure!(
                began.elapsed() < Duration::from_secs(60),
                "摄像头传输超时，带宽不足以传输当前原生画质"
            );
            ensure!(
                video.ready_state() == RTCDataChannelState::Open,
                "摄像头通道已断开"
            );
            sleep(Duration::from_millis(10)).await;
        }
        let [low, high] = (index as u16).to_le_bytes();
        let mut packet = vec![0, u8::from(index + 1 == count), low, high];
        packet.extend_from_slice(piece);
        video.send(&packet.into()).await?;
    }
    timeout(Duration::from_secs(60), ack.recv())
        .await
        .context("摄像头画面确认超时")?
        .context("摄像头通道已关闭")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn encrypted_camera_channel_transfers_native_size_without_input() -> Result<()> {
        use axum::{Json, Router, extract::State, routing::post};
        let state = Arc::new(std::sync::Mutex::new(Session {
            id: "camera-test".into(),
            caller: "viewer".into(),
            target: "host".into(),
            unattended: false,
            camera: true,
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
                        let mut session = state.lock().unwrap();
                        Json(match request {
                            Request::Offer { sdp, .. } => {
                                session.offer = Some(sdp);
                                Value::Null
                            }
                            Request::Answer { sdp, .. } => {
                                session.answer = Some(sdp);
                                Value::Null
                            }
                            Request::Session { .. } => serde_json::to_value(&*session).unwrap(),
                            _ => Value::Null,
                        })
                    },
                ),
            )
            .with_state(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}/v1/rpc", listener.local_addr()?).parse()?;
        let server = tokio::spawn(async move { axum::serve(listener, router).await });
        let log = std::env::temp_dir().join(format!("snowrc-camera-{}.log", uuid::Uuid::new_v4()));
        let backend = Backend {
            http: Client::new(),
            url,
            credentials: None,
            diagnostics: log.clone(),
            access_code: None,
        };
        let api = APIBuilder::new().build();
        let host = api.new_peer_connection(RTCConfiguration::default()).await?;
        let caller = api.new_peer_connection(RTCConfiguration::default()).await?;
        let (stop, _) = watch::channel(false);
        let (mut viewer, io) = Viewer::new_camera(stop);
        let sent = Arc::new(AtomicBool::new(false));
        let completed = sent.clone();
        let fake_camera = async {
            let (tx, mut rx) = mpsc::channel(1);
            host.on_data_channel(Box::new(move |channel| {
                let tx = tx.clone();
                Box::pin(async move {
                    if channel.label() == CAMERA {
                        let _ = tx.try_send(channel);
                    }
                })
            }));
            host.set_remote_description(RTCSessionDescription::offer(
                wait_for_signal(&backend, "camera-test", false).await?,
            )?)
            .await?;
            let sdp = local_sdp(&host, host.create_answer(None).await?).await?;
            backend
                .change(Request::Answer {
                    id: "camera-test".into(),
                    sdp,
                })
                .await?;
            let video = rx.recv().await.context("missing camera channel")?;
            wait_open(&video).await?;
            let (tx, mut ack) = mpsc::channel(1);
            video.on_message(Box::new(move |message| {
                let tx = tx.clone();
                Box::pin(async move {
                    if message.is_string && message.data.as_ref() == b"ack" {
                        let _ = tx.try_send(());
                    }
                })
            }));
            let mut jpeg = Vec::new();
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 100).encode(
                &vec![120; 2560 * 1440 * 3],
                2560,
                1440,
                image::ExtendedColorType::Rgb8,
            )?;
            send_frame(&video, &jpeg, &mut ack).await?;
            completed.store(true, Ordering::Release);
            std::future::pending::<Result<()>>().await
        };
        let result=timeout(Duration::from_secs(40),async{
            tokio::select! {
                result=fake_camera=>{result?;bail!("synthetic camera ended early")},
                result=view(&backend,"camera-test",&caller,io)=>{result?;bail!("camera viewer ended early")},
                result=async {
                    let frame=viewer.frames.wait_for(Option::is_some).await?;
                    ensure!(frame.as_ref().unwrap().image.size==[2560,1440],"camera was resized");
                    ensure!(!frame.as_ref().unwrap().control,"camera granted input");drop(frame);
                    while !sent.load(Ordering::Acquire){sleep(Duration::from_millis(10)).await;}
                    Ok(())
                }=>result,
            }
        }).await;
        let _ = host.close().await;
        let _ = caller.close().await;
        server.abort();
        let _ = fs::remove_file(log);
        result?
    }
}
