//! Host-owned progressive media source for authenticated plugin streams.
//!
//! The provider never sees a path or socket. Only the cache writer publishes the
//! contiguous, already persisted byte prefix. Readers do not conflate a temporary
//! underrun with end-of-file. No network or filesystem wait enters a CPAL callback.
use std::{
    any::Any,
    collections::HashMap,
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex, OnceLock, Weak,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use symphonia::core::io::MediaSource;

const READ_POLL: Duration = Duration::from_millis(24);

/// Host reservation held by a progressive session. Implementations own the
/// budget accounting; the session only asks them to shrink to the bytes that
/// are actually present once the writer stops.
pub(crate) trait ProgressiveReservation: Send + Sync {
    fn shrink(&self, bytes: u64);
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum DownloadState {
    Downloading { available: u64 },
    Complete { bytes: u64 },
    Failed(String),
}

#[derive(Debug)]
struct Progress {
    available: u64,
    written: u64,
    validated: u64,
    complete: bool,
    error: Option<String>,
}

pub(crate) struct ProgressiveSession {
    file: PathBuf,
    progress: Mutex<Progress>,
    changed: Condvar,
    // Keeps a minimal Host disk reservation alive for every live temp session.
    // This is also the marker that prevents orphan-temp cleanup from deleting a
    // file that an early-published reader still owns.
    reservation: Mutex<Option<Arc<dyn ProgressiveReservation>>>,
    /// Opaque Host cache lease retained until the last reader/session owner
    /// drops. The progressive path may hand playback a temp file before the
    /// finalized bucket lease exists; attaching it here keeps that bucket
    /// pinned for the same lifetime.
    lifetime_guard: Mutex<Option<Arc<dyn Any + Send + Sync>>>,
}

static SESSIONS: OnceLock<Mutex<HashMap<PathBuf, Weak<ProgressiveSession>>>> = OnceLock::new();
/// Login/revocation epoch. A materializer that starts before logout must not
/// publish or commit after the cancellation snapshot has been taken.
static CANCELLATION_EPOCH: AtomicU64 = AtomicU64::new(0);

fn sessions() -> &'static Mutex<HashMap<PathBuf, Weak<ProgressiveSession>>> {
    SESSIONS.get_or_init(|| Mutex::new(HashMap::new()))
}

impl std::fmt::Debug for ProgressiveSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProgressiveSession")
            .field("file", &self.file)
            .finish_non_exhaustive()
    }
}

impl ProgressiveSession {
    pub(crate) fn file_path(&self) -> &Path {
        &self.file
    }

    pub(crate) fn register(file: PathBuf) -> Arc<Self> {
        let session = Arc::new(Self {
            file: file.clone(),
            progress: Mutex::new(Progress {
                available: 0,
                written: 0,
                validated: 0,
                complete: false,
                error: None,
            }),
            changed: Condvar::new(),
            reservation: Mutex::new(None),
            lifetime_guard: Mutex::new(None),
        });
        let mut entries = sessions().lock().unwrap_or_else(|e| e.into_inner());
        entries.retain(|_, weak| weak.strong_count() > 0);
        entries.insert(file, Arc::downgrade(&session));
        session
    }

    pub(crate) fn hold_reservation<T: ProgressiveReservation + 'static>(
        &self,
        reservation: Arc<T>,
    ) {
        *self.reservation.lock().unwrap_or_else(|e| e.into_inner()) = Some(reservation);
    }

    /// Retain a Host cache lease for the exact lifetime of this live session.
    /// The finalized bucket may be published after the early temp-file stream
    /// was already handed to playback; this guard prevents GC from evicting
    /// that bucket while the decoder still owns the temp hard link.
    pub(crate) fn hold_lifetime_guard<T: Any + Send + Sync>(&self, guard: Arc<T>) {
        *self
            .lifetime_guard
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(guard);
    }

    /// Shrink the worst-case download reservation to the bytes that actually
    /// exist. A non-zero value is kept for the whole session lifetime so the
    /// orphan-temp sweep never deletes a temp file an early reader still owns.
    pub(crate) fn shrink_reservation(&self, bytes: u64) {
        if let Some(reservation) = self
            .reservation
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            reservation.shrink(bytes);
        }
    }

    pub(crate) fn written_bytes(&self) -> u64 {
        self.progress
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .written
    }

    pub(crate) fn written(&self, available: u64) {
        let mut state = self.progress.lock().unwrap_or_else(|e| e.into_inner());
        state.written = state.written.max(available);
        state.available = state.written.min(state.validated);
        self.changed.notify_all();
    }

    /// Network range metadata must validate before bytes become visible to decoders.
    pub(crate) fn validated(&self, offset: u64) {
        let mut state = self.progress.lock().unwrap_or_else(|e| e.into_inner());
        state.validated = state.validated.max(offset);
        state.available = state.written.min(state.validated);
        self.changed.notify_all();
    }

    pub(crate) fn finish(&self, error: Option<String>) {
        let mut state = self.progress.lock().unwrap_or_else(|e| e.into_inner());
        if state.complete {
            return;
        }
        if state.error.is_none() {
            state.error = error;
        }
        state.complete = true;
        self.changed.notify_all();
    }

    pub(crate) fn cancel(&self) {
        self.finish(Some("progressive playback session cancelled".into()));
    }

    pub(crate) fn is_cancelled(&self) -> bool {
        self.progress
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .error
            .as_deref()
            == Some("progressive playback session cancelled")
    }

    pub(crate) fn snapshot(&self) -> DownloadState {
        let state = self.progress.lock().unwrap_or_else(|e| e.into_inner());
        Self::state_snapshot(&state)
    }

    fn state_snapshot(state: &Progress) -> DownloadState {
        match &state.error {
            Some(error) => DownloadState::Failed(error.clone()),
            None if state.complete => DownloadState::Complete {
                bytes: state.available,
            },
            None => DownloadState::Downloading {
                available: state.available,
            },
        }
    }

    /// Wait for a newly verified prefix, completion or a terminal network error.
    /// Used only by the decode-probe worker, never from the realtime audio callback.
    pub(crate) fn wait_for_change(&self, available: u64, timeout: Duration) -> DownloadState {
        let state = self.progress.lock().unwrap_or_else(|e| e.into_inner());
        if state.available != available || state.complete {
            return Self::state_snapshot(&state);
        }
        let (state, _) = self
            .changed
            .wait_timeout(state, timeout)
            .unwrap_or_else(|err| err.into_inner());
        Self::state_snapshot(&state)
    }

    fn available_at(&self, pos: u64) -> io::Result<usize> {
        let mut state = self.progress.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if pos < state.available {
                return Ok((state.available - pos).min(usize::MAX as u64) as usize);
            }
            if let Some(error) = &state.error {
                return Err(io::Error::new(io::ErrorKind::BrokenPipe, error.clone()));
            }
            if state.complete {
                return Ok(0);
            }
            let (next, timeout) = self
                .changed
                .wait_timeout(state, READ_POLL)
                .unwrap_or_else(|err| err.into_inner());
            state = next;
            if timeout.timed_out() {
                return Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "authenticated stream is buffering",
                ));
            }
        }
    }
}

impl Drop for ProgressiveSession {
    fn drop(&mut self) {
        if let Some(registry) = SESSIONS.get()
            && let Ok(mut sessions) = registry.lock()
        {
            sessions.remove(&self.file);
        }
        // The cache writer also owns the session until it has finished. In
        // particular the last reader cannot delete a live download.
        if let Some(dir) = self.file.parent() {
            let _ = fs::remove_dir_all(dir);
        }
    }
}

/// Cancel active Host-owned transfers on provider revocation / logout.
pub(crate) fn cancel_all() {
    CANCELLATION_EPOCH.fetch_add(1, Ordering::AcqRel);
    let running = {
        let entries = sessions().lock().unwrap_or_else(|e| e.into_inner());
        entries
            .values()
            .filter_map(Weak::upgrade)
            .collect::<Vec<_>>()
    };
    for session in running {
        session.cancel();
    }
}

pub(crate) fn lookup(path: &Path) -> Option<Arc<ProgressiveSession>> {
    sessions().lock().ok()?.get(path).and_then(Weak::upgrade)
}

/// Snapshot the current cancellation epoch before a stream materialization.
pub(crate) fn cancellation_epoch() -> u64 {
    CANCELLATION_EPOCH.load(Ordering::Acquire)
}

/// True when a logout/revocation happened after the caller captured `epoch`.
pub(crate) fn cancelled_since(epoch: u64) -> bool {
    cancellation_epoch() != epoch
}

pub(crate) struct ProgressiveMediaSource {
    file: File,
    session: Arc<ProgressiveSession>,
    pos: u64,
    /// `Seek` updates only the logical position. Sequential reads keep the OS
    /// file cursor in sync, so the next read can skip a redundant seek syscall.
    needs_seek: bool,
}

impl ProgressiveMediaSource {
    pub(crate) fn open(path: &Path, session: Arc<ProgressiveSession>) -> io::Result<Self> {
        Ok(Self {
            file: File::open(path)?,
            session,
            pos: 0,
            needs_seek: false,
        })
    }
}

impl Read for ProgressiveMediaSource {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        let count = self.session.available_at(self.pos)?.min(out.len());
        if count == 0 {
            return Ok(0);
        }
        if self.needs_seek {
            self.file.seek(SeekFrom::Start(self.pos))?;
            self.needs_seek = false;
        }
        let n = self.file.read(&mut out[..count])?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "writer-published bytes have not become readable",
            ));
        }
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for ProgressiveMediaSource {
    fn seek(&mut self, target: SeekFrom) -> io::Result<u64> {
        let next = match target {
            SeekFrom::Start(value) => value,
            SeekFrom::Current(delta) => self.pos.checked_add_signed(delta).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "negative or overflowing seek")
            })?,
            SeekFrom::End(delta) => {
                let bytes = match self.session.snapshot() {
                    DownloadState::Complete { bytes } => bytes,
                    DownloadState::Failed(message) => {
                        return Err(io::Error::new(io::ErrorKind::BrokenPipe, message));
                    }
                    DownloadState::Downloading { .. } => {
                        return Err(io::Error::new(
                            io::ErrorKind::WouldBlock,
                            "end-relative seek needs the completed stream length",
                        ));
                    }
                };
                bytes.checked_add_signed(delta).ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidInput, "negative or overflowing seek")
                })?
            }
        };
        if next != self.pos {
            self.needs_seek = true;
        }
        self.pos = next;
        Ok(next)
    }
}

impl MediaSource for ProgressiveMediaSource {
    fn is_seekable(&self) -> bool {
        true
    }

    fn byte_len(&self) -> Option<u64> {
        match self.session.snapshot() {
            DownloadState::Complete { bytes } => Some(bytes),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn reader_never_treats_temporary_underrun_as_eof() {
        let root = std::env::temp_dir().join(format!(
            "yqd-progressive-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let file = root.join("audio.mp3");
        let mut writer = File::create(&file).unwrap();
        let session = ProgressiveSession::register(file.clone());
        let mut reader = ProgressiveMediaSource::open(&file, session.clone()).unwrap();
        assert_eq!(
            reader.read(&mut [0u8; 4]).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        writer.write_all(b"abc").unwrap();
        session.written(3);
        let mut bytes = [0; 4];
        assert_eq!(
            reader.read(&mut bytes).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        session.validated(3);
        assert_eq!(reader.read(&mut bytes).unwrap(), 3);
        assert_eq!(&bytes[..3], b"abc");
        assert_eq!(
            reader.read(&mut bytes).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        session.finish(None);
        assert_eq!(reader.read(&mut bytes).unwrap(), 0);
        drop(reader);
        drop(writer);
        drop(session);
        assert!(!root.exists());
    }

    #[test]
    fn sequential_reads_skip_redundant_seek_and_seek_repositions() {
        let root = std::env::temp_dir().join(format!(
            "yqd-progressive-seek-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let file = root.join("audio.mp3");
        fs::write(&file, b"abcdef").unwrap();
        let session = ProgressiveSession::register(file.clone());
        session.written(6);
        session.validated(6);
        let mut reader = ProgressiveMediaSource::open(&file, session.clone()).unwrap();
        let mut bytes = [0u8; 3];
        assert_eq!(reader.read(&mut bytes).unwrap(), 3);
        assert_eq!(&bytes, b"abc");
        assert_eq!(reader.read(&mut bytes).unwrap(), 3);
        assert_eq!(&bytes, b"def");
        assert_eq!(reader.seek(SeekFrom::Start(1)).unwrap(), 1);
        assert_eq!(reader.read(&mut bytes[..2]).unwrap(), 2);
        assert_eq!(&bytes[..2], b"bc");
        assert_eq!(reader.seek(SeekFrom::Current(-1)).unwrap(), 2);
        assert_eq!(reader.read(&mut bytes[..2]).unwrap(), 2);
        assert_eq!(&bytes[..2], b"cd");
        drop(reader);
        drop(session);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn lifetime_guard_lives_until_the_last_session_owner_drops() {
        let root = std::env::temp_dir().join(format!(
            "yqd-guard-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let path = root.join("audio.mp3");
        File::create(&path).unwrap();
        let session = ProgressiveSession::register(path);
        struct Guard(Arc<std::sync::atomic::AtomicUsize>);
        impl Drop for Guard {
            fn drop(&mut self) {
                self.0.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
            }
        }
        let drops = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        session.hold_lifetime_guard(Arc::new(Guard(drops.clone())));
        let clone = session.clone();
        drop(session);
        assert_eq!(drops.load(std::sync::atomic::Ordering::Acquire), 0);
        drop(clone);
        assert_eq!(drops.load(std::sync::atomic::Ordering::Acquire), 1);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn cancellation_preserves_terminal_error_state() {
        let root = std::env::temp_dir().join(format!("yqd-cancel-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let path = root.join("audio.mp3");
        File::create(&path).unwrap();
        let session = ProgressiveSession::register(path.clone());
        session.cancel();
        session.finish(None);
        assert!(matches!(session.snapshot(), DownloadState::Failed(_)));
        assert!(session.is_cancelled());
        drop(session);
    }

    #[test]
    fn failures_are_not_reported_as_successful_eof() {
        let root = std::env::temp_dir().join(format!("yqd-failed-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let path = root.join("audio.flac");
        File::create(&path).unwrap();
        let session = ProgressiveSession::register(path.clone());
        let mut reader = ProgressiveMediaSource::open(&path, session.clone()).unwrap();
        session.finish(Some("network closed".into()));
        assert_eq!(
            reader.read(&mut [0u8; 1]).unwrap_err().kind(),
            io::ErrorKind::BrokenPipe
        );
        drop(reader);
        drop(session);
    }
}

#[cfg(test)]
mod reservation_tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

    #[test]
    fn shrinking_reservation_keeps_the_session_marker_alive() {
        let root =
            std::env::temp_dir().join(format!("yqd-reservation-shrink-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let path = root.join("audio.mp3");
        fs::File::create(&path).unwrap();
        let session = ProgressiveSession::register(path);

        #[derive(Debug)]
        struct Probe {
            drops: Arc<AtomicUsize>,
            shrunk: Arc<AtomicU64>,
        }
        impl ProgressiveReservation for Probe {
            fn shrink(&self, bytes: u64) {
                self.shrunk.store(bytes, Ordering::Release);
            }
        }
        impl Drop for Probe {
            fn drop(&mut self) {
                self.drops.fetch_add(1, Ordering::AcqRel);
            }
        }

        let drops = Arc::new(AtomicUsize::new(0));
        let shrunk = Arc::new(AtomicU64::new(u64::MAX));
        session.hold_reservation(Arc::new(Probe {
            drops: drops.clone(),
            shrunk: shrunk.clone(),
        }));
        session.shrink_reservation(1);
        assert_eq!(shrunk.load(Ordering::Acquire), 1);
        assert_eq!(drops.load(Ordering::Acquire), 0);
        assert!(matches!(
            session.snapshot(),
            DownloadState::Downloading { available: 0 }
        ));
        drop(session);
        assert_eq!(drops.load(Ordering::Acquire), 1);
        let _ = fs::remove_dir_all(&root);
    }
}
