//! Source clock metadata remains a legal JPEG APP15 marker for older peers.
use super::*;
const MAGIC: &[u8; 8] = b"SNOWPTS1";
pub fn source_us() -> u64 {
    use windows_sys::Win32::System::Performance::{
        QueryPerformanceCounter, QueryPerformanceFrequency,
    };
    unsafe {
        let mut counter = 0;
        let mut frequency = 0;
        if QueryPerformanceCounter(&mut counter) == 0
            || QueryPerformanceFrequency(&mut frequency) == 0
            || frequency <= 0
        {
            return 0;
        }
        (counter as u128 * 1_000_000 / frequency as u128).min(u64::MAX as u128) as u64
    }
}
#[cfg(test)]
pub fn stamp(jpeg: Vec<u8>) -> Vec<u8> {
    stamp_at(jpeg, source_us())
}
#[cfg(test)]
pub fn stamp_at(jpeg: Vec<u8>, pts: u64) -> Vec<u8> {
    if !jpeg.starts_with(&[255, 216]) {
        return jpeg;
    }
    let mut out = Vec::with_capacity(jpeg.len() + 20);
    out.extend_from_slice(&jpeg[..2]);
    out.extend_from_slice(&[255, 239, 0, 18]);
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&pts.to_be_bytes());
    out.extend_from_slice(&jpeg[2..]);
    out
}
pub fn pts(jpeg: &[u8]) -> Option<u64> {
    (jpeg.len() >= 22 && jpeg[..6] == [255, 216, 255, 239, 0, 18] && &jpeg[6..14] == MAGIC)
        .then(|| u64::from_be_bytes(jpeg[14..22].try_into().unwrap()))
}

pub struct Pacer {
    next: Instant,
    rate: f64,
    source_anchor: Option<(u64, Instant)>,
}
impl Pacer {
    pub fn new() -> Self {
        Self {
            next: Instant::now(),
            rate: 30.0,
            source_anchor: None,
        }
    }
    pub fn source_ready(&mut self, pts: Option<u64>, now: Instant) -> bool {
        let Some(pts) = pts else {
            return true;
        };
        let (source, local) = *self.source_anchor.get_or_insert((pts, now));
        let delta = pts.saturating_sub(source);
        // Clock reset, stream replacement or a corrupt far-future timestamp.
        if pts < source
            || delta > 86_400_000_000
            || local
                .checked_add(Duration::from_micros(delta))
                .is_none_or(|at| {
                    at.saturating_duration_since(now) > Duration::from_secs_f64(1.0 / self.rate)
                })
        {
            self.source_anchor = Some((pts, now));
            return true;
        }
        now >= local + Duration::from_micros(delta)
    }
    pub fn due(&mut self, now: Instant, rate: f64) -> bool {
        let rate = if rate.is_finite() {
            rate.clamp(1.0, 120.0)
        } else {
            30.0
        };
        if (rate - self.rate).abs() > 0.01 {
            self.rate = rate;
            self.next = now;
        }
        if now < self.next {
            return false;
        }
        let period = Duration::from_secs_f64(1.0 / rate);
        self.next += period;
        // Never burst through old deadlines after a window/UI stall.
        if self.next <= now {
            self.next = now + period;
        }
        true
    }
    pub fn delay(&self) -> Duration {
        if self.next <= Instant::now() {
            return Duration::from_secs_f64(1.0 / self.rate);
        }
        self.next
            .saturating_duration_since(Instant::now())
            .clamp(Duration::from_millis(1), Duration::from_millis(50))
    }
}

pub fn monitor_hz() -> f64 {
    use windows_sys::Win32::{Graphics::Gdi::*, UI::WindowsAndMessaging::GetForegroundWindow};
    unsafe {
        let monitor = MonitorFromWindow(GetForegroundWindow(), MONITOR_DEFAULTTOPRIMARY);
        let mut info: MONITORINFOEXW = std::mem::zeroed();
        info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        let mut mode: DEVMODEW = std::mem::zeroed();
        mode.dmSize = std::mem::size_of::<DEVMODEW>() as u16;
        if GetMonitorInfoW(monitor, (&mut info as *mut MONITORINFOEXW).cast()) != 0
            && EnumDisplaySettingsW(info.szDevice.as_ptr(), ENUM_CURRENT_SETTINGS, &mut mode) != 0
            && mode.dmDisplayFrequency > 1
        {
            mode.dmDisplayFrequency as f64
        } else {
            60.0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn source_clock_schedules_by_pts_and_rebases_a_clock_reset() {
        let mut p = Pacer::new();
        let now = Instant::now();
        assert!(p.source_ready(Some(1_000_000), now));
        assert!(p.source_ready(Some(1_000_000), now + Duration::from_millis(20)));
        assert!(!p.source_ready(Some(1_033_333), now + Duration::from_millis(30)));
        assert!(p.source_ready(Some(1_033_333), now + Duration::from_millis(50)));
        assert!(p.source_ready(Some(1), now + Duration::from_millis(60)));
    }
    #[test]
    fn pacing_never_bursts_after_stall_and_accepts_fractional_rates() {
        let mut p = Pacer::new();
        let start = Instant::now();
        assert!(p.due(start, 59.94));
        assert!(!p.due(start, 59.94));
        assert!(p.due(start + Duration::from_secs(3), 59.94));
        assert!(!p.due(start + Duration::from_secs(3), 59.94));
        assert!(p.due(start + Duration::from_secs(3), 30.0));
    }
    #[test]
    fn jpeg_marker_keeps_image_decodable_and_clock_shared_across_calls() -> Result<()> {
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new(&mut jpeg).encode(
            &[100; 48],
            4,
            4,
            image::ExtendedColorType::Rgb8,
        )?;
        let bytes = stamp(jpeg);
        assert!(pts(&bytes).is_some());
        assert_eq!(image::load_from_memory(&bytes)?.width(), 4);
        assert!(source_us() >= pts(&bytes).unwrap());
        assert!(pts(&bytes[..10]).is_none());
        Ok(())
    }
}
