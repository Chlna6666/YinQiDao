use std::{
    cell::Cell,
    f32::consts::{FRAC_PI_2, TAU},
    fs,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use gpui::{
    App, Bounds, Context, Corners, ImagePixelFormat, IntoElement, MouseButton, Pixels, RenderImage,
    WeakEntity, canvas, div, prelude::*, px, rgb,
};

use super::{shell::MusicApp, theme};
use crate::i18n::text;

const RING_SIZE: f32 = 146.0;
const RING_RADIUS: f32 = 57.0;
const RING_WIDTH: f32 = 14.0;
const RESCAN_INTERVAL: Duration = Duration::from_secs(60);
const MAX_VISITS: usize = 200_000;
const MAX_DEPTH: usize = 8;

#[derive(Clone, Copy)]
struct CacheKind {
    path: &'static str,
    key: &'static str,
    label: &'static str,
    color: u32,
}

const KINDS: [CacheKind; 4] = [
    CacheKind {
        path: "app/images",
        key: "chart-usage-images",
        label: "在线封面",
        color: 0x426edc,
    },
    CacheKind {
        path: "app/artwork",
        key: "chart-usage-artwork",
        label: "本地封面",
        color: 0x028769,
    },
    CacheKind {
        path: "app/playback",
        key: "chart-usage-metadata",
        label: "歌词与播放资料",
        color: 0x8e52b7,
    },
    CacheKind {
        path: "plugins/streams",
        key: "chart-usage-streams",
        label: "在线播放音频",
        color: 0xca651a,
    },
];

#[derive(Clone, Copy, Default)]
struct Usage {
    bytes: [u64; KINDS.len()],
    partial: bool,
}

impl Usage {
    fn total(self) -> u64 {
        self.bytes.into_iter().fold(0, u64::saturating_add)
    }

    fn segments(self) -> [(f32, f32); KINDS.len()] {
        let total = self.total();
        let mut offset = 0.0;
        self.bytes.map(|bytes| {
            let span = if total == 0 {
                0.0
            } else {
                (bytes as f64 / total as f64 * f64::from(TAU)) as f32
            };
            let start = offset;
            offset += span;
            (start, offset.min(TAU))
        })
    }

    fn hit(self, dx: f32, dy: f32) -> Option<usize> {
        if (dx.hypot(dy) - RING_RADIUS).abs() > RING_WIDTH / 2.0 + 4.0 {
            return None;
        }
        let angle = (dy.atan2(dx) + FRAC_PI_2).rem_euclid(TAU);
        self.segments()
            .iter()
            .position(|&(from, to)| angle >= from && angle < to)
    }
}

#[derive(Default)]
struct ChartState {
    root: PathBuf,
    usage: Option<Usage>,
    selected: Option<usize>,
    started_at: Option<Instant>,
    in_flight: bool,
    generation: u64,
    ring_image: Option<(RingRasterKey, Arc<RenderImage>)>,
    ring_in_flight: bool,
}

impl gpui::Global for ChartState {}

pub(super) fn render(app: &MusicApp, cx: &mut Context<MusicApp>) -> gpui::AnyElement {
    let root = &app.active_cache_root;
    if !cx.has_global::<ChartState>() {
        cx.set_global(ChartState::default());
    }
    let should_scan = {
        let state = cx.global::<ChartState>();
        state.root != *root
            || (!state.in_flight
                && state
                    .started_at
                    .is_none_or(|time| time.elapsed() >= RESCAN_INTERVAL))
    };
    if should_scan {
        refresh(root.clone(), cx);
    }
    let state = cx.global::<ChartState>();
    let usage = state.usage;
    let selected = state.selected;
    let running = state.in_flight;
    let visible = usage.unwrap_or_default();
    let amount = selected.map_or_else(|| visible.total(), |index| visible.bytes[index]);
    let selection_name = selected.map_or_else(
        || text("chart-usage-total", "缓存合计"),
        |index| text(KINDS[index].key, KINDS[index].label),
    );
    let root = root.clone();
    let header = div()
        .flex()
        .items_center()
        .justify_between()
        .gap_3()
        .child(
            div()
                .text_sm()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .child(text("chart-usage-title", "缓存占用")),
        )
        .child(
            div()
                .id("storage-chart-refresh")
                .px_3()
                .py_1()
                .rounded_full()
                .border_1()
                .border_color(theme::border_card())
                .text_xs()
                .text_color(theme::text_secondary())
                .cursor_pointer()
                .focusable()
                .tab_stop(true)
                .hover(|s| s.bg(theme::bg_hover()))
                .child(if running {
                    text("chart-usage-scanning", "统计中…")
                } else {
                    text("chart-usage-refresh", "刷新")
                })
                .on_click(cx.listener(move |_, _, _, cx| {
                    if !cx.global::<ChartState>().in_flight {
                        refresh(root.clone(), cx);
                        cx.notify();
                    }
                })),
        );

    let bounds = Rc::new(Cell::new(None::<Bounds<Pixels>>));
    let prepaint_bounds = bounds.clone();
    let track = theme::border_card();
    let track = [track.r, track.g, track.b, track.a].map(|channel| (channel * 255.0).round() as u8);
    let sink = cx.weak_entity();
    let circle = canvas(
        move |bounds, window, cx| {
            prepaint_bounds.set(Some(bounds));
            ring_image(
                RingRasterKey {
                    edge: ring_edge(f32::from(bounds.size.width), window.scale_factor()),
                    bytes: visible.bytes,
                    selected,
                    track,
                },
                sink,
                cx,
            )
        },
        |bounds, image, window, _| {
            if let Some(image) = image {
                let _ = window.paint_image(bounds, Corners::default(), image, 0, false);
            }
        },
    )
    .size_full();
    let ring = div()
        .id("storage-chart-ring")
        .relative()
        .size(px(RING_SIZE))
        .flex_shrink_0()
        .child(circle)
        .child(
            div()
                .absolute()
                .inset_0()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_1()
                .child(div().text_sm().font_weight(gpui::FontWeight::BOLD).child(
                    if usage.is_some() {
                        format_bytes(amount)
                    } else {
                        "…".into()
                    },
                ))
                .child(
                    div()
                        .text_xs()
                        .text_color(theme::text_secondary())
                        .child(selection_name),
                ),
        )
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |_, event: &gpui::MouseDownEvent, _, cx| {
                let Some(b) = bounds.get() else {
                    return;
                };
                let dx = f32::from(event.position.x - b.left()) - RING_SIZE / 2.0;
                let dy = f32::from(event.position.y - b.top()) - RING_SIZE / 2.0;
                if let Some(index) = visible.hit(dx, dy) {
                    select(index, cx);
                } else if dx.hypot(dy) < RING_RADIUS - RING_WIDTH
                    && cx.global::<ChartState>().selected.is_some()
                {
                    cx.global_mut::<ChartState>().selected = None;
                    cx.notify();
                }
            }),
        );

    let mut legend = div().flex().flex_col().gap_1().flex_1().min_w(px(186.0));
    for (index, kind) in KINDS.iter().enumerate() {
        let amount = visible.bytes[index];
        let pct = if visible.total() == 0 {
            0.0
        } else {
            amount as f64 * 100.0 / visible.total() as f64
        };
        let detail = if usage.is_some() {
            format!("{} · {:.0}%", format_bytes(amount), pct)
        } else {
            "…".into()
        };
        legend = legend.child(
            div()
                .id(("storage-chart-type", index))
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .px_2()
                .py_1p5()
                .rounded_md()
                .border_1()
                .border_color(if selected == Some(index) {
                    rgb(kind.color)
                } else {
                    theme::border_card()
                })
                .when(selected == Some(index), |row| row.bg(theme::bg_hover()))
                .cursor_pointer()
                .focusable()
                .tab_stop(true)
                .hover(|s| s.bg(theme::bg_hover()))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(div().size(px(9.0)).rounded_full().bg(rgb(kind.color)))
                        .child(div().text_xs().child(text(kind.key, kind.label))),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(theme::text_secondary())
                        .child(detail),
                )
                .on_click(cx.listener(move |_, _, _, cx| select(index, cx))),
        );
    }

    div()
        .flex()
        .flex_col()
        .gap_3()
        .py_2()
        .child(header)
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_4()
                .child(ring)
                .child(legend),
        )
        .child(
            div()
                .text_xs()
                .text_color(theme::text_secondary())
                .child(if visible.partial {
                    text(
                        "chart-usage-partial",
                        "部分目录无法统计，图中只计入已读取的缓存。",
                    )
                } else {
                    text(
                        "chart-usage-note",
                        "只统计当前目录中的可重建缓存，不包含已下载音乐。",
                    )
                }),
        )
        .into_any_element()
}

fn select(index: usize, cx: &mut Context<MusicApp>) {
    let state = cx.global_mut::<ChartState>();
    state.selected = if state.selected == Some(index) {
        None
    } else {
        Some(index)
    };
    cx.notify();
}

fn refresh(root: PathBuf, cx: &mut Context<MusicApp>) {
    let state = cx.global_mut::<ChartState>();
    if state.root != root {
        state.root = root.clone();
        state.usage = None;
        state.selected = None;
    }
    state.in_flight = true;
    state.started_at = Some(Instant::now());
    state.generation = state.generation.wrapping_add(1);
    let generation = state.generation;
    let task = cx
        .background_executor()
        .spawn(async move { collect_usage(&root) });
    cx.spawn(async move |app, cx| {
        let usage = task.await;
        let _ = app.update(cx, |_, cx| {
            let state = cx.global_mut::<ChartState>();
            if state.generation == generation {
                state.in_flight = false;
                state.usage = Some(usage);
                cx.notify();
            }
        });
    })
    .detach();
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct RingRasterKey {
    edge: u32,
    bytes: [u64; KINDS.len()],
    selected: Option<usize>,
    track: [u8; 4],
}

fn ring_edge(logical_size: f32, scale: f32) -> u32 {
    (logical_size * scale).round().clamp(1.0, 768.0) as u32
}

fn ring_image(
    key: RingRasterKey,
    sink: WeakEntity<MusicApp>,
    cx: &mut App,
) -> Option<Arc<RenderImage>> {
    let state = cx.global_mut::<ChartState>();
    let previous = state.ring_image.as_ref();
    let image = previous.map(|(_, image)| Arc::clone(image));
    if state.ring_in_flight || previous.is_some_and(|(last, _)| *last == key) {
        return image;
    }
    state.ring_in_flight = true;

    // The bitmap's identity is stable between usage, selection, theme and DPI changes.
    // Never rasterize or encode images on the GPUI foreground thread.
    let task = cx.background_executor().spawn(async move {
        RenderImage::from_raw_pixels(
            key.edge, key.edge, ImagePixelFormat::Rgba8, raster_ring(key),
        ).ok().map(Arc::new)
    });
    cx.spawn(async move |cx: &mut gpui::AsyncApp| {
        let image = task.await;
        let _ = cx.update(|cx| {
            let state = cx.global_mut::<ChartState>();
            state.ring_in_flight = false;
            if let Some(image) = image {
                state.ring_image = Some((key, image));
            }
            if let Some(sink) = sink.upgrade() {
                sink.update(cx, |_, cx| cx.notify());
            }
        });
    }).detach();
    image
}

type Premultiplied = [f32; 4];

fn premultiply(color: [u8; 4], opacity: f32) -> Premultiplied {
    let alpha = f32::from(color[3]) / 255.0 * opacity;
    [
        f32::from(color[0]) / 255.0 * alpha,
        f32::from(color[1]) / 255.0 * alpha,
        f32::from(color[2]) / 255.0 * alpha,
        alpha,
    ]
}

fn over(front: Premultiplied, back: Premultiplied) -> Premultiplied {
    std::array::from_fn(|index| front[index] + back[index] * (1.0 - front[3]))
}

struct RasterSpan {
    start_ray: (f32, f32),
    end_ray: (f32, f32),
    full: bool,
    reflex: bool,
    inner_squared: f32,
    outer_squared: f32,
    overlay: Premultiplied,
    filled: Premultiplied,
}

impl RasterSpan {
    fn contains(&self, x: f32, y: f32, radius_squared: f32) -> bool {
        if !(self.inner_squared..=self.outer_squared).contains(&radius_squared) {
            return false;
        }
        let past_start = self.start_ray.0 * y - self.start_ray.1 * x >= 0.0;
        let before_end = x * self.end_ray.1 - y * self.end_ray.0 >= 0.0;
        self.full || if self.reflex {
            past_start || before_end
        } else {
            past_start && before_end
        }
    }
}

fn raster_ring(key: RingRasterKey) -> Vec<u8> {
    const SAMPLES: u32 = 4;
    let track = premultiply(key.track, 1.0);
    let usage = Usage { bytes: key.bytes, partial: false };
    let ray = |angle: f32| {
        let (sin, cos) = angle.sin_cos();
        (sin, -cos)
    };
    let radius_bounds = |width: f32| (
        (RING_RADIUS - width / 2.0).powi(2),
        (RING_RADIUS + width / 2.0).powi(2),
    );
    let spans: Vec<_> = usage.segments().into_iter().enumerate().filter_map(|(index, (start, end))| {
        let span = end - start;
        if span <= 0.0 {
            return None;
        }
        let full = span >= TAU - 0.001;
        let gap = if full { 0.0 } else { 0.022_f32.min(span * 0.18) };
        let width = RING_WIDTH + if key.selected == Some(index) { 3.0 } else { 0.0 };
        let (inner_squared, outer_squared) = radius_bounds(width);
        let [_, r, g, b] = KINDS[index].color.to_be_bytes();
        let opacity = if key.selected.is_some_and(|item| item != index) { 0.4 } else { 1.0 };
        let overlay = premultiply([r, g, b, 255], opacity);
        Some(RasterSpan {
            start_ray: ray(start + gap),
            end_ray: ray(end - gap),
            full,
            reflex: span - 2.0 * gap > TAU / 2.0,
            inner_squared,
            outer_squared,
            overlay,
            filled: over(overlay, track),
        })
    }).collect();
    let (track_inner, track_outer) = radius_bounds(RING_WIDTH);
    let (clip_inner, clip_outer) = radius_bounds(RING_WIDTH + 3.0);
    let scale = RING_SIZE / key.edge as f32;
    let area = (SAMPLES * SAMPLES) as f32;
    let origin = RING_SIZE / 2.0;
    let sample_axis: Vec<_> = (0..key.edge * SAMPLES).map(|i| {
        (i as f32 + 0.5) * (scale / SAMPLES as f32) - origin
    }).collect();
    let mut pixels = vec![0; key.edge as usize * key.edge as usize * 4];
    for (py, ys) in sample_axis.chunks_exact(SAMPLES as usize).enumerate() {
        for (px, xs) in sample_axis.chunks_exact(SAMPLES as usize).enumerate() {
            let mut sum = [0.0; 4];
            for &y in ys {
                for &x in xs {
                    let radius_squared = x * x + y * y;
                    if !(clip_inner..=clip_outer).contains(&radius_squared) {
                        continue;
                    }
                    let in_track = (track_inner..=track_outer).contains(&radius_squared);
                    let sample = match spans.iter().find(|span| span.contains(x, y, radius_squared)) {
                        Some(span) if in_track => span.filled,
                        Some(span) => span.overlay,
                        None if in_track => track,
                        None => continue,
                    };
                    for (total, value) in sum.iter_mut().zip(sample) {
                        *total += value;
                    }
                }
            }
            if sum[3] > 0.0 {
                let index = (py * key.edge as usize + px) * 4;
                for channel in 0..3 {
                    // Average premultiplied samples; convert back to straight RGBA for GPUI.
                    pixels[index + channel] = (sum[channel] / sum[3] * 255.0).round() as u8;
                }
                pixels[index + 3] = (sum[3] / area * 255.0).round() as u8;
            }
        }
    }
    pixels
}

fn format_bytes(bytes: u64) -> String {
    for (divisor, unit) in [(1 << 30, "GiB"), (1 << 20, "MiB"), (1 << 10, "KiB")] {
        if bytes >= divisor {
            return format!("{:.1} {unit}", bytes as f64 / divisor as f64);
        }
    }
    format!("{bytes} B")
}

fn collect_usage(root: &Path) -> Usage {
    let mut result = Usage::default();
    let mut visits_left = MAX_VISITS;
    for (index, kind) in KINDS.iter().enumerate() {
        let mut path = root.to_path_buf();
        if !readable_directory(&path, &mut result.partial) {
            break;
        }
        let mut inside = true;
        for subdir in kind.path.split('/') {
            path.push(subdir);
            if !readable_directory(&path, &mut result.partial) {
                inside = false;
                break;
            }
        }
        if inside {
            result.bytes[index] = directory_bytes(&path, 0, &mut visits_left, &mut result.partial);
        }
    }
    result
}

fn readable_directory(path: &Path, partial: &mut bool) -> bool {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() && !linked(&metadata) => true,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        _ => {
            *partial = true;
            false
        }
    }
}

fn linked(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x400 != 0 {
            return true;
        }
    }
    metadata.file_type().is_symlink()
}

fn directory_bytes(path: &Path, depth: usize, visits_left: &mut usize, partial: &mut bool) -> u64 {
    if depth >= MAX_DEPTH || *visits_left == 0 {
        *partial = true;
        return 0;
    }
    let Ok(entries) = fs::read_dir(path) else {
        *partial = true;
        return 0;
    };
    let mut size = 0_u64;
    for entry in entries {
        if *visits_left == 0 {
            *partial = true;
            break;
        }
        *visits_left -= 1;
        let Ok(entry) = entry else {
            *partial = true;
            continue;
        };
        let Ok(metadata) = fs::symlink_metadata(entry.path()) else {
            *partial = true;
            continue;
        };
        if linked(&metadata) {
            *partial = true;
        } else if metadata.is_file() {
            size = size.saturating_add(metadata.len());
        } else if metadata.is_dir() {
            size = size.saturating_add(directory_bytes(
                &entry.path(),
                depth + 1,
                visits_left,
                partial,
            ));
        }
    }
    size
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_has_fractional_inner_and_outer_coverage_at_standard_and_hidpi_scales() {
        for (scale, expected) in [(1.0, 146), (1.25, 183), (2.0, 292)] {
            let edge = ring_edge(RING_SIZE, scale);
            assert_eq!(edge, expected);
            let pixels = raster_ring(RingRasterKey {
                edge, bytes: [1, 0, 0, 0], selected: None, track: [55, 56, 57, 255],
            });
            let size = edge as usize;
            let center = size / 2;
            let alpha = |x: usize, y: usize| pixels[(y * size + x) * 4 + 3];
            let radial_pixels = |radius: f32| (radius * edge as f32 / RING_SIZE).round() as usize;
            assert_eq!(alpha(center, center), 0);
            assert_eq!(alpha(0, 0), 0);
            assert_eq!(alpha(center + radial_pixels(RING_RADIUS), center), 255);
            for radius in [RING_RADIUS - RING_WIDTH / 2.0, RING_RADIUS + RING_WIDTH / 2.0] {
                // Count fractional coverage around the whole edge. A single axis/ray can
                // legitimately line up with the subpixel grid and produce a solid transition.
                let logical_pixel = RING_SIZE / edge as f32;
                let count = pixels.chunks_exact(4).enumerate().filter(|(index, pixel)| {
                    let x = (index % size) as f32 + 0.5 - edge as f32 / 2.0;
                    let y = (index / size) as f32 + 0.5 - edge as f32 / 2.0;
                    (x.hypot(y) * logical_pixel - radius).abs() <= logical_pixel
                        && matches!(pixel[3], 1..=254)
                }).count();
                assert!(count > 8, "scale {scale}, radius {radius}: only {count} mixed pixels");
            }
        }
    }

    #[test]
    fn raster_span_colors_follow_hit_testing_and_selection() {
        let edge = ring_edge(RING_SIZE, 1.0);
        let key = RingRasterKey {
            edge, bytes: [10, 0, 1, 0], selected: Some(0), track: [210, 210, 210, 255],
        };
        let pixels = raster_ring(key);
        let size = edge as usize;
        let center = size / 2;
        let color = |x: usize, y: usize| &pixels[(y * size + x) * 4..][..4];
        let usage = Usage { bytes: key.bytes, partial: false };
        assert_eq!(usage.hit(RING_RADIUS, 0.0), Some(0));
        assert_eq!(color(center + 57, center), &[0x42, 0x6e, 0xdc, 255]);
        // Zero-width sectors are not colored and 0.4-opacity dimming remains on the smaller arc.
        let angle = TAU * 0.955;
        let x = RING_RADIUS * angle.sin();
        let y = -RING_RADIUS * angle.cos();
        assert_eq!(usage.hit(x, y), Some(2));
        assert_eq!(color((center as f32 + x) as usize, (center as f32 + y) as usize),
            &[183, 159, 199, 255]);
    }

    #[test]
    fn hit_testing_ignores_center_and_zero_sections() {
        let usage = Usage {
            bytes: [10, 0, 10, 0],
            partial: false,
        };
        assert_eq!(usage.hit(RING_RADIUS, 0.0), Some(0));
        assert_eq!(usage.hit(-RING_RADIUS, 0.0), Some(2));
        assert_eq!(usage.hit(0.0, 0.0), None);
        assert_eq!(Usage::default().hit(RING_RADIUS, 0.0), None);
    }

    #[test]
    fn usage_counts_only_managed_folders() {
        let path = std::env::temp_dir().join(format!(
            "yinqidao-chart-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let image = path.join("app/images");
        let outside = path.join("Downloads");
        fs::create_dir_all(&image).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(image.join("cache.webp"), b"123").unwrap();
        fs::write(outside.join("music.mp3"), b"excluded").unwrap();
        let usage = collect_usage(&path);
        assert_eq!(usage.bytes, [3, 0, 0, 0]);
        assert!(!usage.partial);
        fs::remove_file(image.join("cache.webp")).unwrap();
        fs::remove_file(outside.join("music.mp3")).unwrap();
        fs::remove_dir(image).unwrap();
        fs::remove_dir(path.join("app")).unwrap();
        fs::remove_dir(outside).unwrap();
        fs::remove_dir(path).unwrap();
    }
}
