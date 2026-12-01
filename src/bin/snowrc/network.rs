//! Shared application-level uplink pacing for concurrent desktop/camera sessions.
//! Targets are best effort; this cannot reserve bandwidth in the network/OS.
use super::*;
use std::{collections::VecDeque, sync::Mutex};
use webrtc::data_channel::data_channel_state::RTCDataChannelState;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Priority {
    Desktop,
    Camera,
    Balanced,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Policy {
    #[serde(default = "smart_default")]
    pub smart_fps: bool,
    #[serde(default)]
    pub foreground_camera: Option<bool>,
    pub priority: Priority,
    pub desktop_fps: u8,
    pub camera_fps: u8,
    pub upload_mbps: u16,
    pub adaptive_desktop: bool,
}
fn smart_default() -> bool {
    true
}
impl Default for Policy {
    fn default() -> Self {
        Self {
            smart_fps: true,
            foreground_camera: None,
            priority: Priority::Desktop,
            desktop_fps: 30,
            camera_fps: 30,
            upload_mbps: 8,
            adaptive_desktop: true,
        }
    }
}
impl Policy {
    pub fn valid(self) -> bool {
        [5, 10, 15, 24, 30, 60, 90, 120].contains(&self.desktop_fps)
            && [5, 10, 15, 24, 30, 60, 90, 120].contains(&self.camera_fps)
            && (1..=10000).contains(&self.upload_mbps)
    }
    pub fn fps(self, camera: bool) -> u8 {
        if self.smart_fps {
            return if self.foreground_camera == Some(camera) {
                120
            } else {
                30
            };
        }
        if camera {
            self.camera_fps
        } else {
            self.desktop_fps
        }
    }
    pub fn preferences(mut self) -> Self {
        self.foreground_camera = None;
        self
    }
    pub fn in_flight(self, camera: bool) -> usize {
        usize::from(self.fps(camera)).div_ceil(4).clamp(6, 32)
    }
    pub fn focus(mut self, camera: bool, focused: bool) -> Self {
        if focused {
            self.foreground_camera = Some(camera);
        } else if self.foreground_camera == Some(camera) {
            self.foreground_camera = None;
        }
        self
    }
    pub fn label(self) -> &'static str {
        if self.smart_fps {
            return match self.foreground_camera {
                Some(false) => "智能帧率 · 远控前台",
                Some(true) => "智能帧率 · 摄像头前台",
                None => "智能帧率 · 双路基础",
            };
        }
        match self.priority {
            Priority::Desktop => "远控优先",
            Priority::Camera => "摄像头优先",
            Priority::Balanced => "两路均衡",
        }
    }
    fn fraction(self, camera: bool) -> f64 {
        match self.priority {
            Priority::Desktop => {
                if camera {
                    0.1
                } else {
                    0.9
                }
            }
            Priority::Camera => {
                if camera {
                    0.9
                } else {
                    0.1
                }
            }
            Priority::Balanced => 0.5,
        }
    }
}
#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Message {
    #[serde(rename = "snowrc_qos_feedback")]
    Feedback {
        camera: bool,
        fps: f64,
        max_width: u32,
    },
    #[serde(rename = "snowrc_qos_query")]
    Query,
    #[serde(rename = "snowrc_qos_supported")]
    Supported,
    #[serde(rename = "snowrc_qos_policy")]
    Policy { policy: Policy },
}
#[derive(Clone, Copy, Debug)]
pub struct Feedback {
    pub fps: f64,
    pub max_width: u32,
}
impl Default for Feedback {
    fn default() -> Self {
        Self {
            fps: 120.0,
            max_width: 1920,
        }
    }
}
pub async fn send_feedback(
    channel: &RTCDataChannel,
    camera: bool,
    feedback: Feedback,
) -> Result<()> {
    channel
        .send_text(serde_json::to_string(&Message::Feedback {
            camera,
            fps: feedback.fps,
            max_width: feedback.max_width,
        })?)
        .await?;
    Ok(())
}
pub fn supported(bytes: &[u8]) -> bool {
    bytes.len() <= 128
        && matches!(
            serde_json::from_slice::<Message>(bytes),
            Ok(Message::Supported)
        )
}
pub async fn send_policy(channel: &RTCDataChannel, policy: Policy) -> Result<()> {
    ensure!(policy.valid(), "网络设置无效");
    channel
        .send_text(serde_json::to_string(&Message::Policy { policy })?)
        .await?;
    Ok(())
}
pub async fn query(channel: &RTCDataChannel) -> Result<()> {
    channel
        .send_text(serde_json::to_string(&Message::Query)?)
        .await?;
    Ok(())
}

struct State {
    feedback: [Option<(Feedback, Instant)>; 2],
    policy: Policy,
    active: [u32; 2],
    demand: [Option<Instant>; 2],
    tokens: [f64; 2],
    last: Instant,
    frame_bytes: [f64; 2],
    audio_bytes: f64,
}
pub struct Scheduler(Mutex<State>);
impl Default for Scheduler {
    fn default() -> Self {
        Self(Mutex::new(State {
            feedback: [None, None],
            policy: Policy::default(),
            active: [0; 2],
            demand: [None; 2],
            tokens: [0.0; 2],
            last: Instant::now(),
            frame_bytes: [0.0; 2],
            audio_bytes: 0.0,
        }))
    }
}
impl Scheduler {
    pub fn feedback(&self, camera: bool) -> Feedback {
        let s = self.0.lock().unwrap_or_else(|e| e.into_inner());
        s.feedback[usize::from(camera)]
            .filter(|(_, at)| at.elapsed() < Duration::from_secs(4))
            .map_or(Feedback::default(), |(f, _)| f)
    }
    pub fn fps(&self, camera: bool) -> f64 {
        f64::from(self.policy().fps(camera)).min(self.feedback(camera).fps)
    }
    pub fn policy(&self) -> Policy {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).policy
    }
    pub fn set(&self, policy: Policy) {
        if policy.valid() {
            let mut s = self.0.lock().unwrap_or_else(|e| e.into_inner());
            if s.policy == policy {
                return;
            }
            s.policy = policy;
            s.tokens = [0.0; 2];
            s.last = Instant::now();
        }
    }
    pub fn register(self: &Arc<Self>, camera: bool) -> Lease {
        let i = usize::from(camera);
        self.0.lock().unwrap_or_else(|e| e.into_inner()).active[i] += 1;
        Lease {
            scheduler: self.clone(),
            camera,
        }
    }
    fn rate(s: &State, camera: bool, now: Instant) -> f64 {
        let other = usize::from(!camera);
        let competing = s.active[other] > 0
            && s.demand[other]
                .is_some_and(|t| now.saturating_duration_since(t) < Duration::from_millis(250));
        let budget = (f64::from(s.policy.upload_mbps) * 125_000.0 * 0.88 - s.audio_bytes * 1.05)
            .max(16_000.0);
        let share = if !competing {
            1.0
        } else if s.policy.smart_fps {
            // Reserve each stream's measured native frame cost at 30 FPS before
            // spending surplus bandwidth on the foreground stream. Insufficient
            // bandwidth is shared proportionally; no fake/duplicate frames.
            let bases = s
                .frame_bytes
                .map(|average| average.max(12_000.0) * 30.0 * 1.05);
            let total = bases[0] + bases[1];
            let i = usize::from(camera);
            if total >= budget {
                bases[i] / total
            } else {
                (bases[i]
                    + (budget - total)
                        * if s.policy.foreground_camera == Some(camera) {
                            1.0
                        } else if s.policy.foreground_camera.is_none() {
                            0.5
                        } else {
                            0.0
                        })
                    / budget
            }
        } else if s.policy.priority == Priority::Balanced {
            0.5
        } else {
            let high_camera = s.policy.priority == Priority::Camera;
            let average = s.frame_bytes[usize::from(high_camera)];
            let high = if average > 0.0 {
                (average * f64::from(s.policy.fps(high_camera)) * 1.15 / budget).clamp(0.5, 0.95)
            } else {
                s.policy.fraction(high_camera)
            };
            if camera == high_camera {
                high
            } else {
                1.0 - high
            }
        };
        budget * share
    }
    fn take_at(&self, camera: bool, bytes: usize, now: Instant) -> bool {
        let mut s = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let dt = now.saturating_duration_since(s.last).as_secs_f64().min(0.1);
        s.last = now;
        for i in 0..2 {
            let rate = Self::rate(&s, i == 1, now);
            s.tokens[i] =
                (s.tokens[i] + rate * dt).min((rate * 0.025).clamp(12_292.0, 256.0 * 1024.0));
        }
        let i = usize::from(camera);
        s.demand[i] = Some(now);
        if s.tokens[i] >= bytes as f64 {
            s.tokens[i] -= bytes as f64;
            true
        } else {
            false
        }
    }
    pub async fn pace(&self, camera: bool, bytes: usize, channel: &RTCDataChannel) -> Result<()> {
        ensure!(bytes <= 12_292, "发送分块超过调度上限");
        let began = Instant::now();
        loop {
            ensure!(
                channel.ready_state() == RTCDataChannelState::Open,
                "视频通道已关闭"
            );
            ensure!(
                began.elapsed() < Duration::from_secs(10),
                "视频发送拥堵，请降低帧率或检查上传带宽预算"
            );
            // A bounded bandwidth-delay window sustains RTT without letting a
            // low-priority camera fill the entire uplink with a native JPEG.
            let limit = {
                let s = self.0.lock().unwrap_or_else(|e| e.into_inner());
                (Self::rate(&s, camera, Instant::now()) * 0.25).clamp(24_576.0, 512.0 * 1024.0)
                    as usize
            };
            if channel.buffered_amount().await <= limit
                && self.take_at(camera, bytes, Instant::now())
            {
                return Ok(());
            }
            sleep(Duration::from_millis(2)).await;
        }
    }
    pub fn video_bitrate(&self, camera: bool) -> u32 {
        let mut s = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        s.demand[usize::from(camera)] = Some(now);
        (Self::rate(&s, camera, now) * 8.0) as u32
    }
    #[cfg(test)]
    pub fn desktop_budget(&self, fps: u8) -> f64 {
        let s = self.0.lock().unwrap_or_else(|e| e.into_inner());
        Self::rate(&s, false, Instant::now()) / f64::from(fps.max(1))
    }
    pub fn frame(&self, camera: bool, bytes: usize) {
        let mut s = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let avg = &mut s.frame_bytes[usize::from(camera)];
        *avg = if *avg == 0.0 {
            bytes as f64
        } else {
            *avg * 0.8 + bytes as f64 * 0.2
        };
    }
    pub fn audio(&self, bytes_per_second: usize) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).audio_bytes = bytes_per_second as f64;
    }
    pub async fn handle(&self, bytes: &[u8], channel: &RTCDataChannel) -> bool {
        if bytes.len() > 512 {
            return false;
        }
        match serde_json::from_slice::<Message>(bytes) {
            Ok(Message::Feedback {
                camera,
                fps,
                max_width,
            }) if fps.is_finite()
                && (1.0..=120.0).contains(&fps)
                && [640, 960, 1280, 1600, 1920].contains(&max_width) =>
            {
                self.0.lock().unwrap_or_else(|e| e.into_inner()).feedback[usize::from(camera)] =
                    Some((Feedback { fps, max_width }, Instant::now()));
                true
            }
            Ok(Message::Query) => {
                let _ = channel
                    .send_text(serde_json::to_string(&Message::Supported).unwrap())
                    .await;
                true
            }
            Ok(Message::Policy { policy }) => {
                self.set(policy);
                true
            }
            _ => false,
        }
    }
}
pub struct Lease {
    scheduler: Arc<Scheduler>,
    camera: bool,
}
impl Drop for Lease {
    fn drop(&mut self) {
        let mut s = self.scheduler.0.lock().unwrap_or_else(|e| e.into_inner());
        let i = usize::from(self.camera);
        s.active[i] = s.active[i].saturating_sub(1);
        s.demand[i] = None;
        s.tokens[i] = 0.0;
    }
}

#[cfg(test)]
pub struct Governor {
    requested: Option<crate::remote::DisplaySettings>,
    effective: crate::remote::DisplaySettings,
    last: Instant,
    good: u32,
}
#[cfg(test)]
impl Governor {
    pub fn new() -> Self {
        Self {
            requested: None,
            effective: crate::remote::DisplaySettings::default(),
            last: Instant::now() - Duration::from_secs(1),
            good: 0,
        }
    }
    pub fn settings(
        &mut self,
        requested: crate::remote::DisplaySettings,
        policy: Policy,
    ) -> crate::remote::DisplaySettings {
        if self.requested != Some(requested) || !policy.adaptive_desktop {
            self.requested = Some(requested);
            self.good = 0;
            self.effective = requested;
        }
        self.effective
    }
    pub fn observe(
        &mut self,
        requested: crate::remote::DisplaySettings,
        bytes: usize,
        spent: Duration,
        budget: f64,
        policy: Policy,
    ) {
        if !policy.adaptive_desktop {
            return;
        }
        let slow = bytes as f64 > budget * 0.9
            || spent > Duration::from_secs_f64(1.0 / f64::from(policy.fps(false)));
        if slow {
            self.good = 0;
            if self.last.elapsed() < Duration::from_millis(250) {
                return;
            }
            self.last = Instant::now();
            if self.effective.quality > 30 {
                self.effective.quality = self.effective.quality.saturating_sub(5).max(30);
            } else if requested.adaptive_detail(policy) && self.effective.width > 640 {
                (self.effective.width, self.effective.height) = match self.effective.width {
                    1920 => (1600, 900),
                    1600 => (1280, 720),
                    1280 => (960, 540),
                    _ => (640, 360),
                };
            }
        } else {
            self.good += 1;
            if self.good >= u32::from(policy.fps(false)) * 5 {
                self.good = 0;
                self.last = Instant::now();
                if self.effective.quality < requested.quality {
                    self.effective.quality = (self.effective.quality + 5).min(requested.quality);
                } else if self.effective.width < requested.width {
                    (self.effective.width, self.effective.height) = match self.effective.width {
                        640 => (960, 540),
                        960 => (1280, 720),
                        1280 => (1600, 900),
                        _ => (1920, 1080),
                    };
                }
            }
        }
    }
}
#[derive(Default)]
pub struct Frames {
    pub(super) h264: std::sync::atomic::AtomicBool,
    pub(super) gpu_failed: std::sync::atomic::AtomicBool,
    pub(super) idle_at: Mutex<Option<Instant>>,
    pub(super) rtt_ms: Mutex<Option<f64>>,
    pub(super) protocol: Mutex<Option<String>>,
    pub(super) codec_reason: Mutex<Option<String>>,
    arrivals: Mutex<VecDeque<(Instant, usize)>>,
    native_fps: Mutex<Option<f64>>,
    pub(super) relayed: Mutex<Option<bool>>,
}
pub struct FrameClock {
    next: Instant,
    precise: bool,
}
#[link(name = "winmm")]
unsafe extern "system" {
    fn timeBeginPeriod(period: u32) -> u32;
    fn timeEndPeriod(period: u32) -> u32;
}
impl Drop for FrameClock {
    fn drop(&mut self) {
        if self.precise {
            unsafe {
                timeEndPeriod(1);
            }
        }
    }
}
impl FrameClock {
    pub fn new() -> Self {
        Self {
            next: Instant::now(),
            precise: false,
        }
    }
    #[cfg(test)]
    pub async fn wait(&mut self, fps: u8) {
        self.wait_rate(f64::from(fps)).await;
    }
    pub async fn wait_rate(&mut self, fps: f64) {
        if fps > 60.0 && !self.precise {
            self.precise = unsafe { timeBeginPeriod(1) } == 0;
        } else if fps <= 60.0 && self.precise {
            unsafe {
                timeEndPeriod(1);
            }
            self.precise = false;
        }
        self.next += Duration::from_secs_f64(1.0 / fps.clamp(1.0, 120.0));
        let now = Instant::now();
        if self.next < now {
            self.next = now;
        }
        tokio::time::sleep_until(tokio::time::Instant::from_std(self.next)).await;
    }
}
impl Frames {
    pub fn camera_rate(&self, rate: f64) {
        if rate.is_finite() && rate > 0.0 {
            *self.native_fps.lock().unwrap_or_else(|e| e.into_inner()) = Some(rate);
        }
    }
    pub fn target(&self, requested: u8) -> f64 {
        self.native_fps
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .map_or(f64::from(requested), |rate| rate.min(f64::from(requested)))
    }
    pub fn received(&self, bytes: usize) {
        let mut q = self.arrivals.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        q.push_back((now, bytes));
        while q
            .front()
            .is_some_and(|(at, _)| now.duration_since(*at) > Duration::from_secs(2))
            || q.len() > 256
        {
            q.pop_front();
        }
    }
    pub fn recent_rate(&self) -> (f64, f64) {
        let q = self.arrivals.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        let mut recent = q
            .iter()
            .filter(|(at, _)| now.duration_since(*at) <= Duration::from_secs(2));
        let Some((start, first_size)) = recent.next() else {
            return (0.0, 0.0);
        };
        let mut count = 0;
        let mut bytes = *first_size;
        for (_, size) in recent {
            count += 1;
            bytes += size;
        }
        (
            count as f64 / now.duration_since(*start).as_secs_f64().max(0.001),
            bytes as f64 / f64::from(count + 1),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn feedback_caps_only_its_stream_and_invalid_or_expired_feedback_cannot_persist()
    -> Result<()> {
        let peer = APIBuilder::new()
            .build()
            .new_peer_connection(RTCConfiguration::default())
            .await?;
        let channel = peer.create_data_channel("feedback-test", None).await?;
        let scheduler = Scheduler::default();
        scheduler.set(Policy {
            foreground_camera: Some(false),
            ..Policy::default()
        });
        assert!(
            scheduler
                .handle(
                    br#"{"type":"snowrc_qos_feedback","camera":false,"fps":29.97,"max_width":640}"#,
                    &channel
                )
                .await
        );
        assert_eq!(scheduler.fps(false), 29.97);
        assert_eq!(scheduler.fps(true), 30.0);
        assert!(
            !scheduler
                .handle(
                    br#"{"type":"snowrc_qos_feedback","camera":false,"fps":0,"max_width":640}"#,
                    &channel
                )
                .await
        );
        assert_eq!(scheduler.fps(false), 29.97);
        scheduler.0.lock().unwrap().feedback[0].as_mut().unwrap().1 =
            Instant::now() - Duration::from_secs(5);
        assert_eq!(scheduler.fps(false), 120.0);
        assert_eq!(scheduler.feedback(false).max_width, 1920);
        peer.close().await?;
        Ok(())
    }
    #[test]
    fn smart_focus_preserves_both_baselines_and_does_not_let_lost_focus_steal_priority() {
        let base = Policy::default();
        assert_eq!((base.fps(false), base.fps(true)), (30, 30));
        let desktop = base.focus(false, true);
        assert_eq!((desktop.fps(false), desktop.fps(true)), (120, 30));
        let camera = desktop.focus(true, true).focus(false, false);
        assert_eq!((camera.fps(false), camera.fps(true)), (30, 120));
        assert_eq!(camera.focus(true, false).foreground_camera, None);
        assert_eq!(camera.preferences().foreground_camera, None);
        assert!(camera.in_flight(true) >= 12);
    }
    #[test]
    fn smart_bandwidth_reserves_both_30_fps_budgets_before_foreground_surplus() {
        let scheduler = Scheduler::default();
        let mut state = scheduler.0.lock().unwrap();
        state.policy = Policy {
            upload_mbps: 32,
            ..Policy::default().focus(true, true)
        };
        state.active = [1, 1];
        let now = Instant::now();
        state.demand = [Some(now); 2];
        state.frame_bytes = [12000.0, 24000.0];
        let desktop = Scheduler::rate(&state, false, now);
        let camera = Scheduler::rate(&state, true, now);
        assert!(desktop >= 12000.0 * 30.0);
        assert!(camera >= 24000.0 * 30.0);
        assert!(camera > desktop);
        state.policy = state.policy.focus(false, true);
        assert!(Scheduler::rate(&state, true, now) >= 24000.0 * 30.0);
    }
    #[test]
    fn fractional_sensor_cap_and_120_fps_telemetry_are_not_rounded_or_truncated() {
        let frames = Frames::default();
        frames.camera_rate(30000.0 / 1001.0);
        assert!((frames.target(120) - 29.97002997).abs() < 0.0001);
        let now = Instant::now();
        *frames.arrivals.lock().unwrap() = (0..240)
            .map(|n| {
                (
                    now - Duration::from_secs_f64(f64::from(239 - n) / 120.0),
                    100_000,
                )
            })
            .collect();
        let (fps, bytes) = frames.recent_rate();
        assert!(fps > 115.0);
        assert_eq!(bytes, 100_000.0);
        assert!(
            Policy {
                desktop_fps: 120,
                camera_fps: 120,
                ..Policy::default()
            }
            .valid()
        );
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn encrypted_parallel_traffic_keeps_desktop_target_with_delayed_acks() -> Result<()> {
        synthetic(false).await
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn encrypted_smart_traffic_switches_120_30_targets_with_foreground() -> Result<()> {
        synthetic(true).await
    }
    async fn synthetic(smart: bool) -> Result<()> {
        use std::sync::atomic::{AtomicUsize, Ordering};
        async fn pair() -> Result<(
            Arc<RTCPeerConnection>,
            Arc<RTCPeerConnection>,
            Arc<RTCDataChannel>,
            Arc<RTCDataChannel>,
        )> {
            let api = APIBuilder::new().build();
            let source = Arc::new(api.new_peer_connection(RTCConfiguration::default()).await?);
            let viewer = Arc::new(api.new_peer_connection(RTCConfiguration::default()).await?);
            let (tx, mut rx) = mpsc::channel(1);
            viewer.on_data_channel(Box::new(move |channel| {
                let tx = tx.clone();
                Box::pin(async move {
                    let _ = tx.try_send(channel);
                })
            }));
            let send = source.create_data_channel("qos-test", None).await?;
            let mut gathered = source.gathering_complete_promise().await;
            let offer = source.create_offer(None).await?;
            source.set_local_description(offer).await?;
            let _ = gathered.recv().await;
            viewer
                .set_remote_description(RTCSessionDescription::offer(
                    source
                        .local_description()
                        .await
                        .context("missing offer")?
                        .sdp,
                )?)
                .await?;
            let mut gathered = viewer.gathering_complete_promise().await;
            let answer = viewer.create_answer(None).await?;
            viewer.set_local_description(answer).await?;
            let _ = gathered.recv().await;
            source
                .set_remote_description(RTCSessionDescription::answer(
                    viewer
                        .local_description()
                        .await
                        .context("missing answer")?
                        .sdp,
                )?)
                .await?;
            let receive = timeout(Duration::from_secs(5), rx.recv())
                .await?
                .context("missing channel")?;
            timeout(Duration::from_secs(5), async {
                while send.ready_state() != RTCDataChannelState::Open
                    || receive.ready_state() != RTCDataChannelState::Open
                {
                    sleep(Duration::from_millis(5)).await;
                }
            })
            .await?;
            Ok((source, viewer, send, receive))
        }
        let (a, b, desktop, display) = pair().await?;
        let (c, d, camera, preview) = pair().await?;
        let scheduler = Arc::new(Scheduler::default());
        scheduler.set(Policy {
            smart_fps: smart,
            foreground_camera: Some(false),
            upload_mbps: if smart { 32 } else { 8 },
            ..Policy::default()
        });
        let _desktop = scheduler.register(false);
        let _camera = scheduler.register(true);
        let desktop_frames = Arc::new(AtomicUsize::new(0));
        let camera_bytes = Arc::new(AtomicUsize::new(0));
        let (frames, mut ack) = mpsc::channel(6);
        desktop.on_message(Box::new(move |_| {
            let _ = frames.try_send(());
            Box::pin(async {})
        }));
        let arrived = desktop_frames.clone();
        let weak = Arc::downgrade(&display);
        display.on_message(Box::new(move |message| {
            if !message.is_string {
                arrived.fetch_add(1, Ordering::Relaxed);
                let weak = weak.clone();
                tokio::spawn(async move {
                    sleep(Duration::from_millis(90)).await;
                    if let Some(channel) = weak.upgrade() {
                        let _ = channel.send_text("ack").await;
                    }
                });
            }
            Box::pin(async {})
        }));
        let arrived = camera_bytes.clone();
        let camera_frames = Arc::new(AtomicUsize::new(0));
        let received_camera = camera_frames.clone();
        preview.on_message(Box::new(move |message| {
            received_camera.fetch_add(1, Ordering::Relaxed);
            arrived.fetch_add(message.data.len(), Ordering::Relaxed);
            Box::pin(async {})
        }));
        let camera_scheduler = scheduler.clone();
        let uploading = tokio::spawn(async move {
            let mut clock = FrameClock::new();
            let payload = vec![0u8; 12_288];
            loop {
                camera_scheduler.frame(true, if smart { 12_288 } else { 120_000 });
                camera_scheduler.pace(true, payload.len(), &camera).await?;
                camera.send(&payload.clone().into()).await?;
                if smart {
                    clock.wait(camera_scheduler.policy().fps(true)).await;
                }
            }
            #[allow(unreachable_code)]
            Ok::<(), anyhow::Error>(())
        });
        let result = timeout(Duration::from_secs(8), async {
            let began = Instant::now();
            let mut clock = FrameClock::new();
            let mut pending = 0;
            let packet = vec![0u8; 12_000];
            while began.elapsed() < Duration::from_secs(3) {
                if smart && began.elapsed() > Duration::from_millis(1500) {
                    scheduler.set(scheduler.policy().focus(true, true));
                }
                while ack.try_recv().is_ok() {
                    pending -= 1;
                }
                if pending
                    >= if smart {
                        scheduler.policy().in_flight(false)
                    } else {
                        6
                    }
                {
                    timeout(Duration::from_secs(2), ack.recv())
                        .await?
                        .context("missing delayed ACK")?;
                    pending -= 1;
                }
                scheduler.frame(false, packet.len());
                scheduler.pace(false, packet.len(), &desktop).await?;
                pending += 1;
                desktop.send(&packet.clone().into()).await?;
                clock
                    .wait(if smart {
                        scheduler.policy().fps(false)
                    } else {
                        30
                    })
                    .await;
            }
            let count = desktop_frames.load(Ordering::Relaxed);
            ensure!(
                count >= if smart { 200 } else { 86 },
                "desktop target failed under camera load: {count} frames / 3 seconds"
            );
            if smart {
                ensure!(
                    camera_frames.load(Ordering::Relaxed) >= 200,
                    "camera failed to follow foreground rate: {}",
                    camera_frames.load(Ordering::Relaxed)
                );
            }
            ensure!(
                camera_bytes.load(Ordering::Relaxed) > 50_000,
                "camera was starved"
            );
            Ok::<(usize, f64), anyhow::Error>((count, began.elapsed().as_secs_f64()))
        })
        .await;
        uploading.abort();
        let _ = uploading.await;
        for peer in [a, b, c, d] {
            let _ = peer.close().await;
        }
        let (count, seconds) = result??;
        eprintln!(
            "Synthetic encrypted dual-flow: {count} desktop frames / {seconds:.2} s, camera {} bytes, ACK delay 90 ms",
            camera_bytes.load(Ordering::Relaxed)
        );
        Ok(())
    }
    #[test]
    fn policy_defaults_to_desktop_30_and_rejects_unbounded_values() {
        let p = Policy::default();
        assert_eq!(p.priority, Priority::Desktop);
        assert_eq!(p.desktop_fps, 30);
        assert!(p.valid());
        assert!(
            !Policy {
                desktop_fps: 255,
                ..p
            }
            .valid()
        );
        assert!(
            !Policy {
                upload_mbps: 0,
                ..p
            }
            .valid()
        );
    }
    #[test]
    fn shared_budget_prioritizes_desktop_and_releases_capacity() {
        let scheduler = Arc::new(Scheduler::default());
        scheduler.set(Policy {
            smart_fps: false,
            ..Policy::default()
        });
        let desktop = scheduler.register(false);
        let camera = scheduler.register(true);
        let now = Instant::now();
        let mut counts = [0u64; 2];
        for step in 1..=1000 {
            let t = now + Duration::from_millis(step * 2);
            for (i, count) in counts.iter_mut().enumerate() {
                if scheduler.take_at(i == 1, 1200, t) {
                    *count += 1200;
                }
            }
        }
        assert!(counts[0] > counts[1] * 5, "{counts:?}");
        assert!(counts.iter().sum::<u64>() < 2_000_000);
        drop(desktop);
        let rate = {
            let s = scheduler.0.lock().unwrap();
            Scheduler::rate(&s, true, now + Duration::from_secs(3))
        };
        assert!(rate > 800_000.0);
        drop(camera);
        assert_eq!(scheduler.0.lock().unwrap().active, [0, 0]);
    }
    #[test]
    fn stable_fps_adaptation_has_a_floor_and_manual_override() {
        let mut g = Governor::new();
        let requested = crate::remote::DisplaySettings {
            quality: 50,
            ..Default::default()
        };
        let p = Policy::default();
        g.settings(requested, p);
        for _ in 0..20 {
            g.last = Instant::now() - Duration::from_secs(1);
            g.observe(requested, 500_000, Duration::from_millis(50), 1000.0, p);
        }
        assert_eq!(
            (g.effective.width, g.effective.height, g.effective.quality),
            (640, 360, 30)
        );
        assert_eq!(
            g.settings(
                requested,
                Policy {
                    adaptive_desktop: false,
                    ..p
                }
            ),
            requested
        );
    }
    #[test]
    fn clear_jpeg_reduces_byte_cost_without_changing_selected_resolution() {
        let mut governor = Governor::new();
        let requested = crate::remote::DisplaySettings::default();
        let policy = Policy::default();
        governor.settings(requested, policy);
        for _ in 0..15 {
            governor.last = Instant::now() - Duration::from_secs(1);
            governor.observe(
                requested,
                200_000,
                Duration::from_millis(10),
                25_000.0,
                policy,
            );
            assert_eq!(
                [governor.effective.width, governor.effective.height],
                [1920, 1080]
            );
        }
        assert!(governor.settings(requested, policy).quality < requested.quality);
        assert_eq!(
            governor.settings(
                requested,
                Policy {
                    adaptive_desktop: false,
                    ..policy
                }
            ),
            requested
        );
    }
}
