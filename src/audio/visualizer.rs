use std::{
    f32::consts::PI,
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering, fence},
    },
    time::{Duration, Instant},
};

pub(crate) const VISUALIZER_BANDS: usize = 64;
const CAPTURE_INTERVAL: Duration = Duration::from_millis(30);
const ANALYSIS_FRAMES: usize = 256;
const DB_FLOOR: f32 = -72.0;

#[derive(Clone, Copy, Debug)]
pub(crate) struct VisualizerFrame {
    pub bands: [f32; VISUALIZER_BANDS],
    pub low: f32,
    pub mid: f32,
    pub high: f32,
    pub sequence: u64,
}

impl VisualizerFrame {
    const EMPTY: Self = Self {
        bands: [0.0; VISUALIZER_BANDS],
        low: 0.0,
        mid: 0.0,
        high: 0.0,
        sequence: 0,
    };

    fn from_bands(bands: [f32; VISUALIZER_BANDS], sequence: u64) -> Self {
        let average =
            |start: usize, end: usize| bands[start..end].iter().sum::<f32>() / (end - start) as f32;
        Self {
            low: average(0, 5),
            mid: average(7, 17),
            high: average(18, VISUALIZER_BANDS),
            bands,
            sequence,
        }
    }
}

impl Default for VisualizerFrame {
    fn default() -> Self {
        Self::EMPTY
    }
}

struct VisualizerState {
    bands: [f32; VISUALIZER_BANDS],
    sequence: u64,
    last_capture: Option<Instant>,
}

static EFFECTS_ENABLED: AtomicBool = AtomicBool::new(false);
static FLUID_ENABLED: AtomicBool = AtomicBool::new(false);
static MECHANICAL_ENABLED: AtomicBool = AtomicBool::new(false);
static PUBLISHED: Mutex<VisualizerFrame> = Mutex::new(VisualizerFrame::EMPTY);
static STATE: OnceLock<Mutex<VisualizerState>> = OnceLock::new();

fn state() -> &'static Mutex<VisualizerState> {
    STATE.get_or_init(|| {
        Mutex::new(VisualizerState {
            bands: [0.0; VISUALIZER_BANDS],
            sequence: 0,
            last_capture: None,
        })
    })
}

pub(crate) fn set_enabled(enabled: bool) {
    EFFECTS_ENABLED.store(enabled, Ordering::Release);
}

/// The fluid background and the foreground effect layers own separate enable
/// flags so one can stop without silencing the other.
pub(crate) fn set_fluid_enabled(enabled: bool) {
    FLUID_ENABLED.store(enabled, Ordering::Release);
}

pub(crate) fn set_mechanical_enabled(enabled: bool) {
    MECHANICAL_ENABLED.store(enabled, Ordering::Release);
}

const MECHANICAL_FRAMES: usize = 1024;
static MECHANICAL_PCM: [AtomicU64; MECHANICAL_FRAMES] =
    [const { AtomicU64::new(0) }; MECHANICAL_FRAMES];
static MECHANICAL_RATE: AtomicU32 = AtomicU32::new(0);
// Even values hold a complete snapshot; odd means the device is publishing.
// The render consumer retries next frame instead of waiting on a callback.
static MECHANICAL_SEQUENCE: AtomicU64 = AtomicU64::new(0);

pub(crate) struct MechanicalTap {
    samples: [u64; MECHANICAL_FRAMES],
    write: usize,
    pending: usize,
    filled: usize,
    generation: u64,
}

impl MechanicalTap {
    pub(crate) fn new() -> Self {
        Self {
            samples: [0; MECHANICAL_FRAMES],
            write: 0,
            pending: 0,
            filled: 0,
            generation: 0,
        }
    }

    /// Take a copy of the stereo frames consumed by the device callback, before
    /// volume and device-format conversion. Never wait, allocate, or run DSP here.
    pub(crate) fn begin(&mut self, generation: u64, playing: bool) -> bool {
        let enabled = playing && MECHANICAL_ENABLED.load(Ordering::Acquire);
        if !enabled || self.generation != generation {
            self.generation = generation;
            self.pending = 0;
            self.filled = 0;
        }
        enabled
    }

    pub(crate) fn append(&mut self, stereo: &[f32]) {
        let frames = stereo.len() / 2;
        for frame in stereo
            .chunks_exact(2)
            .skip(frames.saturating_sub(MECHANICAL_FRAMES))
        {
            self.samples[self.write] =
                u64::from(frame[0].to_bits()) | (u64::from(frame[1].to_bits()) << 32);
            self.write = (self.write + 1) % MECHANICAL_FRAMES;
        }
        self.filled = (self.filled + frames).min(MECHANICAL_FRAMES);
        self.pending += frames;
    }

    pub(crate) fn finish(&mut self, rate: u32) {
        if self.filled < MECHANICAL_FRAMES || self.pending < (rate as usize / 45).max(1) {
            return;
        }
        self.pending = 0;
        let seq = MECHANICAL_SEQUENCE.load(Ordering::Relaxed);
        if seq & 1 != 0
            || MECHANICAL_SEQUENCE
                .compare_exchange(
                    seq,
                    seq.wrapping_add(1),
                    Ordering::AcqRel,
                    Ordering::Relaxed,
                )
                .is_err()
        {
            return;
        }
        for (i, dst) in MECHANICAL_PCM.iter().enumerate() {
            dst.store(
                self.samples[(self.write + i) % MECHANICAL_FRAMES],
                Ordering::Relaxed,
            );
        }
        MECHANICAL_RATE.store(rate, Ordering::Relaxed);
        MECHANICAL_SEQUENCE.store(seq.wrapping_add(2), Ordering::Release);
    }
}

pub(crate) fn mechanical_sequence() -> u64 {
    MECHANICAL_SEQUENCE.load(Ordering::Acquire) & !1
}

pub(crate) fn mechanical_after(previous: u64) -> Option<VisualizerFrame> {
    let seq = MECHANICAL_SEQUENCE.load(Ordering::Acquire);
    if seq == 0 || seq == previous || seq & 1 != 0 {
        return None;
    }
    let rate = MECHANICAL_RATE.load(Ordering::Relaxed);
    let mut left = [0.0; MECHANICAL_FRAMES];
    let mut right = [0.0; MECHANICAL_FRAMES];
    for (i, sample) in MECHANICAL_PCM.iter().enumerate() {
        let stereo = sample.load(Ordering::Relaxed);
        left[i] = f32::from_bits(stereo as u32);
        right[i] = f32::from_bits((stereo >> 32) as u32);
    }
    fence(Ordering::Acquire);
    if MECHANICAL_SEQUENCE.load(Ordering::Relaxed) != seq {
        return None;
    }
    let mut bands = analyze::<MECHANICAL_FRAMES>(&left, rate, 1)?;
    // Analyze L/R independently so stereo widening or opposite phases cannot
    // erase audio that is present in one or both channels.
    if left != right {
        for (band, right) in bands
            .iter_mut()
            .zip(analyze::<MECHANICAL_FRAMES>(&right, rate, 1)?)
        {
            *band = band.max(right);
        }
    }
    Some(VisualizerFrame::from_bands(bands, seq))
}

fn enabled() -> bool {
    EFFECTS_ENABLED.load(Ordering::Acquire) || FLUID_ENABLED.load(Ordering::Acquire)
}

/// Reading a published snapshot never contends with frequency analysis. This
/// lock only covers a small Copy, and the audio writer never waits for it.
pub(crate) fn latest() -> VisualizerFrame {
    *PUBLISHED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Called from the audio render path after the limiter. The lock is strictly
/// try-lock: a busy visualizer frame drops the sample instead of blocking audio.
pub(crate) fn capture(samples: &[f32], sample_rate: u32) {
    if !enabled() || samples.len() < 16 || sample_rate == 0 {
        return;
    }
    let Ok(mut state) = state().try_lock() else {
        return;
    };
    if state
        .last_capture
        .is_some_and(|last| last.elapsed() < CAPTURE_INTERVAL)
    {
        return;
    }
    state.last_capture = Some(Instant::now());

    let Some(targets) = analyze::<ANALYSIS_FRAMES>(samples, sample_rate, 2) else {
        return;
    };
    for (band, target) in state.bands.iter_mut().zip(targets) {
        let smoothing = if target > *band { 0.58 } else { 0.16 };
        *band += (target - *band) * smoothing;
    }
    if let Ok(mut frame) = PUBLISHED.try_lock() {
        state.sequence = state.sequence.wrapping_add(1);
        *frame = VisualizerFrame::from_bands(state.bands, state.sequence);
    }
}

fn analyze<const N: usize>(
    samples: &[f32],
    sample_rate: u32,
    channels: usize,
) -> Option<[f32; VISUALIZER_BANDS]> {
    if channels == 0 || sample_rate == 0 {
        return None;
    }
    let frames = (samples.len() / channels).min(N);
    if frames < 8 {
        return None;
    }
    let start = samples.len() / channels - frames;
    let mut windowed = [0.0; N];
    for (index, value) in windowed[..frames].iter_mut().enumerate() {
        let sample_index = (start + index) * channels;
        let mid = if channels == 1 {
            samples[sample_index]
        } else {
            (samples[sample_index] + samples[sample_index + 1]) * 0.5
        };
        let hann = 0.5 - 0.5 * (2.0 * PI * index as f32 / (frames - 1) as f32).cos();
        *value = if mid.is_finite() { mid * hann } else { 0.0 };
    }
    let nyquist = sample_rate as f32 * 0.5;
    let max_frequency = nyquist.min(20_000.0).max(80.0);
    let min_frequency = 24.0_f32.min(max_frequency * 0.5).max(12.0);
    let log_span = (max_frequency / min_frequency).ln();

    let mut bands = [0.0; VISUALIZER_BANDS];
    for (bin, band) in bands.iter_mut().enumerate() {
        let t = if VISUALIZER_BANDS <= 1 {
            0.0
        } else {
            bin as f32 / (VISUALIZER_BANDS - 1) as f32
        };
        let frequency = min_frequency * (log_span * t).exp();
        let omega = 2.0 * PI * frequency / sample_rate as f32;
        let coefficient = 2.0 * omega.cos();
        let mut q1 = 0.0_f32;
        let mut q2 = 0.0_f32;
        for &sample in &windowed[..frames] {
            let q0 = sample + coefficient * q1 - q2;
            q2 = q1;
            q1 = q0;
        }
        let power = (q1 * q1 + q2 * q2 - coefficient * q1 * q2).max(1.0e-20);
        let magnitude = power.sqrt() / (frames as f32 * 0.5);
        let db = 20.0 * magnitude.log10();
        *band = ((db - DB_FLOOR) / -DB_FLOOR).clamp(0.0, 1.0);
    }
    Some(bands)
}

/// Inspect a local source without touching the playback decoder, sound card,
/// transport clock, or the live analyzer's smoothing history.
pub(crate) fn preview_at(path: &std::path::Path, position: Duration) -> Option<VisualizerFrame> {
    if !path.is_file() {
        return None;
    }
    let mut decoder = super::decoder::DecoderStream::open(path).ok()?;
    decoder.seek_for_visualizer(position).ok()?;
    let mut samples = Vec::new();
    let (rate, channels) = decoder.next_chunk_into(&mut samples).ok()??;
    let bands = analyze::<ANALYSIS_FRAMES>(&samples, rate, usize::from(channels))?;
    Some(VisualizerFrame::from_bands(bands, 0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visualizer_disabled_by_default_and_never_blocks() {
        assert!(!enabled());
        capture(&[0.0; 64], 48_000);
    }

    #[test]
    fn visualizer_frame_starts_silent() {
        let frame = latest();
        assert!(frame.low <= 1.0 && frame.mid <= 1.0 && frame.high <= 1.0);
    }
    #[test]
    fn published_snapshot_survives_analysis_contention() {
        let _analysis_busy = state().lock().unwrap();
        let steady = VisualizerFrame::from_bands([0.35; VISUALIZER_BANDS], 17);
        let saved = std::mem::replace(&mut *PUBLISHED.lock().unwrap(), steady);
        let observed = latest();
        *PUBLISHED.lock().unwrap() = saved;
        assert_eq!(observed.sequence, 17);
        assert_eq!(observed.bands, steady.bands);
    }

    #[test]
    fn seek_analysis_moves_between_different_frequencies() {
        fn tone(hz: f32) -> [f32; ANALYSIS_FRAMES] {
            std::array::from_fn(|i| (i as f32 * hz * 2.0 * PI / 48_000.0).sin() * 0.25)
        }
        let low = VisualizerFrame::from_bands(
            analyze::<ANALYSIS_FRAMES>(&tone(180.0), 48_000, 1).unwrap(),
            0,
        );
        let high = VisualizerFrame::from_bands(
            analyze::<ANALYSIS_FRAMES>(&tone(4_000.0), 48_000, 1).unwrap(),
            0,
        );
        let peak = |frame: &VisualizerFrame| {
            frame
                .bands
                .iter()
                .enumerate()
                .max_by(|a, b| a.1.total_cmp(b.1))
                .unwrap()
                .0
        };
        assert!(peak(&low) + 12 < peak(&high));
        let silence = analyze::<ANALYSIS_FRAMES>(&[0.0; ANALYSIS_FRAMES], 48_000, 1).unwrap();
        assert!(silence.iter().all(|&band| band == 0.0));
    }
}
