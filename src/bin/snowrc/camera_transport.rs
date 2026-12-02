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
        #[serde(default)]
        fps_num: u32,
        #[serde(default)]
        fps_den: u32,
    },
    Error {
        message: String,
    },
}

pub(super) async fn view(
    backend: &Backend,
    id: &str,
    peer: &RTCPeerConnection,
    mut io: ViewerIo,
) -> Result<()> {
    let video = peer.create_data_channel(CAMERA, None).await?;
    let tracks = video_rtp::subscribe(peer, backend.session(id).await?.h264).await?;
    let info = Arc::new(video_rtp::StreamInfo::default());
    let clock = Arc::new(std::sync::Mutex::new(Instant::now()));
    let media = video_rtp::receive(
        peer,
        tracks,
        info.clone(),
        video.clone(),
        io.frames.clone(),
        io.status.clone(),
        io.network_frames.clone(),
        true,
        clock.clone(),
    );
    let microphone = peer
        .create_data_channel(audio_transport::MICROPHONE, None)
        .await?;
    let audio_state = io.audio_state.clone();
    let audio_sink = io.recording.clone();
    let audio = async move {
        if let Err(error) = audio_transport::view(
            microphone,
            io.audio_desired,
            audio_state.clone(),
            audio_sink.clone(),
        )
        .await
        {
            let message = format!("{error:#}");
            audio_sink.fail(None, message.clone());
            audio_state.send_replace(audio_transport::AudioState::Failed { id: None, message });
        }
        std::future::pending::<()>().await
    };

    let status = io.status.clone();

    let qos_supported = io.network_supported.clone();
    let network_frames = io.network_frames.clone();
    video.on_message(Box::new(move |message| {
        let info = info.clone();

        let status = status.clone();

        let qos_supported = qos_supported.clone();
        let network_frames = network_frames.clone();
        Box::pin(async move {
            if message.is_string {
                if info.announce(&message.data) {
                    return;
                }
                if let Ok(Message::Info {
                    fps_num, fps_den, ..
                }) = serde_json::from_slice(&message.data)
                    && fps_num > 0
                    && fps_den > 0
                {
                    network_frames.camera_rate(f64::from(fps_num) / f64::from(fps_den));
                }
                if crate::network::supported(&message.data) {
                    qos_supported.send_replace(true);
                }
                if message.data.len() > 1024 {
                    return;
                }
                if let Ok(Message::Error { message }) = serde_json::from_slice(&message.data) {
                    let error =
                        anyhow!("摄像头：{}", message.chars().take(240).collect::<String>());
                    let stage = status.borrow().stage;
                    status.send_replace(ConnectionStatus::failure(&error, stage));
                }
                return;
            }
            let stage = status.borrow().stage;
            status.send_replace(ConnectionStatus::failure(
                &anyhow!("摄像头对端发送了不支持的视频格式，请使用 H.264"),
                stage,
            ));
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
        _=async{media.await;std::future::pending::<()>().await}=>Ok(()),
        _=audio=>Ok(()),

        result=monitor(backend,id,peer,Some(&io.network_frames))=>result,
        result=async {
            timeout(Duration::from_secs(25),wait_open(&video)).await.context("对方版本不支持摄像头，请升级")??;
            crate::network::query(&video).await?;let policy=*io.network.borrow_and_update();crate::network::send_policy(&video,policy).await?;
            let mut queried=Instant::now();
            *clock.lock().unwrap_or_else(|e|e.into_inner())=Instant::now();
            let mut interval=tokio::time::interval(Duration::from_millis(250));
            loop {
                tokio::select!{_=interval.tick()=>{},changed=io.network.changed()=>{if changed.is_err(){return Ok(());}let policy=*io.network.borrow_and_update();crate::network::send_policy(&video,policy).await?;}}
                let feedback=*io.feedback.borrow();crate::network::send_feedback(&video,true,feedback).await?;
                if !*io.network_supported.borrow() && queried.elapsed()>Duration::from_secs(2){crate::network::query(&video).await?;let policy=*io.network.borrow();crate::network::send_policy(&video,policy).await?;queried=Instant::now();}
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
    microphone_io: audio_transport::HostAudioIo,
    network: Arc<crate::network::Scheduler>,
) -> Result<()> {
    crate::diagnostics::event("INFO", "camera_host", Some(id), "starting", "");
    let result = share_inner(backend, id, peer, device, microphone_io, network).await;
    if let Err(error) = &result {
        crate::diagnostics::error("camera_host", Some(id), error);
    }
    crate::diagnostics::event("INFO", "camera_host", Some(id), "ended", "");
    result
}

async fn share_inner(
    backend: &Backend,
    id: &str,
    peer: &RTCPeerConnection,
    device: String,
    microphone_io: audio_transport::HostAudioIo,
    network: Arc<crate::network::Scheduler>,
) -> Result<()> {
    let _network_lease = network.register(true);
    if let Err(error) = backend
        .change(Request::AllowReconnect {
            id: id.into(),
            control: false,
        })
        .await
    {
        crate::diagnostics::error("reconnect_grant", Some(id), &error);
    }
    ensure!(backend.session(id).await?.camera, "摄像头会话类型未授权");
    ensure!(
        windows::default_desktop(),
        "摄像头共享需要本机处于已解锁桌面"
    );
    let (channels, mut received) = mpsc::channel(1);
    let (microphones, mut audio_channel) = mpsc::channel(1);
    let microphone_seen = Arc::new(AtomicBool::new(false));
    peer.on_data_channel(Box::new(move |channel| {
        let channels = channels.clone();
        let microphones = microphones.clone();
        let seen = microphone_seen.clone();
        Box::pin(async move {
            if channel.label() == audio_transport::MICROPHONE {
                if seen.swap(true, Ordering::AcqRel)
                    || microphones.try_send(channel.clone()).is_err()
                {
                    let _ = channel.close().await;
                }
                return;
            }
            if channel.label() != CAMERA || channels.try_send(channel.clone()).is_err() {
                let _ = channel.close().await;
            }
        })
    }));
    let offer = wait_for_signal(backend, id, false).await?;
    let mut stream = video_rtp::Sender::accept_offer(peer, offer).await?;
    let sdp = local_sdp(peer, peer.create_answer(None).await?).await?;
    backend
        .change(Request::Answer { id: id.into(), sdp })
        .await?;
    let video = timeout(Duration::from_secs(25), received.recv())
        .await
        .context("对方版本不支持摄像头，请升级")?
        .context("摄像头通道不可用")?;
    wait_open(&video).await?;

    let stream_feedback = stream.as_ref().map(|s| s.feedback.clone());
    let qos = network.clone();
    let weak_video = Arc::downgrade(&video);
    video.on_message(Box::new(move |message| {
        let feedback = stream_feedback.clone();
        let qos = qos.clone();
        let weak_video = weak_video.clone();
        Box::pin(async move {
            if message.is_string
                && let Some(f) = feedback
            {
                match message.data.as_ref() {
                    b"snowrc-h264-fallback" => {
                        f.stop.store(true, Ordering::Release);
                        return;
                    }
                    b"snowrc-h264-decoded" => {
                        f.confirmed.store(true, Ordering::Release);
                        return;
                    }
                    _ => {}
                }
            }
            if message.is_string
                && let Some(video) = weak_video.upgrade()
                && qos.handle(&message.data, &video).await
            {
                return;
            }
        })
    }));
    // Only this function, reached after explicit camera consent, starts capture.
    let mut capture = camera::Capture::start(device)?;
    capture.request()?;
    let audio = async {
        if let Some(channel) = audio_channel.recv().await {
            let state = microphone_io.state.clone();
            if let Err(error) =
                audio_transport::share(channel, microphone_io, network.clone()).await
            {
                state.send_replace(audio_transport::HostState::Failed(format!("{error:#}")));
            }
        }
        std::future::pending::<()>().await
    };
    let upload = async {
        let started = Instant::now();
        let mut announced = None;
        let mut clock = crate::network::FrameClock::new();
        loop {
            let frame = timeout(Duration::from_secs(15), capture.frames.recv())
                .await
                .context("摄像头采集超时")?
                .context("摄像头采集已结束")?
                .map_err(anyhow::Error::msg)?;
            // Overlap the next native capture/encode with transport and pacing.
            // The bounded single-frame queue prevents growing latency.
            if let Some(sender) = &stream
                && (sender.feedback.stop.load(Ordering::Acquire)
                    || (!sender.feedback.confirmed.load(Ordering::Acquire)
                        && started.elapsed() > Duration::from_secs(5)))
            {
                bail!("摄像头 H.264 视频传输失败或首帧确认超时");
            }
            let native = frame.mode.frame_rate().unwrap_or(30.0);
            let mode = video_rtp::EncodeMode {
                size: [frame.mode.width, frame.mode.height],
                fps: network.fps(true).min(native).round().clamp(1.0, 120.0) as u32,
            };
            capture.request_video(stream.as_mut().map(|s| s.request(&network, true, mode)))?;
            if announced != Some(frame.mode) {
                let info = Message::Info {
                    name: frame.name.chars().take(100).collect(),
                    width: frame.mode.width,
                    height: frame.mode.height,
                    quality: 100,
                    fps_num: frame.mode.fps_num,
                    fps_den: frame.mode.fps_den,
                };
                video.send_text(serde_json::to_string(&info)?).await?;
                announced = Some(frame.mode);
            }
            if frame.h264 {
                if let Some(sender) = &mut stream
                    && !frame.jpeg.is_empty()
                {
                    network.frame(true, frame.jpeg.len());
                    sender
                        .send(frame.jpeg, frame.source_us, false, &video, &network, true)
                        .await?;
                }
                clock.wait_rate(network.fps(true).min(native)).await;
                continue;
            }
            ensure!(
                started.elapsed() < Duration::from_secs(5),
                "摄像头 H.264 编码器未输出视频，请检查显卡驱动"
            );
        }
        #[allow(unreachable_code)]
        Ok::<(), anyhow::Error>(())
    };
    let result = tokio::select! {
        _=audio=>Ok(()),
        result=upload=>result,
        result=monitor(backend,id,peer,None)=>result,
        result=async {
            let mut interval=tokio::time::interval(Duration::from_millis(200));
            loop {interval.tick().await;ensure!(windows::default_desktop(),"摄像头共享已停止：本机桌面已锁定");}
            #[allow(unreachable_code)] Ok::<(),anyhow::Error>(())
        }=>result,
    };
    drop(capture);
    if let Err(error) = &result {
        crate::diagnostics::error("camera_host", Some(id), error);
        let message = Message::Error {
            message: format!("{error:#}").chars().take(240).collect(),
        };
        let _ = video.send_text(serde_json::to_string(&message)?).await;
        sleep(Duration::from_millis(150)).await;
    }
    result
}

#[cfg(test)]
#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn camera_rejects_legacy_video_before_capture() -> Result<()> {
        let pair = test_signaling::Pair::new(true).await?;
        let caller = APIBuilder::new()
            .build()
            .new_peer_connection(Default::default())
            .await?;
        let (stop, _) = watch::channel(false);
        let (_viewer, io) = Viewer::new_camera(stop);
        let error = view(&pair.viewer, &pair.id, &caller, io)
            .await
            .expect_err("legacy camera must be rejected");
        caller.close().await?;
        ensure!(error.to_string().contains("H.264"));
        Ok(())
    }
}
