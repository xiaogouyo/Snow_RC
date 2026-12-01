//! Local timestamp-preserving MP4 recording via Windows Media Foundation.
//! Encoding runs off UI/network threads; overloaded queues stop visibly.
use super::*;
use std::{
    collections::VecDeque,
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
};
use uuid::Uuid;

#[cfg(test)]
use std::io::{Seek, SeekFrom};
#[path = "mp4.rs"]
mod mp4;
#[cfg(test)]
const FPS: u32 = 10;
#[cfg(test)]
const SEGMENT_BYTES: u64 = 1024 * 1024 * 1024;
#[cfg(test)]
const SEGMENT_FRAMES: u32 = FPS * 15 * 60;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioFormat {
    pub rate: u32,
    pub channels: u16,
}
impl AudioFormat {
    pub fn valid(self) -> bool {
        (8000..=192000).contains(&self.rate) && (1..=2).contains(&self.channels)
    }
    fn align(self) -> usize {
        self.channels as usize * 2
    }
    pub(crate) fn bytes_per_second(self) -> usize {
        self.rate as usize * self.align()
    }
}
#[derive(Clone)]
enum FramePixels {
    Jpeg(Arc<Vec<u8>>),
    Nv12(Arc<Vec<u8>>),
    Surface(Arc<crate::remote::video_rtp::Surface>),
}
impl FramePixels {
    fn byte_len(&self) -> usize {
        match self {
            Self::Jpeg(bytes) | Self::Nv12(bytes) => bytes.len(),
            Self::Surface(s) => s.size[0] * s.size[1] * 6,
        }
    }
}
#[derive(Clone)]
struct Video {
    rate: f64,
    pixels: FramePixels,
    width: u32,
    height: u32,
    arrived: Instant,
}
/// Immutable identity shared by the decoded image and its recording payload.
#[derive(Clone)]
pub(crate) struct Frame {
    presentation: u64,
    pub rate: f64,
    pub id: u64,
    pub source_us: Option<u64>,
    pixels: FramePixels,
    width: u32,
    height: u32,
}
impl Frame {
    pub fn new(jpeg: Arc<Vec<u8>>, width: u32, height: u32) -> Self {
        let id = next_frame();
        Self {
            presentation: id,
            rate: 30.0,
            id,
            source_us: crate::media_clock::pts(&jpeg),
            pixels: FramePixels::Jpeg(jpeg),
            width,
            height,
        }
    }
    pub fn nv12(data: Arc<Vec<u8>>, width: u32, height: u32, pts: u64) -> Self {
        let id = next_frame();
        Self {
            id,
            presentation: id,
            rate: 30.0,
            source_us: Some(pts),
            pixels: FramePixels::Nv12(data),
            width,
            height,
        }
    }
    pub fn surface(
        surface: Arc<crate::remote::video_rtp::Surface>,
        width: u32,
        height: u32,
        pts: u64,
    ) -> Self {
        let id = next_frame();
        Self {
            id,
            presentation: id,
            source_us: Some(pts),
            pixels: FramePixels::Surface(surface),
            width,
            height,
            rate: 30.0,
        }
    }
    pub fn gpu(&self) -> Option<&Arc<crate::remote::video_rtp::Surface>> {
        match &self.pixels {
            FramePixels::Surface(s) => Some(s),
            _ => None,
        }
    }
    pub fn schedule(&mut self) {
        self.presentation = next_frame();
    }
}
fn next_frame() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}
struct Pcm {
    sample: u64,
    bytes: Vec<u8>,
    at: Instant,
}
#[derive(Default)]
struct Media {
    accepted: u64,
    source_frame: Option<u64>,
    new_frames: u64,
    repeated_frames: u64,
    native_pending: usize,
    encode_ms: f64,
    written: u64,
    unique_presentations: VecDeque<Instant>,
    longest_interval: Duration,
    source_us: Option<u64>,
    video_anchor: Option<(u64, Instant)>,
    audio_origin: Option<(String, u64)>,
    last_presented: Option<u64>,
    #[cfg(test)]
    presented_ids: Vec<u64>,
    video: Option<Video>,
    history: VecDeque<Video>,
    active: bool,
    audio: VecDeque<Pcm>,
    audio_bytes: usize,
    format: Option<AudioFormat>,
    stream: Option<String>,
    fault: Option<String>,
}
#[derive(Clone, Default)]
pub struct Sink(Arc<Mutex<Media>>);
impl Sink {
    #[cfg(debug_assertions)]
    pub(crate) fn accepted(&self) -> u64 {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).accepted
    }
    pub(crate) fn frame_counts(&self) -> (u64, u64) {
        let m = self.0.lock().unwrap_or_else(|e| e.into_inner());
        (m.new_frames, m.repeated_frames)
    }
    #[cfg(debug_assertions)]
    pub(crate) fn has_presented(&self) -> bool {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .last_presented
            .is_some()
    }
    pub(crate) fn audio_origin(&self, id: String, source: u64) {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .audio_origin = Some((id, source));
    }
    pub(crate) fn encoding(&self, elapsed: Duration, native_pending: usize) {
        let mut m = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let ms = elapsed.as_secs_f64() * 1000.0;
        m.encode_ms = if m.encode_ms == 0.0 {
            ms
        } else {
            m.encode_ms * 0.9 + ms * 0.1
        };
        m.written += 1;
        m.native_pending = native_pending;
    }
    pub(crate) fn metrics(&self) -> (f64, usize, u64, f64, Option<u64>) {
        let m = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        let mut recent = m
            .unique_presentations
            .iter()
            .copied()
            .filter(|&at| now.duration_since(at) < Duration::from_secs(2));
        let fps = recent.next().map_or(0.0, |first| {
            recent.count() as f64 / now.duration_since(first).as_secs_f64().max(0.001)
        });
        (
            if m.active { m.encode_ms } else { 0.0 },
            if m.active {
                m.history.len() + m.native_pending
            } else {
                0
            },
            m.written,
            fps,
            m.source_us,
        )
    }
    pub(crate) fn presentation_intervals(&self) -> (Duration, Duration) {
        let m = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let mut intervals: Vec<_> = m
            .unique_presentations
            .iter()
            .zip(m.unique_presentations.iter().skip(1))
            .map(|(a, b)| b.duration_since(*a))
            .collect();
        let p99 = (intervals.len() * 99)
            .div_ceil(100)
            .checked_sub(1)
            .map_or(Duration::ZERO, |i| *intervals.select_nth_unstable(i).1);
        (
            p99,
            m.longest_interval.max(
                m.unique_presentations
                    .back()
                    .map_or(Duration::ZERO, Instant::elapsed),
            ),
        )
    }
    #[cfg(test)]
    pub fn video(&self, jpeg: Arc<Vec<u8>>, width: u32, height: u32) {
        self.present(&Frame::new(jpeg, width, height));
    }
    #[cfg(test)]
    pub(crate) fn presented_ids(&self) -> Vec<u64> {
        self.0.lock().unwrap().presented_ids.clone()
    }
    /// Called only when the viewer submits this image for drawing. Network
    /// arrival and texture upload alone never enqueue a recording frame.
    pub(crate) fn present(&self, frame: &Frame) {
        let mut media = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if media
            .last_presented
            .is_some_and(|id| id == frame.presentation)
        {
            return;
        }
        media.last_presented = Some(frame.presentation);
        if media.source_frame == Some(frame.id)
            || (frame.source_us.is_some() && frame.source_us == media.source_us)
        {
            media.repeated_frames += 1;
        } else {
            media.new_frames += 1;
            let now = Instant::now();
            if let Some(previous) = media.unique_presentations.back() {
                media.longest_interval = media.longest_interval.max(now.duration_since(*previous));
            }
            media.unique_presentations.push_back(now);
            if media.unique_presentations.len() > 256 {
                media.unique_presentations.pop_front();
            }
        }
        media.source_frame = Some(frame.id);
        media.source_us = frame.source_us;
        if let Some(source) = frame.source_us
            && media.video_anchor.is_none_or(|(old, _)| source < old)
        {
            media.video_anchor = Some((source, Instant::now()));
        }
        #[cfg(test)]
        media.presented_ids.push(frame.id);
        let video = Video {
            rate: frame.rate,
            pixels: frame.pixels.clone(),
            width: frame.width,
            height: frame.height,
            arrived: Instant::now(),
        };
        if media.active {
            let bytes: usize = media.history.iter().map(|v| v.pixels.byte_len()).sum();
            if media.history.len() >= 240
                || bytes.saturating_add(video.pixels.byte_len()) > 128 * 1024 * 1024
            {
                media.fault = Some("录像编码速度不足，已停止录像，避免静默丢帧".into());
            } else {
                media.history.push_back(video.clone());
                media.accepted += 1;
            }
        }
        media.video = Some(video);
    }
    pub fn audio(&self, id: &str, sample: u64, bytes: Vec<u8>) {
        let mut media = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if !media.active || media.stream.as_deref() != Some(id) {
            return;
        }
        let Some(format) = media.format else { return };
        if sample > u64::from(format.rate) * 24 * 60 * 60
            || bytes.is_empty()
            || !bytes.len().is_multiple_of(format.align())
            || media.audio_bytes + bytes.len() > format.bytes_per_second() * 2
        {
            media.fault = Some("录像音频队列异常或磁盘写入过慢，录像已停止".into());
            return;
        }
        let at = media
            .audio_origin
            .as_ref()
            .filter(|(origin_id, _)| origin_id == id)
            .zip(media.video_anchor)
            .and_then(|((_, origin), (video, local))| {
                let source =
                    origin.checked_add(sample.checked_mul(1_000_000)? / u64::from(format.rate))?;
                let delta = source.abs_diff(video);
                if delta > 86_400_000_000 {
                    return None;
                }
                if source >= video {
                    local.checked_add(Duration::from_micros(delta))
                } else {
                    local.checked_sub(Duration::from_micros(delta))
                }
            })
            .unwrap_or_else(Instant::now);
        media.audio_bytes += bytes.len();
        media.audio.push_back(Pcm { sample, bytes, at });
    }
    pub fn fail(&self, id: Option<&str>, message: impl Into<String>) {
        let mut media = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if media.format.is_some() && id.is_none_or(|id| media.stream.as_deref() == Some(id)) {
            media.fault = Some(message.into());
        }
    }
}
#[cfg(debug_assertions)]
pub(crate) fn verify_qa_mp4(directory: PathBuf, expected: u64, files: usize) -> Result<()> {
    std::thread::spawn(move || -> Result<()> {
        let _platform = crate::camera::Platform::new()?;
        let mut total = 0;
        let mut found = 0;
        for entry in fs::read_dir(directory)? {
            let path = entry?.path();
            if path.extension().is_some_and(|ext| ext == "mp4") {
                total += mp4::count_qa_frames(&path)?;
                found += 1;
            }
        }
        ensure!(found == files, "合成录像文件数异常：{found}/{files}");
        ensure!(
            total == expected && total > 2,
            "渲染/录像帧数不一致：{expected}/{total}"
        );
        Ok(())
    })
    .join()
    .map_err(|_| anyhow!("MP4 回读线程异常"))?
}
#[derive(Clone, Debug)]
pub enum State {
    Idle,
    Starting,
    Recording {
        path: PathBuf,
        since: Instant,
        segments: u32,
    },
    Finishing,
    Saved(PathBuf),
    Failed(String),
}
pub struct Recorder {
    pub sink: Sink,
    state: Arc<Mutex<State>>,
    stop: Arc<AtomicBool>,
    worker: Option<std::thread::JoinHandle<()>>,
}
impl Default for Recorder {
    fn default() -> Self {
        Self {
            sink: Sink::default(),
            state: Arc::new(Mutex::new(State::Idle)),
            stop: Arc::new(AtomicBool::new(false)),
            worker: None,
        }
    }
}
impl Recorder {
    #[cfg(debug_assertions)]
    pub(crate) fn finish_qa(&mut self) -> Result<()> {
        self.stop();
        if let Some(worker) = self.worker.take() {
            worker.join().map_err(|_| anyhow!("录像工作线程异常"))?;
        }
        ensure!(
            matches!(self.state(), State::Saved(_)),
            "合成录像未保存：{:?}",
            self.state()
        );
        Ok(())
    }
    pub fn state(&self) -> State {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
    pub fn busy(&self) -> bool {
        self.worker.as_ref().is_some_and(|w| !w.is_finished())
    }
    pub fn start(
        &mut self,
        directory: PathBuf,
        audio: Option<(String, AudioFormat)>,
        camera: bool,
    ) -> Result<()> {
        ensure!(!self.busy(), "上一段录像尚未保存完成");
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        ensure!(directory.is_absolute(), "录像目录必须是绝对路径");
        let format = audio.as_ref().map(|(_, format)| *format);
        ensure!(format.is_none_or(AudioFormat::valid), "录像音频格式异常");
        {
            let mut media = self.sink.0.lock().unwrap_or_else(|e| e.into_inner());
            ensure!(
                media
                    .video
                    .as_ref()
                    .is_some_and(|v| v.arrived.elapsed() < Duration::from_secs(3)),
                "请等待收到实时画面后再开始录像"
            );
            media.audio.clear();
            media.encode_ms = 0.0;
            media.native_pending = 0;
            media.written = 0;
            media.history.clear();
            media.accepted = 0;
            if let Some(mut video) = media.video.clone() {
                video.arrived = Instant::now();
                media.history.push_back(video);
                media.accepted = 1;
            }
            media.active = true;
            media.audio_bytes = 0;
            media.fault = None;
            media.format = format;
            media.stream = audio.map(|(id, _)| id);
        }
        self.stop.store(false, Ordering::Release);
        *self.state.lock().unwrap_or_else(|e| e.into_inner()) = State::Starting;
        let sink = self.sink.clone();
        let state = self.state.clone();
        let stop = self.stop.clone();
        self.worker = Some(std::thread::spawn(move || {
            let result = mp4::record(&directory, format, camera, &sink, &state, &stop);
            if let Err(error) = &result {
                crate::diagnostics::error("recording", None, error);
            }
            {
                let mut media = sink.0.lock().unwrap_or_else(|e| e.into_inner());
                media.format = None;
                media.stream = None;
                media.active = false;
                media.native_pending = 0;
                media.history.clear();
                media.audio.clear();
                media.audio_bytes = 0;
            }
            *state.lock().unwrap_or_else(|e| e.into_inner()) = match result {
                Ok(path) => State::Saved(path),
                Err(e) => State::Failed(format!("{e:#}")),
            };
        }));
        Ok(())
    }
    pub fn stop(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if self.busy() {
            self.sink.0.lock().unwrap_or_else(|e| e.into_inner()).active = false;
            self.stop.store(true, Ordering::Release);
            if matches!(*state, State::Starting | State::Recording { .. }) {
                *state = State::Finishing;
            }
        }
    }
}
impl Drop for Recorder {
    fn drop(&mut self) {
        self.sink.0.lock().unwrap_or_else(|e| e.into_inner()).active = false;
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
#[allow(dead_code)]
fn record_avi(
    directory: &Path,
    audio: Option<AudioFormat>,
    camera: bool,
    sink: &Sink,
    state: &Mutex<State>,
    stop: &AtomicBool,
) -> Result<PathBuf> {
    fs::create_dir_all(directory).context("无法创建录像保存目录")?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_secs();
    let prefix = format!(
        "SnowRC-{}-{stamp}-{}",
        if camera { "camera" } else { "desktop" },
        &Uuid::new_v4().simple().to_string()[..8]
    );
    let since = Instant::now();
    let delay = Duration::from_millis(if audio.is_some() { 200 } else { 0 });
    let mut next = since + delay;
    let mut segment = 0;
    let mut writer: Option<Avi> = None;
    let mut first = None;
    let mut cursor = 0u64;
    let mut ticks = 0u64;
    let mut last_audio = since;
    let mut end_ticks = None;
    let result = (|| -> Result<()> {
        loop {
            if stop.load(Ordering::Acquire) {
                let end = *end_ticks.get_or_insert_with(|| {
                    ((since.elapsed().as_millis() * u128::from(FPS)).div_ceil(1000) as u64).max(1)
                });
                if ticks >= end {
                    break;
                }
            }
            let now = Instant::now();
            if now < next && end_ticks.is_none() {
                std::thread::sleep((next - now).min(Duration::from_millis(20)));
                continue;
            }
            ensure!(
                now.saturating_duration_since(next) < Duration::from_secs(2),
                "磁盘写入过慢，录像已停止；已完成片段仍保留"
            );
            let (video, packets) = {
                let mut media = sink.0.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(fault) = media.fault.take() {
                    bail!("{fault}");
                }
                let target = since + Duration::from_millis(ticks * 1000 / u64::from(FPS));
                let video = media
                    .history
                    .iter()
                    .rev()
                    .find(|v| v.arrived <= target)
                    .cloned()
                    .or_else(|| media.history.front().cloned())
                    .or_else(|| media.video.clone())
                    .context("录像画面不可用")?;
                let packets = media.audio.drain(..).collect::<Vec<_>>();
                media.audio_bytes = 0;
                (video, packets)
            };
            ensure!(
                video.arrived.elapsed() < Duration::from_secs(3),
                "超过 3 秒未收到画面，已停止录像，避免重复保存停滞画面"
            );
            if writer.as_ref().is_none_or(|w| {
                w.width != video.width
                    || w.height != video.height
                    || w.frames >= SEGMENT_FRAMES
                    || w.bytes >= SEGMENT_BYTES
            }) {
                if let Some(mut previous) = writer.take() {
                    previous.finish()?;
                }
                segment += 1;
                let path = directory.join(format!("{prefix}-{segment:03}.avi"));
                let opened = Avi::create(&path, video.width, video.height, audio)?;
                first.get_or_insert(path.clone());
                *state.lock().unwrap_or_else(|e| e.into_inner()) = State::Recording {
                    path,
                    since,
                    segments: segment,
                };
                writer = Some(opened);
            }
            let writer = writer.as_mut().unwrap();
            let FramePixels::Jpeg(bytes) = &video.pixels else {
                bail!("AVI test writer requires JPEG")
            };
            writer.video(bytes)?;
            if let Some(format) = audio {
                let end = (ticks + 1) * u64::from(format.rate) / u64::from(FPS);
                let mut pcm = vec![0u8; (end - cursor) as usize * format.align()];
                // Keep packet samples on a common audio clock; missing samples are silence.
                for packet in packets {
                    last_audio = now;
                    let samples = packet.bytes.len() / format.align();
                    let from = packet.sample.max(cursor);
                    let to = (packet.sample + samples as u64).min(end);
                    if to > from {
                        let target = (from - cursor) as usize * format.align();
                        let source = (from - packet.sample) as usize * format.align();
                        let len = (to - from) as usize * format.align();
                        pcm[target..target + len]
                            .copy_from_slice(&packet.bytes[source..source + len]);
                    }
                    if packet.sample + samples as u64 > end {
                        let used = end.saturating_sub(packet.sample) as usize * format.align();
                        let remaining = packet.bytes[used..].to_vec();
                        let mut media = sink.0.lock().unwrap_or_else(|e| e.into_inner());
                        media.audio_bytes += remaining.len();
                        media.audio.push_front(Pcm {
                            at: packet.at
                                + Duration::from_secs_f64(
                                    used as f64 / format.bytes_per_second() as f64,
                                ),
                            sample: packet.sample.max(end),
                            bytes: remaining,
                        });
                    }
                }
                ensure!(
                    last_audio.elapsed() < Duration::from_secs(3),
                    "麦克风音频中断，有声录像已停止"
                );
                writer.audio(&pcm)?;
                cursor = end;
            }
            ticks += 1;
            next = since + delay + Duration::from_millis(ticks * 1000 / u64::from(FPS));
        }
        Ok(())
    })();
    // Finalize even after a capture/network/write error when the file is still writable.
    let finalized = writer.as_mut().map_or(Ok(()), Avi::finish);
    result?;
    finalized?;
    first.context("录像尚未收到画面")
}

#[cfg(test)]
struct Avi {
    file: fs::File,
    width: u32,
    height: u32,
    audio_format: Option<AudioFormat>,
    frames: u32,
    samples: u32,
    bytes: u64,
    movi: u64,
    index: Vec<([u8; 4], u32, u32)>,
    finished: bool,
}
#[cfg(test)]
fn u16le(out: &mut Vec<u8>, n: u16) {
    out.extend(n.to_le_bytes());
}
#[cfg(test)]
fn u32le(out: &mut Vec<u8>, n: u32) {
    out.extend(n.to_le_bytes());
}
#[cfg(test)]
fn chunk(out: &mut Vec<u8>, id: &[u8; 4], data: &[u8]) {
    out.extend(id);
    u32le(out, data.len() as u32);
    out.extend(data);
    if data.len() % 2 == 1 {
        out.push(0);
    }
}
#[cfg(test)]
fn list(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    let mut body = kind.to_vec();
    body.extend(data);
    chunk(out, b"LIST", &body);
}
#[cfg(test)]
impl Avi {
    fn header(
        width: u32,
        height: u32,
        audio: Option<AudioFormat>,
        frames: u32,
        samples: u32,
    ) -> Vec<u8> {
        let mut main = Vec::new();
        for n in [
            1_000_000 / FPS,
            0,
            0,
            0x10,
            frames,
            0,
            if audio.is_some() { 2 } else { 1 },
            0,
            width,
            height,
            0,
            0,
            0,
            0,
        ] {
            u32le(&mut main, n);
        }
        let mut hdrl = Vec::new();
        chunk(&mut hdrl, b"avih", &main);
        let mut stream = b"vidsMJPG".to_vec();
        u32le(&mut stream, 0);
        u16le(&mut stream, 0);
        u16le(&mut stream, 0);
        for n in [0, 1, FPS, 0, frames, 0, u32::MAX, 0] {
            u32le(&mut stream, n);
        }
        for n in [0, 0, width as u16, height as u16] {
            u16le(&mut stream, n);
        }
        let mut video = Vec::new();
        chunk(&mut video, b"strh", &stream);
        let mut bitmap = Vec::new();
        for n in [40, width, height] {
            u32le(&mut bitmap, n);
        }
        u16le(&mut bitmap, 1);
        u16le(&mut bitmap, 24);
        bitmap.extend(b"MJPG");
        for n in [width * height * 3, 0, 0, 0, 0] {
            u32le(&mut bitmap, n);
        }
        chunk(&mut video, b"strf", &bitmap);
        list(&mut hdrl, b"strl", &video);
        if let Some(format) = audio {
            let align = format.align() as u32;
            let mut stream = b"auds\0\0\0\0".to_vec();
            u32le(&mut stream, 0);
            u16le(&mut stream, 0);
            u16le(&mut stream, 0);
            for n in [
                0,
                align,
                format.rate * align,
                0,
                samples,
                format.rate * align,
                u32::MAX,
                align,
            ] {
                u32le(&mut stream, n);
            }
            stream.extend([0u8; 8]);
            let mut audio = Vec::new();
            chunk(&mut audio, b"strh", &stream);
            let mut wave = Vec::new();
            u16le(&mut wave, 1);
            u16le(&mut wave, format.channels);
            u32le(&mut wave, format.rate);
            u32le(&mut wave, format.rate * align);
            u16le(&mut wave, align as u16);
            u16le(&mut wave, 16);
            chunk(&mut audio, b"strf", &wave);
            list(&mut hdrl, b"strl", &audio);
        }
        let mut header = b"RIFF\0\0\0\0AVI ".to_vec();
        list(&mut header, b"hdrl", &hdrl);
        header.extend(b"LIST\0\0\0\0movi");
        header
    }
    fn create(path: &Path, width: u32, height: u32, audio: Option<AudioFormat>) -> Result<Self> {
        ensure!(
            width > 0 && height > 0 && width <= 8192 && height <= 8192,
            "录像尺寸异常"
        );
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .context("无法写入录像目录，请检查权限和磁盘空间")?;
        let header = Self::header(width, height, audio, 0, 0);
        file.write_all(&header)?;
        Ok(Self {
            file,
            width,
            height,
            audio_format: audio,
            frames: 0,
            samples: 0,
            bytes: header.len() as u64,
            movi: header.len() as u64 - 4,
            index: Vec::new(),
            finished: false,
        })
    }
    fn data(&mut self, id: [u8; 4], bytes: &[u8]) -> Result<()> {
        ensure!(bytes.len() <= crate::camera::MAX_FRAME, "录像帧过大");
        let offset = u32::try_from(self.bytes - self.movi)?;
        self.file.write_all(&id)?;
        self.file.write_all(&(bytes.len() as u32).to_le_bytes())?;
        self.file.write_all(bytes)?;
        if bytes.len() % 2 == 1 {
            self.file.write_all(&[0])?;
        }
        self.bytes += 8 + bytes.len() as u64 + (bytes.len() % 2) as u64;
        self.index.push((id, offset, bytes.len() as u32));
        Ok(())
    }
    fn video(&mut self, jpeg: &[u8]) -> Result<()> {
        self.data(*b"00dc", jpeg)?;
        self.frames += 1;
        Ok(())
    }
    fn audio(&mut self, pcm: &[u8]) -> Result<()> {
        let format = self.audio_format.context("无音频流")?;
        ensure!(pcm.len().is_multiple_of(format.align()), "PCM 对齐异常");
        self.data(*b"01wb", pcm)?;
        self.samples += (pcm.len() / format.align()) as u32;
        Ok(())
    }
    fn finish(&mut self) -> Result<()> {
        if self.finished {
            return Ok(());
        }
        let movi_end = self.bytes;
        let mut index = Vec::with_capacity(self.index.len() * 16);
        for (id, offset, size) in &self.index {
            index.extend(id);
            u32le(&mut index, 0x10);
            u32le(&mut index, *offset);
            u32le(&mut index, *size);
        }
        let mut idx = Vec::new();
        chunk(&mut idx, b"idx1", &index);
        self.file.write_all(&idx)?;
        self.bytes += idx.len() as u64;
        let mut header = Self::header(
            self.width,
            self.height,
            self.audio_format,
            self.frames,
            self.samples,
        );
        header[4..8].copy_from_slice(&u32::try_from(self.bytes - 8)?.to_le_bytes());
        let movi_size = u32::try_from(movi_end - self.movi)?;
        let pos = header.len() - 8;
        header[pos..pos + 4].copy_from_slice(&movi_size.to_le_bytes());
        self.file.seek(SeekFrom::Start(0))?;
        self.file.write_all(&header)?;
        self.file.flush()?;
        self.file.sync_all()?;
        self.finished = true;
        Ok(())
    }
}

pub fn default_directory() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("Videos")
        .join("SnowRC")
}
#[derive(Serialize, Deserialize)]
struct Preferences {
    directory: PathBuf,
}
pub fn load_directory(config: &Path) -> PathBuf {
    fs::read(config)
        .ok()
        .and_then(|b| serde_json::from_slice::<Preferences>(&b).ok())
        .filter(|p| p.directory.is_absolute())
        .map_or_else(default_directory, |p| p.directory)
}
pub fn save_directory(config: &Path, directory: &Path) -> Result<()> {
    ensure!(directory.is_absolute(), "请选择绝对路径作为录像目录");
    fs::create_dir_all(directory)?;
    let probe = directory.join(format!(".snowrc-write-test-{}", Uuid::new_v4()));
    let file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&probe)
        .context("录像目录不可写")?;
    drop(file);
    fs::remove_file(probe)?;
    if let Some(parent) = config.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(
        config,
        serde_json::to_vec(&Preferences {
            directory: directory.into(),
        })?,
    )?;
    Ok(())
}

pub fn choose_directory() -> Result<Option<PathBuf>> {
    use ::windows::{
        Win32::{System::Com::*, UI::Shell::*},
        core::w,
    };
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        struct Com;
        impl Drop for Com {
            fn drop(&mut self) {
                unsafe {
                    CoUninitialize();
                }
            }
        }
        let _com = Com;
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
        dialog.SetOptions(
            FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST | FOS_NOCHANGEDIR,
        )?;
        dialog.SetTitle(w!("选择 SnowRC 录像保存目录"))?;
        if let Err(error) = dialog.Show(None) {
            if error.code().0 as u32 == 0x800704c7 {
                return Ok(None);
            }
            return Err(error.into());
        }
        let item = dialog.GetResult()?;
        let path = item.GetDisplayName(SIGDN_FILESYSPATH)?;
        let result = path.to_string().map(PathBuf::from);
        CoTaskMemFree(Some(path.0.cast()));
        Ok(Some(result?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn repaint_is_deduplicated_but_scheduled_hold_frame_is_recorded_and_counted() {
        let sink = Sink::default();
        let mut frame = Frame::new(Arc::new(vec![1, 2, 3]), 320, 240);
        sink.present(&frame);
        sink.present(&frame);
        assert_eq!(sink.frame_counts(), (1, 0));
        frame.schedule();
        sink.present(&frame);
        sink.present(&frame);
        assert_eq!(sink.frame_counts(), (1, 1));
        assert_eq!(sink.presented_ids(), vec![frame.id, frame.id]);
    }
    #[test]
    fn microphone_samples_use_source_clock_not_network_arrival() {
        let sink = Sink::default();
        let anchor = Instant::now();
        {
            let mut m = sink.0.lock().unwrap();
            m.active = true;
            m.stream = Some("test".into());
            m.format = Some(AudioFormat {
                rate: 48000,
                channels: 1,
            });
            m.video_anchor = Some((10_000_000, anchor));
        }
        sink.audio_origin("test".into(), 9_000_000);
        std::thread::sleep(Duration::from_millis(25));
        sink.audio("test", 48000, vec![0; 960]);
        let m = sink.0.lock().unwrap();
        assert_eq!(
            m.audio.front().unwrap().at,
            anchor,
            "network delay must not shift microphone samples"
        );
    }
    fn picture(width: u32, height: u32) -> Result<Arc<Vec<u8>>> {
        let mut bytes = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 100).encode(
            &vec![120; width as usize * height as usize * 3],
            width,
            height,
            image::ExtendedColorType::Rgb8,
        )?;
        Ok(Arc::new(bytes))
    }
    #[allow(dead_code)]
    fn chunks(bytes: &[u8], id: &[u8; 4]) -> Vec<Vec<u8>> {
        let start = bytes.windows(4).position(|b| b == b"movi").unwrap() + 4;
        let mut offset = start;
        let mut result = Vec::new();
        while offset + 8 <= bytes.len() && &bytes[offset..offset + 4] != b"idx1" {
            let len =
                u32::from_le_bytes(bytes[offset + 4..offset + 8].try_into().unwrap()) as usize;
            if &bytes[offset..offset + 4] == id {
                result.push(bytes[offset + 8..offset + 8 + len].to_vec());
            }
            offset += 8 + len + len % 2;
        }
        result
    }
    fn clean(directory: &Path) -> Result<()> {
        for entry in fs::read_dir(directory)? {
            fs::remove_file(entry?.path())?;
        }
        fs::remove_dir(directory)?;
        Ok(())
    }
    #[test]
    fn worker_preserves_jpeg_and_pcm_timing_and_finalizes_on_stop() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("snowrc-record-test-{}", Uuid::new_v4()));
        let mut recorder = Recorder::default();
        let jpeg = picture(320, 240)?;
        recorder.sink.video(jpeg.clone(), 320, 240);
        recorder.start(
            dir.clone(),
            Some((
                "test".into(),
                AudioFormat {
                    rate: 48000,
                    channels: 1,
                },
            )),
            true,
        )?;
        for tick in 0..12 {
            recorder.sink.video(jpeg.clone(), 320, 240);
            recorder.sink.audio("test", tick * 4800, vec![0x37; 9600]);
            std::thread::sleep(Duration::from_millis(100));
        }
        recorder.stop();
        if let Some(worker) = recorder.worker.take() {
            worker.join().unwrap();
        }
        let State::Saved(path) = recorder.state() else {
            bail!("recording failed: {:?}", recorder.state())
        };
        let bytes = fs::read(path)?;
        ensure!(bytes.windows(4).any(|b| b == b"ftyp"));
        ensure!(bytes.windows(4).any(|b| b == b"moov"));
        ensure!(bytes.windows(4).any(|b| b == b"avc1"));
        ensure!(bytes.windows(4).any(|b| b == b"mp4a"));
        clean(&dir)?;
        Ok(())
    }
    #[test]
    fn dimensions_change_creates_new_segment_and_preferences_round_trip() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("snowrc-segment-test-{}", Uuid::new_v4()));
        let config = dir.join("recording.json");
        save_directory(&config, &dir)?;
        ensure!(load_directory(&config) == dir);
        ensure!(save_directory(&config, Path::new("relative")).is_err());
        let mut recorder = Recorder::default();
        recorder.sink.video(picture(320, 240)?, 320, 240);
        recorder.start(dir.clone(), None, false)?;
        std::thread::sleep(Duration::from_millis(180));
        recorder.sink.video(picture(640, 480)?, 640, 480);
        std::thread::sleep(Duration::from_millis(220));
        recorder.stop();
        if let Some(w) = recorder.worker.take() {
            w.join().unwrap();
        }
        ensure!(matches!(recorder.state(), State::Saved(_)));
        let count = fs::read_dir(&dir)?
            .filter_map(|e| e.ok())
            .filter(|e| e.path().extension().is_some_and(|x| x == "mp4"))
            .count();
        ensure!(count == 2);
        clean(&dir)?;
        Ok(())
    }
    #[test]
    fn disk_failure_is_reported_without_overwriting_existing_file() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("snowrc-disk-test-{}", Uuid::new_v4()));
        fs::write(&dir, b"preserve")?;
        let mut recorder = Recorder::default();
        recorder.sink.video(picture(16, 8)?, 16, 8);
        recorder.start(dir.clone(), None, false)?;
        if let Some(w) = recorder.worker.take() {
            w.join().unwrap();
        }
        ensure!(matches!(recorder.state(), State::Failed(_)));
        ensure!(fs::read(&dir)? == b"preserve");
        fs::remove_file(dir)?;
        Ok(())
    }
    #[test]
    #[ignore = "Exports synthetic AVI files for external playback verification; never activates sensors"]
    fn export_synthetic_recordings() -> Result<()> {
        let dir = PathBuf::from(
            std::env::var_os("SNOWRC_RECORDING_QA_DIRECTORY")
                .context("Set an isolated output directory")?,
        );
        ensure!(dir.is_absolute());
        fs::create_dir_all(&dir)?;
        for (name, audio, width, height) in [
            ("desktop-silent", None, 1280, 720),
            ("camera-silent", None, 2560, 1440),
            (
                "camera-with-audio",
                Some(AudioFormat {
                    rate: 48000,
                    channels: 1,
                }),
                2560,
                1440,
            ),
        ] {
            let mut avi = Avi::create(&dir.join(format!("{name}.avi")), width, height, audio)?;
            let jpeg = picture(width, height)?;
            for frame in 0..20 {
                avi.video(&jpeg)?;
                if audio.is_some() {
                    let mut pcm = Vec::new();
                    for sample in frame * 4800..(frame + 1) * 4800 {
                        let value = ((sample as f32 / 48000.0 * 440.0 * std::f32::consts::TAU)
                            .sin()
                            * 12000.0) as i16;
                        pcm.extend(value.to_le_bytes());
                    }
                    avi.audio(&pcm)?;
                }
            }
            avi.finish()?;
        }
        Ok(())
    }
    #[test]
    fn avi_headers_indexes_and_audio_lengths_are_consistent() -> Result<()> {
        let path = std::env::temp_dir().join(format!("snowrc-recording-{}.avi", Uuid::new_v4()));
        let mut avi = Avi::create(
            &path,
            16,
            8,
            Some(AudioFormat {
                rate: 48000,
                channels: 1,
            }),
        )?;
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new(&mut jpeg).encode(
            &vec![80; 16 * 8 * 3],
            16,
            8,
            image::ExtendedColorType::Rgb8,
        )?;
        for _ in 0..10 {
            avi.video(&jpeg)?;
            avi.audio(&vec![0; 9600])?;
        }
        avi.finish()?;
        drop(avi);
        let bytes = fs::read(&path)?;
        ensure!(&bytes[..4] == b"RIFF" && &bytes[8..12] == b"AVI ");
        ensure!(u32::from_le_bytes(bytes[4..8].try_into()?) as usize + 8 == bytes.len());
        let movi = bytes.windows(4).position(|b| b == b"movi").unwrap();
        let idx = bytes.windows(4).rposition(|b| b == b"idx1").unwrap();
        ensure!(u32::from_le_bytes(bytes[movi - 4..movi].try_into()?) as usize == idx - movi);
        for item in bytes[idx + 8..].as_chunks::<16>().0 {
            let offset = u32::from_le_bytes(item[8..12].try_into()?) as usize;
            ensure!(&bytes[movi + offset..movi + offset + 4] == &item[..4]);
        }
        fs::remove_file(path)?;
        Ok(())
    }
    #[test]
    fn recording_requires_picture_and_audio_is_bounded() {
        let mut r = Recorder::default();
        assert!(r.start(std::env::temp_dir(), None, false).is_err());
        r.sink.0.lock().unwrap().format = Some(AudioFormat {
            rate: 48000,
            channels: 1,
        });
        r.sink.0.lock().unwrap().active = true;
        r.sink.0.lock().unwrap().stream = Some("test".into());
        r.sink.audio("test", 0, vec![0; 192002]);
        assert!(r.sink.0.lock().unwrap().fault.is_some());
    }
    #[test]
    fn stale_audio_packets_and_errors_cannot_affect_new_recording() {
        let sink = Sink::default();
        {
            let mut media = sink.0.lock().unwrap();
            media.active = true;
            media.format = Some(AudioFormat {
                rate: 48000,
                channels: 1,
            });
            media.stream = Some("new".into());
        }
        sink.audio("old", 0, vec![1; 960]);
        sink.fail(Some("old"), "stale rejection");
        {
            let media = sink.0.lock().unwrap();
            assert!(media.audio.is_empty());
            assert!(media.fault.is_none());
        }
        sink.audio("new", 0, vec![1; 960]);
        assert_eq!(sink.0.lock().unwrap().audio_bytes, 960);
    }
}
