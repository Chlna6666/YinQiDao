use std::f32::consts::PI;

#[path = "spatial_environment.rs"]
mod spatial_environment;
pub(crate) use spatial_environment::spatial_environment_settings;

#[path = "stereo_virtual_bed.rs"]
mod stereo_virtual_bed;

use crate::model::{SpatialMotionMode, SpatialSettings, VirtualBedMode};
use stereo_virtual_bed::StereoVirtualBed;
use yinqidao_audio_spatial::{
    COMMON_CAUSAL_DELAY_SAMPLES, ChannelLayout, EngineConfig, EnvironmentSettings,
    MAX_DEBUG_SOURCES, SourceActivity, SourcePose, SpatialDebugSnapshot, SpatialEngine,
    SpeakerBedGeometry, SpeakerLayout, Trajectory, TrajectoryKind, Vec3,
};

const MIN_TRAJECTORY_RADIUS_METERS: f32 = 0.45;
const TRAJECTORY_RADIUS_RANGE_METERS: f32 = 0.55;
const STATIC_VIRTUAL_FRONT_ELEVATION_DEGREES: f32 = 8.0;
const STATIC_VIRTUAL_SURROUND_ELEVATION_DEGREES: f32 = -22.0;
const STATIC_VIRTUAL_REAR_ELEVATION_DEGREES: f32 = -32.0;
const STATIC_VIRTUAL_TOP_ELEVATION_DEGREES: f32 = 14.0;
const MIN_STEREO_DISTANCE_METERS: f32 = 0.72;
const STEREO_DISTANCE_RANGE_METERS: f32 = 2.00;
const MAX_TRAJECTORY_SEGMENT_DEGREES: f32 = 1.0;
const MAX_VIRTUAL_BED_CHANNELS: usize = 12;
const TONAL_INFRA_HZ: f32 = 24.0;
const TONAL_SUB_HZ: f32 = 105.0;
const TONAL_PUNCH_HZ: f32 = 240.0;
const TONAL_AIR_HZ: f32 = 5_600.0;
const TONAL_CONTROL_SMOOTH_SECONDS: f32 = 0.015;
const MAX_SUB_FOUNDATION_DB: f32 = 3.5;
const MAX_BASS_PUNCH_DB: f32 = 2.0;
const MAX_AIR_PRESENCE_DB: f32 = 1.5;

#[derive(Clone, Copy, Debug, PartialEq)]
struct TrajectorySignature {
    kind: TrajectoryKind,
    speed_hz: f32,
    radius_meters: f32,
    clockwise: bool,
}

impl TrajectorySignature {
    fn from_settings(settings: &SpatialSettings) -> Option<Self> {
        if !settings.enabled || settings.motion_intensity <= 0.001 {
            return None;
        }
        let kind = match settings.motion_mode {
            SpatialMotionMode::Static => return None,
            SpatialMotionMode::Orbit8d => TrajectoryKind::FigureEight,
            SpatialMotionMode::Orbit360 => TrajectoryKind::Orbit360,
            SpatialMotionMode::Pendulum => TrajectoryKind::Pendulum,
            SpatialMotionMode::FrontBack => TrajectoryKind::FrontBack,
            SpatialMotionMode::Planetary => TrajectoryKind::Planetary,
            SpatialMotionMode::NearEar => TrajectoryKind::NearEar,
            SpatialMotionMode::Helix => TrajectoryKind::Helix,
        };
        let speed_hz = if settings.motion_speed_hz.is_finite() {
            settings.motion_speed_hz.clamp(0.005, 2.0)
        } else {
            0.10
        };
        Some(Self {
            kind,
            speed_hz,
            radius_meters: MIN_TRAJECTORY_RADIUS_METERS
                + settings.motion_radius.clamp(0.0, 1.0) * TRAJECTORY_RADIUS_RANGE_METERS,
            clockwise: settings.clockwise,
        })
    }
}

/// Apply the user-facing trajectory to a native authored speaker bed. The spatial crate owns the
/// sample clock once configured, so 5.1/7.1/.2/.4 beds and stereo-derived virtual beds use the same
/// spherical scene-motion semantics without a second UI-clock oscillator.
pub(crate) fn apply_scene_motion_settings(engine: &mut SpatialEngine, settings: &SpatialSettings) {
    if let Some(signature) = TrajectorySignature::from_settings(settings) {
        engine.set_scene_motion(
            Some(signature.kind),
            signature.speed_hz,
            signature.radius_meters,
            settings.motion_intensity.clamp(0.0, 1.0),
            signature.clockwise,
        );
    } else {
        engine.set_scene_motion(None, 0.10, 1.0, 0.0, true);
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct FieldSignature {
    crossfeed: f32,
    distance: f32,
    depth: f32,
    immersive_3d: f32,
}

impl FieldSignature {
    fn from_settings(settings: &SpatialSettings) -> Self {
        Self {
            crossfeed: settings.crossfeed,
            distance: settings.distance,
            depth: settings.depth,
            immersive_3d: settings.immersive_3d,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct StereoField {
    distance_meters: f32,
    spread: f32,
}

impl StereoField {
    fn from_settings(settings: &SpatialSettings) -> Self {
        let depth = settings.depth.clamp(0.0, 1.0);
        let immersive = settings.immersive_3d.clamp(0.0, 1.0);
        let distance_meters = MIN_STEREO_DISTANCE_METERS
            + settings.distance.clamp(0.0, 1.0) * STEREO_DISTANCE_RANGE_METERS
            + depth * 0.24;
        // `spread` intentionally stays conservative. Large spread values weaken the directional
        // pinna cue, which made the previous strong presets paradoxically sound less localized.
        let spread =
            (0.035 + immersive * 0.14 + settings.crossfeed.clamp(0.0, 1.0) * 0.07).clamp(0.0, 0.25);
        Self {
            distance_meters,
            spread,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct EnvironmentSignature {
    settings: EnvironmentSettings,
}

impl EnvironmentSignature {
    fn from_settings(settings: &SpatialSettings) -> Self {
        Self {
            settings: spatial_environment_settings(settings),
        }
    }

    fn settings(self) -> EnvironmentSettings {
        self.settings
    }
}

/// Static stereo-derived beds use a different vertical calibration from moving Scene Motion.
///
/// Dynamic trajectories already supply signed elevation to the whole bed, so adding another fixed
/// tilt there would double-count height and distort a rigid 8D/360/Helix scene. Static virtual beds
/// instead place synthesized surround/rear support below the horizon while lifting top roles above
/// their standard +45° geometry. The centre channel remains at 0° in the spatial crate. These are
/// virtual-source positions only; they do not redefine 5.1.4/7.1.4 as having floor speakers.
#[inline]
fn static_virtual_bed_geometry(settings: &SpatialSettings, dynamic: bool) -> SpeakerBedGeometry {
    if dynamic || !settings.enabled {
        return SpeakerBedGeometry::IDENTITY;
    }
    let immersive = settings.immersive_3d.clamp(0.0, 1.0);
    let depth = settings.depth.clamp(0.0, 1.0);
    let vertical = (immersive * 0.82 + depth * 0.18).clamp(0.0, 1.0);
    if vertical <= 1.0e-5 {
        return SpeakerBedGeometry::IDENTITY;
    }
    SpeakerBedGeometry {
        front_elevation_offset_degrees: STATIC_VIRTUAL_FRONT_ELEVATION_DEGREES * vertical,
        surround_elevation_offset_degrees: STATIC_VIRTUAL_SURROUND_ELEVATION_DEGREES * vertical,
        rear_elevation_offset_degrees: STATIC_VIRTUAL_REAR_ELEVATION_DEGREES * vertical,
        top_elevation_offset_degrees: STATIC_VIRTUAL_TOP_ELEVATION_DEGREES * vertical,
    }
}

/// Low-frequency foundation and dry-air anchor applied only while stereo programme is being mixed
/// with the binaural wet field. This is not a synthetic LFE channel: the original stereo programme
/// supplies the energy and the virtual speaker bed keeps its LFE slot silent. The anchor compensates
/// for bass/air loss caused by dense HRTF + room mixing while preserving a stable sub-bass centre.
#[derive(Clone, Copy, Debug, Default)]
struct StereoTonalTarget {
    sub_gain: f32,
    punch_gain: f32,
    air_gain: f32,
    sub_mono_blend: f32,
}

impl StereoTonalTarget {
    fn from_settings(settings: &SpatialSettings, wet_mix: f32) -> Self {
        let immersive = settings.immersive_3d.clamp(0.0, 1.0);
        let depth = settings.depth.clamp(0.0, 1.0);
        let width = settings.width.clamp(0.0, 1.0);
        let room = settings.room_size.clamp(0.0, 1.0);
        let distance = settings.distance.clamp(0.0, 1.0);
        let mix = settings.mix.clamp(0.0, 1.0);
        let bass_amount = (immersive * 0.58 + depth * 0.22 + mix * 0.20).clamp(0.0, 1.0);
        let air_amount = (0.08 + width * 0.18 + immersive * 0.34 + depth * 0.10 + room * 0.12
            - distance * 0.12)
            .clamp(0.0, 1.0);
        let wet_weight = wet_mix.clamp(0.0, 1.0).sqrt();
        Self {
            sub_gain: (db_to_linear(MAX_SUB_FOUNDATION_DB * bass_amount) - 1.0) * wet_weight,
            punch_gain: (db_to_linear(MAX_BASS_PUNCH_DB * bass_amount) - 1.0) * wet_weight,
            air_gain: (db_to_linear(MAX_AIR_PRESENCE_DB * air_amount) - 1.0) * wet_weight,
            sub_mono_blend: (bass_amount * 0.58).clamp(0.0, 0.58),
        }
    }
}

#[derive(Clone, Debug)]
struct StereoTonalAnchor {
    infra_left: f32,
    infra_right: f32,
    sub_left: f32,
    sub_right: f32,
    punch_left: f32,
    punch_right: f32,
    air_low_left: f32,
    air_low_right: f32,
    infra_alpha: f32,
    sub_alpha: f32,
    punch_alpha: f32,
    air_alpha: f32,
    control_alpha: f32,
    sub_gain: f32,
    punch_gain: f32,
    air_gain: f32,
    sub_mono_blend: f32,
}

impl StereoTonalAnchor {
    fn new(sample_rate: u32) -> Self {
        let sample_rate = sample_rate.max(1) as f32;
        Self {
            infra_left: 0.0,
            infra_right: 0.0,
            sub_left: 0.0,
            sub_right: 0.0,
            punch_left: 0.0,
            punch_right: 0.0,
            air_low_left: 0.0,
            air_low_right: 0.0,
            infra_alpha: one_pole_alpha(sample_rate, TONAL_INFRA_HZ),
            sub_alpha: one_pole_alpha(sample_rate, TONAL_SUB_HZ),
            punch_alpha: one_pole_alpha(sample_rate, TONAL_PUNCH_HZ),
            air_alpha: one_pole_alpha(sample_rate, TONAL_AIR_HZ),
            control_alpha: 1.0
                - (-1.0 / (sample_rate * TONAL_CONTROL_SMOOTH_SECONDS).max(1.0)).exp(),
            sub_gain: 0.0,
            punch_gain: 0.0,
            air_gain: 0.0,
            sub_mono_blend: 0.0,
        }
    }

    fn reset(&mut self) {
        self.infra_left = 0.0;
        self.infra_right = 0.0;
        self.sub_left = 0.0;
        self.sub_right = 0.0;
        self.punch_left = 0.0;
        self.punch_right = 0.0;
        self.air_low_left = 0.0;
        self.air_low_right = 0.0;
        self.sub_gain = 0.0;
        self.punch_gain = 0.0;
        self.air_gain = 0.0;
        self.sub_mono_blend = 0.0;
    }

    #[inline]
    fn mix_pair(
        &mut self,
        dry_left: f32,
        dry_right: f32,
        wet_left: f32,
        wet_right: f32,
        dry_mix: f32,
        wet_mix: f32,
        target: StereoTonalTarget,
    ) -> (f32, f32) {
        self.sub_gain += self.control_alpha * (target.sub_gain - self.sub_gain);
        self.punch_gain += self.control_alpha * (target.punch_gain - self.punch_gain);
        self.air_gain += self.control_alpha * (target.air_gain - self.air_gain);
        self.sub_mono_blend += self.control_alpha * (target.sub_mono_blend - self.sub_mono_blend);

        self.infra_left += self.infra_alpha * (dry_left - self.infra_left);
        self.infra_right += self.infra_alpha * (dry_right - self.infra_right);
        self.sub_left += self.sub_alpha * (dry_left - self.sub_left);
        self.sub_right += self.sub_alpha * (dry_right - self.sub_right);
        self.punch_left += self.punch_alpha * (dry_left - self.punch_left);
        self.punch_right += self.punch_alpha * (dry_right - self.punch_right);
        self.air_low_left += self.air_alpha * (dry_left - self.air_low_left);
        self.air_low_right += self.air_alpha * (dry_right - self.air_low_right);

        // 24..105 Hz forms the deep foundation. Only this band is gently pulled toward mono to
        // stabilize headphone impact and prevent phasey stereo sub-bass from collapsing after HRTF
        // mixing. 105..240 Hz punch stays fully stereo so kick/bass attack keeps authored width.
        let sub_left = self.sub_left - self.infra_left;
        let sub_right = self.sub_right - self.infra_right;
        let mono_sub = (sub_left + sub_right) * 0.5;
        let sub_left = sub_left + (mono_sub - sub_left) * self.sub_mono_blend;
        let sub_right = sub_right + (mono_sub - sub_right) * self.sub_mono_blend;
        let punch_left = self.punch_left - self.sub_left;
        let punch_right = self.punch_right - self.sub_right;
        let air_left = dry_left - self.air_low_left;
        let air_right = dry_right - self.air_low_right;

        let mixed_left = dry_left * dry_mix + wet_left * wet_mix;
        let mixed_right = dry_right * dry_mix + wet_right * wet_mix;
        (
            mixed_left
                + sub_left * self.sub_gain
                + punch_left * self.punch_gain
                + air_left * self.air_gain,
            mixed_right
                + sub_right * self.sub_gain
                + punch_right * self.punch_gain
                + air_right * self.air_gain,
        )
    }
}

#[derive(Clone, Debug)]
struct Decorrelator {
    buffer: Vec<f32>,
    cursor: usize,
    feedback: f32,
}

impl Decorrelator {
    fn new(sample_rate: u32, delay_seconds: f32, feedback: f32) -> Self {
        let capacity = ((sample_rate.max(1) as f32 * delay_seconds).round() as usize + 2).max(8);
        Self {
            buffer: vec![0.0; capacity],
            cursor: 0,
            feedback: feedback.clamp(-0.95, 0.95),
        }
    }

    fn reset(&mut self) {
        self.buffer.fill(0.0);
        self.cursor = 0;
    }

    /// First-order allpass: flat magnitude, frequency-dependent phase. Two different allpass
    /// lengths decorrelate the mono/centre component without adding an audible Haas echo.
    #[inline]
    fn process(&mut self, input: f32) -> f32 {
        let delayed = self.buffer[self.cursor];
        let output = delayed - self.feedback * input;
        self.buffer[self.cursor] = input + self.feedback * output;
        self.cursor += 1;
        if self.cursor == self.buffer.len() {
            self.cursor = 0;
        }
        output
    }
}

/// Restores the envelopment the binaural wet path loses when symmetric sources are summed.
/// Side energy is expanded from the authored difference, and a decorrelated high-mid ambience is
/// synthesized from the centre so mono/centre-heavy programme still fills the sphere.
#[derive(Clone, Debug)]
struct StereoEnvelopment {
    allpass_a: Decorrelator,
    allpass_b: Decorrelator,
    highpass_state: f32,
    highpass_alpha: f32,
    control_alpha: f32,
    side_boost: f32,
    ambience_gain: f32,
}

impl StereoEnvelopment {
    fn new(sample_rate: u32) -> Self {
        let sample_rate = sample_rate.max(1);
        let sample_rate_f32 = sample_rate as f32;
        Self {
            allpass_a: Decorrelator::new(sample_rate, 0.0071, 0.58),
            allpass_b: Decorrelator::new(sample_rate, 0.0113, -0.62),
            highpass_state: 0.0,
            highpass_alpha: one_pole_alpha(sample_rate_f32, 260.0),
            control_alpha: 1.0 - (-1.0 / (sample_rate_f32 * 0.015).max(1.0)).exp(),
            side_boost: 0.0,
            ambience_gain: 0.0,
        }
    }

    fn reset(&mut self) {
        self.allpass_a.reset();
        self.allpass_b.reset();
        self.highpass_state = 0.0;
        self.side_boost = 0.0;
        self.ambience_gain = 0.0;
    }

    #[inline]
    fn enhance(
        &mut self,
        dry_left: f32,
        dry_right: f32,
        wet_left: f32,
        wet_right: f32,
        settings: &SpatialSettings,
        wet_mix: f32,
    ) -> (f32, f32) {
        let width = settings.width.clamp(0.0, 1.0);
        let depth = settings.depth.clamp(0.0, 1.0);
        let immersive = settings.immersive_3d.clamp(0.0, 1.0);
        let room = settings.room_size.clamp(0.0, 1.0);
        let wet_mix = wet_mix.clamp(0.0, 1.0);

        // Side restoration is deliberately stronger than a plain M/S widen: the binaural path
        // loses several dB of difference when L/R sources are summed at the ears.
        // Static M/S restoration gives spaciousness, but during scene motion it becomes a
        // stationary image that masks the moving wet field. Fade the authored/diffuse side as
        // motion intensity rises so the rotating HRTF scene stays dominant.
        let motion = if settings.motion_mode == SpatialMotionMode::Static {
            0.0
        } else {
            settings.motion_intensity.clamp(0.0, 1.0)
        };
        let static_side_scale = 1.0 - motion * 0.65;
        let target_side =
            (wet_mix * (1.0 + width * 0.55 + immersive * 0.45 + depth * 0.15) * static_side_scale)
                .clamp(0.0, 1.65);
        let target_ambience = (wet_mix
            * (0.06 + width * 0.18 + immersive * 0.34 + depth * 0.14 + room * 0.16)
            * static_side_scale)
            .clamp(0.0, 0.52);
        self.side_boost += self.control_alpha * (target_side - self.side_boost);
        self.ambience_gain += self.control_alpha * (target_ambience - self.ambience_gain);

        let mid = (dry_left + dry_right) * 0.5;
        self.highpass_state += self.highpass_alpha * (mid - self.highpass_state);
        let high_mid = mid - self.highpass_state;
        let decor_left = self.allpass_a.process(high_mid);
        let decor_right = self.allpass_b.process(high_mid);
        let authored_side = (dry_left - dry_right) * 0.5 * self.side_boost;
        // Inject the diffuse field as pure side. Summing two differently phased copies into L and R
        // also adds a common mid term, which comb-filters the direct sound at 2–8 kHz. Taking the
        // difference keeps the mid magnitude untouched and survives mono fold-down.
        let diffuse_side = (decor_left - decor_right) * 0.5 * self.ambience_gain;

        (
            wet_left + authored_side + diffuse_side,
            wet_right - authored_side - diffuse_side,
        )
    }
}

/// Delays the dry programme by the spatial engine's fixed causal latency so the dry/wet sum is
/// phase-aligned. Without this, the two-sample wet delay turns into a 180 degree phase inversion
/// at 12 kHz and a broad 2–5 kHz comb once dry and wet are mixed.
#[derive(Clone, Debug)]
struct DryAligner {
    left: Vec<f32>,
    right: Vec<f32>,
    cursor: usize,
}

impl DryAligner {
    fn new() -> Self {
        Self {
            left: vec![0.0; COMMON_CAUSAL_DELAY_SAMPLES.max(1)],
            right: vec![0.0; COMMON_CAUSAL_DELAY_SAMPLES.max(1)],
            cursor: 0,
        }
    }

    fn reset(&mut self) {
        self.left.fill(0.0);
        self.right.fill(0.0);
        self.cursor = 0;
    }

    #[inline]
    fn align(&mut self, left: f32, right: f32) -> (f32, f32) {
        let delayed = (self.left[self.cursor], self.right[self.cursor]);
        self.left[self.cursor] = left;
        self.right[self.cursor] = right;
        self.cursor += 1;
        if self.cursor == self.left.len() {
            self.cursor = 0;
        }
        delayed
    }
}

#[derive(Clone, Debug)]
pub(crate) struct StereoSpatializer {
    sample_rate: u32,
    block_frames: usize,
    engine: SpatialEngine,
    trajectory: Option<Trajectory>,
    trajectory_signature: Option<TrajectorySignature>,
    field_signature: Option<FieldSignature>,
    field: StereoField,
    environment_signature: Option<EnvironmentSignature>,
    virtual_bed: StereoVirtualBed,
    virtual_bed_layout: Option<ChannelLayout>,
    virtual_bed_scratch: Vec<f32>,
    wet_scratch: Vec<f32>,
    mid_scratch: Vec<f32>,
    tonal_anchor: StereoTonalAnchor,
    envelopment: StereoEnvelopment,
    dry_alignment: DryAligner,
}

impl StereoSpatializer {
    pub(crate) fn new(sample_rate: u32) -> Option<Self> {
        let sample_rate = sample_rate.max(1);
        let mut config = EngineConfig::new(sample_rate);
        config.environment.mix = 0.0;
        let block_frames = config.block_frames;
        Some(Self {
            sample_rate,
            block_frames,
            engine: SpatialEngine::new(config).ok()?,
            trajectory: None,
            trajectory_signature: None,
            field_signature: None,
            field: StereoField {
                distance_meters: 1.0,
                spread: 0.1,
            },
            environment_signature: None,
            virtual_bed: StereoVirtualBed::new(sample_rate),
            virtual_bed_layout: None,
            virtual_bed_scratch: vec![0.0; block_frames.saturating_mul(MAX_VIRTUAL_BED_CHANNELS)],
            wet_scratch: vec![0.0; block_frames.saturating_mul(2)],
            mid_scratch: vec![0.0; block_frames.saturating_mul(2)],
            tonal_anchor: StereoTonalAnchor::new(sample_rate),
            envelopment: StereoEnvelopment::new(sample_rate),
            dry_alignment: DryAligner::new(),
        })
    }

    pub(crate) fn reset(&mut self) {
        self.engine.reset();
        self.virtual_bed.reset();
        self.tonal_anchor.reset();
        self.envelopment.reset();
        self.dry_alignment.reset();
        if let Some(trajectory) = self.trajectory.as_mut() {
            trajectory.reset();
        }
    }

    pub(crate) fn set_debug_enabled(&mut self, enabled: bool) {
        self.engine.set_debug_enabled(enabled);
    }

    pub(crate) fn debug_snapshot(&self) -> Option<SpatialDebugSnapshot> {
        self.engine.debug_snapshot()
    }

    pub(crate) fn debug_source_activity(&self) -> Option<[SourceActivity; MAX_DEBUG_SOURCES]> {
        self.engine.debug_source_activity()
    }

    pub(crate) fn process_in_place(
        &mut self,
        samples: &mut [f32],
        settings: &SpatialSettings,
    ) -> bool {
        if !settings.enabled || samples.is_empty() {
            self.tonal_anchor.reset();
            self.envelopment.reset();
            self.dry_alignment.reset();
            return true;
        }
        if samples.len() % 2 != 0 {
            return false;
        }

        self.ensure_field(settings);
        self.ensure_environment(settings);
        let trajectory_signature = TrajectorySignature::from_settings(settings);
        let dynamic = trajectory_signature.is_some();
        let virtual_layout = virtual_bed_layout(settings, dynamic);
        let virtual_geometry = static_virtual_bed_geometry(settings, dynamic);
        let wet_mix = stereo_wet_mix(settings, dynamic);
        if wet_mix <= 1.0e-5 {
            self.tonal_anchor.reset();
            self.envelopment.reset();
            self.dry_alignment.reset();
            return true;
        }
        let tonal_target = StereoTonalTarget::from_settings(settings, wet_mix);

        if self.virtual_bed_layout != virtual_layout {
            self.virtual_bed.reset();
            self.engine.reset();
            self.virtual_bed_layout = virtual_layout;
        }

        if let Some(layout) = virtual_layout {
            // The native engine owns motion for a speaker bed. Clear the direct-path trajectory
            // so there is exactly one sample clock and exactly one spatialization pass.
            self.ensure_trajectory(None);
            apply_scene_motion_settings(&mut self.engine, settings);
            return self.process_virtual_bed(
                samples,
                settings,
                layout,
                virtual_geometry,
                wet_mix,
                tonal_target,
            );
        }

        self.engine.set_scene_motion(None, 0.10, 1.0, 0.0, true);
        self.ensure_trajectory(trajectory_signature);
        let segment_frames =
            trajectory_segment_frames(self.sample_rate, self.block_frames, trajectory_signature);
        let pair_field = self.field;
        let dry_mix = 1.0 - wet_mix;
        let trim = spatial_output_trim(wet_mix);
        let total_frames = samples.len() / 2;
        let mut frame_offset = 0usize;

        while frame_offset < total_frames {
            let frames = (total_frames - frame_offset).min(segment_frames);
            let sample_start = frame_offset * 2;
            let (center_start, center_end) = if let Some(trajectory) = self.trajectory.as_mut() {
                trajectory.next_segment(frames)
            } else {
                let center = SourcePose::new(Vec3::new(0.0, 0.0, pair_field.distance_meters));
                (center, center)
            };
            // A correlated L/R pair rendered through two HRTFs and summed at each ear creates a
            // deep mid-high comb (measured -6..-12 dB around 2–5 kHz) and a narrower image. Render
            // the centre image once, then restore the authored difference as a phase-flat M/S
            // side field. This keeps the spatial colour while preserving programme timbre.
            for frame in 0..frames {
                let index = sample_start + frame * 2;
                let mid = (samples[index] + samples[index + 1]) * 0.25;
                self.mid_scratch[frame * 2] = mid;
                self.mid_scratch[frame * 2 + 1] = mid;
            }
            let left_pose = SourcePose {
                spread: pair_field.spread,
                ..center_start
            };
            let left_end = SourcePose {
                spread: pair_field.spread,
                ..center_end
            };
            let rendered = self.engine.render_interleaved_stereo_pair(
                &self.mid_scratch[..frames * 2],
                left_pose,
                left_end,
                left_pose,
                left_end,
                &mut self.wet_scratch[..frames * 2],
            );
            if rendered.is_err() {
                return false;
            }
            for frame in 0..frames {
                let output_index = sample_start + frame * 2;
                let wet_index = frame * 2;
                let dry_left = samples[output_index];
                let dry_right = samples[output_index + 1];
                let (dry_left, dry_right) = self.dry_alignment.align(dry_left, dry_right);
                let (left, right) = self.tonal_anchor.mix_pair(
                    dry_left,
                    dry_right,
                    self.wet_scratch[wet_index],
                    self.wet_scratch[wet_index + 1],
                    dry_mix,
                    wet_mix,
                    tonal_target,
                );
                let (left, right) = self
                    .envelopment
                    .enhance(dry_left, dry_right, left, right, settings, wet_mix);
                samples[output_index] = left * trim;
                samples[output_index + 1] = right * trim;
            }
            frame_offset += frames;
        }
        true
    }

    fn process_virtual_bed(
        &mut self,
        samples: &mut [f32],
        settings: &SpatialSettings,
        layout: ChannelLayout,
        geometry: SpeakerBedGeometry,
        wet_mix: f32,
        tonal_target: StereoTonalTarget,
    ) -> bool {
        let channels = SpeakerLayout::for_layout(layout).channels();
        if channels <= 2 || channels > MAX_VIRTUAL_BED_CHANNELS {
            return false;
        }
        let dry_mix = 1.0 - wet_mix;
        let trim = spatial_output_trim(wet_mix);
        let total_frames = samples.len() / 2;
        let mut frame_offset = 0usize;

        while frame_offset < total_frames {
            let frames = (total_frames - frame_offset).min(self.block_frames);
            let sample_start = frame_offset * 2;
            let sample_end = sample_start + frames * 2;
            let virtual_samples = frames * channels;
            if self
                .virtual_bed
                .render(
                    &samples[sample_start..sample_end],
                    layout,
                    &mut self.virtual_bed_scratch[..virtual_samples],
                )
                .is_none()
            {
                return false;
            }
            if self
                .engine
                .render_interleaved_virtual_bed_with_geometry(
                    &self.virtual_bed_scratch[..virtual_samples],
                    layout,
                    geometry,
                    &mut self.wet_scratch[..frames * 2],
                )
                .is_err()
            {
                return false;
            }
            for frame in 0..frames {
                let output_index = sample_start + frame * 2;
                let wet_index = frame * 2;
                let dry_left = samples[output_index];
                let dry_right = samples[output_index + 1];
                let (dry_left, dry_right) = self.dry_alignment.align(dry_left, dry_right);
                let (left, right) = self.tonal_anchor.mix_pair(
                    dry_left,
                    dry_right,
                    self.wet_scratch[wet_index],
                    self.wet_scratch[wet_index + 1],
                    dry_mix,
                    wet_mix,
                    tonal_target,
                );
                let (left, right) = self
                    .envelopment
                    .enhance(dry_left, dry_right, left, right, settings, wet_mix);
                samples[output_index] = left * trim;
                samples[output_index + 1] = right * trim;
            }
            frame_offset += frames;
        }
        true
    }

    fn ensure_field(&mut self, settings: &SpatialSettings) {
        let signature = FieldSignature::from_settings(settings);
        if self.field_signature == Some(signature) {
            return;
        }
        self.field = StereoField::from_settings(settings);
        self.field_signature = Some(signature);
    }

    fn ensure_environment(&mut self, settings: &SpatialSettings) {
        let signature = EnvironmentSignature::from_settings(settings);
        if self.environment_signature == Some(signature) {
            return;
        }
        self.engine.set_environment(signature.settings());
        self.environment_signature = Some(signature);
    }

    fn ensure_trajectory(&mut self, signature: Option<TrajectorySignature>) {
        if signature == self.trajectory_signature {
            return;
        }
        self.engine.reset();
        self.trajectory = signature.map(|signature| {
            let mut trajectory = Trajectory::new(
                signature.kind,
                self.sample_rate,
                signature.speed_hz,
                signature.radius_meters,
                0.0,
            );
            trajectory.set_clockwise(signature.clockwise);
            trajectory
        });
        self.trajectory_signature = signature;
    }

    #[cfg(test)]
    pub(crate) fn sample_clock(&self) -> Option<u64> {
        self.engine
            .scene_motion_sample_clock()
            .or_else(|| self.trajectory.as_ref().map(Trajectory::sample_clock))
    }

    #[cfg(test)]
    fn active_virtual_layout(&self) -> Option<ChannelLayout> {
        self.virtual_bed_layout
    }
}

#[inline]
fn virtual_bed_layout(settings: &SpatialSettings, dynamic: bool) -> Option<ChannelLayout> {
    if !settings.enabled {
        return None;
    }

    match settings.virtual_bed {
        VirtualBedMode::Off => None,
        VirtualBedMode::Surround5_1 => Some(ChannelLayout::Surround5_1),
        VirtualBedMode::Surround7_1 => Some(ChannelLayout::Surround7_1),
        VirtualBedMode::Surround5_1_2 => Some(ChannelLayout::Surround5_1_2),
        VirtualBedMode::Surround5_1_4 => Some(ChannelLayout::Surround5_1_4),
        VirtualBedMode::Surround7_1_2 => Some(ChannelLayout::Surround7_1_2),
        VirtualBedMode::Surround7_1_4 => Some(ChannelLayout::Surround7_1_4),
        VirtualBedMode::Auto => {
            let immersive = settings.immersive_3d.clamp(0.0, 1.0);
            let depth = settings.depth.clamp(0.0, 1.0);
            let width = settings.width.clamp(0.0, 1.0);

            if dynamic || immersive >= 0.64 {
                Some(ChannelLayout::Surround7_1_4)
            } else if immersive >= 0.52 || depth >= 0.50 {
                Some(ChannelLayout::Surround5_1_4)
            } else if immersive >= 0.36 {
                Some(ChannelLayout::Surround7_1_2)
            } else if width >= 0.78 && depth >= 0.18 {
                Some(ChannelLayout::Surround7_1)
            } else {
                None
            }
        }
    }
}

#[inline]
fn stereo_wet_mix(settings: &SpatialSettings, dynamic: bool) -> f32 {
    let mix = settings.mix.clamp(0.0, 1.0);
    if !dynamic {
        return mix;
    }
    // A moving scene must not leave a large stationary dry image behind: that anchors the sound at
    // the front and makes 8D/360 read as a subtle effect. Raise the wet floor as motion intensity
    // rises, while keeping a small dry anchor for punch and centre stability.
    let motion = settings.motion_intensity.clamp(0.0, 1.0);
    mix + (1.0 - mix) * motion * 0.75
}

/// The wet path adds binaurally correlated energy plus tonal foundation on top of the dry
/// programme. At a 0.6 wet mix a full-scale master can peak around +2 dB and make the downstream
/// safety limiter audibly compress transients. Trim proportionally to wet mix so spatial playback
/// keeps the same perceived loudness as direct playback without flattening dynamics.
#[inline]
fn spatial_output_trim(wet_mix: f32) -> f32 {
    1.0 - 0.22 * wet_mix.clamp(0.0, 1.0)
}

#[inline]
fn trajectory_segment_frames(
    sample_rate: u32,
    block_frames: usize,
    signature: Option<TrajectorySignature>,
) -> usize {
    let block_frames = block_frames.max(1);
    let Some(signature) = signature else {
        return block_frames;
    };
    let speed_hz = if signature.speed_hz.is_finite() {
        signature.speed_hz.abs().clamp(0.005, 2.0)
    } else {
        0.10
    };
    let frames_for_limit = (sample_rate.max(1) as f32 * MAX_TRAJECTORY_SEGMENT_DEGREES
        / (speed_hz * 360.0))
        .floor()
        .max(1.0) as usize;
    block_frames.min(frames_for_limit.max(1))
}

#[inline]
fn one_pole_alpha(sample_rate: f32, cutoff_hz: f32) -> f32 {
    1.0 - (-2.0 * PI * cutoff_hz.min(sample_rate * 0.45) / sample_rate.max(1.0)).exp()
}

#[inline]
fn db_to_linear(db: f32) -> f32 {
    10.0_f32.powf(db / 20.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::dsp::SpatialPreset;

    #[test]
    fn orbit8d_maps_to_audio_clock_figure_eight() {
        let settings = SpatialPreset::Orbit8d.settings();
        let signature = TrajectorySignature::from_settings(&settings).expect("dynamic");
        assert_eq!(signature.kind, TrajectoryKind::FigureEight);
    }

    #[test]
    fn helix_sphere_maps_to_audio_clock_helix() {
        let settings = SpatialPreset::HelixSphere.settings();
        let signature = TrajectorySignature::from_settings(&settings).expect("dynamic");
        assert_eq!(signature.kind, TrajectoryKind::Helix);
        assert!(signature.radius_meters > MIN_TRAJECTORY_RADIUS_METERS);
    }

    #[test]
    fn front_back_preset_maps_to_audio_clock_front_back() {
        let settings = SpatialPreset::FrontBack.settings();
        let signature = TrajectorySignature::from_settings(&settings).expect("dynamic");
        assert_eq!(signature.kind, TrajectoryKind::FrontBack);
        assert!(signature.radius_meters > MIN_TRAJECTORY_RADIUS_METERS);
    }

    #[test]
    fn dynamic_mix_prioritizes_the_moving_wet_field() {
        let settings = SpatialPreset::Orbit8d.settings();
        let wet = stereo_wet_mix(&settings, true);
        let expected = settings.mix + (1.0 - settings.mix) * settings.motion_intensity * 0.75;
        assert!((wet - expected).abs() < 1.0e-6);
        assert!(
            wet > settings.mix,
            "motion must not leave a dominant static image"
        );
        assert!(
            wet < 1.0,
            "keep a small dry anchor for punch and centre stability"
        );
    }

    #[test]
    fn wide_stereo_promotes_to_virtual_seven_one_bed() {
        let settings = SpatialPreset::Wide.settings();
        assert_eq!(
            virtual_bed_layout(&settings, false),
            Some(ChannelLayout::Surround7_1)
        );
    }

    #[test]
    fn cinema_and_immersive_promote_to_height_beds() {
        assert_eq!(
            virtual_bed_layout(&SpatialPreset::Cinema.settings(), false),
            Some(ChannelLayout::Surround5_1_4)
        );
        assert_eq!(
            virtual_bed_layout(&SpatialPreset::Immersive3d.settings(), false),
            Some(ChannelLayout::Surround7_1_4)
        );
    }

    #[test]
    fn every_dynamic_stereo_mode_uses_full_virtual_seven_one_four() {
        for preset in [
            SpatialPreset::Orbit8d,
            SpatialPreset::Orbit360,
            SpatialPreset::Pendulum,
            SpatialPreset::FrontBack,
            SpatialPreset::Planetary,
            SpatialPreset::NearEar,
            SpatialPreset::HelixSphere,
        ] {
            let settings = preset.settings();
            assert_eq!(
                virtual_bed_layout(&settings, true),
                Some(ChannelLayout::Surround7_1_4)
            );
        }
    }

    #[test]
    fn hifi_direct_disables_virtual_bed_and_synthetic_spatial_processing() {
        let settings = SpatialPreset::Hifi.settings();
        assert!(!settings.enabled);
        assert_eq!(settings.virtual_bed, VirtualBedMode::Off);
        assert_eq!(settings.motion_mode, SpatialMotionMode::Static);
        assert_eq!(settings.mix, 0.0);
        assert_eq!(virtual_bed_layout(&settings, false), None);
    }

    #[test]
    fn virtual_bed_off_keeps_dynamic_stereo_on_two_source_trajectory() {
        let mut settings = SpatialPreset::Orbit8d.settings();
        settings.virtual_bed = VirtualBedMode::Off;
        assert_eq!(virtual_bed_layout(&settings, true), None);

        let mut spatializer = StereoSpatializer::new(48_000).expect("engine");
        let mut samples = vec![0.25_f32; 128 * 2];
        assert!(spatializer.process_in_place(&mut samples, &settings));
        assert_eq!(spatializer.active_virtual_layout(), None);
        assert_eq!(spatializer.sample_clock(), Some(128));
    }

    #[test]
    fn explicit_virtual_bed_modes_preserve_ambiguous_layout_semantics() {
        let mut settings = SpatialPreset::Studio.settings();
        settings.virtual_bed = VirtualBedMode::Surround5_1_2;
        assert_eq!(
            virtual_bed_layout(&settings, false),
            Some(ChannelLayout::Surround5_1_2)
        );
        settings.virtual_bed = VirtualBedMode::Surround7_1_2;
        assert_eq!(
            virtual_bed_layout(&settings, false),
            Some(ChannelLayout::Surround7_1_2)
        );
    }

    #[test]
    fn every_explicit_virtual_bed_mode_maps_without_channel_count_guessing() {
        let modes = [
            (VirtualBedMode::Surround5_1, ChannelLayout::Surround5_1),
            (VirtualBedMode::Surround7_1, ChannelLayout::Surround7_1),
            (VirtualBedMode::Surround5_1_2, ChannelLayout::Surround5_1_2),
            (VirtualBedMode::Surround5_1_4, ChannelLayout::Surround5_1_4),
            (VirtualBedMode::Surround7_1_2, ChannelLayout::Surround7_1_2),
            (VirtualBedMode::Surround7_1_4, ChannelLayout::Surround7_1_4),
        ];
        for (mode, layout) in modes {
            let mut settings = SpatialPreset::Studio.settings();
            settings.virtual_bed = mode;
            assert_eq!(virtual_bed_layout(&settings, false), Some(layout));
        }
    }

    #[test]
    fn static_virtual_bed_uses_both_hemispheres_without_redefining_dynamic_scene_motion() {
        let static_geometry =
            static_virtual_bed_geometry(&SpatialPreset::Immersive3d.settings(), false);
        assert!(static_geometry.front_elevation_offset_degrees > 5.0);
        assert!(static_geometry.surround_elevation_offset_degrees < -15.0);
        assert!(static_geometry.rear_elevation_offset_degrees < -22.0);
        assert!(static_geometry.top_elevation_offset_degrees > 10.0);

        for preset in [
            SpatialPreset::Orbit8d,
            SpatialPreset::Orbit360,
            SpatialPreset::HelixSphere,
        ] {
            assert_eq!(
                static_virtual_bed_geometry(&preset.settings(), true),
                SpeakerBedGeometry::IDENTITY
            );
        }
    }

    #[test]
    fn static_immersive_virtual_bed_publishes_upper_and_lower_source_geometry() {
        let settings = SpatialPreset::Immersive3d.settings();
        let mut spatializer = StereoSpatializer::new(48_000).expect("engine");
        spatializer.set_debug_enabled(true);
        let mut samples = vec![0.12_f32; 64 * 2];
        assert!(spatializer.process_in_place(&mut samples, &settings));
        let snapshot = spatializer.debug_snapshot().expect("debug snapshot");
        assert_eq!(snapshot.layout, Some(ChannelLayout::Surround7_1_4));
        assert!(snapshot.sources[4].position.y < -0.35);
        assert!(snapshot.sources[6].position.y < -0.25);
        assert!(snapshot.sources[8].position.y > 0.75);
        assert!(snapshot.sources[10].position.y > 0.75);
        assert!(snapshot.sources[2].position.y.abs() < 1.0e-5);
        assert_eq!(
            snapshot.sources[3].kind,
            yinqidao_audio_spatial::SpatialDebugSourceKind::Lfe
        );
        assert_eq!(snapshot.sources[3].position, Vec3::FORWARD);
    }

    #[test]
    fn tonal_anchor_scales_from_studio_to_immersive() {
        let studio = StereoTonalTarget::from_settings(&SpatialPreset::Studio.settings(), 0.5);
        let immersive =
            StereoTonalTarget::from_settings(&SpatialPreset::Immersive3d.settings(), 0.64);
        assert!(immersive.sub_gain > studio.sub_gain * 2.0);
        assert!(immersive.punch_gain > studio.punch_gain * 2.0);
        assert!(immersive.air_gain > studio.air_gain);
        assert!(immersive.sub_mono_blend > studio.sub_mono_blend);
    }

    #[test]
    fn tonal_anchor_keeps_processing_finite_under_full_impact() {
        let mut settings = SpatialPreset::Immersive3d.settings();
        settings.width = 1.0;
        settings.depth = 1.0;
        settings.mix = 1.0;
        settings.immersive_3d = 1.0;
        let target = StereoTonalTarget::from_settings(&settings, 1.0);
        let mut anchor = StereoTonalAnchor::new(48_000);
        let mut phase = 0.0_f32;
        for _ in 0..4_800 {
            let dry = (phase * 2.0 * PI).sin() * 0.2;
            phase += 55.0 / 48_000.0;
            let (left, right) = anchor.mix_pair(dry, dry, 0.0, 0.0, 0.25, 0.75, target);
            assert!(left.is_finite());
            assert!(right.is_finite());
        }
        assert!(anchor.sub_gain > 0.4);
        assert!(anchor.punch_gain > 0.15);
    }

    #[test]
    fn high_speed_motion_is_segmented_to_about_one_degree() {
        let signature = TrajectorySignature {
            kind: TrajectoryKind::Orbit360,
            speed_hz: 2.0,
            radius_meters: 1.0,
            clockwise: true,
        };
        let frames = trajectory_segment_frames(44_100, 64, Some(signature));
        let degrees = frames as f32 * signature.speed_hz * 360.0 / 44_100.0;
        assert!(frames < 64);
        assert!(degrees <= MAX_TRAJECTORY_SEGMENT_DEGREES + 1.0e-5);
    }

    #[test]
    fn normal_motion_keeps_default_block_size() {
        let signature = TrajectorySignature {
            kind: TrajectoryKind::Orbit360,
            speed_hz: 0.5,
            radius_meters: 1.0,
            clockwise: true,
        };
        assert_eq!(trajectory_segment_frames(48_000, 64, Some(signature)), 64);
    }

    #[test]
    fn processing_advances_and_reset_rewinds_scene_clock() {
        let settings = SpatialPreset::Orbit360.settings();
        let mut spatializer = StereoSpatializer::new(48_000).expect("engine");
        let mut samples = vec![0.25_f32; 128 * 2];
        assert!(spatializer.process_in_place(&mut samples, &settings));
        assert_eq!(
            spatializer.active_virtual_layout(),
            Some(ChannelLayout::Surround7_1_4)
        );
        assert_eq!(spatializer.sample_clock(), Some(128));
        spatializer.reset();
        assert_eq!(spatializer.sample_clock(), Some(0));
    }

    #[test]
    fn helix_virtual_bed_uses_native_scene_motion_clock() {
        let settings = SpatialPreset::HelixSphere.settings();
        let mut spatializer = StereoSpatializer::new(48_000).expect("engine");
        let mut samples = vec![0.20_f32; 128 * 2];
        assert!(spatializer.process_in_place(&mut samples, &settings));
        assert_eq!(
            spatializer.active_virtual_layout(),
            Some(ChannelLayout::Surround7_1_4)
        );
        assert_eq!(spatializer.sample_clock(), Some(128));
        assert!(samples.iter().all(|sample| sample.is_finite()));
    }

    #[test]
    fn static_immersive_uses_virtual_seven_one_four_without_motion_clock() {
        let settings = SpatialPreset::Immersive3d.settings();
        let mut spatializer = StereoSpatializer::new(48_000).expect("engine");
        let mut samples = vec![0.20_f32; 128 * 2];
        assert!(spatializer.process_in_place(&mut samples, &settings));
        assert_eq!(
            spatializer.active_virtual_layout(),
            Some(ChannelLayout::Surround7_1_4)
        );
        assert_eq!(spatializer.sample_clock(), None);
        assert!(samples.iter().all(|sample| sample.is_finite()));
    }

    #[test]
    fn debug_snapshot_tracks_virtual_bed_sources() {
        let settings = SpatialPreset::Orbit360.settings();
        let mut spatializer = StereoSpatializer::new(48_000).expect("engine");
        spatializer.set_debug_enabled(true);
        let mut samples = vec![0.10_f32; 64 * 2];
        assert!(spatializer.process_in_place(&mut samples, &settings));
        let snapshot = spatializer.debug_snapshot().expect("debug snapshot");
        let activity = spatializer
            .debug_source_activity()
            .expect("debug source activity");
        assert_eq!(snapshot.layout, Some(ChannelLayout::Surround7_1_4));
        assert_eq!(snapshot.source_count, 12);
        assert_eq!(snapshot.rendered_frames, 64);
        // DC input has no side component, so the side-only front pair is silent and all mono
        // energy is anchored in the single centre speaker instead of a combing symmetric pair.
        assert_eq!(activity[0].peak, 0.0);
        let expected_center = 0.10
            * stereo_virtual_bed::VIRTUAL_BED_HEADROOM
            * stereo_virtual_bed::CENTER_FULL_GAIN
            * (0.62 / 0.42);
        assert!((activity[2].peak - expected_center).abs() < 2.0e-3);
        assert_eq!(activity[3].peak, 0.0);
    }

    #[test]
    fn wet_and_virtual_workspaces_are_fixed_at_construction() {
        let settings = SpatialPreset::Orbit360.settings();
        let mut spatializer = StereoSpatializer::new(48_000).expect("engine");
        let wet_ptr = spatializer.wet_scratch.as_ptr();
        let wet_capacity = spatializer.wet_scratch.capacity();
        let virtual_ptr = spatializer.virtual_bed_scratch.as_ptr();
        let virtual_capacity = spatializer.virtual_bed_scratch.capacity();
        let mut samples = vec![0.1_f32; 1024 * 2];
        assert!(spatializer.process_in_place(&mut samples, &settings));
        assert_eq!(spatializer.wet_scratch.as_ptr(), wet_ptr);
        assert_eq!(spatializer.wet_scratch.capacity(), wet_capacity);
        assert_eq!(spatializer.virtual_bed_scratch.as_ptr(), virtual_ptr);
        assert_eq!(spatializer.virtual_bed_scratch.capacity(), virtual_capacity);
    }

    fn test_rms(samples: &[f32]) -> f32 {
        (samples.iter().map(|sample| sample * sample).sum::<f32>() / samples.len().max(1) as f32)
            .sqrt()
    }

    fn test_peak(samples: &[f32]) -> f32 {
        samples
            .iter()
            .fold(0.0_f32, |peak, sample| peak.max(sample.abs()))
    }

    fn test_side_rms(samples: &[f32]) -> f32 {
        (samples
            .chunks_exact(2)
            .map(|frame| ((frame[0] - frame[1]) * 0.5).powi(2))
            .sum::<f32>()
            / (samples.len() / 2).max(1) as f32)
            .sqrt()
    }

    fn test_mid_rms(samples: &[f32]) -> f32 {
        (samples
            .chunks_exact(2)
            .map(|frame| ((frame[0] + frame[1]) * 0.5).powi(2))
            .sum::<f32>()
            / (samples.len() / 2).max(1) as f32)
            .sqrt()
    }

    fn test_correlation(samples: &[f32]) -> f32 {
        let mut left = 0.0;
        let mut right = 0.0;
        let mut cross = 0.0;
        for frame in samples.chunks_exact(2) {
            left += frame[0] * frame[0];
            right += frame[1] * frame[1];
            cross += frame[0] * frame[1];
        }
        if left <= 1.0e-12 || right <= 1.0e-12 {
            return 0.0;
        }
        (cross / (left * right).sqrt()).clamp(-1.0, 1.0)
    }

    fn sine_input(freq: f32, mono: bool, frames: usize) -> Vec<f32> {
        let mut input = Vec::with_capacity(frames * 2);
        for frame in 0..frames {
            let phase = frame as f32 * 2.0 * PI * freq / 48_000.0;
            let left = phase.sin() * 0.2;
            input.push(left);
            input.push(if mono {
                left
            } else {
                (phase + 0.8).sin() * 0.2
            });
        }
        input
    }

    fn multitone_input(mono: bool) -> Vec<f32> {
        const FREQS: [f32; 12] = [
            55.0, 110.0, 220.0, 330.0, 440.0, 660.0, 880.0, 1_320.0, 2_640.0, 5_280.0, 8_000.0,
            11_000.0,
        ];
        let frames = 48_000 * 2;
        let mut input = Vec::with_capacity(frames * 2);
        for frame in 0..frames {
            let t = frame as f32 / 48_000.0;
            let mut left = 0.0;
            let mut right = 0.0;
            for (index, freq) in FREQS.iter().copied().enumerate() {
                let weight = 0.32 / (1.0 + index as f32 * 0.18);
                let phase = 2.0 * PI * freq * t;
                let pan = ((index as f32 * 0.7).sin() * 0.55).clamp(-0.55, 0.55);
                left += phase.sin() * weight * (1.0 - pan.max(0.0));
                right += phase.sin() * weight * (1.0 + pan.min(0.0));
            }
            let left = left.clamp(-1.0, 1.0);
            input.push(left);
            input.push(if mono { left } else { right.clamp(-1.0, 1.0) });
        }
        input
    }

    fn process_preset(
        input: &[f32],
        preset: SpatialPreset,
        virtual_bed: VirtualBedMode,
    ) -> Vec<f32> {
        let mut settings = preset.settings();
        settings.virtual_bed = virtual_bed;
        let mut samples = input.to_vec();
        let mut spatializer = StereoSpatializer::new(48_000).expect("engine");
        assert!(spatializer.process_in_place(&mut samples, &settings));
        samples
    }

    #[test]
    fn dry_alignment_matches_the_engine_causal_delay() {
        assert!(COMMON_CAUSAL_DELAY_SAMPLES >= 1);
        let mut aligner = DryAligner::new();
        let mut output = Vec::new();
        for index in 0..(COMMON_CAUSAL_DELAY_SAMPLES + 2) {
            let input = if index == 0 { 1.0 } else { 0.0 };
            output.push(aligner.align(input, input));
        }
        assert!(
            output[..COMMON_CAUSAL_DELAY_SAMPLES]
                .iter()
                .all(|&(left, right)| left == 0.0 && right == 0.0)
        );
        assert_eq!(
            output[COMMON_CAUSAL_DELAY_SAMPLES],
            (1.0, 1.0),
            "dry must arrive exactly when the wet path's fixed causal delay releases it"
        );
    }

    #[test]
    fn static_binaural_paths_preserve_full_band_energy_without_dry_wet_comb() {
        for mono in [true, false] {
            for bed in [VirtualBedMode::Off, VirtualBedMode::Auto] {
                let mut ratios = Vec::new();
                for freq in [
                    60.0, 120.0, 250.0, 500.0, 1_000.0, 2_000.0, 5_000.0, 8_000.0, 12_000.0,
                ] {
                    let input = sine_input(freq, mono, 24_000);
                    let output = process_preset(&input, SpatialPreset::ConcertHall, bed);
                    let ratio = test_rms(&output) / test_rms(&input);
                    assert!(
                        (0.72..=1.22).contains(&ratio),
                        "{bed:?} mono={mono} {freq} Hz level ratio {ratio:.3} indicates dry/wet cancellation"
                    );
                    ratios.push(ratio);
                }
                let max = ratios.iter().copied().fold(0.0_f32, f32::max);
                let min = ratios.iter().copied().fold(f32::INFINITY, f32::min);
                assert!(
                    max / min < 1.45,
                    "{bed:?} mono={mono} full-band tilt {:.2} dB is too large",
                    20.0 * (max / min).log10()
                );
            }
        }
    }

    #[test]
    fn spacious_presets_add_side_energy_without_shifting_the_mid() {
        for mono in [true, false] {
            let input = multitone_input(mono);
            let studio = process_preset(&input, SpatialPreset::Studio, VirtualBedMode::Off);
            let studio_side = test_side_rms(&studio);
            for bed in [VirtualBedMode::Off, VirtualBedMode::Auto] {
                let concert = process_preset(&input, SpatialPreset::ConcertHall, bed);
                let concert_side = test_side_rms(&concert);
                if mono {
                    assert!(
                        concert_side > studio_side * 2.0,
                        "{bed:?} hall side {concert_side:.4} must clearly exceed studio {studio_side:.4}"
                    );
                    assert!(
                        test_correlation(&concert) < 0.96,
                        "{bed:?} mono hall correlation {:.3} is still too close to mono",
                        test_correlation(&concert)
                    );
                } else {
                    assert!(
                        concert_side > test_side_rms(&input) * 1.2,
                        "{bed:?} hall side {concert_side:.4} did not widen the authored image"
                    );
                    assert!(test_correlation(&concert) < 0.87);
                }
                let mid_ratio = test_mid_rms(&concert) / test_mid_rms(&input);
                assert!(
                    (0.80..=1.08).contains(&mid_ratio),
                    "{bed:?} mono={mono} mid ratio {mid_ratio:.3} means width processing changed the centre"
                );
            }
        }
    }

    #[test]
    fn spatial_output_keeps_master_limiter_headroom() {
        for mono in [true, false] {
            let input = multitone_input(mono);
            let input_rms = test_rms(&input);
            for preset in [
                SpatialPreset::Wide,
                SpatialPreset::ConcertHall,
                SpatialPreset::LiveConcert,
                SpatialPreset::Immersive3d,
                SpatialPreset::Orbit8d,
                SpatialPreset::Orbit360,
            ] {
                for bed in [VirtualBedMode::Off, VirtualBedMode::Auto] {
                    let output = process_preset(&input, preset, bed);
                    let level_ratio = test_rms(&output) / input_rms;
                    assert!(
                        (0.80..=1.20).contains(&level_ratio),
                        "{preset:?} {bed:?} mono={mono} level {level_ratio:.3}"
                    );
                    let peak = test_peak(&output);
                    assert!(
                        peak <= 1.25,
                        "{preset:?} {bed:?} mono={mono} peak {peak:.3} drives the limiter"
                    );
                    let overs = output.iter().filter(|sample| sample.abs() > 1.0).count();
                    let overs = overs as f32 / output.len() as f32;
                    assert!(
                        overs <= 0.02,
                        "{preset:?} {bed:?} mono={mono} overs {overs:.3}"
                    );
                    assert!(output.iter().all(|sample| sample.is_finite()));
                }
            }
        }
    }

    #[test]
    fn roomy_presets_add_a_longer_tail_than_studio() {
        let decay = |preset: SpatialPreset, bed: VirtualBedMode| {
            let mut samples = vec![0.0_f32; 48_000 * 2];
            samples[0] = 0.5;
            samples[1] = 0.5;
            let mut settings = preset.settings();
            settings.virtual_bed = bed;
            let mut spatializer = StereoSpatializer::new(48_000).expect("engine");
            assert!(spatializer.process_in_place(&mut samples, &settings));
            let early_tail = test_rms(&samples[4_848 * 2..14_448 * 2]);
            let late_tail = test_rms(&samples[14_448 * 2..38_448 * 2]);
            (early_tail, late_tail)
        };
        for bed in [VirtualBedMode::Off, VirtualBedMode::Auto] {
            let studio = decay(SpatialPreset::Studio, bed);
            let concert = decay(SpatialPreset::ConcertHall, bed);
            let immersive = decay(SpatialPreset::Immersive3d, bed);
            assert!(
                concert.0 > studio.0 * 8.0 + 1.0e-7,
                "{bed:?} 100-300 ms concert tail {:.6} vs studio {:.6}",
                concert.0,
                studio.0
            );
            assert!(concert.1 > studio.1 * 4.0 + 1.0e-7);
            assert!(immersive.0 > studio.0 * 8.0 + 1.0e-7);
            assert!(
                concert.0 < 0.004,
                "{bed:?} late field must stay below the direct anchor"
            );
        }
    }

    #[test]
    fn orbit_motion_moves_the_lateral_balance() {
        let input = sine_input(3_000.0, true, 48_000 * 8);
        for preset in [SpatialPreset::Orbit8d, SpatialPreset::Orbit360] {
            for bed in [VirtualBedMode::Off, VirtualBedMode::Auto] {
                let output = process_preset(&input, preset, bed);
                let mut ratios = Vec::new();
                for window in 0..16 {
                    let start = window * 48_000 / 2 * 2;
                    let end = start + 48_000 / 2 * 2;
                    let left = test_rms(
                        &output[start..end]
                            .iter()
                            .copied()
                            .step_by(2)
                            .collect::<Vec<_>>(),
                    );
                    let right = test_rms(
                        &output[start + 1..end]
                            .iter()
                            .copied()
                            .step_by(2)
                            .collect::<Vec<_>>(),
                    );
                    ratios.push(left / (right + 1.0e-9));
                }
                let max = ratios.iter().copied().fold(0.0_f32, f32::max);
                let min = ratios.iter().copied().fold(f32::INFINITY, f32::min);
                assert!(
                    max > min * 1.8,
                    "{preset:?} {bed:?} orbit only changes lateral balance by {:.2} dB",
                    20.0 * (max / min).log10()
                );
            }
        }
    }

    #[test]
    fn rear_and_lower_sources_keep_high_frequency_energy() {
        let frames = 24_000usize;
        let mut engine = SpatialEngine::new({
            let mut config = EngineConfig::new(48_000);
            config.environment =
                spatial_environment_settings(&SpatialPreset::ConcertHall.settings());
            config
        })
        .expect("engine");
        let front = pose_for_test(0.0, 0.0);
        let down = pose_for_test(0.0, -45.0);
        let rear = pose_for_test(180.0, 0.0);
        for freq in [8_000.0, 12_000.0] {
            let mut front_energy = 0.0;
            let mut down_energy = 0.0;
            let mut rear_energy = 0.0;
            for (pose, energy) in [
                (front, &mut front_energy),
                (down, &mut down_energy),
                (rear, &mut rear_energy),
            ] {
                let input = sine_input(freq, true, frames);
                let mut output = vec![0.0_f32; frames * 2];
                engine
                    .render_interleaved_stereo_pair(&input, pose, pose, pose, pose, &mut output)
                    .expect("render");
                *energy = test_rms(&output[4_800 * 2..]);
            }
            assert!(
                down_energy > front_energy * 0.68,
                "{freq} Hz lower source is too dark: {:.3} vs front {:.3}",
                down_energy / front_energy,
                1.0
            );
            assert!(
                rear_energy > front_energy * 0.68,
                "{freq} Hz rear source is too dark: {:.3} vs front {:.3}",
                rear_energy / front_energy,
                1.0
            );
        }
    }

    fn pose_for_test(azimuth_degrees: f32, elevation_degrees: f32) -> SourcePose {
        let azimuth = azimuth_degrees.to_radians();
        let elevation = elevation_degrees.to_radians();
        SourcePose::new(Vec3::new(
            1.1 * elevation.cos() * azimuth.sin(),
            1.1 * elevation.sin(),
            1.1 * elevation.cos() * azimuth.cos(),
        ))
    }

    #[test]
    fn spatial_stage_adds_no_algorithmic_lookahead() {
        let mut settings = SpatialPreset::Studio.settings();
        settings.virtual_bed = VirtualBedMode::Off;
        let mut samples = vec![0.0_f32; 64 * 2];
        samples[0] = 0.5;
        samples[1] = 0.5;
        let mut spatializer = StereoSpatializer::new(48_000).expect("engine");
        assert!(spatializer.process_in_place(&mut samples, &settings));
        let first = samples
            .chunks_exact(2)
            .position(|frame| frame[0].abs() > 1.0e-6 || frame[1].abs() > 1.0e-6)
            .expect("impulse response");
        assert!(
            first <= COMMON_CAUSAL_DELAY_SAMPLES.max(1),
            "spatial stage introduced {first} frames of lookahead"
        );
    }

    #[test]
    fn spatial_stage_stays_well_under_realtime() {
        for preset in [SpatialPreset::ConcertHall, SpatialPreset::Orbit360] {
            let seconds = 5;
            let frames = 48_000 * seconds;
            let mut input = Vec::with_capacity(frames * 2);
            for frame in 0..frames {
                let t = frame as f32 / 48_000.0;
                input.push((2.0 * PI * 440.0 * t).sin() * 0.1);
                input.push((2.0 * PI * 660.0 * t).sin() * 0.1);
            }
            let settings = preset.settings();
            let mut spatializer = StereoSpatializer::new(48_000).expect("engine");
            let start = std::time::Instant::now();
            assert!(spatializer.process_in_place(&mut input, &settings));
            let elapsed = start.elapsed().as_secs_f64();
            assert!(
                elapsed < 0.60,
                "{preset:?} spatial stage took {elapsed:.3}s for {seconds}s of audio"
            );
        }
    }

    #[test]
    fn auto_virtual_bed_matches_direct_binaural_loudness() {
        let input = multitone_input(true);
        for preset in [
            SpatialPreset::ConcertHall,
            SpatialPreset::LiveConcert,
            SpatialPreset::Immersive3d,
        ] {
            let off = test_rms(&process_preset(&input, preset, VirtualBedMode::Off));
            let auto = test_rms(&process_preset(&input, preset, VirtualBedMode::Auto));
            let ratio = auto / off;
            assert!(
                (0.90..=1.15).contains(&ratio),
                "{preset:?} virtual bed changes loudness by {:.2} dB",
                20.0 * ratio.log10()
            );
        }
    }
}
