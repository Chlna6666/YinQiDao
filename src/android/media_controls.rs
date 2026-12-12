//! Android system transport reuses the normal MusicApp event and media-sync lanes.
use std::{hash::{Hash, Hasher}, sync::{Arc, Mutex, mpsc::Sender}, time::Duration};
use crate::model::{PlaybackState, Track};

#[allow(dead_code)]
pub(crate) enum SystemMediaEvent {
    Play, Pause, Toggle, Next, Previous, Stop, SeekBy(i64), SetPosition(Duration), SetVolume(f32),
}

pub struct AndroidMediaTrack {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration_ms: u64,
    pub artwork: Option<Arc<[u8]>>,
}

type Publisher = dyn Fn(bool, Option<&AndroidMediaTrack>, i32, u64) -> bool + Send + Sync;
static PUBLISHER: Mutex<Option<Arc<Publisher>>> = Mutex::new(None);
static EVENTS: Mutex<Option<Sender<SystemMediaEvent>>> = Mutex::new(None);

pub fn set_android_media_publisher(publisher: Option<Arc<Publisher>>) {
    *PUBLISHER.lock().unwrap_or_else(|error| error.into_inner()) = publisher;
    *EVENTS.lock().unwrap_or_else(|error| error.into_inner()) = None;
}

pub fn dispatch_android_media_event(action: i32, value: i64) {
    let event = match action {
        1 => SystemMediaEvent::Play,
        2 => SystemMediaEvent::Pause,
        3 => SystemMediaEvent::Previous,
        4 => SystemMediaEvent::Next,
        5 => SystemMediaEvent::Stop,
        6 => SystemMediaEvent::SetPosition(Duration::from_millis(value.max(0) as u64)),
        7 => SystemMediaEvent::Toggle,
        _ => return,
    };
    if let Some(sender) = EVENTS.lock().unwrap_or_else(|error| error.into_inner()).as_ref() {
        let _ = sender.send(event);
    }
}

pub(crate) struct SystemMediaBridge {
    publisher: Arc<Publisher>,
    track: Option<AndroidMediaTrack>,
    artwork: Option<Arc<[u8]>>,
    last_fingerprint: Option<u64>,
    dirty: bool,
}
impl SystemMediaBridge {
    pub(crate) fn new(sender: Sender<SystemMediaEvent>) -> Option<Self> { Self::try_create(sender).ok() }
    pub(crate) fn try_create(sender: Sender<SystemMediaEvent>) -> Result<Self, String> {
        let publisher = PUBLISHER.lock().unwrap_or_else(|error| error.into_inner())
            .clone().ok_or("Android media session is not installed")?;
        *EVENTS.lock().unwrap_or_else(|error| error.into_inner()) = Some(sender);
        Ok(Self { publisher, track: None, artwork: None, last_fingerprint: None, dirty: true })
    }
    pub(crate) fn set_artwork(&mut self, artwork: Option<Arc<[u8]>>) {
        let changed = match (&self.artwork, &artwork) {
            (Some(old), Some(new)) => !Arc::ptr_eq(old, new),
            (None, None) => false,
            _ => true,
        };
        if changed {
            self.last_fingerprint = None;
            self.artwork = artwork;
        }
    }
    pub(crate) fn update_metadata(&mut self, track: Option<&Track>) -> bool {
        let fingerprint = metadata_fingerprint(track);
        if self.last_fingerprint == Some(fingerprint) { return true; }
        self.track = track.map(|track| AndroidMediaTrack {
            title: track.title.clone(),
            artist: track.artist.clone(),
            album: track.album.clone(),
            duration_ms: track.duration_ms,
            artwork: self.artwork.clone(),
        });
        self.last_fingerprint = Some(fingerprint);
        self.dirty = true;
        true
    }
    pub(crate) fn update_playback(&mut self, state: PlaybackState, position: u64) -> bool {
        let state = match state {
            PlaybackState::Stopped => 1,
            PlaybackState::Paused => 2,
            PlaybackState::Playing => 3,
            PlaybackState::Loading | PlaybackState::Buffering => 6,
            PlaybackState::Error => 7,
        };
        let done = (self.publisher)(self.dirty, self.track.as_ref(), state, position);
        if done { self.dirty = false; }
        done
    }
}

pub(crate) fn metadata_fingerprint(track: Option<&Track>) -> u64 {
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    if let Some(track) = track {
        track.id.hash(&mut hash);
        track.title.hash(&mut hash);
        track.artist.hash(&mut hash);
        track.album.hash(&mut hash);
        track.duration_ms.hash(&mut hash);
    }
    hash.finish()
}
