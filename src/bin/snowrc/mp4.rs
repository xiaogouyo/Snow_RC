//! Native H.264/AAC MP4 encoding; sample timestamps preserve received cadence.
use super::*;
use ::windows::{Win32::Media::MediaFoundation::*, core::PCWSTR};

#[cfg(debug_assertions)]
pub(super) fn count_qa_frames(path: &Path) -> Result<u64> {
    let name = path
        .to_string_lossy()
        .encode_utf16()
        .chain(Some(0))
        .collect::<Vec<_>>();
    let reader = unsafe { MFCreateSourceReaderFromURL(PCWSTR(name.as_ptr()), None)? };
    let mut count = 0;
    loop {
        let mut flags = 0;
        let mut sample = None;
        unsafe {
            reader.ReadSample(
                MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32,
                0,
                None,
                Some(&mut flags),
                None,
                Some(&mut sample),
            )?;
        }
        count += u64::from(sample.is_some());
        if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
            break;
        }
    }
    Ok(count)
}

pub(super) struct Mp4 {
    writer: IMFSinkWriter,
    video: u32,
    audio: Option<(u32, AudioFormat)>,
    pub width: u32,
    pub height: u32,
    _platform: crate::camera::Platform,
}
impl Mp4 {
    pub fn create(
        path: &Path,
        width: u32,
        height: u32,
        audio: Option<AudioFormat>,
        fps: f64,
    ) -> Result<Self> {
        let platform = crate::camera::Platform::new()?;
        ensure!(
            width.is_multiple_of(2) && height.is_multiple_of(2),
            "MP4 编码要求偶数分辨率"
        );
        let name = path
            .as_os_str()
            .to_string_lossy()
            .encode_utf16()
            .chain(Some(0))
            .collect::<Vec<_>>();
        unsafe {
            let mut attrs = None;
            MFCreateAttributes(&mut attrs, 2)?;
            let attrs = attrs.unwrap();
            attrs.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)?;
            attrs.SetUINT32(&MF_SINK_WRITER_DISABLE_THROTTLING, 1)?;
            let writer = MFCreateSinkWriterFromURL(PCWSTR(name.as_ptr()), None, &attrs)?;
            let output = MFCreateMediaType()?;
            output.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            output.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
            output.SetUINT32(
                &MF_MT_AVG_BITRATE,
                (u64::from(width) * u64::from(height) * 8).clamp(2_000_000, 100_000_000) as u32,
            )?;
            output.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            output.SetUINT64(
                &MF_MT_FRAME_SIZE,
                (u64::from(width) << 32) | u64::from(height),
            )?;
            output.SetUINT64(
                &MF_MT_FRAME_RATE,
                (((fps.clamp(1.0, 120.0) * 1000.0).round() as u64) << 32) | 1000,
            )?;
            output.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1u64 << 32) | 1)?;
            let video = writer.AddStream(&output).context("创建 H.264 轨道")?;
            let input = MFCreateMediaType()?;
            output.CopyAllItems(&input)?;
            input.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
            input.DeleteItem(&MF_MT_AVG_BITRATE)?;
            writer
                .SetInputMediaType(video, &input, None)
                .context("设置 NV12 输入")?;
            let audio = if let Some(format) = audio {
                let encoded = MFCreateMediaType()?;
                encoded.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
                encoded.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC)?;
                encoded.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, format.channels.into())?;
                encoded.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, format.rate)?;
                encoded.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
                encoded.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, 24_000)?;
                let stream = writer.AddStream(&encoded).context("创建 AAC 轨道")?;
                let pcm = MFCreateMediaType()?;
                pcm.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
                pcm.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)?;
                pcm.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, format.channels.into())?;
                pcm.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, format.rate)?;
                pcm.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
                pcm.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, format.align() as u32)?;
                pcm.SetUINT32(
                    &MF_MT_AUDIO_AVG_BYTES_PER_SECOND,
                    format.bytes_per_second() as u32,
                )?;
                writer
                    .SetInputMediaType(stream, &pcm, None)
                    .context("设置 PCM 输入")?;
                Some((stream, format))
            } else {
                None
            };
            writer.BeginWriting().context("开始 MP4 写入")?;
            Ok(Self {
                writer,
                video,
                audio,
                width,
                height,
                _platform: platform,
            })
        }
    }
    fn sample(&self, stream: u32, bytes: &[u8], time: i64, duration: i64) -> Result<()> {
        unsafe {
            let buffer = MFCreateMemoryBuffer(bytes.len().try_into()?)?;
            let mut pointer = std::ptr::null_mut();
            buffer.Lock(&mut pointer, None, None)?;
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), pointer, bytes.len());
            buffer.Unlock()?;
            buffer.SetCurrentLength(bytes.len().try_into()?)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime(time)?;
            sample.SetSampleDuration(duration.max(1))?;
            self.writer.WriteSample(stream, &sample)?;
        }
        Ok(())
    }
    pub fn video(&self, frame: &Video, time: i64, duration: i64) -> Result<()> {
        let bytes = match &frame.pixels {
            FramePixels::Nv12(data) => {
                ensure!(
                    data.len() == self.width as usize * self.height as usize * 3 / 2,
                    "录像画面尺寸不一致"
                );
                return self.sample(self.video, data, time, duration);
            }
            FramePixels::Surface(surface) => {
                return self.sample(self.video, &surface.download(false)?, time, duration);
            }
            FramePixels::Jpeg(bytes) => bytes,
        };
        let rgb = image::load_from_memory(bytes)?.into_rgb8();
        let w = self.width as usize;
        let h = self.height as usize;
        let mut nv12 = vec![0u8; w * h * 3 / 2];
        let data = rgb.as_raw();
        for y in 0..h {
            for x in 0..w {
                let i = (y * w + x) * 3;
                let r = data[i] as i32;
                let g = data[i + 1] as i32;
                let b = data[i + 2] as i32;
                nv12[y * w + x] =
                    (((66 * r + 129 * g + 25 * b + 128) >> 8) + 16).clamp(0, 255) as u8;
            }
        }
        for y in (0..h).step_by(2) {
            for x in (0..w).step_by(2) {
                let mut r = 0;
                let mut g = 0;
                let mut b = 0;
                for dy in 0..2 {
                    for dx in 0..2 {
                        let i = ((y + dy) * w + x + dx) * 3;
                        r += data[i] as i32;
                        g += data[i + 1] as i32;
                        b += data[i + 2] as i32;
                    }
                }
                r /= 4;
                g /= 4;
                b /= 4;
                let i = w * h + (y / 2) * w + x;
                nv12[i] = (((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128).clamp(0, 255) as u8;
                nv12[i + 1] = (((112 * r - 94 * g - 18 * b + 128) >> 8) + 128).clamp(0, 255) as u8;
            }
        }
        self.sample(self.video, &nv12, time, duration)
    }
    pub fn audio(&self, packet: &Pcm, base: Instant) -> Result<()> {
        if let Some((stream, format)) = self.audio {
            let skip = if packet.at < base {
                (base.duration_since(packet.at).as_secs_f64() * format.rate as f64).ceil() as usize
                    * format.align()
            } else {
                0
            };
            if skip >= packet.bytes.len() {
                return Ok(());
            }
            let time = ticks(packet.at.saturating_duration_since(base));
            let duration = ((packet.bytes.len() - skip) / format.align()) as u64 * 10_000_000
                / u64::from(format.rate);
            self.sample(stream, &packet.bytes[skip..], time, duration as i64)?;
        }
        Ok(())
    }
    pub fn finish(&self) -> Result<()> {
        unsafe {
            self.writer.Finalize()?;
        }
        Ok(())
    }
    fn queued(&self) -> Result<usize> {
        let mut stats = MF_SINK_WRITER_STATISTICS {
            cb: std::mem::size_of::<MF_SINK_WRITER_STATISTICS>() as u32,
            ..Default::default()
        };
        unsafe {
            self.writer.GetStatistics(self.video, &mut stats)?;
        }
        ensure!(
            stats.dwByteCountQueued < 128 * 1024 * 1024,
            "原生编码器积压超过安全上限，录像已停止"
        );
        Ok(stats
            .qwNumSamplesReceived
            .saturating_sub(stats.qwNumSamplesProcessed)
            .min(usize::MAX as u64) as usize)
    }
}

pub(super) fn record(
    directory: &Path,
    audio: Option<AudioFormat>,
    camera: bool,
    sink: &Sink,
    state: &Mutex<State>,
    stop: &AtomicBool,
) -> Result<PathBuf> {
    fs::create_dir_all(directory)?;
    let since = Instant::now();
    let prefix = format!(
        "SnowRC-{}-{}",
        if camera { "camera" } else { "desktop" },
        Uuid::new_v4()
    );
    let mut writer: Option<Mp4> = None;
    let mut previous: Option<Video> = None;
    let mut base = since;
    let mut segments = 0;
    let mut first = None;
    let mut last_audio = Instant::now();
    let result = (|| -> Result<()> {
        loop {
            let (frames, packets) = {
                let mut media = sink.0.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(error) = media.fault.take() {
                    bail!("{error}");
                }
                media.audio_bytes = 0;
                (
                    media.history.drain(..).collect::<Vec<_>>(),
                    media.audio.drain(..).collect::<Vec<_>>(),
                )
            };
            if !packets.is_empty() {
                last_audio = Instant::now();
            }
            ensure!(
                audio.is_none() || last_audio.elapsed() < Duration::from_secs(3),
                "麦克风音频中断，有声录像已停止"
            );
            let mut packets: VecDeque<Pcm> = packets.into();
            for frame in frames {
                if let Some(prev) = previous.take()
                    && let Some(w) = &writer
                {
                    let encoding_started = Instant::now();
                    w.video(
                        &prev,
                        ticks(prev.arrived.saturating_duration_since(base)),
                        ticks(frame.arrived.saturating_duration_since(prev.arrived)),
                    )?;
                    sink.encoding(encoding_started.elapsed(), w.queued()?);
                }
                if writer.as_ref().is_none_or(|w| {
                    w.width != frame.width
                        || w.height != frame.height
                        || base.elapsed() > Duration::from_secs(900)
                }) {
                    if let Some(w) = writer.take() {
                        if let Some(format) = audio {
                            while packets.front().is_some_and(|p| p.at < frame.arrived) {
                                let mut packet = packets.pop_front().unwrap();
                                let cut = ((frame.arrived.duration_since(packet.at).as_secs_f64()
                                    * format.rate as f64)
                                    .ceil() as usize
                                    * format.align())
                                .min(packet.bytes.len());
                                if cut < packet.bytes.len() {
                                    let rest = packet.bytes.split_off(cut);
                                    packets.push_front(Pcm {
                                        sample: packet.sample + (cut / format.align()) as u64,
                                        bytes: rest,
                                        at: packet.at
                                            + Duration::from_secs_f64(
                                                cut as f64 / format.bytes_per_second() as f64,
                                            ),
                                    });
                                }
                                w.audio(&packet, base)?;
                            }
                        }
                        w.finish()?;
                    }
                    segments += 1;
                    let path = directory.join(format!("{prefix}-{segments:03}.mp4"));
                    // Reserve a unique path before handing it to the native writer.
                    OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(&path)?;
                    writer = Some(Mp4::create(
                        &path,
                        frame.width,
                        frame.height,
                        audio,
                        frame.rate,
                    )?);
                    base = frame.arrived;
                    first.get_or_insert(path.clone());
                    *state.lock().unwrap_or_else(|e| e.into_inner()) = State::Recording {
                        path,
                        since,
                        segments,
                    };
                }
                previous = Some(frame);
            }
            if let Some(w) = &writer {
                for packet in packets {
                    w.audio(&packet, base)?;
                }
            }
            if stop.load(Ordering::Acquire)
                && sink
                    .0
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .history
                    .is_empty()
            {
                break;
            }
            // Encoding can lag behind the render queue. An old *processed*
            // frame does not mean that the viewer stopped presenting frames.
            let media = sink.0.lock().unwrap_or_else(|e| e.into_inner());
            let fresh = media
                .video
                .as_ref()
                .is_none_or(|v| v.arrived.elapsed() < Duration::from_secs(3));
            ensure!(
                stop.load(Ordering::Acquire) || fresh || !media.history.is_empty(),
                "超过 3 秒未收到画面，录像已停止"
            );
            drop(media);
            std::thread::sleep(Duration::from_millis(2));
        }
        Ok(())
    })();
    let finalized = if let Some(w) = &writer {
        let tail = if let Some(prev) = previous {
            w.video(
                &prev,
                ticks(prev.arrived.saturating_duration_since(base)),
                ticks(prev.arrived.elapsed().min(Duration::from_secs(3))),
            )
        } else {
            Ok(())
        };
        let finished = w.finish();
        tail.and(finished)
    } else {
        Ok(())
    };
    result?;
    finalized?;
    first.context("录像尚未收到画面")
}
fn ticks(duration: Duration) -> i64 {
    (duration.as_nanos() / 100).min(i64::MAX as u128) as i64
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mp4_preserves_late_audio_start_on_the_video_clock() -> Result<()> {
        let path = std::env::temp_dir().join(format!("snowrc-av-clock-{}.mp4", Uuid::new_v4()));
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new(&mut jpeg).encode(
            &vec![100; 320 * 240 * 3],
            320,
            240,
            image::ExtendedColorType::Rgb8,
        )?;
        let base = Instant::now();
        let frame = Video {
            pixels: FramePixels::Jpeg(Arc::new(jpeg)),
            width: 320,
            height: 240,
            arrived: base,
            rate: 30.0,
        };
        let writer = Mp4::create(
            &path,
            320,
            240,
            Some(AudioFormat {
                rate: 48000,
                channels: 1,
            }),
            30.0,
        )?;
        for i in 0..18 {
            writer.video(&frame, i * 10_000_000 / 30, 10_000_000 / 30)?;
        }
        writer.audio(
            &Pcm {
                sample: 0,
                bytes: vec![0; 4800 * 2],
                at: base + Duration::from_millis(250),
            },
            base,
        )?;
        writer.finish()?;
        let name = path
            .to_string_lossy()
            .encode_utf16()
            .chain(Some(0))
            .collect::<Vec<_>>();
        let reader = unsafe { MFCreateSourceReaderFromURL(PCWSTR(name.as_ptr()), None)? };
        let mut first = None;
        for _ in 0..32 {
            let mut flags = 0;
            let mut time = 0;
            let mut sample = None;
            unsafe {
                reader.ReadSample(
                    MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32,
                    0,
                    None,
                    Some(&mut flags),
                    Some(&mut time),
                    Some(&mut sample),
                )?;
            }
            if sample.is_some() {
                first = Some(time);
                break;
            }
            if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                break;
            }
        }
        let time = first.context("MP4 缺少音轨")?;
        ensure!(
            (time - 2_500_000).abs() < 300_000,
            "AAC 起点偏离视频时间轴：{time}"
        );
        drop(reader);
        drop(writer);
        fs::remove_file(path)?;
        Ok(())
    }
    #[test]
    fn native_mp4_retains_30_60_120_and_fractional_frame_timestamps() -> Result<()> {
        for (numerator, denominator) in [(30u64, 1u64), (60, 1), (120, 1), (30000, 1001)] {
            let path = std::env::temp_dir().join(format!("snowrc-mp4-{}.mp4", Uuid::new_v4()));
            let mut jpeg = Vec::new();
            image::codecs::jpeg::JpegEncoder::new(&mut jpeg).encode(
                &vec![100u8; 320 * 240 * 3],
                320,
                240,
                image::ExtendedColorType::Rgb8,
            )?;
            let video = Video {
                rate: numerator as f64 / denominator as f64,
                pixels: FramePixels::Jpeg(Arc::new(jpeg)),
                width: 320,
                height: 240,
                arrived: Instant::now(),
            };
            let writer = Mp4::create(&path, 320, 240, None, video.rate)?;
            let mut expected = (0..12)
                .map(|i| i * 10_000_000 * denominator / numerator)
                .collect::<Vec<_>>();
            if numerator == 30 && denominator == 1 {
                // Change cadence within the same resolution/MP4 track.
                expected.extend((0..12).map(|i| 4_000_000 + i * 10_000_000 / 60));
            }
            for (index, &time) in expected.iter().enumerate() {
                let end = expected
                    .get(index + 1)
                    .copied()
                    .unwrap_or(time + 10_000_000 * denominator / numerator);
                writer.video(&video, time as i64, (end - time) as i64)?;
            }
            writer.finish()?;
            let name = path
                .to_string_lossy()
                .encode_utf16()
                .chain(Some(0))
                .collect::<Vec<_>>();
            let reader = unsafe { MFCreateSourceReaderFromURL(PCWSTR(name.as_ptr()), None)? };
            let mut times = Vec::new();
            loop {
                let mut flags = 0;
                let mut time = 0;
                let mut sample = None;
                unsafe {
                    reader.ReadSample(
                        MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32,
                        0,
                        None,
                        Some(&mut flags),
                        Some(&mut time),
                        Some(&mut sample),
                    )?;
                }
                if sample.is_some() {
                    times.push(time);
                }
                if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                    break;
                }
            }
            times.sort_unstable();
            ensure!(times.len() == expected.len(), "MP4 不应丢帧或插入重复帧");
            for (actual, expected) in times.iter().zip(&expected) {
                ensure!(
                    (*actual - *expected as i64).abs() < 1000,
                    "MP4 时间戳改变了输入帧率"
                );
            }
            drop(reader);
            drop(writer);
            fs::remove_file(path)?;
        }
        Ok(())
    }
}
