use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs,
    io::Cursor,
    path::PathBuf,
    sync::{Arc, Mutex, OnceLock, RwLock},
    time::{Duration, Instant},
};

use gpui::{
    AnyElement, App, Context, EncodedImageBytes, ImageFormat, IntoElement, ObjectFit, Styled, div,
    img, prelude::*, px,
};
use lucide_gpui::icon;

mod disk;

use super::theme::{self, ACCENT_RED, border_hairline, text_secondary, themed_icon};

/// 远端图片内存缓存条目上限（512px PNG 约 50–300KB/张）。FIFO 驱逐：渲染
/// working set（首屏与当前歌单）远小于该上限，不会抖动；被驱逐的图片仍可
/// 从磁盘缓存秒回（`load_disk_cached`）。
const MEM_CACHE_MAX_ENTRIES: usize = 256;
const MEM_CACHE_MAX_BYTES: usize = 64 * 1024 * 1024;
/// `EncodedImageBytes::new` hashes the entire PNG. Cache the constructed source
/// by byte identity so visible covers do not re-hash 0.3–1 MB on every frame.
/// The cap is intentionally small; entries share the artwork Arc, not the PNG.
const ENCODED_PNG_CACHE_MAX_ENTRIES: usize = 48;

#[derive(Default)]
struct MemCache {
    map: HashMap<String, Arc<[u8]>>,
    bytes: usize,
    /// FIFO 驱逐序，与 map 的键集同步维护。
    order: VecDeque<String>,
}

impl MemCache {
    fn get(&self, url: &str) -> Option<Arc<[u8]>> {
        self.map.get(url).cloned()
    }

    fn insert(&mut self, url: String, bytes: Arc<[u8]>) {
        self.bytes += bytes.len();
        if let Some(old) = self.map.insert(url.clone(), bytes) {
            self.bytes -= old.len();
        } else {
            self.order.push_back(url);
        }
        while self.order.len() > MEM_CACHE_MAX_ENTRIES || self.bytes > MEM_CACHE_MAX_BYTES {
            let Some(oldest) = self.order.pop_front() else { break };
            if let Some(removed) = self.map.remove(&oldest) {
                self.bytes -= removed.len();
            }
        }
    }
}

type EncodedPngKey = (usize, usize);

struct EncodedPngEntry {
    bytes: Arc<[u8]>,
    encoded: EncodedImageBytes,
}

#[derive(Default)]
struct EncodedPngCache {
    map: HashMap<EncodedPngKey, EncodedPngEntry>,
    order: VecDeque<EncodedPngKey>,
}

static MEM_CACHE: OnceLock<RwLock<MemCache>> = OnceLock::new();
static ENCODED_PNG_CACHE: OnceLock<Mutex<EncodedPngCache>> = OnceLock::new();
struct ImageFlight {
    done: tokio::sync::watch::Sender<()>,
    listeners: HashSet<gpui::EntityId>,
}

#[must_use]
struct FlightOwner(String);

impl Drop for FlightOwner {
    fn drop(&mut self) {
        if let Ok(mut flights) = in_flight().lock() {
            flights.remove(&self.0);
        }
    }
}

impl ImageFlight {
    fn new() -> Self {
        Self { done: tokio::sync::watch::channel(()).0, listeners: HashSet::new() }
    }
}

static IN_FLIGHT: OnceLock<Mutex<HashMap<String, ImageFlight>>> = OnceLock::new();
static FAILED_RECENTLY: OnceLock<Mutex<HashMap<String, Instant>>> = OnceLock::new();
struct ImageDiskRoots {
    active: PathBuf,
    fallback: Option<PathBuf>,
}

impl ImageDiskRoots {
    fn read(&self, filename: &str) -> Option<Vec<u8>> {
        disk::read(&self.active, filename).or_else(|| {
            // The former location stays read-only. Only the active root is pruned.
            let bytes = disk::read_without_touch(self.fallback.as_deref()?, filename)?;
            let _ = disk::write(&self.active, filename, &bytes);
            Some(bytes)
        })
    }
}

static DISK_DIR: OnceLock<ImageDiskRoots> = OnceLock::new();
static REMOTE_IMAGE_CLIENT: OnceLock<Option<reqwest::Client>> = OnceLock::new();

const PREFETCH_VISIBLE_LIMIT: usize = 8;
const PREFETCH_BATCH_SIZE: usize = 4;
const FAILED_RETRY_TTL: Duration = Duration::from_secs(30);
const FAILED_CACHE_MAX_ENTRIES: usize = 128;

fn mem_cache() -> &'static RwLock<MemCache> {
    MEM_CACHE.get_or_init(|| RwLock::new(MemCache::default()))
}

/// Return an encoded image source for shared PNG bytes, reusing the expensive
/// content hash while the same allocation is still resident.
pub fn encoded_png(bytes: Arc<[u8]>) -> EncodedImageBytes {
    let key = (Arc::as_ptr(&bytes) as *const u8 as usize, bytes.len());
    let mut cache = ENCODED_PNG_CACHE
        .get_or_init(|| Mutex::new(EncodedPngCache::default()))
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if let Some(entry) = cache.map.get(&key)
        && Arc::ptr_eq(&entry.bytes, &bytes)
    {
        return entry.encoded.clone();
    }

    let encoded = EncodedImageBytes::new(ImageFormat::Png, bytes.clone());
    cache.map.insert(
        key,
        EncodedPngEntry {
            bytes,
            encoded: encoded.clone(),
        },
    );
    // A reused allocation key must not leave a stale duplicate in FIFO order.
    cache.order.retain(|candidate| *candidate != key);
    cache.order.push_back(key);
    while cache.order.len() > ENCODED_PNG_CACHE_MAX_ENTRIES {
        let Some(oldest) = cache.order.pop_front() else {
            break;
        };
        cache.map.remove(&oldest);
    }
    encoded
}

fn in_flight() -> &'static Mutex<HashMap<String, ImageFlight>> {
    IN_FLIGHT.get_or_init(|| Mutex::new(HashMap::new()))
}

fn claim_flight(url: &str) -> Option<FlightOwner> {
    let mut flights = in_flight().lock().ok()?;
    let std::collections::hash_map::Entry::Vacant(entry) = flights.entry(url.to_string()) else {
        return None;
    };
    entry.insert(ImageFlight::new());
    Some(FlightOwner(url.to_string()))
}

fn failed_recently(url: &str) -> bool {
    FAILED_RECENTLY
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .ok()
        .and_then(|mut failures| {
            let now = Instant::now();
            failures.retain(|_, failed_at| {
                now.saturating_duration_since(*failed_at) < FAILED_RETRY_TTL
            });
            failures.get(url).copied()
        })
        .is_some()
}

fn mark_failed(url: &str) {
    let Ok(mut failures) = FAILED_RECENTLY
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
    else {
        return;
    };
    if failures.len() >= FAILED_CACHE_MAX_ENTRIES {
        failures.clear();
    }
    failures.insert(url.to_owned(), Instant::now());
}

fn clear_failed(url: &str) {
    if let Ok(mut failures) = FAILED_RECENTLY
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
    {
        failures.remove(url);
    }
}

pub(crate) fn init_disk_cache(path: PathBuf, legacy: PathBuf) {
    let _ = fs::create_dir_all(&path);
    let roots = ImageDiskRoots {
        fallback: (path != legacy).then_some(legacy),
        active: path.clone(),
    };
    if DISK_DIR.set(roots).is_ok() {
        disk::schedule(path);
    }
}

fn url_disk_filename(url: &str) -> String {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in url.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}.png")
}

/// Render-safe cache lookup. This function never touches the filesystem.
pub fn get_cached(url: &str) -> Option<Arc<[u8]>> {
    mem_cache().read().ok().and_then(|cache| cache.get(url))
}

/// Blocking disk lookup for worker threads only. A hit is promoted into the in-memory cache.
pub fn load_disk_cached(url: &str) -> Option<Arc<[u8]>> {
    if let Some(cached) = get_cached(url) {
        return Some(cached);
    }

    let bytes = DISK_DIR.get()?.read(&url_disk_filename(url))?;
    let arc: Arc<[u8]> = bytes.into();
    if let Ok(mut cache) = mem_cache().write() {
        cache.insert(url.to_string(), arc.clone());
    }
    Some(arc)
}

async fn load_or_fetch(url: String) -> Option<Arc<[u8]>> {
    let disk_url = url.clone();
    if let Ok(Some(bytes)) = tokio::task::spawn_blocking(move || load_disk_cached(&disk_url)).await
    {
        clear_failed(&url);
        return Some(bytes);
    }

    let bytes = match fetch_and_normalize(&url).await {
        Some(bytes) => bytes,
        None => {
            mark_failed(&url);
            return None;
        }
    };
    clear_failed(&url);
    let arc: Arc<[u8]> = bytes.into();

    if let Some(disk_dir) = DISK_DIR.get() {
        let filename = url_disk_filename(&url);
        let write_bytes = arc.clone();
        let _ = tokio::task::spawn_blocking(move || disk::write(&disk_dir.active, &filename, write_bytes.as_ref())).await;
    }

    if let Ok(mut cache) = mem_cache().write() {
        cache.insert(url, arc.clone());
    }
    Some(arc)
}

pub fn load_remote_image<V: 'static>(url: &str, cx: &Context<V>) -> Option<Arc<[u8]>> {
    let cached = get_cached(url);
    if cached.is_none() {
        request_remote_image(url, cx.weak_entity(), cx);
    }
    cached
}

/// Join an existing fetch or start one. Each live page receives at most one
/// notification per URL, including when a detached prefetch owns the download.
pub fn request_remote_image<V: 'static>(url: &str, sink: gpui::WeakEntity<V>, cx: &App) {
    if get_cached(url).is_some() || failed_recently(url) {
        return;
    }
    let Some(sink_id) = sink.upgrade().map(|entity| entity.entity_id()) else {
        return;
    };
    let (owner, mut done) = {
        let Ok(mut flights) = in_flight().lock() else { return };
        let (owner, flight) = match flights.entry(url.to_string()) {
            std::collections::hash_map::Entry::Occupied(entry) => (None, entry.into_mut()),
            std::collections::hash_map::Entry::Vacant(entry) => (
                Some(FlightOwner(url.to_string())),
                entry.insert(ImageFlight::new()),
            ),
        };
        if !flight.listeners.insert(sink_id) {
            return;
        }
        (owner, flight.done.subscribe())
    };
    if let Some(owner) = owner {
        let fetch_url = url.to_string();
        // Dropping Tokio::spawn's GPUI Task aborts its producer. Keep the
        // shared flight alive so sidebar covers load without opening a playlist.
        gpui_tokio::Tokio::spawn(cx, async move {
            let _owner = owner;
            let _ = load_or_fetch(fetch_url).await;
        })
        .detach();
    }
    let url = url.to_string();
    cx.spawn(async move |cx: &mut gpui::AsyncApp| {
        // The owner drops its sender after it inserts the pixels or fails.
        let _ = done.changed().await;
        if get_cached(&url).is_some() {
            let _ = sink.update(cx, |_, cx| cx.notify());
        }
    }).detach();
}

fn remote_image_client() -> Option<&'static reqwest::Client> {
    REMOTE_IMAGE_CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .timeout(Duration::from_secs(10))
                .build()
                .ok()
        })
        .as_ref()
}

fn normalize_remote_image(body: Vec<u8>) -> Option<Vec<u8>> {
    let img = image::load_from_memory(&body).ok()?;
    let img = if img.width() > 512 || img.height() > 512 {
        img.thumbnail(512, 512)
    } else {
        img
    };

    let mut out = Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png).ok()?;
    Some(out.into_inner())
}

async fn fetch_and_normalize(url: &str) -> Option<Vec<u8>> {
    let client = remote_image_client()?;
    let response = client.get(url).send().await.ok()?;
    if !response.status().is_success() {
        return None;
    }
    let body = response.bytes().await.ok()?.to_vec();

    // Image decode/resize/PNG encoding is CPU-heavy and must not occupy the async runtime workers
    // that also drive plugin RPC/network requests.
    tokio::task::spawn_blocking(move || normalize_remote_image(body))
        .await
        .ok()
        .flatten()
}

pub fn render_remote_avatar<V: 'static>(
    url: Option<&str>,
    size_px: f32,
    is_default: bool,
    cx: &Context<V>,
) -> AnyElement {
    let border_col = if is_default {
        ACCENT_RED
    } else {
        border_hairline()
    };

    let Some(url) = url.filter(|u| !u.trim().is_empty()) else {
        return div()
            .size(px(size_px))
            .rounded_full()
            .bg(theme::bg_canvas())
            .border_1()
            .border_color(border_col)
            .flex()
            .items_center()
            .justify_center()
            .flex_none()
            .child(themed_icon(
                icon!(user),
                (size_px * 0.45).clamp(12.0, 36.0),
                text_secondary().into(),
            ))
            .into_any_element();
    };

    if let Some(png_bytes) = load_remote_image(url, cx) {
        img(encoded_png(png_bytes.clone()))
            .render_to_bounds()
            .size(px(size_px))
            .rounded_full()
            .border_1()
            .border_color(border_col)
            .object_fit(ObjectFit::Cover)
            .flex_none()
            .into_any_element()
    } else {
        div()
            .size(px(size_px))
            .rounded_full()
            .bg(theme::bg_canvas())
            .border_1()
            .border_color(border_col)
            .flex()
            .items_center()
            .justify_center()
            .flex_none()
            .child(themed_icon(
                icon!(user),
                (size_px * 0.45).clamp(12.0, 36.0),
                text_secondary().into(),
            ))
            .into_any_element()
    }
}

/// Spawns a background fetch without waking any view. Kept for fire-and-forget warmers;
/// render paths should prefer the notifying `load_remote_image` so covers appear as soon
/// as their bytes land.
pub fn fetch_detached(url: &str) {
    if get_cached(url).is_some() || failed_recently(url) {
        return;
    }
    if let Some(owner) = claim_flight(url)
        && let Ok(handle) = crate::runtime::io_handle()
    {
        let url = url.to_string();
        handle.spawn(async move {
            let _owner = owner;
            let _ = load_or_fetch(url).await;
        });
    }
}

pub fn prefetch_urls<V: 'static>(urls: Vec<String>, cx: &mut Context<V>) {
    let mut seen = HashSet::new();
    let urls_to_fetch: Vec<String> = urls
        .into_iter()
        .filter(|url| {
            !url.trim().is_empty()
                && get_cached(url).is_none()
                && !failed_recently(url)
                && seen.insert(url.clone())
        })
        .take(PREFETCH_VISIBLE_LIMIT)
        .collect();
    if urls_to_fetch.is_empty() {
        return;
    }

    // Warm only the first-screen working set. Two small batches can overlap without turning a
    // 100-track playlist into 100 background image jobs. Each batch triggers one repaint when its
    // bytes are resident, so visible covers appear progressively without per-image root churn.
    for batch in urls_to_fetch.chunks(PREFETCH_BATCH_SIZE) {
        let batch = batch.to_vec();
        let task = gpui_tokio::Tokio::spawn_result(cx, async move {
            for url in batch {
                if let Some(_owner) = claim_flight(&url) {
                    let _ = load_or_fetch(url).await;
                }
            }
            Ok(())
        });

        cx.spawn(async move |this, cx| {
            let _ = task.await;
            let _ = this.update(cx, |_, cx| {
                cx.notify();
            });
        })
        .detach();
    }
}

pub fn render_remote_cover<V: 'static>(
    url: Option<&str>,
    width_px: f32,
    height_px: f32,
    rounded_px: f32,
    cx: &Context<V>,
) -> AnyElement {
    render_remote_cover_scoped(url, width_px, height_px, rounded_px, true, None, cx)
}

/// Use only resident pixels when the home snapshot is still read-only.
pub(super) fn render_remote_cover_scoped<V: 'static>(
    url: Option<&str>,
    width_px: f32,
    height_px: f32,
    rounded_px: f32,
    allow_fetch: bool,
    retained_id: Option<&'static str>,
    cx: &Context<V>,
) -> AnyElement {
    let Some(url) = url.filter(|u| !u.trim().is_empty()) else {
        return div()
            .w(px(width_px))
            .h(px(height_px))
            .rounded(px(rounded_px))
            .bg(theme::bg_canvas())
            .border_1()
            .border_color(border_hairline())
            .flex()
            .items_center()
            .justify_center()
            .flex_none()
            .child(themed_icon(
                icon!(music),
                (width_px * 0.3).clamp(14.0, 48.0),
                text_secondary().into(),
            ))
            .into_any_element();
    };

    if let Some(png_bytes) = get_cached(url) {
        let cover = img(encoded_png(png_bytes))
            .render_to_bounds()
            .w(px(width_px))
            .h(px(height_px))
            .rounded(px(rounded_px))
            .object_fit(ObjectFit::Cover)
            .flex_none();
        match retained_id {
            Some(id) => cover.id(id).into_any_element(),
            None => cover.into_any_element(),
        }
    } else {
        if allow_fetch {
            request_remote_image(url, cx.weak_entity(), cx);
        }
        div()
            .w(px(width_px))
            .h(px(height_px))
            .rounded(px(rounded_px))
            .bg(theme::bg_canvas())
            .border_1()
            .border_color(border_hairline())
            .flex()
            .items_center()
            .justify_center()
            .flex_none()
            .child(themed_icon(
                icon!(music),
                (width_px * 0.3).clamp(14.0, 48.0),
                text_secondary().into(),
            ))
            .into_any_element()
    }
}

/// `render_remote_cover` twin for item closures that only receive `&mut App` (e.g.
/// `uniform_list` items): wakes `sink` instead of a render context.
pub fn render_remote_cover_with_sink<V: 'static>(
    url: Option<&str>,
    width_px: f32,
    height_px: f32,
    rounded_px: f32,
    sink: &gpui::WeakEntity<V>,
    cx: &mut App,
) -> AnyElement {
    let placeholder = || {
        div()
            .w(px(width_px))
            .h(px(height_px))
            .rounded(px(rounded_px))
            .bg(theme::bg_canvas())
            .border_1()
            .border_color(border_hairline())
            .flex()
            .items_center()
            .justify_center()
            .flex_none()
            .child(themed_icon(
                icon!(music),
                (width_px * 0.3).clamp(14.0, 48.0),
                text_secondary().into(),
            ))
            .into_any_element()
    };

    let Some(url) = url.filter(|u| !u.trim().is_empty()) else {
        return placeholder();
    };

    if let Some(png_bytes) = get_cached(url) {
        img(encoded_png(png_bytes.clone()))
            .render_to_bounds()
            .w(px(width_px))
            .h(px(height_px))
            .rounded(px(rounded_px))
            .object_fit(ObjectFit::Cover)
            .flex_none()
            .into_any_element()
    } else {
        request_remote_image(url, sink.clone(), cx);
        placeholder()
    }
}

/// Full-bleed cover for absolutely-positioned card backgrounds (`inset_0` containers).
///
/// The image and its placeholder both stretch to the container, so fluid-width cards never
/// expose an uncovered strip the overlay scrims would paint over.
pub fn render_remote_cover_fill<V: 'static>(
    url: Option<&str>,
    rounded_px: f32,
    cx: &Context<V>,
) -> AnyElement {
    let placeholder = |icon_size: f32| {
        div()
            .size_full()
            .rounded(px(rounded_px))
            .bg(theme::bg_canvas())
            .flex()
            .items_center()
            .justify_center()
            .child(themed_icon(icon!(music), icon_size, text_secondary().into()))
            .into_any_element()
    };

    let Some(url) = url.filter(|u| !u.trim().is_empty()) else {
        return placeholder(48.0);
    };

    if let Some(png_bytes) = get_cached(url) {
        img(encoded_png(png_bytes.clone()))
            .absolute()
            .inset_0()
            .size_full()
            .rounded(px(rounded_px))
            .object_fit(ObjectFit::Cover)
            .into_any_element()
    } else {
        request_remote_image(url, cx.weak_entity(), cx);
        placeholder(48.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_cover_promotes_to_selected_cache_without_changing_original() {
        let root = std::env::temp_dir().join(format!(
            "yinqidao-cover-directory-{}-{}", std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        let active = root.join("custom/app/images");
        let legacy = root.join("default/app/images");
        fs::create_dir_all(&active).unwrap();
        fs::create_dir_all(&legacy).unwrap();
        let file = "0123456789abcdef.png";
        let expected = b"\x89PNG\r\n\x1a\nfixture";
        let previous = legacy.join(file);
        fs::write(&previous, expected).unwrap();
        let old_mtime = fs::metadata(&previous).unwrap().modified().unwrap();
        let paths = ImageDiskRoots { active: active.clone(), fallback: Some(legacy) };
        assert_eq!(paths.read(file).as_deref(), Some(expected.as_slice()));
        assert_eq!(fs::read(active.join(file)).unwrap(), expected);
        assert_eq!(fs::metadata(&previous).unwrap().modified().unwrap(), old_mtime);
        assert_eq!(fs::read(&previous).unwrap(), expected);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn mem_cache_evicts_oldest_beyond_cap() {
        let mut cache = MemCache::default();
        for i in 0..(MEM_CACHE_MAX_ENTRIES + 8) {
            cache.insert(format!("u{i}"), Arc::from(&b"x"[..]));
        }
        assert_eq!(cache.map.len(), MEM_CACHE_MAX_ENTRIES);
        assert!(!cache.map.contains_key("u0"));
        assert!(
            cache
                .map
                .contains_key(&format!("u{}", MEM_CACHE_MAX_ENTRIES + 7))
        );

        // 重复插入既有键不应在驱逐序中产生重复条目。
        cache.insert("u1".into(), Arc::from(&b"y"[..]));
        assert_eq!(
            cache
                .order
                .iter()
                .filter(|url| url.as_str() == "u1")
                .count(),
            1
        );
        assert_eq!(cache.order.len(), MEM_CACHE_MAX_ENTRIES);
    }

    #[test]
    fn encoded_png_reuses_the_same_bytes_source() {
        let bytes: Arc<[u8]> = Arc::from(&b"\x89PNG\r\n\x1a\ncached"[..]);
        let first = encoded_png(bytes.clone());
        let second = encoded_png(bytes);
        assert_eq!(first, second);
    }

    #[test]
    fn failed_remote_image_is_suppressed_until_cleared() {
        let url = "https://example.invalid/missing-cover.png";
        clear_failed(url);
        assert!(!failed_recently(url));
        mark_failed(url);
        assert!(failed_recently(url));
        clear_failed(url);
        assert!(!failed_recently(url));
    }
}
