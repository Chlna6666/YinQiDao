use std::{
    f32::consts::PI,
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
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

impl Default for VisualizerFrame {
    fn default() -> Self {
        Self {
            bands: [0.0; VISUALIZER_BANDS],
            low: 0.0,
            mid: 0.0,
            high: 0.0,
            sequence: 0,
        }
    }
}

struct VisualizerState {
    bands: [f32; VISUALIZER_BANDS],
    sequence: u64,
    last_capture: Option<Instant>,
}

static EFFECTS_ENABLED: AtomicBool = AtomicBool::new(false);
static FLUID_ENABLED: AtomicBool = AtomicBool::new(false);
static SEQUENCE: AtomicU64 = AtomicU64::new(0);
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

fn enabled() -> bool {
    EFFECTS_ENABLED.load(Ordering::Acquire) || FLUID_ENABLED.load(Ordering::Acquire)
}

pub(crate) fn latest() -> VisualizerFrame {
    let sequence = SEQUENCE.load(Ordering::Acquire);
    let Ok(state) = state().try_lock() else {
        return VisualizerFrame {
            sequence,
            ..Default::default()
        };
    };
    let (low_start, low_end) = (0, 5);
    let (mid_start, mid_end) = (7, 17);
    let (high_start, high_end) = (18, VISUALIZER_BANDS);
    let average = |bands: &[f32; VISUALIZER_BANDS], start: usize, end: usize| {
        bands[start..end].iter().sum::<f32>() / (end - start).max(1) as f32
    };
    VisualizerFrame {
        bands: state.bands,
        low: average(&state.bands, low_start, low_end),
        mid: average(&state.bands, mid_start, mid_end),
        high: average(&state.bands, high_start, high_end),
        sequence: state.sequence,
    }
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

    let frames = (samples.len() / 2).min(ANALYSIS_FRAMES);
    if frames < 8 {
        return;
    }
    let start = samples.len() / 2 - frames;
    let nyquist = sample_rate as f32 * 0.5;
    let max_frequency = nyquist.min(20_000.0).max(80.0);
    let min_frequency = 24.0_f32.min(max_frequency * 0.5).max(12.0);
    let log_span = (max_frequency / min_frequency).ln();

    for (bin, band) in state.bands.iter_mut().enumerate() {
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
        for index in 0..frames {
            let sample_index = (start + index) * 2;
            let mid = (samples[sample_index] + samples[sample_index + 1]) * 0.5;
            let window = 0.5
                - 0.5 * (2.0 * PI * index as f32 / (frames.saturating_sub(1).max(1)) as f32).cos();
            let q0 = mid * window + coefficient * q1 - q2;
            q2 = q1;
            q1 = q0;
        }
        let power = (q1 * q1 + q2 * q2 - coefficient * q1 * q2).max(1.0e-20);
        let magnitude = power.sqrt() / (frames as f32 * 0.5);
        let db = 20.0 * magnitude.log10();
        let target = ((db - DB_FLOOR) / -DB_FLOOR).clamp(0.0, 1.0);
        let attack = target > *band;
        let smoothing = if attack { 0.58 } else { 0.16 };
        *band += (target - *band) * smoothing;
    }
    state.sequence = state.sequence.wrapping_add(1);
    SEQUENCE.store(state.sequence, Ordering::Release);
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
}
