use std::{fs, path::Path, sync::Arc};

use lofty::{prelude::TaggedFileExt, tag::ItemKey};
use serde_json::Value;

mod formats;

use formats::{SyncedLyricsFormat, detect_synced_format, parse_synced_lyrics};

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct LyricsDocument {
    pub plain: Option<String>,
    pub synced: Option<String>,
    pub translation: Option<String>,
    pub source: String,
    timed: Arc<[LyricLine]>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LyricWord {
    /// Absolute transport timestamp for the beginning of this authored lyric segment.
    pub timestamp_ms: u64,
    /// Authored segment duration when the source format supplies one (QRC/YRC/TTML). Enhanced LRC
    /// only carries start timestamps, so this remains `None` and the presentation layer may infer a
    /// bounded duration from the next authored segment without pretending it came from the source.
    pub duration_ms: Option<u64>,
    /// Segment text exactly as authored by the source format. Leading/trailing whitespace is
    /// intentionally preserved so the UI can rebuild CJK/Latin lines without synthetic gaps.
    pub text: String,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum LyricLineKind {
    #[default]
    Lyrics,
    /// An authored timed span without words, such as an interlude marker in TTML. It occupies the
    /// timeline but never renders lyric text.
    Instrumental,
}

/// Source-provided pitch for one authored segment.
///
/// Pitch is stored as fixed-point MIDI note numbers (`midi * 100`) so the lyric model stays
/// deterministic and `Eq`. The points are offsets relative to the owning word's timestamp. A
/// missing pitch entry means the source did not provide pitch data; consumers must not invent one
/// from text length, timing or an FFT of the mixed song.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LyricPitch {
    pub points: Arc<[LyricPitchPoint]>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LyricPitchPoint {
    pub offset_ms: u32,
    pub midi_centi: i32,
}

impl LyricPitch {
    pub fn from_midi_centi(midi_centi: i32) -> Self {
        Self {
            points: Arc::from([LyricPitchPoint {
                offset_ms: 0,
                midi_centi,
            }]),
        }
    }

    pub fn first_midi_centi(&self) -> Option<i32> {
        self.points.first().map(|point| point.midi_centi)
    }

    /// Highest authored pitch in this segment. A contour's peak is the useful
    /// value for high-note emphasis; the renderer does not flatten it to onset.
    pub fn peak_midi_centi(&self) -> Option<i32> {
        self.points.iter().map(|point| point.midi_centi).max()
    }
}

/// A background-vocal fragment nested inside a lead line (`ttm:role="x-bg"` in TTML).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct LyricBackground {
    pub timestamp_ms: u64,
    pub end_ms: Option<u64>,
    pub text: String,
    pub translation: Option<String>,
    pub words: Arc<[LyricWord]>,
    /// Parallel to `words`; `None` when the source did not author pitch for that segment.
    pub pitch: Arc<[Option<LyricPitch>]>,
    pub agent: Option<String>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct LyricLine {
    pub timestamp_ms: u64,
    pub end_ms: Option<u64>,
    pub text: String,
    pub translation: Option<String>,
    /// Authored word/syllable timing from Enhanced LRC, QRC, YRC or TTML. A line-only source leaves
    /// this empty; consumers must never manufacture word timing from character count.
    pub words: Arc<[LyricWord]>,
    /// Parallel to `words`; source-authored pitch only.
    pub pitch: Arc<[Option<LyricPitch>]>,
    pub kind: LyricLineKind,
    /// TTML `ttm:agent`, used by duet/multi-voice timelines.
    pub agent: Option<String>,
    /// Nested background/harmony fragments with independent timing.
    pub background: Arc<[LyricBackground]>,
}

impl LyricsDocument {
    pub fn from_sources(
        plain: Option<String>,
        synced: Option<String>,
        translation: Option<String>,
        source: impl Into<String>,
    ) -> Self {
        let source = source.into();
        let plain = plain.map(|text| sanitize_plain_text(&text));
        let translation = translation.map(|text| sanitize_plain_text(&text));
        let mut timed = match (synced.as_deref(), translation.as_deref()) {
            (Some(original), Some(translated)) => pair_translated_synced(original, translated),
            (Some(original), None)
                if is_legacy_bilingual_source(&source)
                    && detect_synced_format(original) == SyncedLyricsFormat::Lrc =>
            {
                collapse_legacy_bilingual_lrc(original)
            }
            (Some(original), None) => parse_synced_lyrics(original),
            (None, Some(translated)) => parse_synced_lyrics(translated),
            (None, None) => Vec::new(),
        };
        sanitize_timed_lines(&mut timed);
        let timed = timed.into();
        Self {
            plain,
            synced,
            translation,
            source,
            timed,
        }
    }

    #[allow(dead_code)]
    pub fn best_text(&self) -> Option<&str> {
        self.synced
            .as_deref()
            .or(self.translation.as_deref())
            .or(self.plain.as_deref())
    }

    pub fn timed_lines(&self) -> &[LyricLine] {
        &self.timed
    }

    /// True when the document was produced by a plugin provider. Those lyrics
    /// are authoritative for that platform and must not be cross-upgraded with
    /// another platform's line segmentation or word timing.
    pub fn is_plugin_sourced(&self) -> bool {
        self.source.trim_start().starts_with("插件")
    }

    pub fn has_translation(&self) -> bool {
        self.timed.iter().any(|line| {
            line.translation
                .as_deref()
                .is_some_and(|translation| !translation.trim().is_empty())
                || line.background.iter().any(|background| {
                    background
                        .translation
                        .as_deref()
                        .is_some_and(|translation| !translation.trim().is_empty())
                })
        })
    }
}

/// 自动识别并解码字节流（支持 UTF-8 BOM, UTF-8, GBK/GB2312/GB18030）
pub fn decode_bytes_to_string(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return String::new();
    }
    if let Some((encoding, bom_len)) = encoding_rs::Encoding::for_bom(bytes) {
        let (cow, _, _) = encoding.decode(&bytes[bom_len..]);
        return cow.into_owned();
    }
    if let Ok(utf8_str) = std::str::from_utf8(bytes) {
        return utf8_str.to_owned();
    }
    let (cow, _, _) = encoding_rs::GB18030.decode(bytes);
    cow.into_owned()
}

/// Some plugin sources return provider metadata (credits, artist links) as a
/// JSON object embedded in a lyric line. Rendering it verbatim leaks URLs and
/// provider internals into the stage. Keep only the readable `tx`/`text`
/// fragments and discard the rest.
fn sanitize_timed_lines(lines: &mut [LyricLine]) {
    for line in lines {
        if let Some(cleaned) = embedded_json_text(&line.text) {
            line.text = cleaned;
            // Metadata JSON cannot carry trustworthy per-word timings.
            line.words = Arc::from(Vec::new());
            line.pitch = Arc::from(Vec::new());
        }
        if let Some(translation) = line.translation.take() {
            line.translation = Some(clean_lyric_text(&translation));
        }
        if !line.background.is_empty() {
            let mut backgrounds = line.background.to_vec();
            for background in &mut backgrounds {
                if let Some(cleaned) = embedded_json_text(&background.text) {
                    background.text = cleaned;
                    background.words = Arc::from(Vec::new());
                    background.pitch = Arc::from(Vec::new());
                }
                if let Some(translation) = background.translation.take() {
                    background.translation = Some(clean_lyric_text(&translation));
                }
            }
            line.background = Arc::from(backgrounds);
        }
    }
}

fn sanitize_plain_text(input: &str) -> String {
    input
        .lines()
        .map(clean_lyric_text)
        .collect::<Vec<_>>()
        .join(
            "
",
        )
}

fn clean_lyric_text(text: &str) -> String {
    if let Some(cleaned) = embedded_json_text(text) {
        return cleaned;
    }
    // Plain fallback sources may keep the LRC timestamp prefix in front of an
    // embedded metadata object. Drop the prefix when the payload is JSON so a
    // provider credit cannot leak as a raw line.
    if let Some(payload) = strip_lyric_prefix(text)
        && let Some(cleaned) = embedded_json_text(payload)
    {
        return cleaned;
    }
    text.to_owned()
}

fn strip_lyric_prefix(text: &str) -> Option<&str> {
    let mut index = 0;
    while text.as_bytes().get(index) == Some(&b'[') {
        let end = text[index..].find(']')?;
        index += end + 1;
    }
    (index > 0).then(|| text[index..].trim_start())
}

/// Returns `Some(readable_text)` only when the whole trimmed line is JSON.
fn embedded_json_text(text: &str) -> Option<String> {
    let trimmed = text.trim();
    if !(trimmed.starts_with('{') || trimmed.starts_with('[')) {
        return None;
    }
    let value = serde_json::from_str::<Value>(trimmed).ok()?;
    Some(json_readable_text(&value).trim().to_owned())
}

fn json_readable_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Object(map) => {
            for key in ["tx", "text", "t"] {
                if let Some(text) = map.get(key).and_then(Value::as_str) {
                    return text.to_owned();
                }
            }
            for key in ["c", "content", "lyric"] {
                if let Some(nested) = map.get(key) {
                    let text = json_readable_text(nested);
                    if !text.is_empty() {
                        return text;
                    }
                }
            }
            String::new()
        }
        Value::Array(items) => {
            let mut output = String::new();
            for item in items {
                output.push_str(&json_readable_text(item));
            }
            output
        }
        _ => String::new(),
    }
}

pub fn read_local(path: &Path) -> Option<LyricsDocument> {
    const SIDECARS: [(&str, &str); 4] = [
        ("ttml", "本地 TTML"),
        ("qrc", "本地 QRC"),
        ("yrc", "本地 YRC"),
        ("lrc", "本地 LRC"),
    ];

    for (extension, source) in SIDECARS {
        let sidecar = path.with_extension(extension);
        let Ok(bytes) = fs::read(&sidecar) else {
            continue;
        };
        let text = decode_bytes_to_string(&bytes);
        if text.trim().is_empty() {
            continue;
        }
        if !parse_synced_lyrics(&text).is_empty() {
            return Some(LyricsDocument::from_sources(None, Some(text), None, source));
        }
        if extension == "lrc" {
            return Some(LyricsDocument::from_sources(Some(text), None, None, source));
        }
    }

    let tagged = lofty::read_from_path(path).ok()?;
    let lyrics = tagged
        .tags()
        .iter()
        .find_map(|tag| tag.get_string(&ItemKey::Lyrics))?
        .trim()
        .to_owned();
    if lyrics.is_empty() {
        return None;
    }
    let synced = (!parse_synced_lyrics(&lyrics).is_empty()).then(|| lyrics.clone());
    Some(LyricsDocument::from_sources(
        synced.is_none().then_some(lyrics.clone()),
        synced,
        None,
        "内嵌歌词",
    ))
}

const TRANSLATION_SYNC_TOLERANCE_MS: u64 = 1_500;

fn pair_translated_synced(original: &str, translated: &str) -> Vec<LyricLine> {
    let mut primary = parse_synced_lyrics(original);
    let translations = parse_synced_lyrics(translated);

    if primary.len() == translations.len() {
        for (line, translation) in primary.iter_mut().zip(&translations) {
            attach_translation(line, translation);
        }
        return primary;
    }

    let mut used = vec![false; translations.len()];
    for line in &mut primary {
        let lower = line
            .timestamp_ms
            .saturating_sub(TRANSLATION_SYNC_TOLERANCE_MS);
        let upper = line
            .timestamp_ms
            .saturating_add(TRANSLATION_SYNC_TOLERANCE_MS);
        let window_start = translations.partition_point(|candidate| candidate.timestamp_ms < lower);
        let window_end = translations.partition_point(|candidate| candidate.timestamp_ms <= upper);
        let best = translations[window_start..window_end]
            .iter()
            .enumerate()
            .filter(|(offset, _)| !used[window_start + *offset])
            .min_by_key(|(_, candidate)| candidate.timestamp_ms.abs_diff(line.timestamp_ms))
            .map(|(offset, _)| window_start + offset);
        if let Some(index) = best {
            used[index] = true;
            attach_translation(line, &translations[index]);
        }
    }
    primary
}

fn attach_translation(line: &mut LyricLine, translation: &LyricLine) {
    let value = translation.text.trim();
    if !value.is_empty() && value != line.text.trim() {
        line.translation = Some(value.to_owned());
    }
}

fn is_legacy_bilingual_source(source: &str) -> bool {
    matches!(source, "网易云音乐" | "QQ音乐" | "qqmusic" | "缓存")
}

fn collapse_legacy_bilingual_lrc(input: &str) -> Vec<LyricLine> {
    let mut collapsed: Vec<LyricLine> = Vec::new();
    for line in parse_lrc(input) {
        if let Some(previous) = collapsed.last_mut()
            && previous.timestamp_ms == line.timestamp_ms
            && previous.translation.is_none()
            && previous.text.trim() != line.text.trim()
        {
            previous.translation = Some(line.text);
            continue;
        }
        collapsed.push(line);
    }
    collapsed
}

/// 全功能 LRC 解析引擎：
/// 1. 支持 [offset:+/-ms] 偏移补偿
/// 2. 兼容多种时间格式（mm:ss.xx, mm:ss:xx, mm:ss.xxx, mm:ss, hh:mm:ss.xx）
/// 3. 支持一行多时间标签（含空格分隔）
/// 4. 保留 Enhanced LRC 行内逐词时间戳（如 `<00:12.34>你<00:12.60>好`）
/// 5. 过滤常见元数据头
pub fn parse_lrc(input: &str) -> Vec<LyricLine> {
    let global_offset = parse_offset(input);
    let mut lines = Vec::new();

    for line in input.lines() {
        let mut remaining = line.trim();
        let mut first_timestamp = None;
        let mut extra_timestamps = Vec::new();

        loop {
            remaining = remaining.trim_start();
            if let Some(rest) = remaining.strip_prefix('[')
                && let Some(end) = rest.find(']')
            {
                let stamp = &rest[..end];
                if let Some(timestamp_ms) = parse_timestamp(stamp) {
                    if first_timestamp.is_none() {
                        first_timestamp = Some(timestamp_ms);
                    } else {
                        extra_timestamps.push(timestamp_ms);
                    }
                    remaining = &rest[end + 1..];
                    continue;
                }
            }
            break;
        }

        let Some(first_timestamp) = first_timestamp else {
            continue;
        };

        let (enhanced_text, enhanced_words) = parse_inline_words(remaining, global_offset);
        let text = if enhanced_words.is_empty() {
            clean_inline_tags(remaining)
        } else {
            clean_inline_tags(&enhanced_text)
        };
        let words: Arc<[LyricWord]> = if extra_timestamps.is_empty() {
            enhanced_words.into()
        } else {
            Arc::from([])
        };

        for raw_ts in std::iter::once(first_timestamp).chain(extra_timestamps) {
            lines.push(LyricLine {
                timestamp_ms: apply_offset(raw_ts, global_offset),
                text: text.clone(),
                words: words.clone(),
                ..LyricLine::default()
            });
        }
    }

    lines.sort_by_key(|line| line.timestamp_ms);
    lines
}

fn parse_offset(input: &str) -> i64 {
    for line in input.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed
            .strip_prefix("[offset:")
            .or_else(|| trimmed.strip_prefix("[OFFSET:"))
            && let Some(end) = rest.find(']')
        {
            let offset_str = rest[..end].trim();
            if let Ok(offset) = offset_str.parse::<i64>() {
                return offset;
            }
        }
    }
    0
}

#[inline]
fn apply_offset(timestamp_ms: u64, offset_ms: i64) -> u64 {
    if offset_ms >= 0 {
        timestamp_ms.saturating_add(offset_ms as u64)
    } else {
        timestamp_ms.saturating_sub((-offset_ms) as u64)
    }
}

fn parse_inline_words(input: &str, offset_ms: i64) -> (String, Vec<LyricWord>) {
    let mut plain = String::with_capacity(input.len());
    let mut words = Vec::new();
    let mut cursor = 0usize;

    while cursor < input.len() {
        let Some(relative_start) = input[cursor..].find('<') else {
            plain.push_str(&input[cursor..]);
            break;
        };
        let start = cursor + relative_start;
        plain.push_str(&input[cursor..start]);
        let Some(relative_end) = input[start + 1..].find('>') else {
            plain.push_str(&input[start..]);
            break;
        };
        let end = start + 1 + relative_end;
        let stamp = &input[start + 1..end];
        let Some(timestamp_ms) = parse_timestamp(stamp) else {
            plain.push_str(&input[start..=end]);
            cursor = end + 1;
            continue;
        };

        let segment_start = end + 1;
        let segment_end = input[segment_start..]
            .find('<')
            .map_or(input.len(), |relative| segment_start + relative);
        let segment = &input[segment_start..segment_end];
        plain.push_str(segment);
        if !segment.is_empty() {
            words.push(LyricWord {
                timestamp_ms: apply_offset(timestamp_ms, offset_ms),
                duration_ms: None,
                text: segment.to_owned(),
            });
        }
        cursor = segment_end;
    }

    (plain.trim().to_owned(), words)
}

fn parse_timestamp(value: &str) -> Option<u64> {
    let value = value.trim();
    let (first, rest) = value.split_once(':')?;
    if let Some((second, third)) = rest.split_once(':') {
        let p0 = first.parse::<u64>().ok()?;
        let p1 = second.parse::<u64>().ok()?;
        if third.contains('.') {
            let (sec, ms) = parse_seconds_and_fraction(third)?;
            (p1 < 60 && sec < 60).then(|| p0 * 3_600_000 + p1 * 60_000 + sec * 1_000 + ms)
        } else {
            let frac = third.parse::<u64>().ok()?;
            let ms = if third.len() == 2 {
                frac * 10
            } else if third.len() == 1 {
                frac * 100
            } else {
                frac
            };
            (p1 < 60).then(|| p0 * 60_000 + p1 * 1_000 + ms)
        }
    } else {
        let minutes = first.parse::<u64>().ok()?;
        let (seconds, ms) = parse_seconds_and_fraction(rest)?;
        (seconds < 60).then(|| minutes * 60_000 + seconds * 1_000 + ms)
    }
}

fn parse_seconds_and_fraction(val: &str) -> Option<(u64, u64)> {
    if let Some((sec_str, frac_str)) = val.split_once('.') {
        let sec = sec_str.parse::<u64>().ok()?;
        let frac_val = frac_str.parse::<u64>().ok()?;
        let ms = match frac_str.len() {
            1 => frac_val * 100,
            2 => frac_val * 10,
            3 => frac_val,
            len if len > 3 => frac_str[..3].parse::<u64>().ok()?,
            _ => 0,
        };
        Some((sec, ms))
    } else {
        let sec = val.parse::<u64>().ok()?;
        Some((sec, 0))
    }
}

fn clean_inline_tags(input: &str) -> String {
    let mut result = String::with_capacity(input.len());
    let mut in_tag = false;
    for ch in input.chars() {
        if ch == '<' {
            in_tag = true;
        } else if ch == '>' && in_tag {
            in_tag = false;
        } else if !in_tag {
            result.push(ch);
        }
    }
    result.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plugin_sourced_lyrics_are_marked_authoritative() {
        let plugin = LyricsDocument::from_sources(
            None,
            None,
            None,
            "插件 netease · yinqidao-plugin-netease",
        );
        assert!(plugin.is_plugin_sourced());
        let local = LyricsDocument::from_sources(None, None, None, "本地 LRC");
        assert!(!local.is_plugin_sourced());
    }

    #[test]
    fn embedded_json_metadata_becomes_readable_credit_text() {
        let raw = r#"{"c":[{"tx":"作词: "},{"tx":"GO哥_Official","li":"http://p1.music.126.net/cover.jpg","or":"orpheus://nm/artist/home?id=1"}]}"#;
        assert_eq!(clean_lyric_text(raw), "作词: GO哥_Official");
        assert_eq!(clean_lyric_text("普通歌词"), "普通歌词");
        assert_eq!(
            clean_lyric_text(&format!("[00:00.00]{raw}")),
            "作词: GO哥_Official"
        );

        let mut lines = vec![LyricLine {
            text: raw.to_owned(),
            words: Arc::from(vec![LyricWord {
                timestamp_ms: 0,
                duration_ms: None,
                text: raw.to_owned(),
            }]),
            ..LyricLine::default()
        }];
        sanitize_timed_lines(&mut lines);
        assert_eq!(lines[0].text, "作词: GO哥_Official");
        assert!(lines[0].words.is_empty());
    }

    #[test]
    fn lrc_parser_orders_multiple_timestamps() {
        let lines = parse_lrc("[00:03.20][00:01.00]同一句\n[00:02.50]第二句\n[ar:歌手]");
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0].timestamp_ms, 1_000);
        assert_eq!(lines[1].text, "第二句");
        assert_eq!(lines[2].timestamp_ms, 3_200);
    }

    #[test]
    fn lrc_parser_handles_offset_and_colon_ms() {
        let input = "[offset:500]\n[01:10:50]冒号百分秒测试\n[01:20.250]三位毫秒";
        let lines = parse_lrc(input);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].timestamp_ms, 71_000);
        assert_eq!(lines[0].text, "冒号百分秒测试");
        assert_eq!(lines[1].timestamp_ms, 80_750);
    }

    #[test]
    fn lrc_parser_preserves_enhanced_word_timing() {
        let input = "[00:10.00]<00:10.00>你好 <00:10.50>世界";
        let lines = parse_lrc(input);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].text, "你好 世界");
        assert_eq!(lines[0].words.len(), 2);
        assert_eq!(lines[0].words[0].timestamp_ms, 10_000);
        assert_eq!(lines[0].words[0].duration_ms, None);
        assert_eq!(lines[0].words[0].text, "你好 ");
        assert_eq!(lines[0].words[1].timestamp_ms, 10_500);
        assert_eq!(lines[0].words[1].text, "世界");
    }

    #[test]
    fn lrc_offset_applies_to_enhanced_word_timing() {
        let lines = parse_lrc("[offset:-250]\n[00:10.00]<00:10.00>A<00:10.50>B");
        assert_eq!(lines[0].timestamp_ms, 9_750);
        assert_eq!(lines[0].words[0].timestamp_ms, 9_750);
        assert_eq!(lines[0].words[1].timestamp_ms, 10_250);
    }

    #[test]
    fn repeated_outer_timestamps_do_not_guess_word_timeline() {
        let lines = parse_lrc("[00:10.00][00:20.00]<00:10.00>重复句");
        assert_eq!(lines.len(), 2);
        assert!(lines.iter().all(|line| line.words.is_empty()));
    }

    #[test]
    fn decode_bytes_detects_gbk() {
        let gbk_bytes = [0xC4, 0xE3, 0xBA, 0xC3];
        let decoded = decode_bytes_to_string(&gbk_bytes);
        assert_eq!(decoded, "你好");
    }

    #[test]
    fn translated_synced_lyrics_are_paired_on_the_same_timeline() {
        let document = LyricsDocument::from_sources(
            None,
            Some("[00:01.00]Hello\n[00:02.00]Goodbye".into()),
            Some("[00:01.08]你好\n[00:02.12]再见".into()),
            "测试",
        );
        assert_eq!(document.timed_lines().len(), 2);
        assert_eq!(document.timed_lines()[0].text, "Hello");
        assert_eq!(
            document.timed_lines()[0].translation.as_deref(),
            Some("你好")
        );
        assert_eq!(document.timed_lines()[1].text, "Goodbye");
        assert_eq!(
            document.timed_lines()[1].translation.as_deref(),
            Some("再见")
        );
        assert!(document.has_translation());
    }

    #[test]
    fn equal_length_translation_survives_provider_timestamp_drift() {
        let document = LyricsDocument::from_sources(
            None,
            Some("[00:10.00]Hello\n[00:20.00]Goodbye".into()),
            Some("[00:12.50]你好\n[00:22.50]再见".into()),
            "测试",
        );
        assert_eq!(document.timed_lines().len(), 2);
        assert_eq!(
            document.timed_lines()[0].translation.as_deref(),
            Some("你好")
        );
        assert_eq!(
            document.timed_lines()[1].translation.as_deref(),
            Some("再见")
        );
        assert!(document.has_translation());
    }

    #[test]
    fn unequal_translation_count_uses_nearest_unused_candidate_in_time_window() {
        let document = LyricsDocument::from_sources(
            None,
            Some("[00:01.00]First\n[00:02.00]Second".into()),
            Some("[00:00.90]较远\n[00:01.05]第一\n[00:02.00]第二".into()),
            "测试",
        );
        assert_eq!(document.timed_lines().len(), 2);
        assert_eq!(
            document.timed_lines()[0].translation.as_deref(),
            Some("第一")
        );
        assert_eq!(
            document.timed_lines()[1].translation.as_deref(),
            Some("第二")
        );
    }

    #[test]
    fn unmatched_translation_does_not_become_primary_lyric_row() {
        let document = LyricsDocument::from_sources(
            None,
            Some("[00:10.00]Hello".into()),
            Some("[00:10.10]你好\n[00:30.00]额外字幕".into()),
            "测试",
        );
        assert_eq!(document.timed_lines().len(), 1);
        assert_eq!(document.timed_lines()[0].text, "Hello");
        assert_eq!(
            document.timed_lines()[0].translation.as_deref(),
            Some("你好")
        );
    }

    #[test]
    fn legacy_merged_provider_lyrics_restore_translation() {
        let document = LyricsDocument::from_sources(
            None,
            Some("[00:01.00]Hello\n[00:01.00]你好".into()),
            None,
            "网易云音乐",
        );
        assert_eq!(document.timed_lines().len(), 1);
        assert_eq!(document.timed_lines()[0].text, "Hello");
        assert_eq!(
            document.timed_lines()[0].translation.as_deref(),
            Some("你好")
        );
    }
}
