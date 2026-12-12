use std::collections::{BTreeMap, HashSet};

use serde_json::{Value, json};

use crate::{bindings::yinqidao::music_plugin::types, protocol};

const PROVIDER_ID: &str = "netease";
const MAX_QUERY_BYTES: usize = 2 * 1024;
const MAX_SEARCH_LIMIT: u16 = 100;
const MAX_DETAIL_IDS: usize = 200;

pub fn search(
    provider_id: &str,
    account_id: Option<&str>,
    query: &str,
    limit: u16,
) -> Result<Vec<types::RemoteTrack>, String> {
    ensure_provider(provider_id)?;
    let query = query.trim();
    if query.is_empty() || query.len() > MAX_QUERY_BYTES || query.contains('\0') {
        return Err("搜索关键字为空或超过大小限制".into());
    }
    if limit == 0 || limit > MAX_SEARCH_LIMIT {
        return Err(format!("搜索 limit 必须位于 1..={MAX_SEARCH_LIMIT}"));
    }

    let response = request_eapi(
        account_id,
        "/api/cloudsearch/pc",
        json!({
            "s": query,
            "type": 1,
            "limit": limit,
            "offset": 0,
            "total": true,
        }),
    )?;
    Ok(response
        .pointer("/result/songs")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .take(usize::from(limit))
        .filter_map(|s| parse_remote_track(s).ok())
        .collect())
}

pub fn resolve_track(
    provider_id: &str,
    account_id: Option<&str>,
    query: &types::TrackQuery,
) -> Result<Option<types::RemoteTrack>, String> {
    ensure_provider(provider_id)?;
    let title = query.title.trim();
    if title.is_empty() {
        return Ok(None);
    }
    let mut terms = title.to_owned();
    if let Some(artist) = query.artists.first().map(String::as_str).map(str::trim)
        && !artist.is_empty()
    {
        terms.push(' ');
        terms.push_str(artist);
    }

    let candidates = search(provider_id, account_id, &terms, 20)?;
    let normalized_title = normalize_identity_text(title);
    let normalized_artists = query
        .artists
        .iter()
        .map(|artist| normalize_identity_text(artist))
        .filter(|artist| !artist.is_empty())
        .collect::<HashSet<_>>();

    let mut best: Option<(u8, types::RemoteTrack)> = None;
    for track in candidates {
        let mut score = 0_u8;
        if normalize_identity_text(&track.title) == normalized_title {
            score = score.saturating_add(4);
        }
        if !normalized_artists.is_empty()
            && track
                .artists
                .iter()
                .map(|artist| normalize_identity_text(artist))
                .any(|artist| normalized_artists.contains(&artist))
        {
            score = score.saturating_add(2);
        }
        if let (Some(expected), Some(actual)) = (query.duration_ms, track.duration_ms)
            && expected.abs_diff(actual) <= 3_000
        {
            score = score.saturating_add(1);
        }
        if best
            .as_ref()
            .is_none_or(|(best_score, _)| score > *best_score)
        {
            best = Some((score, track));
        }
    }
    Ok(best
        .filter(|(score, _)| *score >= 4)
        .map(|(_, track)| track))
}

pub fn lyrics(
    provider_id: &str,
    account_id: Option<&str>,
    track: &types::SourceTrackRef,
) -> Result<Option<types::LyricDocument>, String> {
    ensure_source(provider_id, track)?;
    let id = numeric_source_id(&track.source_id)?;
    let response = request_eapi(
        account_id,
        "/api/song/lyric/v1",
        json!({
            "id": id.to_string(),
            "cp": false,
            "tv": 0,
            "lv": 0,
            "rv": 0,
            "kv": 0,
            "yv": 0,
            "ytv": 0,
            "yrv": 0,
        }),
    )?;

    let original = response.pointer("/lrc/lyric").and_then(Value::as_str);
    let word_by_word = response
        .pointer("/yrc/lyric")
        .and_then(Value::as_str)
        .or_else(|| response.pointer("/klyric/lyric").and_then(Value::as_str));
    if original.is_none() && word_by_word.is_none() {
        return Ok(None);
    }
    let translated = response
        .pointer("/tlyric/lyric")
        .and_then(Value::as_str)
        .unwrap_or("");

    let word_aligned_translation = response
        .pointer("/ytlrc/lyric")
        .and_then(Value::as_str)
        .unwrap_or("");
    let lines = word_by_word
        .map(|value| merge_yrc(value, word_aligned_translation, translated))
        .filter(|lines| !lines.is_empty())
        .unwrap_or_else(|| merge_lrc(original.unwrap_or(""), translated));
    let plain = original
        .filter(|value| !value.trim().is_empty())
        .map(str::to_owned);

    Ok(Some(types::LyricDocument {
        source: "netease".into(),
        plain,
        lines,
    }))
}

pub fn artwork(
    provider_id: &str,
    account_id: Option<&str>,
    track: &types::SourceTrackRef,
) -> Result<Option<types::ArtworkDescriptor>, String> {
    ensure_source(provider_id, track)?;
    let songs = song_detail(account_id, &[numeric_source_id(&track.source_id)?])?;
    let Some(song) = songs.first() else {
        return Ok(None);
    };
    let url = song
        .get("al")
        .or_else(|| song.get("album"))
        .and_then(|album| value_string(album, &["picUrl"]));
    Ok(url.map(|url| types::ArtworkDescriptor {
        url: force_https(url),
        headers: Vec::new(),
        expires_at_ms: None,
    }))
}

pub fn validate_account(provider_id: &str, account_id: &str) -> Result<bool, String> {
    ensure_provider(provider_id)?;
    validate_account_id(account_id)?;
    crate::auth::check_login_status(account_id)
}

pub fn track_engagement(
    provider_id: &str,
    account_id: Option<&str>,
    track: &types::SourceTrackRef,
) -> Result<types::TrackEngagement, String> {
    ensure_source(provider_id, track)?;
    let account_id = account_id.ok_or_else(|| "网易云互动数据需要登录账号".to_string())?;
    validate_account_id(account_id)?;
    let id = numeric_source_id(&track.source_id)?;

    // Comment total is public and authoritative for the song thread.
    let comment_count = protocol::get(
        account_id,
        &format!("/api/v1/resource/comments/R_SO_4_{id}?limit=1&offset=0"),
    )
    .ok()
    .and_then(|response| value_u64(&response, &["total"]));

    // The per-song like count is not part of every public detail response;
    // keep it optional instead of fabricating a value.
    let like_count = song_detail(Some(account_id), &[id])
        .ok()
        .and_then(|songs| songs.first().cloned())
        .and_then(|song| value_u64(&song, &["likedCount"]));

    Ok(types::TrackEngagement {
        like_count,
        comment_count,
    })
}

pub fn stream(
    provider_id: &str,
    account_id: &str,
    request: &types::StreamRequest,
) -> Result<types::StreamDescriptor, String> {
    ensure_source(provider_id, &request.track)?;
    validate_account_id(account_id)?;
    let id = numeric_source_id(&request.track.source_id)?;
    let preferred = quality_level(request.quality.as_deref());
    // A premium/spatial level can return a null URL even when the same
    // authenticated account is allowed to play a lower official level. Try the
    // requested profile first, then degrade through the official account API
    // before declaring the track unplayable.
    let levels = stream_quality_candidates(preferred);
    let mut last_code = None;
    let mut official_failure = String::new();
    for level in levels.iter().copied() {
        let mut data = json!({
            "ids": format!("[{id}]"),
            "level": level,
            "encodeType": "flac",
        });
        if level == "sky" {
            data["immerseType"] = Value::String("c51".into());
        }
        match protocol::eapi(account_id, "/api/song/enhance/player/url/v1", data) {
            Ok(response) => {
                let item = response
                    .get("data")
                    .and_then(Value::as_array)
                    .and_then(|items| items.first());
                if let Some(item) = item {
                    let url = value_string(item, &["url"]).filter(|url| !url.is_empty());
                    if let Some(url) = url {
                        return Ok(types::StreamDescriptor {
                            url: force_https(url),
                            headers: vec![types::KeyValue {
                                key: "Referer".into(),
                                value: "https://music.163.com/".into(),
                            }],
                            codec: value_string(item, &["type"])
                                .map(|value| value.to_ascii_lowercase())
                                .filter(|value| !value.is_empty()),
                            bitrate: value_u64(item, &["br"])
                                .and_then(|value| u32::try_from(value).ok()),
                            sample_rate: value_u64(item, &["sr"])
                                .and_then(|value| u32::try_from(value).ok()),
                            channels: value_u64(item, &["channels"])
                                .or_else(|| value_u64(item, &["channel"]))
                                .and_then(|value| u16::try_from(value).ok()),
                            expires_at_ms: None,
                        });
                    }
                }
                // Preserve numeric upstream status for diagnostics, without
                // including a signed URL, account token or full response.
                last_code = item
                    .and_then(|entry| value_u64(entry, &["code"]))
                    .or_else(|| value_u64(&response, &["code"]));
            }
            Err(error) => {
                official_failure = if error.contains("Cookie") || error.contains("登录") {
                    "网易云账号登录凭证不可用，请检查插件登录态".into()
                } else {
                    // Repeating a failed protocol/HTTP request for all quality
                    // levels only adds timeouts and triggers provider rate limits.
                    let lower = error.to_ascii_lowercase();
                    if lower.contains("://") || lower.contains("token") {
                        "网易云官方音频接口请求失败（网络或协议层）".into()
                    } else {
                        let detail: String = error.chars().take(120).collect();
                        format!("网易云官方音频接口请求失败：{detail}")
                    }
                };
                break;
            }
        }
    }
    if official_failure.is_empty() {
        official_failure = format!(
            "网易云官方音质 {} 均无播放地址{}",
            levels.join("/"),
            last_code.map_or_else(String::new, |code| format!(" (最后 code={code})"))
        );
    }

    // Distinguish an expired session from genuine copyright/VIP denial. A code=200 response can
    // still carry an empty URL for a stale anonymous-like session, which previously surfaced as a
    // misleading copyright message.
    match crate::auth::check_login_status(account_id) {
        Ok(false) => {
            return Err("网易云登录态已失效（Cookie 过期或账号被登出），请重新登录后再播放".into());
        }
        Err(error) if error.contains("Cookie") || error.contains("登录") => {
            return Err("网易云登录凭证不可用，请重新登录后再播放".into());
        }
        _ => {}
    }

    // 官方接口未返回可用播放地址（歌曲为灰色/版权受限/VIP限制），自动启动音源解灰
    let (title, artists, duration_ms) = {
        let songs = song_detail(Some(account_id), &[id]).unwrap_or_default();
        if let Some(song) = songs.first() {
            let name = value_string(song, &["name"]).unwrap_or_default();
            let arts = song
                .get("ar")
                .or_else(|| song.get("artists"))
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| value_string(v, &["name"]))
                        .collect()
                })
                .unwrap_or_default();
            let dur = value_u64(song, &["dt"]).or_else(|| value_u64(song, &["duration"]));
            (name, arts, dur)
        } else {
            (String::new(), Vec::new(), None)
        }
    };

    crate::unblock::resolve_stream(id, &title, &artists, duration_ms)
        .map_err(|fallback| format!("{official_failure}；备用音源未匹配：{fallback}"))
}

fn request_eapi(account_id: Option<&str>, path: &str, data: Value) -> Result<Value, String> {
    match account_id {
        Some(account_id) => protocol::eapi(account_id, path, data),
        None => protocol::eapi_anonymous(path, data),
    }
}

fn request_weapi(account_id: Option<&str>, path: &str, data: Value) -> Result<Value, String> {
    match account_id {
        Some(account_id) => protocol::weapi(account_id, path, data),
        None => protocol::weapi_anonymous(path, data),
    }
}

pub fn song_detail(account_id: Option<&str>, ids: &[u64]) -> Result<Vec<Value>, String> {
    if ids.is_empty() || ids.len() > MAX_DETAIL_IDS {
        return Err("歌曲详情批量 id 数量非法".into());
    }
    let c = ids.iter().map(|id| json!({ "id": id })).collect::<Vec<_>>();
    let c = serde_json::to_string(&c)
        .map_err(|error| format!("序列化网易云歌曲详情请求失败: {error}"))?;
    let response = request_weapi(account_id, "/api/v3/song/detail", json!({ "c": c }))?;
    Ok(response
        .get("songs")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default())
}

pub fn parse_remote_track(value: &Value) -> Result<types::RemoteTrack, String> {
    let id = value_u64(value, &["id"]).ok_or_else(|| "歌曲缺少 id".to_string())?;
    let title = value_string(value, &["name"])
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "歌曲缺少 name".to_string())?;

    let mut artists = Vec::new();
    if let Some(arr) = value
        .get("ar")
        .or_else(|| value.get("artists"))
        .and_then(Value::as_array)
    {
        for a in arr {
            if let Some(name) = a.get("name").and_then(Value::as_str) {
                if !name.is_empty() {
                    artists.push(name.to_string());
                }
            } else if let Some(name) = a.as_str()
                && !name.is_empty()
            {
                artists.push(name.to_string());
            }
        }
    }

    let album_value = value.get("al").or_else(|| value.get("album"));
    let album = album_value
        .and_then(|alb| alb.get("name"))
        .and_then(Value::as_str)
        .map(String::from)
        .unwrap_or_default();

    let cover_url = album_value
        .and_then(|alb| alb.get("picUrl").or_else(|| alb.get("coverImgUrl")))
        .and_then(Value::as_str)
        .or_else(|| value.get("picUrl").and_then(Value::as_str))
        .map(str::to_string)
        .map(force_https);

    let duration_ms = value_u64(value, &["dt"]).or_else(|| value_u64(value, &["duration"]));
    let isrc = value_string(value, &["isrc"]);

    Ok(types::RemoteTrack {
        source: types::SourceTrackRef {
            provider_id: PROVIDER_ID.into(),
            source_id: id.to_string(),
        },
        title,
        artists,
        album,
        duration_ms,
        isrc,
        cover_url,
        playable: true,
        explicit: false,
    })
}

fn merge_yrc(original: &str, aligned: &str, fallback: &str) -> Vec<types::LyricLine> {
    let mut lines = original
        .lines()
        .filter_map(parse_yrc_line)
        .map(
            |(timestamp_ms, _duration_ms, text, words)| types::LyricLine {
                timestamp_ms,
                text,
                translation: None,
                words,
            },
        )
        .collect::<Vec<_>>();
    lines.sort_by_key(|line| line.timestamp_ms);
    attach_translations(&mut lines, aligned);
    attach_translations(&mut lines, fallback);
    lines
}

fn parse_yrc_line(raw: &str) -> Option<(u64, u64, String, Vec<types::LyricWord>)> {
    let raw = raw.trim();
    let after_open = raw.strip_prefix('[')?;
    let header_end = after_open.find(']')?;
    let mut header = after_open[..header_end].split(',');
    let timestamp_ms = header.next()?.trim().parse::<u64>().ok()?;
    let duration_ms = header.next()?.trim().parse::<u64>().ok()?;
    let mut rest = &after_open[header_end + 1..];
    let mut words = Vec::new();
    let mut text = String::new();

    while let Some(after_word_open) = rest.strip_prefix('(') {
        let metadata_end = after_word_open.find(')')?;
        let mut metadata = after_word_open[..metadata_end].split(',');
        let word_timestamp = metadata.next()?.trim().parse::<u64>().ok()?;
        let word_duration = metadata.next()?.trim().parse::<u64>().ok()?;
        let after_metadata = &after_word_open[metadata_end + 1..];
        let next = after_metadata.find('(').unwrap_or(after_metadata.len());
        let word_text = &after_metadata[..next];
        text.push_str(word_text);
        words.push(types::LyricWord {
            timestamp_ms: word_timestamp,
            duration_ms: Some(word_duration),
            text: word_text.to_owned(),
        });
        rest = &after_metadata[next..];
    }

    if words.is_empty() {
        text = rest.trim().to_owned();
    }
    Some((timestamp_ms, duration_ms, text, words))
}

fn merge_lrc(original: &str, translated: &str) -> Vec<types::LyricLine> {
    let mut unique = BTreeMap::<u64, String>::new();
    for (timestamp, text) in parse_lrc(original) {
        unique.entry(timestamp).or_insert(text);
    }
    let mut lines = unique
        .into_iter()
        .map(|(timestamp_ms, text)| types::LyricLine {
            timestamp_ms,
            text,
            translation: None,
            words: Vec::new(),
        })
        .collect::<Vec<_>>();
    attach_translations(&mut lines, translated);
    lines
}

fn attach_translations(lines: &mut [types::LyricLine], translated: &str) {
    const MAX_DRIFT_MS: u64 = 400;
    let mut available = parse_lrc(translated)
        .into_iter()
        .filter(|(_, text)| !text.trim().is_empty())
        .collect::<BTreeMap<_, _>>();
    // Reserve exact timestamps first, even for cues already filled by a
    // better-aligned source, so fallback rows cannot be used by a neighbor.
    for line in lines.iter_mut() {
        if let Some(text) = available.remove(&line.timestamp_ms)
            && line.translation.is_none()
            && text.trim() != line.text.trim()
        {
            line.translation = Some(text);
        }
    }
    for i in 0..lines.len() {
        let anchor = lines[i].timestamp_ms;
        let prev = i.checked_sub(1).map(|index| lines[index].timestamp_ms);
        let next = lines.get(i + 1).map(|line| line.timestamp_ms);
        let stamp = available
            .range(anchor.saturating_sub(MAX_DRIFT_MS)..=anchor.saturating_add(MAX_DRIFT_MS))
            .filter(|(stamp, text)| {
                let stamp = **stamp;
                let distance = anchor.abs_diff(stamp);
                // Do not cross the midpoint of adjacent primary cues.
                prev.is_none_or(|neighbor| neighbor.abs_diff(stamp) > distance)
                    && next.is_none_or(|neighbor| neighbor.abs_diff(stamp) > distance)
                    && text.trim() != lines[i].text.trim()
            })
            .min_by_key(|(stamp, _)| anchor.abs_diff(**stamp))
            .map(|(&stamp, _)| stamp);
        if let Some(stamp) = stamp {
            let value = available.remove(&stamp);
            if lines[i].translation.is_none() {
                lines[i].translation = value;
            }
        }
    }
}

fn parse_lrc(input: &str) -> Vec<(u64, String)> {
    let mut output = Vec::new();
    for raw_line in input.lines() {
        let mut rest = raw_line.trim();
        let mut stamps = Vec::new();
        while let Some(after_open) = rest.strip_prefix('[') {
            let Some(end) = after_open.find(']') else {
                break;
            };
            let stamp = &after_open[..end];
            let Some(timestamp) = parse_lrc_timestamp(stamp) else {
                break;
            };
            stamps.push(timestamp);
            rest = &after_open[end + 1..];
        }
        let text = rest.trim().to_owned();
        for stamp in stamps {
            output.push((stamp, text.clone()));
        }
    }
    output.sort_by_key(|(timestamp, _)| *timestamp);
    output
}

fn parse_lrc_timestamp(value: &str) -> Option<u64> {
    let (minutes, seconds) = value.split_once(':')?;
    let minutes = minutes.trim().parse::<u64>().ok()?;
    let seconds = seconds.trim();
    let (whole_seconds, fraction) = seconds.split_once('.').unwrap_or((seconds, ""));
    let whole_seconds = whole_seconds.parse::<u64>().ok()?;
    if whole_seconds >= 60 {
        return None;
    }
    let millis = match fraction.len() {
        0 => 0,
        1 => fraction.parse::<u64>().ok()?.saturating_mul(100),
        2 => fraction.parse::<u64>().ok()?.saturating_mul(10),
        _ => fraction.get(..3)?.parse::<u64>().ok()?,
    };
    minutes
        .checked_mul(60_000)?
        .checked_add(whole_seconds.checked_mul(1_000)?)?
        .checked_add(millis)
}

fn stream_quality_candidates(preferred: &'static str) -> Vec<&'static str> {
    match preferred {
        "vivid" => vec![
            "vivid", "sky", "jymaster", "hires", "lossless", "exhigh", "higher", "standard",
        ],
        "sky" => vec![
            "sky", "jymaster", "hires", "lossless", "exhigh", "higher", "standard",
        ],
        "dolby" => vec!["dolby", "lossless", "exhigh", "higher", "standard"],
        "jyeffect" => vec![
            "jyeffect", "jymaster", "hires", "lossless", "exhigh", "higher", "standard",
        ],
        "jymaster" => vec![
            "jymaster", "hires", "lossless", "exhigh", "higher", "standard",
        ],
        "hires" => vec!["hires", "lossless", "exhigh", "higher", "standard"],
        "lossless" => vec!["lossless", "exhigh", "higher", "standard"],
        "exhigh" => vec!["exhigh", "higher", "standard"],
        "higher" => vec!["higher", "standard"],
        _ => vec![preferred],
    }
}

fn quality_level(quality: Option<&str>) -> &'static str {
    match quality.unwrap_or("").trim().to_ascii_lowercase().as_str() {
        "low" | "standard" | "128k" => "standard",
        "higher" | "192k" => "higher",
        "high" | "exhigh" | "320k" => "exhigh",
        "lossless" => "lossless",
        "hires" => "hires",
        "jyeffect" => "jyeffect",
        "jymaster" => "jymaster",
        "vivid" => "vivid",
        "sky" => "sky",
        "dolby" => "dolby",
        _ => "exhigh",
    }
}

fn normalize_identity_text(value: &str) -> String {
    value
        .chars()
        .filter(|ch| !ch.is_whitespace() && !ch.is_ascii_punctuation())
        .flat_map(char::to_lowercase)
        .collect()
}

fn ensure_provider(provider_id: &str) -> Result<(), String> {
    if provider_id == PROVIDER_ID {
        Ok(())
    } else {
        Err(format!("unknown provider id: {provider_id}"))
    }
}

fn ensure_source(provider_id: &str, source: &types::SourceTrackRef) -> Result<(), String> {
    ensure_provider(provider_id)?;
    if source.provider_id != PROVIDER_ID {
        return Err("source provider 与网易云 route 不匹配".into());
    }
    Ok(())
}

fn validate_account_id(account_id: &str) -> Result<(), String> {
    if account_id.is_empty()
        || account_id.len() > 32
        || !account_id.bytes().all(|byte| byte.is_ascii_digit())
    {
        return Err("网易云 account id 非法".into());
    }
    Ok(())
}

fn numeric_source_id(source_id: &str) -> Result<u64, String> {
    if source_id.is_empty()
        || source_id.len() > 32
        || !source_id.bytes().all(|byte| byte.is_ascii_digit())
    {
        return Err("网易云 source id 非法".into());
    }
    source_id
        .parse::<u64>()
        .map_err(|_| "网易云 source id 超出数值范围".into())
}

fn value_string(value: &Value, path: &[&str]) -> Option<String> {
    let mut current = value;
    for key in path {
        current = current.get(*key)?;
    }
    current.as_str().map(str::to_owned)
}

fn value_u64(value: &Value, path: &[&str]) -> Option<u64> {
    let mut current = value;
    for key in path {
        current = current.get(*key)?;
    }
    current
        .as_u64()
        .or_else(|| current.as_i64().and_then(|value| u64::try_from(value).ok()))
        .or_else(|| current.as_str().and_then(|value| value.parse::<u64>().ok()))
}

fn force_https(url: String) -> String {
    if let Some(rest) = url.strip_prefix("http://") {
        format!("https://{rest}")
    } else {
        url
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn yrc_parser_preserves_word_timing() {
        let (_, _, text, words) =
            parse_yrc_line("[1000,900](1000,300,0)你(1300,200,0)好(1500,400,0)世界").unwrap();
        assert_eq!(text, "你好世界");
        assert_eq!(words.len(), 3);
        assert_eq!(words[0].timestamp_ms, 1000);
        assert_eq!(words[2].duration_ms, Some(400));
    }

    #[test]
    fn timed_translation_prefers_yrc_alignment_without_losing_word_timing() {
        let yrc = "[46220,1600](46220,180,0)歩いて
[54000,800](54000,750,0)待ってる
[61620,900](61620,900,0)また明日";
        let aligned = "[00:46.220]走过这里
[00:54.000]仍在等待";
        let line_aligned = "[00:46.230]备用翻译
[00:54.000]备用等待
[01:01.570]明天见";
        let lines = merge_yrc(yrc, aligned, line_aligned);
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0].translation.as_deref(), Some("走过这里"));
        assert_eq!(lines[1].translation.as_deref(), Some("仍在等待"));
        assert_eq!(lines[2].translation.as_deref(), Some("明天见"));
        assert_eq!(lines[0].words[0].duration_ms, Some(180));
        assert_eq!(lines[0].words[0].timestamp_ms, 46220);
    }

    #[test]
    fn translation_does_not_steal_a_neighbor_exact_timestamp_or_fill_large_gaps() {
        let lines = merge_lrc(
            "[00:01.000]First
[00:01.110]Second
[00:03.000]Third",
            "[00:01.110]第二句
[00:02.500]未对齐的一句",
        );
        assert!(lines[0].translation.is_none());
        assert_eq!(lines[1].translation.as_deref(), Some("第二句"));
        assert!(lines[2].translation.is_none());
    }

    #[test]
    fn official_stream_quality_fallback_degrades_before_failing() {
        assert_eq!(
            stream_quality_candidates(quality_level(None)),
            vec!["exhigh", "higher", "standard"]
        );
        assert_eq!(
            stream_quality_candidates(quality_level(Some("192k"))),
            vec!["higher", "standard"]
        );
        assert_eq!(
            stream_quality_candidates(quality_level(Some("lossless"))),
            vec!["lossless", "exhigh", "higher", "standard"]
        );
        assert_eq!(
            stream_quality_candidates(quality_level(Some("vivid"))).last(),
            Some(&"standard")
        );
        assert_eq!(
            stream_quality_candidates(quality_level(Some("sky")))[..2],
            ["sky", "jymaster"]
        );
    }

    #[test]
    fn every_premium_quality_chain_ends_at_standard_without_duplicates() {
        for quality in [
            "vivid", "sky", "dolby", "jyeffect", "jymaster", "hires", "lossless", "exhigh",
            "higher", "standard",
        ] {
            let chain = stream_quality_candidates(quality);
            assert_eq!(
                chain.last(),
                Some(&"standard"),
                "{quality} must always reach standard"
            );
            for (index, level) in chain.iter().enumerate() {
                assert!(
                    !chain[index + 1..].contains(level),
                    "{quality} contains duplicate level {level}"
                );
            }
        }
    }

    #[test]
    fn quality_aliases_map_to_v1_levels() {
        assert_eq!(quality_level(Some("320k")), "exhigh");
        assert_eq!(quality_level(Some("lossless")), "lossless");
        assert_eq!(quality_level(Some("sky")), "sky");
        assert_eq!(quality_level(Some("jymaster")), "jymaster");
        assert_eq!(quality_level(Some("vivid")), "vivid");
    }
}
