use std::{
    any::Any,
    fmt,
    ops::{Deref, DerefMut},
    path::PathBuf,
    sync::{Arc, OnceLock},
};

use serde::{Deserialize, Serialize};

pub type TrackId = i64;

/// Opaque lifetime guard attached to a Track without teaching the player about plugin/cache types.
///
/// The contained value is never inspected by the audio path. Its only responsibility is to stay
/// alive across Track clones (engine registry, snapshots and preload requests) and be dropped when
/// the final Track handle disappears. Do not attach values whose Drop implementation is intended to
/// run from a realtime callback; Track ownership changes happen on control/decoder/UI paths.
#[derive(Clone)]
struct TrackPlaybackBacking {
    _inner: Arc<dyn Any + Send + Sync>,
}

impl fmt::Debug for TrackPlaybackBacking {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TrackPlaybackBacking")
            .finish_non_exhaustive()
    }
}

/// Cheap-to-clone handle to immutable-by-default track metadata.
///
/// Playback snapshots, preload requests, engine registration, enrichment tasks and UI projections
/// frequently retain the same logical track concurrently. Keeping the payload behind `Arc` makes
/// those clones O(1); rare metadata edits use `DerefMut`/`Arc::make_mut` for copy-on-write updates.
/// An optional opaque backing guard follows the handle across clones without leaking plugin/cache
/// implementation types into the audio model.
#[derive(Clone, Debug)]
pub struct Track {
    data: Arc<TrackData>,
    playback_backing: Option<TrackPlaybackBacking>,
}

#[derive(Clone, Debug)]
pub struct TrackData {
    pub id: TrackId,
    pub path: PathBuf,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub year: Option<i32>,
    pub genre: Option<String>,
    pub duration_ms: u64,
    pub codec: String,
    pub sample_rate: u32,
    pub channels: u16,
    pub artwork_key: Option<String>,
}

impl Track {
    pub fn new(data: TrackData) -> Self {
        Self {
            data: Arc::new(data),
            playback_backing: None,
        }
    }

    /// Attach an opaque non-realtime resource lifetime to this track. The player never downcasts or
    /// invokes the value; clones merely retain its Arc. Plugin streaming uses this to pin a Host
    /// cache lease for as long as any decoder/preloader/snapshot Track handle can still reference the
    /// materialized file.
    pub(crate) fn with_playback_backing<T>(mut self, backing: T) -> Self
    where
        T: Any + Send + Sync,
    {
        self.playback_backing = Some(TrackPlaybackBacking {
            _inner: Arc::new(backing),
        });
        self
    }

    /// Clone only immutable metadata, deliberately dropping any playback
    /// backing/lease. UI caches use this so displaying a remote track cannot
    /// pin a progressive session or finalized cache bucket indefinitely.
    pub(crate) fn without_playback_backing(&self) -> Self {
        Self {
            data: self.data.clone(),
            playback_backing: None,
        }
    }

    #[inline]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.data, &other.data)
    }

    #[cfg(test)]
    fn has_playback_backing(&self) -> bool {
        self.playback_backing.is_some()
    }
}

impl Deref for Track {
    type Target = TrackData;

    fn deref(&self) -> &Self::Target {
        self.data.as_ref()
    }
}

impl DerefMut for Track {
    fn deref_mut(&mut self) -> &mut Self::Target {
        Arc::make_mut(&mut self.data)
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum PlaybackState {
    #[default]
    Stopped,
    Loading,
    Playing,
    Paused,
    #[allow(dead_code)]
    Buffering,
    Error,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub enum RepeatMode {
    #[default]
    Off,
    All,
    One,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default)]
pub struct EqSettings {
    pub enabled: bool,
    pub preamp_db: f32,
    pub bands_db: [f32; 10],
}

impl Default for EqSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            preamp_db: 0.0,
            bands_db: [0.0; 10],
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SpatialMotionMode {
    #[default]
    Static,
    Orbit8d,
    Orbit360,
    Pendulum,
    FrontBack,
    Planetary,
    NearEar,
    Helix,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum VirtualBedMode {
    Off,
    #[default]
    Auto,
    Surround5_1,
    Surround7_1,
    Surround5_1_2,
    Surround5_1_4,
    Surround7_1_2,
    Surround7_1_4,
}

/// User-confirmed speaker layout for a decoded multichannel stream whose codec/container exposes
/// no reliable speaker metadata. This is deliberately independent from `VirtualBedMode`: declaring
/// what an existing N-channel source means is not the same operation as synthesizing a speaker bed
/// from mono/stereo programme.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceLayoutOverride {
    #[default]
    None,
    Surround5_1,
    Surround7_1,
    Surround5_1_2,
    Surround5_1_4,
    Surround7_1_2,
    Surround7_1_4,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default)]
pub struct SpatialSettings {
    pub enabled: bool,
    /// Mid/side stereo width. 0 keeps the image narrow, 1 enables the maximum safe widening.
    pub width: f32,
    /// Early-reflection/decorrelation depth.
    pub depth: f32,
    /// Perceptual listener distance. Also drives high-frequency air absorption.
    pub distance: f32,
    /// Wet/dry amount of the spatial processor.
    pub mix: f32,
    /// Controlled inter-channel feed for headphone compatibility and center stability.
    pub crossfeed: f32,
    /// Early-room reflection size/amount.
    pub room_size: f32,
    /// Static externalization/envelopment amount independent from trajectory motion.
    pub immersive_3d: f32,
    /// Internal virtual speaker bed synthesized from mono/stereo programme only.
    pub virtual_bed: VirtualBedMode,
    /// Explicit speaker semantics for metadata-less/discrete multichannel PCM. Reliable
    /// codec/container metadata always wins; the selected layout is accepted only when its exact
    /// speaker count matches the decoded PCM channel count.
    pub source_layout_override: SourceLayoutOverride,
    /// Dynamic source trajectory used by moving spherical scenes, including lower-hemisphere Helix.
    pub motion_mode: SpatialMotionMode,
    /// Orbit cycles per second. Normal UI range is roughly 0.02..0.30 Hz.
    pub motion_speed_hz: f32,
    /// Normalized virtual orbit radius around the listener.
    pub motion_radius: f32,
    /// How strongly the moving virtual source is mixed into the processed signal.
    pub motion_intensity: f32,
    /// Reverse the orbital direction without changing the preset geometry.
    pub clockwise: bool,
}

impl Default for SpatialSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            width: 0.5,
            depth: 0.35,
            distance: 0.2,
            mix: 0.5,
            crossfeed: 0.08,
            room_size: 0.15,
            immersive_3d: 0.10,
            virtual_bed: VirtualBedMode::Auto,
            source_layout_override: SourceLayoutOverride::None,
            motion_mode: SpatialMotionMode::Static,
            motion_speed_hz: 0.08,
            motion_radius: 0.65,
            motion_intensity: 0.0,
            clockwise: true,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default)]
pub struct SmartAudioSettings {
    /// Automatically choose EQ/spatial parameters from track metadata on track changes.
    pub enabled: bool,
    /// 0 keeps the manual baseline, 1 applies the complete automatically selected profile.
    pub intensity: f32,
}

impl Default for SmartAudioSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            intensity: 0.85,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TransitionMode {
    #[default]
    Direct,
    FadeOutIn,
    Crossfade,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default)]
pub struct TrackTransitionSettings {
    /// Global switch. Disabled always behaves like Direct.
    pub enabled: bool,
    pub mode: TransitionMode,
    /// Total transition duration. Crossfade overlaps both tracks for this amount of time.
    pub duration_ms: u64,
    /// Analyze the beginning of a preloaded next track and start at a stable musical onset.
    pub smart_cue: bool,
    /// Never skip more than this much audio even if the detected onset is later.
    pub max_smart_cue_ms: u64,
    /// Manual Next/Previous remain immediate unless explicitly enabled.
    pub apply_to_manual_skip: bool,
}

impl Default for TrackTransitionSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            mode: TransitionMode::Crossfade,
            duration_ms: 3_500,
            smart_cue: true,
            max_smart_cue_ms: 3_500,
            apply_to_manual_skip: false,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum LibraryTab {
    #[default]
    Songs,
    Favorites,
    Recent,
    Albums,
    Artists,
    Playlists,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum AppPage {
    #[default]
    Home,
    Library,
    Search,
    Player,
    Settings,
    OnlinePlaylist,
}

impl AppPage {
    pub fn pathname(self) -> &'static str {
        match self {
            Self::Home => "/",
            Self::Library => "/library",
            Self::Search => "/search",
            Self::Player => "/player",
            Self::Settings => "/settings",
            Self::OnlinePlaylist => "/online-playlist",
        }
    }

    pub fn from_pathname(path: &str) -> Self {
        match path {
            "/player" => Self::Player,
            "/library" => Self::Library,
            "/search" => Self::Search,
            "/settings" => Self::Settings,
            "/online-playlist" => Self::OnlinePlaylist,
            _ => Self::Home,
        }
    }
}

fn empty_track_queue() -> Arc<Vec<TrackId>> {
    static EMPTY: OnceLock<Arc<Vec<TrackId>>> = OnceLock::new();
    EMPTY.get_or_init(|| Arc::new(Vec::new())).clone()
}

#[derive(Clone, Debug)]
pub struct PlayerSnapshot {
    pub state: PlaybackState,
    pub current_track: Option<Track>,
    pub position_ms: u64,
    pub duration_ms: u64,
    pub volume: f32,
    pub queue: Arc<Vec<TrackId>>,
    pub repeat: RepeatMode,
    pub shuffle: bool,
    pub error: Option<String>,
}

impl Default for PlayerSnapshot {
    fn default() -> Self {
        Self {
            state: PlaybackState::default(),
            current_track: None,
            position_ms: 0,
            duration_ms: 0,
            volume: 0.0,
            queue: empty_track_queue(),
            repeat: RepeatMode::default(),
            shuffle: false,
            error: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    fn track() -> Track {
        Track::new(TrackData {
            id: 1,
            path: PathBuf::from("song.flac"),
            title: "Song".into(),
            artist: "Artist".into(),
            album: "Album".into(),
            year: Some(2026),
            genre: Some("Test".into()),
            duration_ms: 180_000,
            codec: "FLAC".into(),
            sample_rate: 48_000,
            channels: 2,
            artwork_key: Some("cover".into()),
        })
    }

    #[test]
    fn track_clone_shares_payload_until_first_write() {
        let original = track();
        let mut edited = original.clone();

        assert!(original.ptr_eq(&edited));

        edited.title = "Edited".into();
        edited.duration_ms = 181_000;

        assert!(!original.ptr_eq(&edited));
        assert_eq!(original.title, "Song");
        assert_eq!(original.duration_ms, 180_000);
        assert_eq!(edited.title, "Edited");
        assert_eq!(edited.duration_ms, 181_000);
    }

    #[test]
    fn playback_backing_lives_until_last_track_clone_drops() {
        #[derive(Debug)]
        struct DropProbe(Arc<AtomicUsize>);

        impl Drop for DropProbe {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::AcqRel);
            }
        }

        let drops = Arc::new(AtomicUsize::new(0));
        let backed = track().with_playback_backing(DropProbe(drops.clone()));
        let cloned = backed.clone();

        assert!(backed.has_playback_backing());
        assert!(cloned.has_playback_backing());
        drop(backed);
        assert_eq!(drops.load(Ordering::Acquire), 0);
        drop(cloned);
        assert_eq!(drops.load(Ordering::Acquire), 1);
    }

    #[test]
    fn metadata_clone_drops_playback_backing() {
        #[derive(Debug)]
        struct DropProbe(Arc<AtomicUsize>);

        impl Drop for DropProbe {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::AcqRel);
            }
        }

        let drops = Arc::new(AtomicUsize::new(0));
        let backed = track().with_playback_backing(DropProbe(drops.clone()));
        let metadata = backed.without_playback_backing();
        assert!(!metadata.has_playback_backing());
        assert_eq!(metadata.id, backed.id);
        drop(backed);
        assert_eq!(drops.load(Ordering::Acquire), 1);
        drop(metadata);
        assert_eq!(drops.load(Ordering::Acquire), 1);
    }

    #[test]
    fn default_snapshots_share_empty_queue_until_first_write() {
        let first = PlayerSnapshot::default();
        let mut second = PlayerSnapshot::default();

        assert!(Arc::ptr_eq(&first.queue, &second.queue));
        Arc::make_mut(&mut second.queue).push(7);

        assert!(first.queue.is_empty());
        assert_eq!(second.queue.as_slice(), &[7]);
        assert!(!Arc::ptr_eq(&first.queue, &second.queue));
    }
}
