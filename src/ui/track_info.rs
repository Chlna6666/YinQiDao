use std::{fs, path::Path, time::UNIX_EPOCH};

use gpui::{AnyElement, Context, IntoElement, div, point, prelude::*, px};
use lucide_gpui::icon;

use crate::{
    model::Track,
    ui::{
        components::{
            dialog::DialogTheme,
            scrollbar::{scrollbar_geometry, scrollbar_progress_for_pointer},
        },
        shell::MusicApp,
        theme::themed_icon,
    },
};

/// Detailed, read-only information for the currently playing track. Rows with
/// no source data stay present but blank on purpose; provider metadata is never
/// guessed or filled with placeholders.
pub(crate) fn render(app: &MusicApp, cx: &mut Context<MusicApp>) -> AnyElement {
    let track = app.snapshot.current_track.as_ref();
    let online = track.and_then(|track| {
        app.online_remote_tracks
            .get(&track.id)
            .map(|(route, remote)| (route, &remote.source))
            .or_else(|| {
                app.online_playback_meta
                    .get(&track.id)
                    .map(|(route, source, _)| (route, source))
            })
    });
    let online_route = online.map(|(route, _)| route);
    let source = match (track, online_route) {
        (Some(_), Some(route)) => {
            let labels = crate::plugin::management::provider_display_labels();
            let provider = labels
                .get(&route.provider_id)
                .map(String::as_str)
                .unwrap_or(&route.provider_id);
            format!("插件 · {provider} ({})", route.plugin_id)
        }
        (Some(track), None) if track.path.to_string_lossy().starts_with("remote://") => {
            crate::i18n::text("ui-plugin-online-stream-78f54b","插件 · 在线播放").to_owned()
        }
        (Some(_), None) => crate::i18n::text("ui-local-file-57e88a","本地文件").to_owned(),
        (None, _) => String::new(),
    };

    let rows = vec![
        (crate::i18n::text("ui-source-a488e9","来源"), source),
        (
            crate::i18n::text("ui-url-path-499c63", "URL / 路径"),
            track
                .map(|track| track_location(track, online))
                .unwrap_or_default(),
        ),
        (
            crate::i18n::text("ui-filename-a6e48a","文件名"),
            track
                .map(|track| file_name(track, online.is_some()))
                .unwrap_or_default(),
        ),
        (
            crate::i18n::text("ui-track-title-7ec515","歌曲名"),
            track.map(|track| track.title.clone()).unwrap_or_default(),
        ),
        (
            crate::i18n::text("ui-artist-810452","艺术家"),
            track.map(|track| track.artist.clone()).unwrap_or_default(),
        ),
        (
            crate::i18n::text("ui-album-9e0707","专辑"),
            track.map(|track| track.album.clone()).unwrap_or_default(),
        ),
        (
            crate::i18n::text("ui-genre-05803f","流派"),
            track
                .and_then(|track| track.genre.clone())
                .unwrap_or_default(),
        ),
        (crate::i18n::text("ui-actual-quality-2d071e","实际音质"), track.map(actual_quality).unwrap_or_default()),
        (
            crate::i18n::text("ui-track-duration-37c38b","音频长度"),
            track
                .map(|track| format_duration(track.duration_ms))
                .unwrap_or_default(),
        ),
        (
            crate::i18n::text("ui-date-70d0c1","日期"),
            track
                .map(|track| track_date(track, online.is_some()))
                .unwrap_or_default(),
        ),
        (crate::i18n::text("ui-file-size-b9bf69","文件大小"), track.map(file_size).unwrap_or_default()),
        (
            crate::i18n::text("ui-track-id-a2b8cf","曲目 ID"),
            track.map(|track| track.id.to_string()).unwrap_or_default(),
        ),
    ];
    let estimated_content_height = rows.len() as f32 * INFO_ROW_ESTIMATE;
    let dialog = DialogTheme::dark();

    div()
        .id("global-modal-backdrop")
        .absolute()
        .inset_0()
        .occlude()
        .bg(dialog.backdrop)
        .flex()
        .items_center()
        .justify_center()
        .p_6()
        .on_mouse_move(|_, _, cx| cx.stop_propagation())
        .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
        .on_mouse_down(
            gpui::MouseButton::Left,
            cx.listener(|app, _, _, cx| {
                cx.stop_propagation();
                app.close_modal(cx);
            }),
        )
        .child(
            div()
                .id("track-info-modal")
                .occlude()
                .w(px(520.0))
                .max_w_full()
                .max_h(px(560.0))
                .rounded_2xl()
                .bg(dialog.surface)
                .border_1()
                .border_color(dialog.border)
                .when(crate::ui::theme::BOX_SHADOWS_ENABLED, |element| element.shadow_lg())
                .p_5()
                .flex()
                .flex_col()
                .gap_4()
                .on_mouse_move(|_, _, cx| cx.stop_propagation())
                .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
                .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                .child(
                    div()
                        .flex()
                        .items_start()
                        .justify_between()
                        .gap_4()
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(
                                    div()
                                        .text_lg()
                                        .font_weight(gpui::FontWeight::BOLD)
                                        .text_color(dialog.text_primary)
                                        .child(crate::i18n::text("ui-audio-details-739afc", "音频详细信息")),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(dialog.text_tertiary)
                                        .child(crate::i18n::text("ui-current-playback-stream-and-source-metadata-50a049", "当前实际播放流与来源元数据；缺失项留空")),
                                ),
                        )
                        .child(
                            div()
                                .id("track-info-close")
                                .p_1()
                                .rounded_full()
                                .cursor_pointer()
                                .hover(|style| style.bg(dialog.hover))
                                .child(themed_icon(icon!(x), 16.0, dialog.text_secondary))
                                .on_mouse_down(
                                    gpui::MouseButton::Left,
                                    cx.listener(|app, _, _, cx| app.close_modal(cx)),
                                ),
                        ),
                )
                .child(
                    div()
                        .relative()
                        .w_full()
                        .child(
                            div()
                                .id("track-info-scroll")
                                .flex()
                                .flex_col()
                                .max_h(px(360.0))
                                .min_h(px(0.0))
                                .overflow_y_scroll()
                                .when(!cfg!(target_os = "android"), |scroll| scroll.scrollbar_width(px(9.0)))
                                .track_scroll(&app.track_info_scroll)
                                .child(info_rows(rows, dialog)),
                        )
                        .children((!cfg!(target_os = "android")).then(|| {
                            track_info_scrollbar(app, estimated_content_height, dialog, cx)
                        })),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(dialog.text_quaternary)
                        .child(crate::i18n::text("ui-quality-is-estimated-from-codec-sample-rate-b4eb3e", "实际音质以当前解码文件的编码、采样率、声道与文件大小估算结果为准")),
                ),
        )
        .into_any_element()
}

const INFO_SCROLL_TRACK_INSET: f32 = 2.0;
const INFO_SCROLL_MIN_THUMB: f32 = 34.0;
const INFO_BODY_MAX_HEIGHT: f32 = 360.0;
const INFO_ROW_ESTIMATE: f32 = 36.0;

fn track_info_scrollbar(
    app: &MusicApp,
    estimated_content_height: f32,
    dialog: DialogTheme,
    cx: &mut Context<MusicApp>,
) -> AnyElement {
    let viewport = app.track_info_scroll.bounds();
    let actual_height = f32::from(viewport.size.height);
    let actual_max = f32::from(app.track_info_scroll.max_offset().height);
    let actual_offset = f32::from(app.track_info_scroll.offset().y);
    // ScrollHandle bounds arrive after the first paint. Until then, derive a
    // deterministic thumb from the row count so overflow is never invisible.
    let (viewport_height, max_offset, offset) = if actual_max > 0.5 {
        (actual_height, actual_max, actual_offset)
    } else if estimated_content_height > INFO_BODY_MAX_HEIGHT {
        (
            INFO_BODY_MAX_HEIGHT,
            estimated_content_height - INFO_BODY_MAX_HEIGHT,
            0.0,
        )
    } else {
        return div().into_any_element();
    };
    let Some(geometry) = scrollbar_geometry(
        viewport_height,
        max_offset,
        offset,
        INFO_SCROLL_TRACK_INSET,
        INFO_SCROLL_MIN_THUMB,
    ) else {
        return div().into_any_element();
    };

    let thumb = div()
        .absolute()
        .top(px(geometry.thumb_top))
        .right(px(2.0))
        .w(px(5.0))
        .h(px(geometry.thumb_height))
        .rounded_full()
        .bg(dialog.text_tertiary)
        .hover(|style| style.bg(dialog.text_secondary));

    div()
        .id("track-info-scrollbar")
        .absolute()
        .top(px(INFO_SCROLL_TRACK_INSET))
        .bottom(px(INFO_SCROLL_TRACK_INSET))
        .right_0()
        .w(px(9.0))
        .rounded_full()
        .cursor_pointer()
        .opacity(0.72)
        .hover(|style| style.opacity(1.0))
        .on_mouse_down(
            gpui::MouseButton::Left,
            cx.listener(|app, event: &gpui::MouseDownEvent, _, cx| {
                let viewport = app.track_info_scroll.bounds();
                let viewport_height = f32::from(viewport.size.height);
                let max_offset = f32::from(app.track_info_scroll.max_offset().height);
                let offset = f32::from(app.track_info_scroll.offset().y);
                if max_offset <= 0.5 {
                    return;
                }
                let Some(geometry) = scrollbar_geometry(
                    viewport_height,
                    max_offset,
                    offset,
                    INFO_SCROLL_TRACK_INSET,
                    INFO_SCROLL_MIN_THUMB,
                ) else {
                    return;
                };
                let local_y = f32::from(event.position.y)
                    - f32::from(viewport.top())
                    - INFO_SCROLL_TRACK_INSET;
                let Some(progress) = scrollbar_progress_for_pointer(
                    local_y,
                    geometry.track_height,
                    geometry.thumb_height,
                    geometry.thumb_height / 2.0,
                ) else {
                    return;
                };
                app.track_info_scroll
                    .set_offset(point(px(0.0), px(-progress * max_offset)));
                cx.stop_propagation();
                cx.notify();
            }),
        )
        .child(thumb)
        .into_any_element()
}

fn info_rows(rows: Vec<(&'static str, String)>, dialog: DialogTheme) -> AnyElement {
    let mut list = div().flex().flex_col();
    for (label, value) in rows {
        list = list.child(
            div()
                .flex()
                .items_start()
                .gap_4()
                .py_2()
                .border_b_1()
                .border_color(dialog.divider)
                .child(
                    div()
                        .w(px(72.0))
                        .flex_none()
                        .text_xs()
                        .text_color(dialog.text_tertiary)
                        .child(label),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .text_xs()
                        .text_color(dialog.text_primary)
                        .child(value),
                ),
        );
    }
    list.into_any_element()
}

fn track_location(
    track: &Track,
    online: Option<(
        &crate::plugin::abi::PluginRoute,
        &crate::plugin::abi::SourceTrackRef,
    )>,
) -> String {
    if let Some((route, source)) = online {
        return network_url(&route.provider_id, &source.source_id);
    }
    track.path.to_string_lossy().to_string()
}

fn network_url(provider_id: &str, source_id: &str) -> String {
    match provider_id {
        "netease" => format!("https://music.163.com/song?id={source_id}"),
        "qqmusic" => format!("https://y.qq.com/n/ryqq/songDetail/{source_id}"),
        _ => format!("plugin://{provider_id}/{source_id}"),
    }
}

fn file_name(track: &Track, online: bool) -> String {
    if online || track.path.to_string_lossy().starts_with("remote://") {
        return String::new();
    }
    track
        .path
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_default()
}

fn actual_quality(track: &Track) -> String {
    let codec = track.codec.trim();
    let known_codec = !codec.is_empty() && !codec.eq_ignore_ascii_case("remote");
    let mut parts = Vec::new();
    if known_codec {
        parts.push(codec.to_uppercase());
        if track.sample_rate > 0 {
            parts.push(format!("{:.1} kHz", f64::from(track.sample_rate) / 1000.0));
        }
        if track.channels > 0 {
            parts.push(format!("{} 声道", track.channels));
        }
    }
    if let Some(kbps) = estimated_bitrate_kbps(track) {
        parts.push(format!("{kbps} kbps"));
    }
    parts.join(" · ")
}

fn estimated_bitrate_kbps(track: &Track) -> Option<u64> {
    if track.duration_ms == 0 {
        return None;
    }
    let bytes = fs::metadata(&track.path).ok()?.len();
    let kbps = bytes.saturating_mul(8) / track.duration_ms.max(1);
    (kbps > 0).then_some(kbps)
}

fn file_size(track: &Track) -> String {
    let Ok(metadata) = fs::metadata(&track.path) else {
        return String::new();
    };
    let bytes = metadata.len() as f64;
    if bytes >= 1_048_576.0 {
        format!("{:.1} MB", bytes / 1_048_576.0)
    } else if bytes >= 1024.0 {
        format!("{:.0} KB", bytes / 1024.0)
    } else if bytes > 0.0 {
        format!("{bytes:.0} B")
    } else {
        String::new()
    }
}

fn track_date(track: &Track, online: bool) -> String {
    if let Some(year) = track.year.filter(|year| *year > 0) {
        return year.to_string();
    }
    if online || track.path.to_string_lossy().starts_with("remote://") {
        return String::new();
    }
    modified_date(&track.path).unwrap_or_default()
}

fn modified_date(path: &Path) -> Option<String> {
    let seconds = fs::metadata(path)
        .ok()?
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_secs();
    Some(civil_date((seconds / 86_400) as i64))
}

/// Howard Hinnant's civil-from-days conversion, kept local so the info panel
/// does not introduce a date/time dependency just to show file dates.
fn civil_date(days_since_epoch: i64) -> String {
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let y = y + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

fn format_duration(duration_ms: u64) -> String {
    if duration_ms == 0 {
        return String::new();
    }
    let total_seconds = duration_ms / 1000;
    let seconds = total_seconds % 60;
    let minutes = (total_seconds / 60) % 60;
    let hours = total_seconds / 3600;
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duration_and_date_formatting_are_stable() {
        assert_eq!(format_duration(0), "");
        assert_eq!(format_duration(9_000), "0:09");
        assert_eq!(format_duration(3_725_000), "1:02:05");
        assert_eq!(civil_date(0), "1970-01-01");
        assert_eq!(civil_date(20_000), "2024-10-04");
    }

    #[test]
    fn network_providers_get_canonical_urls() {
        assert_eq!(
            network_url("netease", "186016"),
            "https://music.163.com/song?id=186016"
        );
        assert_eq!(
            network_url("qqmusic", "0039MnYb0qxYhV"),
            "https://y.qq.com/n/ryqq/songDetail/0039MnYb0qxYhV"
        );
        assert_eq!(network_url("other", "42"), "plugin://other/42");
    }

    #[test]
    fn missing_metadata_rows_stay_blank() {
        let track = Track::new(crate::model::TrackData {
            id: 1,
            path: std::path::PathBuf::from("remote://netease/1"),
            title: "标题".into(),
            artist: String::new(),
            album: String::new(),
            year: None,
            genre: None,
            duration_ms: 0,
            codec: "remote".into(),
            sample_rate: 44_100,
            channels: 2,
            artwork_key: None,
        });
        assert_eq!(file_name(&track, true), "");
        assert_eq!(actual_quality(&track), "");
        assert_eq!(format_duration(track.duration_ms), "");
        assert_eq!(track_date(&track, true), "");
    }
}
