//! Per-recording microphone consent on a separate authenticated WebRTC channel.
use super::*;
use crate::recording::{AudioFormat, Sink};
use uuid::Uuid;
pub(super) const MICROPHONE: &str = "snowrc-microphone-v1";

#[derive(Clone, Debug, Default)]
pub enum AudioState {
    #[default]
    Off,
    Pending,
    Ready {
        id: String,
        format: AudioFormat,
    },
    Failed {
        id: Option<String>,
        message: String,
    },
}
#[derive(Clone, Debug, Default)]
pub enum HostState {
    #[default]
    Off,
    Pending(String),
    Active(String),
    Failed(String),
}
pub struct HostAudio {
    pub state: watch::Receiver<HostState>,
    decision: watch::Sender<Option<(String, bool)>>,
}
pub struct HostAudioIo {
    pub(super) state: watch::Sender<HostState>,
    decision: watch::Receiver<Option<(String, bool)>>,
}
pub fn host_audio_pair() -> (HostAudio, HostAudioIo) {
    let (state, rx) = watch::channel(HostState::Off);
    let (decision, decision_rx) = watch::channel(None);
    (
        HostAudio {
            state: rx,
            decision,
        },
        HostAudioIo {
            state,
            decision: decision_rx,
        },
    )
}
impl HostAudio {
    pub fn decide(&self, id: String, allow: bool) {
        self.decision.send_replace(Some((id, allow)));
    }
}
#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Message {
    Clock { id: String, source_us: u64 },
    Hello,
    Supported,
    Start { id: String },
    Stop { id: String },
    Granted { id: String, format: AudioFormat },
    Denied { id: String, message: String },
}
fn valid_id(id: &str) -> bool {
    Uuid::parse_str(id).is_ok() && id.len() == 36
}
async fn send(channel: &RTCDataChannel, message: Message) -> Result<()> {
    channel.send_text(serde_json::to_string(&message)?).await?;
    Ok(())
}

pub(super) async fn view(
    channel: Arc<RTCDataChannel>,
    mut desired: watch::Receiver<Option<String>>,
    state: watch::Sender<AudioState>,
    sink: Sink,
) -> Result<()> {
    let received_desired = desired.clone();
    let (supported, mut support) = watch::channel(false);
    let received_state = state.clone();
    let audio_sink = sink.clone();
    channel.on_message(Box::new(move |packet| {
        if packet.is_string
            && packet.data.len() <= 64
            && matches!(
                serde_json::from_slice::<Message>(&packet.data),
                Ok(Message::Supported)
            )
        {
            supported.send_replace(true);
            return Box::pin(async {});
        }
        let desired = received_desired.borrow().clone();
        if let Some(id) = desired {
            if packet.is_string && packet.data.len() <= 1024 {
                match serde_json::from_slice::<Message>(&packet.data) {
                    Ok(Message::Clock{id:reply,source_us}) if reply==id => {audio_sink.audio_origin(reply,source_us);}
                    Ok(Message::Granted { id: reply, format }) if reply == id && format.valid() => {
                        received_state.send_replace(AudioState::Ready { id:reply,format });
                    }
                    Ok(Message::Denied { id: reply, message }) if reply == id => {
                        let message = message.chars().take(200).collect::<String>();
                        audio_sink.fail(Some(&reply),message.clone());
                        received_state.send_replace(AudioState::Failed { id:Some(reply),message });
                    }
                    _ => {}
                }
            } else if !packet.is_string
                && (24..=24 + 16 * 1024).contains(&packet.data.len())
                && matches!(&*received_state.borrow(), AudioState::Ready {id:active,..} if active==&id)
                && Uuid::from_slice(&packet.data[..16]).is_ok_and(|uuid| uuid.to_string() == id)
            {
                let sample = u64::from_le_bytes(packet.data[16..24].try_into().unwrap());
                audio_sink.audio(&id,sample, packet.data[24..].to_vec());
            }
        }
        Box::pin(async {})
    }));
    let mut sent: Option<String> = None;
    let mut requested = None;
    let mut tick = tokio::time::interval(Duration::from_millis(100));
    loop {
        tokio::select! {
            changed=desired.changed()=>{if changed.is_err(){break}},
            _=tick.tick()=>{}
        }
        let current = desired.borrow().clone();
        if current != sent {
            if let Some(id) = sent.take() {
                let _ = send(&channel, Message::Stop { id }).await;
            }
            if let Some(id) = current {
                state.send_replace(AudioState::Pending);
                if let Err(error) = timeout(Duration::from_secs(5), wait_open(&channel))
                    .await
                    .context("对方版本不支持有声录像，请升级双方客户端")
                    .and_then(|r| r)
                {
                    state.send_replace(AudioState::Failed {
                        id: Some(id.clone()),
                        message: format!("{error:#}"),
                    });
                    sent = Some(id);
                    continue;
                }
                let ready = timeout(Duration::from_secs(5), async {
                    loop {
                        send(&channel, Message::Hello).await?;
                        if *support.borrow_and_update() {
                            return Ok::<(), anyhow::Error>(());
                        }
                        sleep(Duration::from_millis(200)).await;
                    }
                })
                .await;
                if !matches!(ready, Ok(Ok(()))) {
                    state.send_replace(AudioState::Failed {
                        id: Some(id.clone()),
                        message: "对方版本不支持有声录像，请升级双方客户端".into(),
                    });
                    sent = Some(id);
                    continue;
                }
                send(&channel, Message::Start { id: id.clone() }).await?;
                sent = Some(id);
                requested = Some(Instant::now());
            } else {
                state.send_replace(AudioState::Off);
                requested = None;
            }
        }
        if sent.is_some() {
            if channel.ready_state() != RTCDataChannelState::Open {
                bail!("麦克风通道已断开");
            }
            if requested.is_some_and(|t| t.elapsed() > Duration::from_secs(35))
                && matches!(*state.borrow(), AudioState::Pending)
            {
                state.send_replace(AudioState::Failed {
                    id: sent.clone(),
                    message: "等待对方麦克风授权超时".into(),
                });
                if let Some(id) = sent.clone() {
                    let _ = send(&channel, Message::Stop { id }).await;
                }
                requested = None;
            }
        }
    }
    Ok(())
}

struct Reset(
    watch::Sender<HostState>,
    Option<Arc<crate::network::Scheduler>>,
);
impl Drop for Reset {
    fn drop(&mut self) {
        self.0.send_replace(HostState::Off);
        if let Some(network) = &self.1 {
            network.audio(0);
        }
    }
}
pub(super) async fn share(
    channel: Arc<RTCDataChannel>,
    mut io: HostAudioIo,
    network: Arc<crate::network::Scheduler>,
) -> Result<()> {
    share_inner(
        channel,
        &mut io,
        windows::default_desktop,
        crate::microphone::Capture::start,
        Some(network),
    )
    .await
}
async fn share_inner(
    channel: Arc<RTCDataChannel>,
    io: &mut HostAudioIo,
    desktop: fn() -> bool,
    start: impl Fn() -> Result<crate::microphone::Capture>,
    network: Option<Arc<crate::network::Scheduler>>,
) -> Result<()> {
    let _reset = Reset(io.state.clone(), network.clone());
    wait_open(&channel).await?;
    let (tx, mut commands) = mpsc::channel(4);
    channel.on_message(Box::new(move |packet| {
        if packet.is_string
            && packet.data.len() <= 256
            && let Ok(message @ (Message::Start { .. } | Message::Stop { .. } | Message::Hello)) =
                serde_json::from_slice::<Message>(&packet.data)
        {
            let _ = tx.try_send(message);
        }
        Box::pin(async {})
    }));
    let mut capture: Option<crate::microphone::Capture> = None;
    let mut id: Option<String> = None;
    let mut pending = None;
    let mut sample = 0u64;
    let mut last_clock = 0u64;
    let mut format = None;
    let mut last_request = None;
    let mut check = tokio::time::interval(Duration::from_millis(50));
    loop {
        if capture.is_none()
            && let Some(network) = &network
        {
            network.audio(0);
        }
        tokio::select! {
            command=commands.recv()=>{
                let Some(command)=command else{break};
                match command {
                    Message::Hello=>{send(&channel,Message::Supported).await?;},
                    Message::Start{id:requested} if valid_id(&requested)=>{
                        if id.is_some() || last_request.is_some_and(|t:Instant|t.elapsed()<Duration::from_secs(3)) {
                            send(&channel,Message::Denied{id:requested,message:"已有麦克风请求或请求过于频繁".into()}).await?;continue;
                        }
                        last_request=Some(Instant::now());id=Some(requested.clone());pending=Some(Instant::now());sample=0;format=None;
                        io.state.send_replace(HostState::Pending(requested));
                    },
                    Message::Stop{id:requested} if id.as_ref()==Some(&requested)=>{capture=None;pending=None;id=None;format=None;io.state.send_replace(HostState::Off);},
                    _=>{}
                }
            },
            packet=async{match capture.as_mut(){Some(c)=>c.packets.recv().await,None=>std::future::pending().await}}=>{
                let Some(current)=id.clone() else{continue};
                match packet {
                    Some(Ok(crate::microphone::Packet::Ready(actual)))=>{format=Some(actual);if let Some(network)=&network{network.audio(actual.rate as usize*actual.channels as usize*2);}send(&channel,Message::Granted{id:current.clone(),format:actual}).await?;io.state.send_replace(HostState::Active(current));},
                    Some(Ok(crate::microphone::Packet::Samples {bytes,source_us}))=>{
                        let f=format.context("麦克风格式未就绪")?;
                        if sample==0 || source_us.saturating_sub(last_clock)>1_000_000 {
                            let origin=source_us.saturating_sub(sample*1_000_000/u64::from(f.rate));
                            send(&channel,Message::Clock{id:current.clone(),source_us:origin}).await?;
                            last_clock=source_us;
                        }
                        if channel.buffered_amount().await>f.rate as usize*f.channels as usize*4 {capture=None;id=None;io.state.send_replace(HostState::Failed("麦克风传输拥堵，采集已停止".into()));send(&channel,Message::Denied{id:current,message:"麦克风传输拥堵，有声录像已停止".into()}).await?;continue;}
                        let uuid=Uuid::parse_str(&current)?;let align=f.channels as usize*2;
                        for piece in bytes.chunks(16*1024/align*align){let mut packet=uuid.as_bytes().to_vec();packet.extend(sample.to_le_bytes());packet.extend(piece);channel.send(&packet.into()).await?;sample+= (piece.len()/align) as u64;}
                    },
                    error=>{let message=match error{Some(Err(e))=>e,_=>"麦克风采集已结束".into()};capture=None;id=None;format=None;io.state.send_replace(HostState::Failed(message.clone()));send(&channel,Message::Denied{id:current,message}).await?;}
                }
            },
            _=check.tick()=>{
                ensure!(desktop(),"锁屏已停止麦克风共享");ensure!(channel.ready_state()==RTCDataChannelState::Open,"麦克风通道已关闭");
                let decision=io.decision.borrow_and_update().clone();
                if let Some(current)=id.clone(){
                    if let Some((reply,allow))=decision && reply==current {
                        if !allow {capture=None;id=None;pending=None;format=None;io.state.send_replace(HostState::Off);send(&channel,Message::Denied{id:current,message:"对方拒绝或停止了麦克风共享".into()}).await?;}
                        else if pending.take().is_some(){capture=Some(start()?);}
                    }else if pending.is_some_and(|t|t.elapsed()>Duration::from_secs(30)){id=None;pending=None;io.state.send_replace(HostState::Off);send(&channel,Message::Denied{id:current,message:"等待麦克风授权超时".into()}).await?;}
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn encrypted_microphone_requires_fresh_consent_and_revocation_stops_capture() -> Result<()>
    {
        use std::sync::atomic::AtomicUsize;
        let api = APIBuilder::new().build();
        let caller = api.new_peer_connection(RTCConfiguration::default()).await?;
        let host = api.new_peer_connection(RTCConfiguration::default()).await?;
        let (tx, mut rx) = mpsc::channel(1);
        host.on_data_channel(Box::new(move |channel| {
            let tx = tx.clone();
            Box::pin(async move {
                if channel.label() == MICROPHONE {
                    let _ = tx.try_send(channel);
                }
            })
        }));
        let channel = caller.create_data_channel(MICROPHONE, None).await?;
        let offer = local_sdp(&caller, caller.create_offer(None).await?).await?;
        host.set_remote_description(RTCSessionDescription::offer(offer)?)
            .await?;
        let answer = local_sdp(&host, host.create_answer(None).await?).await?;
        caller
            .set_remote_description(RTCSessionDescription::answer(answer)?)
            .await?;
        let remote = timeout(Duration::from_secs(5), rx.recv())
            .await?
            .context("missing microphone channel")?;
        let (host_control, mut io) = host_audio_pair();
        let mut host_state = host_control.state.clone();
        let count = Arc::new(AtomicUsize::new(0));
        let started = count.clone();
        let stopped = Arc::new(AtomicBool::new(false));
        let stop = stopped.clone();
        let serving = tokio::spawn(async move {
            share_inner(
                remote,
                &mut io,
                || true,
                move || {
                    started.fetch_add(1, Ordering::SeqCst);
                    Ok(crate::microphone::Capture::synthetic(stop.clone()))
                },
                None,
            )
            .await
        });
        let (desired, requests) = watch::channel(None);
        let (state, mut status) = watch::channel(AudioState::Off);
        let watching = tokio::spawn(view(channel, requests, state, Sink::default()));
        let result = timeout(Duration::from_secs(12), async {
            let first = Uuid::new_v4().to_string();
            desired.send_replace(Some(first.clone()));
            let _ = host_state
                .wait_for(|s| matches!(s, HostState::Pending(_)))
                .await?;
            ensure!(
                count.load(Ordering::SeqCst) == 0,
                "microphone opened before consent"
            );
            host_control.decide(first.clone(), false);
            let _ = status
                .wait_for(|s| matches!(s, AudioState::Failed { .. }))
                .await?;
            ensure!(
                count.load(Ordering::SeqCst) == 0,
                "rejection opened microphone"
            );
            desired.send_replace(None);
            sleep(Duration::from_secs(3)).await;
            let second = Uuid::new_v4().to_string();
            desired.send_replace(Some(second.clone()));
            let _ = host_state
                .wait_for(|s| matches!(s,HostState::Pending(id) if id==&second))
                .await?;
            host_control.decide(first, true);
            sleep(Duration::from_millis(100)).await;
            ensure!(
                count.load(Ordering::SeqCst) == 0,
                "old consent authorized new recording"
            );
            host_control.decide(second.clone(), true);
            let _ = status
                .wait_for(|s| matches!(s, AudioState::Ready { .. }))
                .await?;
            ensure!(count.load(Ordering::SeqCst) == 1);
            host_control.decide(second, false);
            let _ = status
                .wait_for(|s| matches!(s, AudioState::Failed { .. }))
                .await?;
            ensure!(
                stopped.load(Ordering::Acquire),
                "revoked microphone capture was not dropped"
            );
            Ok::<(), anyhow::Error>(())
        })
        .await;
        desired.send_replace(None);
        watching.abort();
        serving.abort();
        let _ = watching.await;
        let _ = serving.await;
        let _ = caller.close().await;
        let _ = host.close().await;
        result?
    }
    #[test]
    fn consent_is_off_and_each_recording_has_distinct_id() {
        let (host, io) = host_audio_pair();
        assert!(matches!(*host.state.borrow(), HostState::Off));
        assert!(io.decision.borrow().is_none());
        assert!(!valid_id("allow"));
        let id = Uuid::new_v4().to_string();
        host.decide(id.clone(), true);
        assert_eq!(*io.decision.borrow(), Some((id, true)));
        assert!(
            AudioFormat {
                rate: 48000,
                channels: 2
            }
            .valid()
        );
        assert!(
            !AudioFormat {
                rate: u32::MAX,
                channels: 2
            }
            .valid()
        );
    }
}
