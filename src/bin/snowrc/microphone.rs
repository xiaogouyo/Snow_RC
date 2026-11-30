//! Default microphone capture, started only after per-recording local consent.
use super::*;
use crate::recording::AudioFormat;
use ::windows::{
    Win32::Media::MediaFoundation::*,
    core::{HRESULT, Ref, implement},
};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc as sync,
};

pub enum Packet {
    Ready(AudioFormat),
    Samples { bytes: Vec<u8>, source_us: u64 },
}
struct CapturedAudio {
    bytes: Vec<u8>,
    pts: i64,
    callback_us: u64,
}
#[implement(IMFSourceReaderCallback)]
struct Callback {
    tx: sync::SyncSender<Result<Option<CapturedAudio>, String>>,
}
impl IMFSourceReaderCallback_Impl for Callback_Impl {
    fn OnReadSample(
        &self,
        status: HRESULT,
        _stream: u32,
        flags: u32,
        timestamp: i64,
        sample: Ref<IMFSample>,
    ) -> ::windows::core::Result<()> {
        let result = (|| -> Result<Option<CapturedAudio>> {
            status
                .ok()
                .context("麦克风读取失败，请检查权限或设备占用")?;
            ensure!(
                flags
                    & (MF_SOURCE_READERF_ENDOFSTREAM.0
                        | MF_SOURCE_READERF_ERROR.0
                        | MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0) as u32
                    == 0,
                "麦克风已断开或音频格式改变"
            );
            let Some(sample) = sample.as_ref() else {
                return Ok(None);
            };
            let buffer = unsafe { sample.ConvertToContiguousBuffer()? };
            let (mut ptr, mut len) = (std::ptr::null_mut(), 0);
            unsafe {
                buffer.Lock(&mut ptr, None, Some(&mut len))?;
            }
            let bytes = if !ptr.is_null() && len > 0 && len <= 1024 * 1024 {
                Ok(unsafe { std::slice::from_raw_parts(ptr, len as usize) }.to_vec())
            } else {
                Err(anyhow!("麦克风缓冲区异常"))
            };
            unsafe {
                let _ = buffer.Unlock();
            }
            bytes.map(|bytes| {
                Some(CapturedAudio {
                    bytes,
                    pts: timestamp,
                    callback_us: crate::media_clock::source_us(),
                })
            })
        })()
        .map_err(|e| format!("{e:#}"));
        let _ = self.tx.try_send(result);
        Ok(())
    }
    fn OnFlush(&self, _: u32) -> ::windows::core::Result<()> {
        Ok(())
    }
    fn OnEvent(&self, _: u32, _: Ref<IMFMediaEvent>) -> ::windows::core::Result<()> {
        Ok(())
    }
}
struct Source {
    reader: IMFSourceReader,
    source: IMFMediaSource,
    rx: sync::Receiver<Result<Option<CapturedAudio>, String>>,
    format: AudioFormat,
}
impl Drop for Source {
    fn drop(&mut self) {
        unsafe {
            let _ = self
                .reader
                .Flush(MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32);
            let _ = self.source.Shutdown();
        }
    }
}
impl Source {
    fn open() -> Result<Self> {
        unsafe {
            let mut attributes = None;
            MFCreateAttributes(&mut attributes, 2)?;
            let attributes = attributes.context("麦克风初始化失败")?;
            attributes.SetGUID(
                &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE,
                &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_AUDCAP_GUID,
            )?;
            // eConsole: the user's default recording device, never loopback/system audio.
            attributes.SetUINT32(&MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_AUDCAP_ROLE, 0)?;
            let source = MFCreateDeviceSource(&attributes)
                .context("无法打开默认麦克风，请检查 Windows 麦克风权限及设备")?;
            let opened = (|| -> Result<Self> {
                let (tx, rx) = sync::sync_channel(2);
                let callback: IMFSourceReaderCallback = Callback { tx }.into();
                let mut attrs = None;
                MFCreateAttributes(&mut attrs, 1)?;
                let attrs = attrs.context("麦克风读取器初始化失败")?;
                attrs.SetUnknown(&MF_SOURCE_READER_ASYNC_CALLBACK, &callback)?;
                let reader = MFCreateSourceReaderFromMediaSource(&source, &attrs)?;
                let stream = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;
                reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
                reader.SetStreamSelection(stream, true)?;
                let native = reader.GetNativeMediaType(stream, 0)?;
                let format = AudioFormat {
                    rate: native.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND)?,
                    channels: native.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS)?.try_into()?,
                };
                ensure!(
                    format.valid(),
                    "麦克风格式不支持（需要 1–2 声道、8–192 kHz）"
                );
                let output = MFCreateMediaType()?;
                output.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
                output.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)?;
                output.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, format.channels.into())?;
                output.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, format.rate)?;
                output.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
                output.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, u32::from(format.channels) * 2)?;
                output.SetUINT32(
                    &MF_MT_AUDIO_AVG_BYTES_PER_SECOND,
                    format.rate * u32::from(format.channels) * 2,
                )?;
                reader
                    .SetCurrentMediaType(stream, None, &output)
                    .context("麦克风无法转换成 PCM 16 位音频")?;
                let actual = reader.GetCurrentMediaType(stream)?;
                ensure!(
                    actual.GetGUID(&MF_MT_SUBTYPE)? == MFAudioFormat_PCM
                        && actual.GetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE)? == 16
                        && actual.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS)?
                            == u32::from(format.channels)
                        && actual.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND)? == format.rate,
                    "麦克风输出格式不一致"
                );
                Ok(Self {
                    reader,
                    source: source.clone(),
                    rx,
                    format,
                })
            })();
            if opened.is_err() {
                let _ = source.Shutdown();
            }
            opened
        }
    }
    fn read(&self, stop: &AtomicBool) -> Result<Option<CapturedAudio>> {
        unsafe {
            self.reader.ReadSample(
                MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32,
                0,
                None,
                None,
                None,
                None,
            )?;
        }
        let began = Instant::now();
        loop {
            if stop.load(Ordering::Acquire) {
                return Ok(None);
            }
            match self.rx.recv_timeout(Duration::from_millis(50)) {
                Ok(Ok(Some(bytes))) => return Ok(Some(bytes)),
                Ok(Ok(None)) => {
                    return Ok(Some(CapturedAudio {
                        bytes: Vec::new(),
                        pts: 0,
                        callback_us: crate::media_clock::source_us(),
                    }));
                }
                Ok(Err(e)) => bail!("{e}"),
                Err(sync::RecvTimeoutError::Disconnected) => bail!("麦克风读取已关闭"),
                Err(sync::RecvTimeoutError::Timeout) => {
                    ensure!(began.elapsed() < Duration::from_secs(3), "麦克风读取超时")
                }
            }
        }
    }
}
pub struct Capture {
    pub packets: mpsc::Receiver<Result<Packet, String>>,
    stop: Arc<AtomicBool>,
}
impl Capture {
    #[cfg(test)]
    pub fn synthetic(stopped: Arc<AtomicBool>) -> Self {
        let (tx, packets) = mpsc::channel(16);
        let stop = stopped.clone();
        std::thread::spawn(move || {
            let _ = tx.try_send(Ok(Packet::Ready(AudioFormat {
                rate: 48000,
                channels: 1,
            })));
            while !stopped.load(Ordering::Acquire) {
                if tx
                    .try_send(Ok(Packet::Samples {
                        bytes: vec![0x37; 960],
                        source_us: crate::media_clock::source_us().saturating_sub(10_000),
                    }))
                    .is_err()
                {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        });
        Self { packets, stop }
    }
    pub fn start() -> Result<Self> {
        let (tx, packets) = mpsc::channel(16);
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        std::thread::Builder::new()
            .name("snowrc-microphone".into())
            .spawn(move || {
                let result = (|| -> Result<()> {
                    let _platform = crate::camera::Platform::new()?;
                    let source = Source::open()?;
                    tx.try_send(Ok(Packet::Ready(source.format)))
                        .map_err(|_| anyhow!("麦克风通道已关闭"))?;
                    let mut anchor: Option<(i64, u64)> = None;
                    while !stopped.load(Ordering::Acquire) {
                        let Some(captured) = source.read(&stopped)? else {
                            break;
                        };
                        let bytes = captured.bytes;
                        if bytes.is_empty() {
                            continue;
                        }
                        let duration = bytes.len() as u64 * 1_000_000
                            / source.format.bytes_per_second() as u64;
                        let (first_pts, first_clock) = *anchor.get_or_insert((
                            captured.pts,
                            captured.callback_us.saturating_sub(duration),
                        ));
                        ensure!(captured.pts >= first_pts, "麦克风源时间戳倒退");
                        let source_us =
                            first_clock.saturating_add((captured.pts - first_pts) as u64 / 10);
                        if bytes.is_empty() {
                            continue;
                        }
                        ensure!(
                            bytes
                                .len()
                                .is_multiple_of(source.format.channels as usize * 2),
                            "麦克风 PCM 对齐异常"
                        );
                        tx.try_send(Ok(Packet::Samples { bytes, source_us }))
                            .map_err(|_| anyhow!("麦克风音频队列拥堵，已停止采集"))?;
                    }
                    Ok(())
                })();
                if let Err(error) = result {
                    let _ = tx.try_send(Err(format!("{error:#}")));
                }
            })?;
        Ok(Self { packets, stop })
    }
}
impl Drop for Capture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}
