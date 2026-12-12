//! Disposable remote-cover disk cache. Does not manage library artwork, audio, or plug-in data.
use std::{
    fs::{self, File, Metadata, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    thread,
    time::{Duration, SystemTime},
};

const MIB: u64 = 1024 * 1024;
const MAX_FILE: u64 = 4 * MIB;
const DISK_LIMIT: u64 = 256 * MIB;
const DISK_TARGET: u64 = 224 * MIB;
const UNUSED_LIMIT: Duration = Duration::from_secs(45 * 86_400);
const TOUCH_INTERVAL: Duration = Duration::from_secs(86_400);
const MAINTENANCE_INTERVAL: Duration = Duration::from_secs(30 * 60);
const PNG_MAGIC: &[u8] = b"\x89PNG\r\n\x1a\n";
static TEMP_ID: AtomicU64 = AtomicU64::new(0);

fn no_redirect(metadata: &Metadata) -> bool {
    if metadata.file_type().is_symlink() {
        return false;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // Includes directory junctions, not just symlinks.
        if metadata.file_attributes() & 0x400 != 0 {
            return false;
        }
    }
    true
}

fn ordinary_directory(path: &Path) -> bool {
    path.ancestors().take(4).all(|part| {
        fs::symlink_metadata(part).is_ok_and(|metadata| metadata.is_dir() && no_redirect(&metadata))
    })
}

fn cover_name(name: &str) -> bool {
    name.strip_suffix(".png")
        .is_some_and(|hash| hash.len() == 16 && hash.bytes().all(|c| c.is_ascii_hexdigit()))
}

fn temp_name(name: &str) -> bool {
    name.strip_prefix(".cover-")
        .and_then(|name| name.strip_suffix(".tmp"))
        .and_then(|name| name.split_once('-'))
        .is_some_and(|(pid, seq)| {
            !pid.is_empty()
                && !seq.is_empty()
                && pid.bytes().all(|c| c.is_ascii_digit())
                && seq.bytes().all(|c| c.is_ascii_digit())
        })
}

pub(super) fn read(root: &Path, filename: &str) -> Option<Vec<u8>> {
    read_cover(root, filename, true)
}

pub(super) fn read_without_touch(root: &Path, filename: &str) -> Option<Vec<u8>> {
    read_cover(root, filename, false)
}

fn read_cover(root: &Path, filename: &str, touch: bool) -> Option<Vec<u8>> {
    if !cover_name(filename) {
        return None;
    }
    let path = root.join(filename);
    let metadata = fs::symlink_metadata(&path).ok()?;
    if !metadata.is_file()
        || !no_redirect(&metadata)
        || !(PNG_MAGIC.len() as u64..=MAX_FILE).contains(&metadata.len())
    {
        return None;
    }
    let file = File::open(&path).ok()?;
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    (&file).take(MAX_FILE + 1).read_to_end(&mut bytes).ok()?;
    if !bytes.starts_with(PNG_MAGIC) || bytes.len() as u64 > MAX_FILE {
        return None;
    }
    if touch && metadata
        .modified()
        .ok()
        .and_then(|last| last.elapsed().ok())
        .is_some_and(|age| age >= TOUCH_INTERVAL)
    {
        if let Ok(file) = OpenOptions::new().write(true).open(&path) {
            let _ = file.set_modified(SystemTime::now());
        }
    }
    Some(bytes)
}

pub(super) fn write(root: &Path, filename: &str, bytes: &[u8]) -> std::io::Result<()> {
    if !cover_name(filename)
        || bytes.len() as u64 > MAX_FILE
        || !bytes.starts_with(PNG_MAGIC)
        || !ordinary_directory(root)
    {
        return Ok(());
    }
    let temp = root.join(format!(
        ".cover-{}-{}.tmp",
        std::process::id(),
        TEMP_ID.fetch_add(1, Ordering::Relaxed)
    ));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)?;
    let result = file.write_all(bytes);
    drop(file);
    let result = result.and_then(|_| fs::rename(&temp, root.join(filename)));
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

#[derive(Debug, Default)]
struct Sweep {
    removed: usize,
    bytes: u64,
}

fn trim(root: &Path, now: SystemTime, limit: u64, target: u64) -> std::io::Result<Sweep> {
    let mut result = Sweep::default();
    if !ordinary_directory(root) {
        return Ok(result);
    }
    let mut entries = Vec::new();
    let mut used = 0_u64;
    for entry in fs::read_dir(root)?.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if !cover_name(name) && !temp_name(name) {
            continue;
        }
        let Ok(metadata) = fs::symlink_metadata(entry.path()) else {
            continue;
        };
        if !metadata.is_file() || !no_redirect(&metadata) {
            continue;
        }
        let Ok(last) = metadata.modified() else {
            continue;
        };
        let age = now.duration_since(last).unwrap_or_default();
        if temp_name(name) {
            if age >= TOUCH_INTERVAL && fs::remove_file(entry.path()).is_ok() {
                result.removed += 1;
            }
            continue;
        }
        let size = metadata.len();
        if (age >= UNUSED_LIMIT || size > MAX_FILE || size < PNG_MAGIC.len() as u64)
            && fs::remove_file(entry.path()).is_ok()
        {
            result.removed += 1;
            continue;
        }
        entries.push((last, entry.path(), size));
        used = used.saturating_add(size);
    }
    if used > limit {
        entries.sort_unstable_by_key(|(last, _, _)| *last);
        for (_, path, length) in entries {
            if used <= target {
                break;
            }
            if fs::remove_file(path).is_ok() {
                used = used.saturating_sub(length);
                result.removed += 1;
            }
        }
    }
    result.bytes = used;
    Ok(result)
}

pub(super) fn schedule(root: PathBuf) {
    let _ = thread::Builder::new()
        .name("yinqidao-cover-cache".into())
        .spawn(move || {
            thread::sleep(Duration::from_secs(15));
            loop {
                match trim(&root, SystemTime::now(), DISK_LIMIT, DISK_TARGET) {
                    Ok(report) if report.removed > 0 => tracing::info!(
                        removed = report.removed,
                        remaining_bytes = report.bytes,
                        "封面磁盘缓存后台清理"
                    ),
                    Ok(_) => {}
                    Err(error) => tracing::debug!(%error, "封面缓存维护暂缓"),
                }
                thread::sleep(MAINTENANCE_INTERVAL);
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expiry_and_budget_keep_recent_cover_and_ignore_user_files() {
        let nonce = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("yqd-cover-test-{nonce}"));
        fs::create_dir(&root).unwrap();
        let now = SystemTime::now();
        for (name, age) in [
            ("aaaaaaaaaaaaaaaa.png", 90),
            ("bbbbbbbbbbbbbbbb.png", 5),
            ("cccccccccccccccc.png", 1),
            ("my-photo.png", 90),
        ] {
            let mut file = File::create(root.join(name)).unwrap();
            file.write_all(&[0; 24]).unwrap();
            file.set_modified(now - Duration::from_secs(age * 86_400))
                .unwrap();
        }
        let report = trim(&root, now, 40, 25).unwrap();
        assert_eq!(report.removed, 2);
        assert_eq!(report.bytes, 24);
        assert!(root.join("cccccccccccccccc.png").is_file());
        assert!(root.join("my-photo.png").is_file());
        fs::remove_file(root.join("cccccccccccccccc.png")).unwrap();
        fs::remove_file(root.join("my-photo.png")).unwrap();
        fs::remove_dir(root).unwrap();
    }
}
