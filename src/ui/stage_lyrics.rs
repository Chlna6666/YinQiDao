mod native;

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use gpui::{
    Animation, AnimationExt as _, AnimationProperty, AnimationSpec, AnyView, BorrowAppContext as _,
    Context, Easing, ElementId, Entity, Global, HorizontalRevealEdge, IntoElement, Render,
    SharedString, Subscription, TextAlign, TransformOrigin, WeakEntity, Window, bounds_observer,
    div, point, prelude::*, px,
};
use lucide_gpui::icon;

use crate::{
    audio::AudioEngine,
    lyrics::LyricLine,
    model::{PlaybackState, TrackId},
    settings::{StageLyricAlignment, StageLyricEffect, StageLyricsSettings},
};

use super::{
    app_ui_events::{self, AppUiEvent},
    shell::MusicApp,
    theme::{dark, hover_transition, themed_icon},
};

const READING_MODE_DURATION: Duration = Duration::from_secs(3);
const READING_WHEEL_STEP_PX: f32 = 48.0;
const MAX_READING_SCROLL_ROWS_PER_EVENT: usize = 8;
// Focus the active lyric just above the artwork's visual center, rather than
// anchoring it close to the top of the fullscreen viewport.
const LYRIC_ANCHOR_RATIO: f32 = 0.42;
const PORTRAIT_LYRIC_ANCHOR_RATIO: f32 = 0.036;
const PORTRAIT_LYRIC_REVEAL: Duration = Duration::from_millis(210);

// Preview the real preceding lines, then roll up to the playing line. The
// bounded entry scroll does not change the transport or restart the cue.
const STAGE_OPEN_MIN_TRAVEL_MS: f32 = 240.0;
const STAGE_OPEN_MAX_TRAVEL_MS: f32 = 380.0;
const STAGE_OPEN_LOOKBACK_ROWS: usize = 5;
const STAGE_OPEN_MAX_DISTANCE_RATIO: f32 = 0.88;

// Keep row focus independent of scroll geometry. Focus changes opacity
// only; an identity scale still introduces a transform around glyphs.
const LYRIC_FOCUS_TRANSITION_DURATION: Duration = Duration::from_millis(480);
const LYRIC_INACTIVE_ALPHA: f32 = 0.40;
const LYRIC_ACTIVE_ALPHA: f32 = 1.0;

// A single presentation clock drives independent row positions. Focus and
// word emphasis remain on their own audio-timed path.
const LYRIC_STACK_SCROLL_DURATION: Duration = Duration::from_millis(420);
/// Manual lyric browsing is direct manipulation, not a playback cue. Keep it
/// short so rapid wheel/trackpad input is not queued behind a long animation.
const LYRIC_READING_SCROLL_DURATION: Duration = Duration::from_millis(140);
/// Manual scrolling moves the semantic focus with the wheel. Keep the crossfade
/// short so the centre row is readable immediately, but never snap all rows to
/// full opacity.
const LYRIC_READING_FOCUS_DURATION: Duration = Duration::from_millis(140);
/// A completed long note keeps its emphasis through the next onset, then
/// releases as a group. This avoids both the premature shrink-back and the
/// one-frame snap when the next syllable becomes current.
const SUSTAINED_RELEASE_MS: u64 = 240;

fn lyric_stack_easing() -> Easing {
    Easing::CubicBezier {
        x1: 0.22,
        y1: 0.05,
        x2: 0.12,
        y2: 1.0,
    }
}

/// A cue shorter than the nominal scroll duration must not leave the stack
/// behind the next line forever; clamp the motion to the cue spacing.
fn bounded_lyric_scroll_duration(cue_gap_ms: u64) -> Duration {
    LYRIC_STACK_SCROLL_DURATION.min(Duration::from_millis(
        cue_gap_ms.clamp(120, LYRIC_STACK_SCROLL_DURATION.as_millis() as u64),
    ))
}

/// Short lyric cues also shorten the focus fade; otherwise the previous line
/// would still be fading when the next cue is already active.
fn bounded_focus_duration(cue_gap_ms: u64) -> Duration {
    LYRIC_FOCUS_TRANSITION_DURATION.min(Duration::from_millis(
        cue_gap_ms.clamp(160, LYRIC_FOCUS_TRANSITION_DURATION.as_millis() as u64),
    ))
}

// Edge fade is positional, while Gaussian blur follows lyric indices. A
// moving active row never acquires a Gaussian filter as it crosses the viewport.
const LYRIC_VIEWPORT_FADE_TOP_RATIO: f32 = 0.20;
const LYRIC_VIEWPORT_FADE_BOTTOM_RATIO: f32 = 0.28;
// Mobile lyric text is larger relative to the available width. Preserve
// sharp current ink, and use a softer falloff for the selected nearby rows.
const LYRIC_VIEWPORT_MAX_BLUR_PX: f32 = if cfg!(target_os = "android") { 4.0 } else { 2.50 };
const LYRIC_SEEK_BOTTOM_GUARD_PX: f32 = 24.0;
const LYRIC_SEEK_MIN_VIEWPORT_ALPHA: f32 = 0.16;
const LYRIC_VIEWPORT_BLUR_MIN_APPLY_PX: f32 = 0.50;
const LYRIC_VIEWPORT_BLUR_QUANTUM_PX: f32 = 0.25;

const PLAYBACK_STACK_HISTORY_ROWS: usize = 4;
const PLAYBACK_STACK_FUTURE_ROWS: usize = 7;
const PLAYBACK_STACK_DEFAULT_ROW_HEIGHT_PX: f32 = 82.0;
const TRANSLATION_GAP_PX: f32 = 5.0;
const TRANSLATION_FONT_RATIO: f32 = 0.56;
const TRANSLATION_LINE_HEIGHT_RATIO: f32 = 1.30;
const READING_STACK_HISTORY_ROWS: usize = 5;
const READING_STACK_FUTURE_ROWS: usize = 7;
const TRANSPORT_MIN_SLEEP: u64 = 8;
// Only an authored, substantial opening gap gets the three-dot cue.
const INTRO_MIN_GAP_MS: u64 = 7_000;
const INTRO_DOT_FILL_MS: u64 = 1_050;
const INTRO_HANDOFF_MS: u64 = 220;
// The current karaoke leaf alone samples the short sustained attack/release
// at 60 Hz; holds and ordinary words remain event/deadline-driven.
#[cfg(test)]
const SUSTAINED_TRANSITION_FRAME_INTERVAL: Duration = Duration::from_micros(16_667);
// Limit malformed enhanced lyrics from expanding into an unbounded number of
// per-word renderer trees on the main UI stack.
const MAX_KARAOKE_WORDS_PER_LINE: usize = 96;

#[derive(Clone, Copy, Debug)]
struct LyricPlaybackStackHandoff {
    // Store pixel offsets instead of only row indices so an interrupted
    // transition can resume from the currently sampled position.
    from_scroll_px: f32,
    to_scroll_px: f32,
    first_index: usize,
    last_index: usize,
    started_at: Instant,
    duration: Duration,
    entry_velocity_px_s: Option<f32>,
}

impl LyricPlaybackStackHandoff {
    #[inline]
    fn duration(self) -> Duration {
        self.duration
    }

    #[inline]
    fn progress(self, now: Instant) -> f32 {
        let duration = self.duration();
        if duration.is_zero() {
            return 1.0;
        }
        let elapsed = now.saturating_duration_since(self.started_at);
        let t = (elapsed.as_secs_f32() / duration.as_secs_f32()).clamp(0.0, 1.0);
        if t >= 1.0 {
            1.0
        } else {
            lyric_stack_easing().sample(t)
        }
    }

    #[inline]
    fn scroll_px(self, now: Instant) -> f32 {
        if self.entry_velocity_px_s.is_some() {
            self.entry_sample(now).0
        } else {
            self.from_scroll_px + (self.to_scroll_px - self.from_scroll_px) * self.progress(now)
        }
    }

    fn entry_sample(self, now: Instant) -> (f32, f32) {
        let time = self.duration.as_secs_f32();
        if time == 0.0 || self.finished(now) {
            return (self.to_scroll_px, 0.0);
        }
        let t =
            (now.saturating_duration_since(self.started_at).as_secs_f32() / time).clamp(0.0, 1.0);
        let distance = self.to_scroll_px - self.from_scroll_px;
        // A monotone cubic Hermite join carries the previous forward speed
        // without overshooting a short new cue. The terminal speed is zero.
        let speed = self
            .entry_velocity_px_s
            .unwrap_or(0.0)
            .clamp(0.0, 3.0 * distance.max(0.0) / time);
        let tangent = speed * time;
        let position = self.from_scroll_px
            + distance * t * t * (3.0 - 2.0 * t)
            + tangent * t * (1.0 - t) * (1.0 - t);
        let velocity =
            distance * 6.0 * t * (1.0 - t) / time + speed * (1.0 - 4.0 * t + 3.0 * t * t);
        (position, velocity)
    }

    fn rebase(self, delta: f32) -> Self {
        Self {
            from_scroll_px: self.from_scroll_px + delta,
            to_scroll_px: self.to_scroll_px + delta,
            ..self
        }
    }

    #[inline]
    fn finished(self, now: Instant) -> bool {
        now.saturating_duration_since(self.started_at) >= self.duration()
    }
}

/// Each forward cue contributes the distance it adds to the lyric stack.
/// Overlapping contributions keep positions continuous during short cues:
/// the new cue initially contributes its full distance, which cancels the
/// change in the layout anchor, while older cues continue to settle.
#[derive(Clone, Copy, Debug)]
struct LyricCueWave {
    lead_index: usize,
    distance_px: f32,
    started_at: Instant,
    duration: Duration,
}

impl LyricCueWave {
    const STAGGER: Duration = Duration::from_millis(36);
    const STAGGER_ROWS: usize = 4;

    fn remaining_px(self, index: usize, now: Instant) -> f32 {
        let step = Self::STAGGER.min(self.duration / (Self::STAGGER_ROWS as u32 * 3));
        let rank = index.saturating_sub(self.lead_index).min(Self::STAGGER_ROWS);
        let delay = step * rank as u32;
        let travel = self.duration - step * Self::STAGGER_ROWS as u32;
        let elapsed = now.saturating_duration_since(self.started_at);
        if elapsed <= delay {
            self.distance_px
        } else if elapsed >= delay + travel {
            0.0
        } else {
            let phase = (elapsed - delay).as_secs_f32() / travel.as_secs_f32();
            self.distance_px * (1.0 - smoothstep01(phase))
        }
    }

    fn deadline(self) -> Instant {
        self.started_at + self.duration
    }
}

#[derive(Debug)]
enum LyricStackMotion {
    Reading(LyricPlaybackStackHandoff),
    Playback {
        first_index: usize,
        last_index: usize,
        waves: Vec<LyricCueWave>,
    },
}

impl LyricStackMotion {
    fn bounds(&self) -> (usize, usize) {
        match self {
            Self::Reading(motion) => (motion.first_index, motion.last_index),
            Self::Playback { first_index, last_index, .. } => (*first_index, *last_index),
        }
    }

    fn deadline(&self) -> Instant {
        match self {
            Self::Reading(motion) => motion.started_at + motion.duration(),
            Self::Playback { waves, .. } => waves.iter().map(|wave| wave.deadline()).max()
                .expect("playback handoff contains at least one cue"),
        }
    }

    fn offset_px(&self, index: usize, now: Instant) -> f32 {
        match self {
            Self::Reading(motion) => motion.to_scroll_px - motion.scroll_px(now),
            Self::Playback { waves, .. } => waves.iter().map(|wave| wave.remaining_px(index, now)).sum(),
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct StageOpeningCatchup {
    origin: usize,
    motion: Option<LyricPlaybackStackHandoff>,
}

impl StageOpeningCatchup {
    fn first_index(self) -> usize {
        self.origin.saturating_sub(STAGE_OPEN_LOOKBACK_ROWS)
    }

    fn distance(self, prefix: &[f32], viewport_height: f32) -> f32 {
        let measured = lyric_stack_scroll_offset(prefix, self.origin)
            - lyric_stack_scroll_offset(prefix, self.first_index());
        measured.clamp(0.0, viewport_height * STAGE_OPEN_MAX_DISTANCE_RATIO)
    }

    fn end(self) -> Option<Instant> {
        self.motion.map(|motion| motion.started_at + motion.duration())
    }

    fn finished(self, now: Instant) -> bool {
        self.end().is_some_and(|deadline| now >= deadline)
    }

    fn offset(
        &mut self,
        now: Instant,
        prefix: &[f32],
        center: usize,
        viewport_height: f32,
    ) -> f32 {
        let target = lyric_stack_scroll_offset(prefix, center);
        let motion = match self.motion {
            Some(previous) if (previous.to_scroll_px - target).abs() > 0.5 => {
                // If a new cue arrives during entry, carry the current scroll
                // coordinate and velocity into the new destination. Do not
                // queue a second line-follow after the drawer motion.
                let (from_scroll_px, speed) = previous.entry_sample(now);
                let remaining = (previous.started_at + previous.duration())
                    .saturating_duration_since(now);
                LyricPlaybackStackHandoff {
                    from_scroll_px,
                    to_scroll_px: target,
                    started_at: now,
                    duration: remaining.max(Duration::from_millis(80)),
                    entry_velocity_px_s: Some(speed),
                    ..previous
                }
            }
            Some(previous) => previous,
            None => {
                let distance = self.distance(prefix, viewport_height).min(target);
                let span = (distance / 410.0).clamp(0.0, 1.0);
                let duration = Duration::from_secs_f32(
                    (STAGE_OPEN_MIN_TRAVEL_MS
                        + (STAGE_OPEN_MAX_TRAVEL_MS - STAGE_OPEN_MIN_TRAVEL_MS) * span.sqrt())
                        / 1000.0,
                );
                LyricPlaybackStackHandoff {
                    from_scroll_px: target - distance,
                    to_scroll_px: target,
                    first_index: self.first_index(),
                    last_index: usize::MAX,
                    started_at: now,
                    duration,
                    entry_velocity_px_s: Some(0.0),
                }
            }
        };
        self.motion = Some(motion);
        target - motion.scroll_px(now)
    }
}

#[derive(Default)]
struct StageLyricsViewCache {
    view: Option<Entity<StageLyricsView>>,
}

impl Global for StageLyricsViewCache {}

#[derive(Clone)]
struct StageLyricWord {
    timestamp_ms: u64,
    duration_ms: Option<u64>,
    byte_start: usize,
    byte_end: usize,
    text: SharedString,
}

#[derive(Clone)]
struct StageLyricLine {
    timestamp_ms: u64,
    text: SharedString,
    translation: Option<SharedString>,
    words: Arc<[StageLyricWord]>,
    enhanced_complete: bool,
    time_label: SharedString,
}

impl StageLyricLine {
    fn from_plain(text: &str) -> Self {
        Self {
            timestamp_ms: 0,
            text: SharedString::from(text.to_owned()),
            translation: None,
            words: Arc::from([]),
            enhanced_complete: false,
            time_label: SharedString::new_static(""),
        }
    }

    fn from_source(line: &LyricLine) -> Self {
        let enhanced_complete = line.words.len() <= MAX_KARAOKE_WORDS_PER_LINE
            && enhanced_words_cover_primary_text(line);
        // Providers occasionally concatenate English timed tokens without
        // spaces. Normalize once for both static text and karaoke rendering.
        let mut display_text = String::new();
        let mut words = Vec::with_capacity(line.words.len());
        for (index, word) in line.words.iter().enumerate() {
            let byte_start = display_text.len();
            let segment = if enhanced_complete {
                display_word_segment(&line.words, index)
            } else {
                word.text.clone()
            };
            display_text.push_str(&segment);
            let byte_end = display_text.len();
            let duration_ms = word
                .duration_ms
                .filter(|duration| *duration > 0)
                .or_else(|| {
                    line.words.get(index + 1).and_then(|next| {
                        let duration = next.timestamp_ms.saturating_sub(word.timestamp_ms);
                        (duration > 0).then_some(duration)
                    })
                });
            words.push(StageLyricWord {
                timestamp_ms: word.timestamp_ms,
                duration_ms,
                byte_start,
                byte_end,
                text: SharedString::from(segment),
            });
        }
        Self {
            timestamp_ms: line.timestamp_ms,
            text: SharedString::from(if enhanced_complete {
                display_text
            } else {
                line.text.clone()
            }),
            translation: line
                .translation
                .as_deref()
                .filter(|translation| !translation.trim().is_empty())
                .map(|translation| SharedString::from(translation.to_owned())),
            words: words.into(),
            enhanced_complete,
            time_label: SharedString::from(format_lyric_time(line.timestamp_ms)),
        }
    }
}

/// Some sources flatten bilingual lyrics into consecutive timed rows instead
/// of marking the secondary line as a translation. Normalize only strong
/// Latin-to-Han pairs; never guess from arbitrary bilingual or timed vocals.
fn stage_lyric_lines(source: &[LyricLine]) -> Vec<StageLyricLine> {
    let mut result = Vec::with_capacity(source.len());
    let mut cursor = 0;
    while cursor < source.len() {
        let mut end = cursor;
        while end + 1 < source.len()
            && untagged_translation_pair(&source[end], &source[end + 1], source.get(end + 2))
        {
            end += 2;
        }
        let repeated_pattern = end - cursor >= 6;
        if end > cursor && (repeated_pattern || source[cursor].timestamp_ms == source[cursor + 1].timestamp_ms) {
            // For a short run, exact timestamps are the only evidence.
            let fold_end = if repeated_pattern { end } else { cursor + 2 };
            for pair in source[cursor..fold_end].chunks_exact(2) {
                let mut primary = StageLyricLine::from_source(&pair[0]);
                primary.translation = Some(SharedString::from(pair[1].text.trim().to_owned()));
                result.push(primary);
            }
            cursor = fold_end;
        } else {
            result.push(StageLyricLine::from_source(&source[cursor]));
            cursor += 1;
        }
    }
    result
}

fn untagged_translation_pair(
    primary: &LyricLine,
    secondary: &LyricLine,
    next: Option<&LyricLine>,
) -> bool {
    fn count_scripts(text: &str) -> (usize, usize, bool) {
        let mut latin = 0;
        let mut han = 0;
        let mut other_cjk = false;
        for ch in text.chars() {
            match ch as u32 {
                0x0041..=0x005a | 0x0061..=0x007a | 0x00c0..=0x024f => latin += 1,
                0x3400..=0x4dbf | 0x4e00..=0x9fff | 0x20000..=0x3134f => han += 1,
                0x3040..=0x30ff | 0xac00..=0xd7af => other_cjk = true,
                _ => {}
            }
        }
        (latin, han, other_cjk)
    }
    if primary.translation.is_some()
        || secondary.translation.is_some()
        || !secondary.words.is_empty()
        || primary.kind != crate::lyrics::LyricLineKind::Lyrics
        || secondary.kind != crate::lyrics::LyricLineKind::Lyrics
        || secondary.timestamp_ms < primary.timestamp_ms
    {
        return false;
    }
    let lag = secondary.timestamp_ms - primary.timestamp_ms;
    if lag > 9_000 {
        return false;
    }
    if lag > 1_500 && let Some(next) = next {
        // For off-beat translations, trust them only when they fall between
        // two lyric cues, and not at the very end of the preceding cue.
        // The caller still requires three consecutive structural pairs.
        let beat = next.timestamp_ms.saturating_sub(primary.timestamp_ms);
        if beat <= lag || beat > 16_000 || lag * 100 > beat * 85 {
            return false;
        }
    }
    let (latin, han, other) = count_scripts(&primary.text);
    let (translated_latin, translated_han, translated_other) = count_scripts(&secondary.text);
    latin >= 4 && han == 0 && !other
        && translated_han >= 2 && translated_han >= translated_latin && !translated_other
}

/// Restore missing English word separators without changing source timestamps.
fn display_word_segment(words: &[crate::lyrics::LyricWord], index: usize) -> String {
    let text = words[index].text.as_str();
    let mut output = text.to_owned();
    if let Some(next) = words.get(index + 1) {
        let last = text.chars().last();
        let first = next.text.chars().next();
        let ends_word = last.is_some_and(|ch| {
            ch.is_ascii_alphanumeric() || matches!(ch, ',' | '.' | '!' | '?' | ';' | ':')
        });
        let begins_word = first.is_some_and(|ch| ch.is_ascii_alphanumeric());
        if ends_word && begins_word {
            output.push(' ');
        }
    }
    output
}

struct StageKaraokeLineView {
    engine: Option<Arc<AudioEngine>>,
    line: StageLyricLine,
    position_ms: u64,
    playback_state: PlaybackState,
    scrubbing: bool,
    animation_epoch: u64,
    settings: StageLyricsSettings,
    _ui_subscription: Subscription,
}

impl StageKaraokeLineView {
    fn new(
        engine: Option<Arc<AudioEngine>>,
        line: StageLyricLine,
        position_ms: u64,
        playback_state: PlaybackState,
        scrubbing: bool,
        settings: StageLyricsSettings,
        ui_events: Entity<app_ui_events::AppUiEventBridge>,
        animation_epoch: u64,
        cx: &mut Context<Self>,
    ) -> Self {
        let subscription = cx.subscribe(&ui_events, |this, _bridge, event, cx| match *event {
            AppUiEvent::PlaybackStateChanged(state) => {
                if this.playback_state != state {
                    // Freeze at the audio clock, not at the previous painted glyph.
                    // A parent state event can arrive between two glyph frames.
                    if !this.scrubbing && let Some(engine) = &this.engine {
                        this.position_ms = engine.progress().1;
                    }
                    this.playback_state = state;
                    this.animation_epoch = this.animation_epoch.wrapping_add(1);
                    cx.notify();
                }
            }
            AppUiEvent::ProgressChanged { position_ms, ratio } => {
                let scrubbing = ratio.is_some();
                // Raw thumb movement must not advance or rewind karaoke.
                let position_ms = if scrubbing { this.position_ms } else { position_ms };
                if this.position_ms != position_ms || this.scrubbing != scrubbing {
                    // Do not restart a running GPU word-reveal animation on
                    // every routine position notification.
                    if karaoke_seek_discontinuity(
                        this.position_ms,
                        position_ms,
                        this.scrubbing,
                        scrubbing,
                    ) {
                        this.animation_epoch = this.animation_epoch.wrapping_add(1);
                    }
                    this.position_ms = position_ms;
                    this.scrubbing = scrubbing;
                    cx.notify();
                }
            }
        });
        Self {
            engine,
            line,
            position_ms,
            playback_state,
            scrubbing,
            animation_epoch,
            settings,
            _ui_subscription: subscription,
        }
    }

    fn refresh_position(&mut self) {
        if self.scrubbing || self.playback_state != PlaybackState::Playing {
            return;
        }
        let Some(engine) = &self.engine else {
            return;
        };
        self.position_ms = engine.progress().1;
    }

    fn next_lyric_update(&self) -> Option<LyricUpdate> {
        if self.scrubbing || self.playback_state != PlaybackState::Playing {
            return None;
        }
        let boundary_delay =
            next_karaoke_timestamp(&self.line, self.position_ms).map(|timestamp| {
                Duration::from_millis(
                    timestamp
                        .saturating_sub(self.position_ms)
                        .max(TRANSPORT_MIN_SLEEP),
                )
            });
        let word_motion = active_enhanced_word_index(&self.line, self.position_ms)
            .is_some_and(|index| {
                let Some(word) = self.line.words.get(index) else { return false; };
                let next = self.line.words.get(index + 1).map(|next| next.timestamp_ms);
                let visual = bounded_sustained_word(word, next);
                let reveal_in_progress =
                    word_reveal_remaining_duration(&visual, self.position_ms).is_some();
                reveal_in_progress
                    || LyricWordMotion::resolve(&self.settings, word, next.is_none())
                        .needs_sample(&visual, self.position_ms)
            });
        let reduced = super::theme::prefers_reduced_motion();
        let release_motion = if self.settings.effect_enabled(StageLyricEffect::AutoEmphasis, reduced) {
            active_enhanced_word_index(&self.line, self.position_ms).is_some_and(|active| {
                self.line.words[..active]
                    .iter()
                    .enumerate()
                    .rev()
                    .filter(|(_, word)| should_emphasize_sustained_word(word))
                    .any(|(index, word)| {
                        sustained_release_needs_frame(
                            word,
                            self.line.words.get(index + 1).map(|next| next.timestamp_ms),
                            self.position_ms,
                        )
                    })
            })
        } else {
            false
        };
        if word_motion || release_motion
            || glyph_lift_needs_frame(&self.line, &self.settings, self.position_ms, reduced)
        {
            Some(LyricUpdate::Presentation)
        } else {
            boundary_delay.map(LyricUpdate::After)
        }
    }
}

enum LyricUpdate {
    Presentation,
    After(Duration),
}

impl Render for StageKaraokeLineView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.refresh_position();
        match self.next_lyric_update() {
            Some(LyricUpdate::Presentation) => window.request_animation_frame(),
            Some(LyricUpdate::After(delay)) => window.request_invalidation_at(Instant::now() + delay, cx),
            None => {}
        }

        let current_word = active_enhanced_word_index(&self.line, self.position_ms);
        native::render(&self.line, current_word, self.position_ms, &self.settings)
    }
}

pub(super) fn sync_if_created(app: &MusicApp, cx: &mut Context<MusicApp>) {
    let existing = cx
        .try_global::<StageLyricsViewCache>()
        .and_then(|cache| cache.view.clone());
    if let Some(view) = existing {
        let stage_active = app.stage_open || app.stage_animating;
        view.update(cx, |view, cx| view.sync_from_app(app, stage_active, cx));
    }
}

pub(super) fn commit_seek_if_created(position_ms: u64, cx: &mut Context<MusicApp>) {
    let existing = cx
        .try_global::<StageLyricsViewCache>()
        .and_then(|cache| cache.view.clone());
    if let Some(view) = existing {
        view.update(cx, |view, cx| view.commit_seek(position_ms, cx));
    }
}

pub(super) fn cancel_scrub_if_created(position_ms: u64, cx: &mut Context<MusicApp>) {
    let existing = cx
        .try_global::<StageLyricsViewCache>()
        .and_then(|cache| cache.view.clone());
    if let Some(view) = existing {
        view.update(cx, |view, cx| {
            if view.scrubbing {
                view.commit_seek(position_ms, cx);
            }
        });
    }
}

pub(super) fn view(app: &MusicApp, cx: &mut Context<MusicApp>) -> Entity<StageLyricsView> {
    let parent = cx.entity().downgrade();
    let engine = app.engine.clone();
    let ui_events = app_ui_events::bridge(cx);
    let view = cx.update_default_global(|cache: &mut StageLyricsViewCache, cx| {
        if let Some(view) = &cache.view {
            return view.clone();
        }
        let view_events = ui_events.clone();
        let view = cx.new(move |cx| StageLyricsView::new(parent, engine, view_events, cx));
        cache.view = Some(view.clone());
        view
    });

    let stage_active = app.stage_open || app.stage_animating;
    view.update(cx, |view, cx| view.sync_from_app(app, stage_active, cx));
    view
}

pub(super) struct StageLyricsView {
    parent: WeakEntity<MusicApp>,
    engine: Option<Arc<AudioEngine>>,
    lines: Arc<[StageLyricLine]>,
    track_id: Option<TrackId>,
    source_ptr: usize,
    source_len: usize,
    has_timeline: bool,
    position_ms: u64,
    playback_state: PlaybackState,
    active_index: Option<usize>,
    focus_from_index: Option<usize>,
    focus_started_at: Option<Instant>,
    focus_duration: Duration,
    active_karaoke_index: Option<usize>,
    active_karaoke_line: Option<Entity<StageKaraokeLineView>>,
    ui_events: Entity<app_ui_events::AppUiEventBridge>,
    hovered_index: Option<usize>,
    karaoke_epoch: u64,
    transport_generation: u64,
    reading_until: Option<Instant>,
    reading_center_index: Option<usize>,
    reading_scroll_remainder: f32,
    playback_stack_handoff: Option<LyricStackMotion>,
    opening_catchup: Option<StageOpeningCatchup>,
    portrait_reveal_started: Option<Instant>,
    row_heights: Vec<f32>,
    row_height_measured: Vec<bool>,
    row_prefix_sum: Vec<f32>,
    viewport_width: f32,
    viewport_height: f32,
    stage_active: bool,
    scrubbing: bool,
    settings: StageLyricsSettings,
    _ui_subscription: Subscription,
}

impl StageLyricsView {
    fn new(
        parent: WeakEntity<MusicApp>,
        engine: Option<Arc<AudioEngine>>,
        ui_events: Entity<app_ui_events::AppUiEventBridge>,
        cx: &mut Context<Self>,
    ) -> Self {
        let transport_generation = engine
            .as_ref()
            .map_or(0, |engine| engine.transport_generation());
        let ui_events_for_view = ui_events.clone();
        let ui_subscription = cx.subscribe(&ui_events, |this, _bridge, event, cx| {
            this.apply_ui_event(*event, cx);
        });
        Self {
            parent,
            engine,
            lines: Arc::from(Vec::<StageLyricLine>::new()),
            track_id: None,
            source_ptr: 0,
            source_len: 0,
            has_timeline: false,
            position_ms: 0,
            playback_state: PlaybackState::Paused,
            active_index: None,
            focus_from_index: None,
            focus_started_at: None,
            focus_duration: LYRIC_FOCUS_TRANSITION_DURATION,
            active_karaoke_index: None,
            active_karaoke_line: None,
            ui_events: ui_events_for_view,
            hovered_index: None,
            karaoke_epoch: 0,
            transport_generation,
            reading_until: None,
            reading_center_index: None,
            reading_scroll_remainder: 0.0,
            playback_stack_handoff: None,
            opening_catchup: None,
            portrait_reveal_started: None,
            row_heights: Vec::new(),
            row_height_measured: Vec::new(),
            row_prefix_sum: vec![0.0],
            viewport_width: 0.0,
            viewport_height: 0.0,
            stage_active: false,
            scrubbing: false,
            settings: StageLyricsSettings::default(),
            _ui_subscription: ui_subscription,
        }
    }

    fn apply_ui_event(&mut self, event: AppUiEvent, cx: &mut Context<Self>) {
        match event {
            AppUiEvent::PlaybackStateChanged(state) => {
                if self.playback_state != state {
                    if !self.scrubbing && let Some(engine) = &self.engine {
                        self.position_ms = engine.progress().1;
                        self.update_active_index();
                    }
                    self.playback_state = state;
                    self.karaoke_epoch = self.karaoke_epoch.wrapping_add(1);
                    cx.notify();
                }
            }
            AppUiEvent::ProgressChanged { position_ms, ratio } => {
                let scrubbing = ratio.is_some();
                let was_scrubbing = self.scrubbing;
                if scrubbing {
                    if !was_scrubbing {
                        self.scrubbing = true;
                        self.karaoke_epoch = self.karaoke_epoch.wrapping_add(1);
                        cx.notify();
                    }
                    return;
                }
                if was_scrubbing {
                    self.commit_seek(position_ms, cx);
                    return;
                }
                let mut changed = false;

                let previous_position_ms = self.position_ms;
                self.position_ms = position_ms;

                if karaoke_seek_discontinuity(
                    previous_position_ms,
                    position_ms,
                    was_scrubbing,
                    scrubbing,
                ) {
                    self.opening_catchup = None;
                }
                let active_changed = self.update_active_index();
                changed |= active_changed;

                if changed {
                    cx.notify();
                }
            }
        }
    }

    fn commit_seek(&mut self, position_ms: u64, cx: &mut Context<Self>) {
        self.position_ms = position_ms;
        self.scrubbing = false;
        self.opening_catchup = None;
        self.reading_until = None;
        self.reading_center_index = None;
        self.hovered_index = None;
        self.active_index = lyric_index_at(&self.lines, self.has_timeline, position_ms);
        self.focus_from_index = None;
        self.focus_started_at = None;
        self.playback_stack_handoff = None;
        self.active_karaoke_index = None;
        self.active_karaoke_line = None;
        self.karaoke_epoch = self.karaoke_epoch.wrapping_add(1);
        cx.notify();
    }

    fn sync_from_app(&mut self, app: &MusicApp, stage_active: bool, cx: &mut Context<Self>) {
        let engine_changed = match (&self.engine, &app.engine) {
            (Some(current), Some(next)) => !Arc::ptr_eq(current, next),
            (None, None) => false,
            _ => true,
        };
        if engine_changed {
            self.engine = app.engine.clone();
        }

        let transport_generation = self
            .engine
            .as_ref()
            .map_or(0, |engine| engine.transport_generation());
        let transport_changed = engine_changed || self.transport_generation != transport_generation;
        if transport_changed {
            self.transport_generation = transport_generation;
        }

        let track_id = app.snapshot.current_track.as_ref().map(|track| track.id);
        let document = track_id.and_then(|id| app.lyrics.get(&id));
        let timed_source = document.map_or(&[][..], |document| document.timed_lines());
        let has_timeline = !timed_source.is_empty();
        let plain_source = (!has_timeline)
            .then(|| {
                document.and_then(|document| {
                    document
                        .plain
                        .as_deref()
                        .or(document.translation.as_deref())
                })
            })
            .flatten()
            .filter(|text| !text.trim().is_empty());
        let (source_ptr, source_len) = if has_timeline {
            (timed_source.as_ptr() as usize, timed_source.len())
        } else {
            plain_source.map_or((0, 0), |text| (text.as_ptr() as usize, text.len()))
        };

        let source_changed = self.track_id != track_id
            || self.source_ptr != source_ptr
            || self.source_len != source_len
            || self.has_timeline != has_timeline;
        let playback_state_changed = self.playback_state != app.snapshot.state;
        let stage_active_changed = self.stage_active != stage_active;
        let settings_changed = self.settings != app.config.stage.lyrics;
        let mut changed = engine_changed;
        if settings_changed {
            let next = &app.config.stage.lyrics;
            let geometry_changed = self.settings.font_size != next.font_size
                || self.settings.alignment != next.alignment
                || self.settings.show_translation != next.show_translation;
            let karaoke_changed = geometry_changed
                || self.settings.motion != next.motion
                || self.settings.effects != next.effects;
            self.settings = next.clone();
            let reduced = super::theme::prefers_reduced_motion();
            if !next.effect_enabled(StageLyricEffect::DrawerEntry, reduced) {
                self.opening_catchup = None;
            }
            if !next.effect_enabled(StageLyricEffect::LineFollow, reduced) && !self.is_reading() {
                self.playback_stack_handoff = None;
                self.focus_started_at = None;
                self.focus_from_index = None;
            }
            if karaoke_changed {
                self.active_karaoke_index = None;
                self.active_karaoke_line = None;
                self.karaoke_epoch = self.karaoke_epoch.wrapping_add(1);
            }
            if geometry_changed {
                self.reset_row_geometry();
            }
            changed = true;
        }

        if source_changed {
            self.track_id = track_id;
            self.source_ptr = source_ptr;
            self.source_len = source_len;
            self.has_timeline = has_timeline;
            self.lines = if has_timeline {
                stage_lyric_lines(timed_source).into()
            } else {
                plain_source
                    .map(|text| {
                        text.lines()
                            .map(str::trim)
                            .filter(|line| !line.is_empty())
                            .map(StageLyricLine::from_plain)
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default()
                    .into()
            };
            self.active_index = None;
            self.focus_from_index = None;
            self.focus_started_at = None;
            self.active_karaoke_index = None;
            self.active_karaoke_line = None;
            self.hovered_index = None;
            self.reading_until = None;
            self.reading_center_index = None;
            self.reading_scroll_remainder = 0.0;
            self.playback_stack_handoff = None;
            self.opening_catchup = None;
            self.reset_row_geometry();
            self.scrubbing = false;
            self.karaoke_epoch = self.karaoke_epoch.wrapping_add(1);
            changed = true;
        }

        if transport_changed && !source_changed {
            self.karaoke_epoch = self.karaoke_epoch.wrapping_add(1);
            self.active_karaoke_index = None;
            self.active_karaoke_line = None;
            changed = true;
        }

        let live_position_ms = self
            .engine
            .as_ref()
            .map_or(app.snapshot.position_ms, |engine| engine.progress().1);
        let position_ms = if self.scrubbing {
            self.position_ms
        } else {
            live_position_ms
        };
        let position_changed = self.position_ms != position_ms;
        if position_changed {
            self.position_ms = position_ms;
        }

        if playback_state_changed {
            self.playback_state = app.snapshot.state;
            self.karaoke_epoch = self.karaoke_epoch.wrapping_add(1);
            changed = true;
        }

        if stage_active_changed {
            self.stage_active = stage_active;
            self.focus_from_index = None;
            self.focus_started_at = None;
            self.playback_stack_handoff = None;
            self.hovered_index = None;
            self.active_karaoke_index = None;
            self.active_karaoke_line = None;
            if stage_active {
                self.karaoke_epoch = self.karaoke_epoch.wrapping_add(1);
                // Returning to the stage is not a new lyric cue: start from the
                // current audio position, not the active row remembered before hiding.
                self.active_index = lyric_index_at(&self.lines, self.has_timeline, position_ms);
                if self.has_timeline
                    && let Some(origin) = self.active_index.filter(|&index| index > 0)
                    && app.stage_open
                    && app.stage_animating
                    && self.settings.effect_enabled(
                        StageLyricEffect::DrawerEntry,
                        super::theme::prefers_reduced_motion(),
                    )
                {
                    self.opening_catchup = Some(StageOpeningCatchup {
                        origin,
                        motion: None,
                    });
                }
            } else {
                self.opening_catchup = None;
                self.reading_until = None;
                self.reading_center_index = None;
                self.reading_scroll_remainder = 0.0;
            }
            changed = true;
        }

        let active_changed = self.update_active_index();
        changed |= active_changed;

        if changed {
            cx.notify();
        }
    }

    fn sync_active_karaoke_leaf(&mut self, settings: &StageLyricsSettings, cx: &mut Context<Self>) {
        let desired_index = if self.stage_active && !self.is_reading() {
            self.active_index.filter(|index| {
                self.lines
                    .get(*index)
                    .is_some_and(|line| line.enhanced_complete)
            })
        } else {
            None
        };

        if self.active_karaoke_index == desired_index
            && self.active_karaoke_line.is_some() == desired_index.is_some()
        {
            return;
        }

        self.active_karaoke_index = desired_index;
        self.active_karaoke_line = desired_index.map(|index| {
            let line = self.lines[index].clone();
            let engine = self.engine.clone();
            let ui_events = self.ui_events.clone();
            let position_ms = self.position_ms;
            let playback_state = self.playback_state;
            let scrubbing = self.scrubbing;
            let animation_epoch = self.karaoke_epoch;
            let settings = settings.clone();
            cx.new(move |cx| {
                StageKaraokeLineView::new(
                    engine,
                    line,
                    position_ms,
                    playback_state,
                    scrubbing,
                    settings,
                    ui_events,
                    animation_epoch,
                    cx,
                )
            })
        });
    }

    fn reset_row_geometry(&mut self) {
        // Multi-line primary lyrics and their translations must be allocated
        // BEFORE the first paint. A live cached karaoke leaf can temporarily
        // report a zero-sized intrinsic box; reserving only the 82px single-
        // line slot makes the translation and following line paint on top of
        // the active English lyric until an observer updates the prefix sum.
        let content_width = stage_lyric_content_width(self.viewport_width, 1100.0);
        let settings = fit_lyric_typography(&self.settings, content_width);
        self.row_heights = self
            .lines
            .iter()
            .map(|line| estimated_lyric_row_height_at(line, content_width, &settings))
            .collect();
        self.row_height_measured.clear();
        self.row_height_measured.resize(self.lines.len(), false);
        self.rebuild_row_prefix_sum();
    }

    fn rebuild_row_prefix_sum(&mut self) {
        self.row_prefix_sum.clear();
        self.row_prefix_sum.reserve(self.row_heights.len() + 1);
        self.row_prefix_sum.push(0.0);
        let mut total = 0.0;
        for height in self.row_heights.iter().copied() {
            total += height.max(1.0);
            self.row_prefix_sum.push(total);
        }
    }

    fn update_row_height(&mut self, index: usize, height: f32, cx: &mut Context<Self>) {
        if !height.is_finite() || height <= 1.0 || index >= self.row_heights.len() {
            return;
        }

        if let Some(measured) = self.row_height_measured.get_mut(index) {
            *measured = true;
        }

        // Mark a row measured without invalidating the full lyric tree when
        // its geometry is unchanged. Observers previously caused redundant
        // first-measurement redraws across every visible row during stage open.
        // Absolute lyric slots derive their offsets from the prefix sum.
        // GPUI can briefly report the text-only box (without row margins) as
        // the first measurement while karaoke/blur layers are rebuilt. Never
        // compress below one full line, or an adjacent lyric paints over it.
        // A measured multiline row may grow; keep that footprint for this
        // viewport until the next width change / track reset. Shrinking on
        // each active-word transition caused unstable adjacent offsets.
        let reserved = height.max(PLAYBACK_STACK_DEFAULT_ROW_HEIGHT_PX);
        if reserved > self.row_heights[index] + 0.5 {
            let growth = reserved - self.row_heights[index];
            self.row_heights[index] = reserved;
            self.rebuild_row_prefix_sum();
            let center = if self.is_reading() {
                self.reading_center_index.or(self.active_index)
            } else {
                self.active_index
            };
            if center.is_some_and(|center| index < center) {
                // Wrapped text above the focus changed the coordinate origin.
                // Keep the focus and every unaffected row on the same path.
                if let Some(LyricStackMotion::Reading(motion)) = self.playback_stack_handoff.as_mut() {
                    *motion = motion.rebase(growth);
                }
            }
            cx.notify();
        }
    }

    pub(super) fn begin_portrait_reveal(&mut self, cx: &mut Context<Self>) {
        self.opening_catchup = None;
        self.playback_stack_handoff = None;
        self.portrait_reveal_started = Some(Instant::now());
        cx.notify();
    }

    fn update_viewport_size(&mut self, width: f32, height: f32, cx: &mut Context<Self>) {
        if !width.is_finite() || !height.is_finite() || width <= 1.0 || height <= 1.0 {
            return;
        }

        let width_changed = (self.viewport_width - width).abs() > 0.5;
        let height_changed = (self.viewport_height - height).abs() > 0.5;
        if !width_changed && !height_changed {
            return;
        }

        let had_column = self.viewport_width > 1.0;
        self.viewport_width = width;
        self.viewport_height = height;
        if width_changed {
            // A narrower column may wrap additional rows; a wider one may
            // unwrap them. Recalculate only when the real column width changes.
            self.active_karaoke_index = None;
            self.active_karaoke_line = None;
            if had_column {
                self.playback_stack_handoff = None;
                self.opening_catchup = None;
            }
            self.reset_row_geometry();
        }
        cx.notify();
    }

    fn update_active_index(&mut self) -> bool {
        let active = lyric_index_at(&self.lines, self.has_timeline, self.position_ms);

        if self.active_index == active {
            return false;
        }

        let previous = self.active_index;
        let now = Instant::now();
        let active_elapsed_ms = active
            .and_then(|index| self.lines.get(index))
            .map_or(0, |line| self.position_ms.saturating_sub(line.timestamp_ms));
        let cue_gap_ms = active
            .and_then(|index| {
                self.lines.get(index + 1).map(|next| {
                    next.timestamp_ms
                        .saturating_sub(self.lines[index].timestamp_ms)
                })
            })
            .unwrap_or(u64::MAX);
        let follow_motion = self.settings.effect_enabled(
            StageLyricEffect::LineFollow, super::theme::prefers_reduced_motion(),
        );
        if !self.is_reading() && !follow_motion {
            self.focus_from_index = None;
            self.focus_started_at = None;
        }
        if !self.is_reading() && follow_motion {
            self.focus_duration = bounded_focus_duration(cue_gap_ms);
            // Reading focus is owned by begin_reading_mode. Audio may continue
            // advancing underneath, but it must not steal the visual focus from
            // the row the listener scrolled to.
            self.focus_from_index = previous;
            // Align the focus transition with the audio clock instead of the UI
            // wake-up time. A late repaint must not restart a full fade for a line
            // that already started hundreds of milliseconds ago, and short cues
            // must not wait for a 480ms focus animation.
            self.focus_started_at = previous.map(|_| {
                let elapsed = Duration::from_millis(active_elapsed_ms).min(self.focus_duration);
                now.checked_sub(elapsed).unwrap_or(now)
            });
        }

        self.playback_stack_handoff = match (previous, active) {
            (Some(from_active), Some(to_active))
                if self.stage_active
                    && follow_motion
                    && self.opening_catchup.is_none()
                    && !self.is_reading()
                    && !self.scrubbing
                    && to_active > from_active
                    && to_active - from_active <= 3 =>
            {
                let blur_rows = usize::from(self.settings.lyrics_blur_rows());
                let history = PLAYBACK_STACK_HISTORY_ROWS.max(blur_rows);
                let target = lyric_stack_scroll_offset(&self.row_prefix_sum, to_active);
                let source = lyric_stack_scroll_offset(&self.row_prefix_sum, from_active);
                let mut waves = match self.playback_stack_handoff.take() {
                    Some(LyricStackMotion::Playback { waves, .. }) => waves,
                    _ => Vec::new(),
                };
                waves.retain(|wave| wave.deadline() > now);
                // Drop already elapsed cues; only the last fraction of a second
                // of movement can overlap this one. No per-frame allocation.
                let oldest_offset: f32 = waves.iter().map(|wave| wave.remaining_px(0, now)).sum();
                let first_index = self.row_prefix_sum
                    .partition_point(|top| *top <= source - oldest_offset)
                    .saturating_sub(1 + history);
                let last_index = to_active
                    .saturating_add(PLAYBACK_STACK_FUTURE_ROWS.max(blur_rows))
                    .min(self.lines.len().saturating_sub(1));
                waves.push(LyricCueWave {
                    lead_index: from_active.saturating_sub(1),
                    distance_px: (target - source).max(0.0),
                    started_at: now,
                    duration: bounded_lyric_scroll_duration(cue_gap_ms),
                });
                Some(LyricStackMotion::Playback { first_index, last_index, waves })
            }
            _ if self.is_reading()
                && matches!(self.playback_stack_handoff, Some(LyricStackMotion::Reading(_))) =>
            {
                self.playback_stack_handoff.take()
            }
            _ => None,
        };

        // The same lyric row changes from static text to a timed word
        // layout when it becomes active. Old measured heights are no longer
        // valid; without remeasuring, the next absolute row overlaps wrapped
        // Japanese/Chinese/English lines.
        for index in [previous, active].into_iter().flatten() {
            if let Some(measured) = self.row_height_measured.get_mut(index) {
                *measured = false;
            }
        }

        self.active_index = active;
        self.active_karaoke_index = None;
        self.active_karaoke_line = None;
        if !self.is_reading() {
            self.hovered_index = None;
        }
        self.karaoke_epoch = self.karaoke_epoch.wrapping_add(1);
        if !self.is_reading() {
            self.reading_center_index = None;
        }
        true
    }

    #[inline]
    fn transport_should_run(&self) -> bool {
        self.has_timeline
            && self.stage_active
            && self.playback_state == PlaybackState::Playing
            && self.engine.is_some()
            && !self.lines.is_empty()
    }

    fn next_transport_delay(&self) -> Option<Duration> {
        let (_, position_ms, _) = self.engine.as_ref()?.progress();
        let next = self.lines.partition_point(|line| line.timestamp_ms <= position_ms);
        let timestamp = self.lines.get(next)?.timestamp_ms;
        Some(Duration::from_millis(
            timestamp
                .saturating_sub(position_ms)
                .max(TRANSPORT_MIN_SLEEP),
        ))
    }

    fn refresh_transport(&mut self) {
        if !self.transport_should_run() || self.scrubbing {
            return;
        }
        let Some(engine) = &self.engine else {
            return;
        };
        let (_, position_ms, _) = engine.progress();
        if position_ms == self.position_ms {
            return;
        }

        self.position_ms = position_ms;
        let _active_changed = self.update_active_index();
    }

    #[inline]
    fn is_reading(&self) -> bool {
        !self.has_timeline
            || self
                .reading_until
                .is_some_and(|until| until > Instant::now())
    }

    fn begin_reading_mode(&mut self, wheel_delta_y: f32, cx: &mut Context<Self>) {
        if !wheel_delta_y.is_finite() || self.lines.is_empty() {
            return;
        }
        let was_reading = self.is_reading();
        self.reading_until = Some(Instant::now() + READING_MODE_DURATION);
        if !was_reading {
            self.focus_from_index = None;
            self.focus_started_at = None;
        }

        let wheel_steps =
            take_reading_wheel_steps(&mut self.reading_scroll_remainder, wheel_delta_y);
        if wheel_steps == 0 {
            if !was_reading {
                cx.notify();
            }
            return;
        }

        let max_index = self.lines.len().saturating_sub(1);
        let previous = self
            .reading_center_index
            .or(self.active_index)
            .unwrap_or(0)
            .min(max_index);
        let next = if wheel_steps < 0 {
            previous
                .saturating_add(wheel_steps.unsigned_abs())
                .min(max_index)
        } else {
            previous.saturating_sub(wheel_steps as usize)
        };
        if previous == next {
            return;
        }

        // Reuse the playback stack motion, rather
        // than remounting a different set of rows instantly on every wheel
        // message. Include BOTH sets of visible rows for the transition.
        let now = Instant::now();
        // Once the user is actively scrolling, each new wheel event must move
        // the viewport with the input instead of chasing a short animation.
        // A single isolated notch still gets a 140ms settle.
        let handoff = self.playback_stack_handoff.as_ref().filter(|motion| motion.deadline() > now);
        let continuous = matches!(handoff, Some(LyricStackMotion::Reading(_)))
            || wheel_steps.unsigned_abs() > 1;
        let from_scroll_px = lyric_stack_scroll_offset(&self.row_prefix_sum, previous)
            - handoff.map_or(0.0, |motion| motion.offset_px(previous, now));
        self.playback_stack_handoff = Some(LyricStackMotion::Reading(LyricPlaybackStackHandoff {
            from_scroll_px,
            to_scroll_px: lyric_stack_scroll_offset(&self.row_prefix_sum, next),
            first_index: previous
                .min(next)
                .saturating_sub(READING_STACK_HISTORY_ROWS),
            last_index: previous
                .max(next)
                .saturating_add(READING_STACK_FUTURE_ROWS)
                .min(max_index),
            started_at: now,
            entry_velocity_px_s: None,
            duration: if continuous || super::theme::prefers_reduced_motion() {
                Duration::ZERO
            } else {
                LYRIC_READING_SCROLL_DURATION
            },
        }));
        self.reading_center_index = Some(next);
        self.focus_from_index = Some(previous);
        self.focus_started_at = (!super::theme::prefers_reduced_motion()).then_some(now);
        self.focus_duration = LYRIC_READING_FOCUS_DURATION;
        cx.notify();
    }

    fn expire_deadlines(&mut self, now: Instant) {
        if self.reading_until.is_some_and(|until| until <= now) {
            self.reading_until = None;
            self.reading_center_index = None;
            self.focus_from_index = None;
            self.focus_started_at = None;
            self.karaoke_epoch = self.karaoke_epoch.wrapping_add(1);
        }

        if self
            .focus_started_at
            .is_some_and(|started_at| started_at + self.focus_duration <= now)
        {
            self.focus_from_index = None;
            self.focus_started_at = None;
        }

        if self
            .playback_stack_handoff
            .as_ref()
            .is_some_and(|handoff| handoff.deadline() <= now)
        {
            self.playback_stack_handoff = None;
        }
        if self
            .opening_catchup
            .is_some_and(|catchup| catchup.finished(now))
        {
            self.opening_catchup = None;
        }
    }

    fn departing_highlight(&self, now: Instant) -> Option<(usize, f32)> {
        if self.playback_state != PlaybackState::Playing || self.scrubbing || self.is_reading() {
            return None;
        }
        let index = self.focus_from_index?;
        if Some(index.saturating_add(1)) != self.active_index {
            return None;
        }
        let line = self.lines.get(index).filter(|line| line.enhanced_complete)?;
        let word = line.words.last()?;
        let motion = LyricWordMotion::resolve(&self.settings, word, true);
        let reduced = super::theme::prefers_reduced_motion();
        let letter_hold = line_has_glyph_hold(line, &self.settings, reduced);
        if !letter_hold && !motion.tail_glow && !motion.emphasize {
            return None;
        }
        let next_onset = self.lines.get(index + 1)?.timestamp_ms;
        let word_end = word.timestamp_ms.saturating_add(word.duration_ms.unwrap_or(0));
        if !letter_hold && next_onset.saturating_sub(word_end) >= SUSTAINED_RELEASE_MS {
            return None;
        }
        let elapsed = now.saturating_duration_since(self.focus_started_at?);
        let tail_ms = if letter_hold { GLYPH_RISE_MAX_MS } else { SUSTAINED_RELEASE_MS };
        let duration = self.focus_duration.min(Duration::from_millis(tail_ms));
        let gain = lyric_departure_gain(elapsed, duration);
        (gain > 0.0).then_some((index, gain))
    }

    fn schedule_deadlines(&self, window: &mut Window, cx: &Context<Self>) {
        let now = Instant::now();
        if self.transport_should_run()
            && let Some(delay) = self.next_transport_delay()
        {
            window.request_invalidation_at(now + delay, cx);
        }
        if let Some(until) = self.reading_until
            && until > now
        {
            window.request_invalidation_at(until, cx);
        }
        // Also wake at the boundary so the last animation frame commits its
        // settled clip/visibility even when the audio has no new cue.
        if let Some(handoff) = &self.playback_stack_handoff {
            let deadline = handoff.deadline();
            if deadline > now {
                window.request_invalidation_at(deadline, cx);
            }
        }
        if self.departing_highlight(now).is_some() {
            window.request_animation_frame();
        }
        if let Some(started_at) = self.focus_started_at {
            let deadline = started_at + self.focus_duration;
            if deadline > now {
                window.request_animation_frame();
                window.request_invalidation_at(deadline, cx);
            }
        }
    }
}

impl Render for StageLyricsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let frame_now = window.animation_time();
        self.expire_deadlines(frame_now);
        self.refresh_transport();
        self.schedule_deadlines(window, cx);

        if self.lines.is_empty() {
            return div()
                .id("stage-lyrics-view")
                .flex_1()
                .h_full()
                .min_w(px(0.0))
                .min_h(px(0.0))
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_3()
                .child(themed_icon(icon!(music), 36.0, dark::white(0.25)))
                .child(
                    div()
                        .text_lg()
                        .text_color(dark::white(0.50))
                        .child(crate::i18n::text("ui-no-lyrics-to-display-27f063", "暂无可显示歌词")),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(dark::white(0.30))
                        .child(crate::i18n::text("ui-supports-embedded-lrc-or-online-lyric-lookup-5d4193", "支持内嵌 LRC 或联网自动检索")),
                );
        }

        let active = self
            .active_index
            .unwrap_or(0)
            .min(self.lines.len().saturating_sub(1));
        let reading_mode = self.is_reading();
        let reduced_motion = super::theme::prefers_reduced_motion();
        let intro = (!reading_mode).then(|| {
            let duration = self.engine.as_ref().map_or(0, |engine| engine.progress().2);
            let intro_end = lyric_intro_end(self.has_timeline, self.lines[0].timestamp_ms, duration)?;
            lyric_intro_frame(intro_end, self.position_ms, reduced_motion)
        }).flatten();
        if self.transport_should_run() && !self.scrubbing
            && let Some(intro) = intro
        {
            match intro.wake {
                IntroWake::NextFrame => window.request_animation_frame(),
                IntroWake::At(ms) => window.request_invalidation_at(
                    Instant::now() + Duration::from_millis(ms.saturating_sub(self.position_ms)),
                    cx,
                ),
            }
        }
        let center_index = if reading_mode {
            self.reading_center_index.unwrap_or(active)
        } else {
            active
        }
        .min(self.lines.len().saturating_sub(1));

        let handoff = self
            .playback_stack_handoff
            .as_ref()
            .filter(|handoff| handoff.deadline() > frame_now)
            .filter(|handoff| !reading_mode || matches!(handoff, LyricStackMotion::Reading(_)))
            .map(LyricStackMotion::bounds);
        let opening_catchup = self.opening_catchup;

        let blur_rows = usize::from(self.settings.lyrics_blur_rows());
        let first_index = if reading_mode {
            handoff
                .map(|(first, _)| first)
                .unwrap_or_else(|| center_index.saturating_sub(READING_STACK_HISTORY_ROWS))
        } else {
            handoff
                .map(|(first, _)| first)
                .unwrap_or_else(|| active.saturating_sub(PLAYBACK_STACK_HISTORY_ROWS.max(blur_rows)))
        };
        let first_index = opening_catchup.map_or(first_index, |catchup| {
            first_index.min(catchup.first_index())
        });
        let last_index = if reading_mode {
            handoff.map(|(_, last)| last).unwrap_or_else(|| {
                center_index
                    .saturating_add(READING_STACK_FUTURE_ROWS)
                    .min(self.lines.len().saturating_sub(1))
            })
        } else {
            handoff
                .map(|(_, last)| last)
                .unwrap_or_else(|| {
                    active
                        .saturating_add(PLAYBACK_STACK_FUTURE_ROWS.max(blur_rows))
                        .min(self.lines.len().saturating_sub(1))
                })
        };

        let fallback_viewport = window.viewport_size();
        let viewport_height = if self.viewport_height > 1.0 {
            self.viewport_height
        } else {
            f32::from(fallback_viewport.height).max(1.0)
        };
        let mobile_portrait = cfg!(target_os = "android") && fallback_viewport.width < fallback_viewport.height;
        let anchor_y = if mobile_portrait {
            (viewport_height * PORTRAIT_LYRIC_ANCHOR_RATIO).clamp(14.0, 26.0)
        } else {
            viewport_height * LYRIC_ANCHOR_RATIO
        };
        let reveal_progress = if mobile_portrait {
            self.portrait_reveal_started.map_or(1.0, |started| {
                let end = started + PORTRAIT_LYRIC_REVEAL;
                if frame_now < end {
                    window.request_animation_frame();
                }
                (frame_now.saturating_duration_since(started).as_secs_f32()
                    / PORTRAIT_LYRIC_REVEAL.as_secs_f32()).clamp(0.0, 1.0)
            })
        } else {
            1.0
        };
        let opening = opening_catchup.is_some();
        let opening_offset = if let Some(catchup) = self.opening_catchup.as_mut() {
            let offset = catchup.offset(frame_now, &self.row_prefix_sum, center_index, viewport_height);
            if catchup.end().is_some_and(|end| frame_now < end) {
                // A single clock drives all visible rows. Per-row GPUI
                // animations previously paused/restarted on drawer relayout.
                window.request_animation_frame();
            }
            offset
        } else {
            0.0
        };
        if handoff.is_some() {
            window.request_animation_frame();
        }
        let focus_handoff = self.focus_from_index.zip(self.focus_started_at)
            .map(|(from, started)| {
                let elapsed = frame_now.saturating_duration_since(started);
                let phase = elapsed.as_secs_f32() / self.focus_duration.as_secs_f32().max(f32::EPSILON);
                (from, phase.clamp(0.0, 1.0))
            });
        // Explicit width sidesteps Taffy 0.11's percent-width text measurement
        // mismatch when a padded flex parent contains wrapped lyric text.
        let lyric_text_width =
            if mobile_portrait && self.viewport_width <= 1.0 {
                let width = f32::from(fallback_viewport.width);
                let inner_width = width - 2.0 * (width * 0.042).clamp(12.0, 26.0);
                stage_lyric_content_width(inner_width, width)
            } else {
                stage_lyric_content_width(self.viewport_width, f32::from(fallback_viewport.width))
            };
        let lines = self.lines.clone();
        let lyric_settings = fit_lyric_typography(&self.settings, lyric_text_width);
        self.sync_active_karaoke_leaf(&lyric_settings, cx);
        let active_karaoke_line = self.active_karaoke_line.clone();
        let departing_highlight = self.departing_highlight(frame_now);
        let position_ms = self.position_ms;
        let view = cx.entity().downgrade();
        let parent = self.parent.clone();
        let row_motion = handoff.and(self.playback_stack_handoff.as_ref());

        let mut stack = div()
            .id("stage-lyrics-visible-stack")
            .relative()
            .size_full();

        let intro_offset = if let Some(intro) = intro {
            stack = stack.child(render_intro_dots(
                intro,
                anchor_y,
                lyric_settings.font_size,
                lyric_settings.line_height(),
                lyric_text_width,
                lyric_settings.alignment,
            ));
            PLAYBACK_STACK_DEFAULT_ROW_HEIGHT_PX * intro.opacity
        } else {
            0.0
        };
        // No lyric line is active until its authored onset. Use an out-of-range
        // focus only for paint; layout and indexing still use the first real row.
        let visual_active = if reading_mode {
            center_index
        } else {
            self.active_index.unwrap_or(usize::MAX)
        };

        for index in first_index..=last_index {
            let row_height = self
                .row_heights
                .get(index)
                .copied()
                .unwrap_or(PLAYBACK_STACK_DEFAULT_ROW_HEIGHT_PX)
                .max(PLAYBACK_STACK_DEFAULT_ROW_HEIGHT_PX);
            let y = playback_stack_row_top(index, center_index, &self.row_prefix_sum, anchor_y)
                + intro_offset;
            let seek_allowed = !opening
                && (reading_mode || handoff.is_none())
                && !lines[index].text.trim().is_empty()
                && lyric_seek_area_contains_row(y, row_height, viewport_height);
            let hovered = seek_allowed && self.hovered_index == Some(index);
            // During a handoff the stack can still cover its previous
            // viewport after a newer line boundary is reported.
            // Keep ALL bounded endpoint rows mounted until the animation
            // settles; endpoint-only culling made lines blink/disappear when
            // wheel input or lyric boundaries arrived mid-transition.
            // Outside a handoff we can safely cull genuinely offscreen rows.
            if handoff.is_none()
                && !lyric_row_intersects_viewport(
                    y,
                    y + opening_offset,
                    row_height,
                    viewport_height,
                )
            {
                continue;
            }

            let tail_gain = departing_highlight
                .filter(|(departing, _)| *departing == index)
                .map(|(_, gain)| gain);
            let active_karaoke_overlay = if !reading_mode && index == active {
                active_karaoke_line.as_ref().map(|view| AnyView::from(view.clone()).into_any_element())
            } else {
                tail_gain.map(|gain| native::render_departing(
                    &lines[index],
                    position_ms,
                    &lyric_settings,
                    gain,
                    lines[active].timestamp_ms,
                ).into_any_element())
            };

            let row = render_lyric_row(
                &lines[index],
                lyric_text_width,
                index,
                visual_active,
                focus_handoff,
                &lyric_settings,
                reading_mode,
                "lyric-text",
                hovered,
                seek_allowed,
                active_karaoke_overlay,
                true, // Track wrapped row geometry throughout karaoke/focus transitions.
                view.clone(),
                parent.clone(),
            );

            let row_offset = if opening {
                opening_offset
            } else {
                row_motion.map_or(0.0, |motion| motion.offset_px(index, frame_now))
            };
            let top = y + row_offset;
            let edge_alpha = playback_stack_viewport_alpha(top, row_height, viewport_height);
            let alpha = if hovered {
                1.0
            } else if mobile_portrait {
                // Do not toggle the 100%-visible exception at a cue boundary.
                let presence = lyric_focus_presence(index, visual_active, focus_handoff);
                edge_alpha + (1.0 - edge_alpha) * presence
            } else {
                edge_alpha
            };
            let (reveal, lift) = if mobile_portrait && index > visual_active {
                portrait_lyric_row_reveal(reveal_progress, index - visual_active)
            } else {
                (1.0, 0.0)
            };
            stack = stack.child(
                div()
                    .absolute()
                    .left(px(0.0))
                    .right(px(0.0))
                    .top(px(top - lift))
                    .opacity(alpha * reveal)
                    .child(row),
            );
        }

        let viewport_measure_view = cx.entity().downgrade();
        let viewport_measure = bounds_observer(move |bounds, _window, cx| {
            let width = f32::from(bounds.size.width);
            let height = f32::from(bounds.size.height);
            let _ = viewport_measure_view.update(cx, |this, cx| {
                this.update_viewport_size(width, height, cx);
            });
        })
        .absolute()
        .inset_0();

        div()
            .id("stage-lyrics-view")
            .relative()
            .flex_1()
            .h_full()
            .min_w(px(0.0))
            .min_h(px(0.0))
            .overflow_hidden()
            .on_scroll_wheel(cx.listener(|this, event: &gpui::ScrollWheelEvent, _, cx| {
                let delta = event.delta.pixel_delta(px(48.0));
                if cfg!(target_os = "android")
                    && (delta.y == px(0.0) || f32::from(delta.x).abs() >= f32::from(delta.y).abs())
                {
                    return;
                }
                this.begin_reading_mode(f32::from(delta.y), cx);
                let _ = this
                    .parent
                    .update(cx, |app, cx| app.wake_stage_controls(cx));
            }))
            .child(viewport_measure)
            .child(stack)
    }
}

#[derive(Clone, Copy)]
enum IntroWake {
    NextFrame,
    At(u64),
}

#[derive(Clone, Copy)]
struct IntroDots {
    fill: [f32; 3],
    opacity: f32,
    wake: IntroWake,
}

fn lyric_intro_end(timed: bool, first_cue_ms: u64, track_duration_ms: u64) -> Option<u64> {
    (timed && first_cue_ms >= INTRO_MIN_GAP_MS
        && (track_duration_ms == 0 || first_cue_ms < track_duration_ms))
        .then_some(first_cue_ms)
}

fn lyric_intro_frame(end_ms: u64, position_ms: u64, reduced: bool) -> Option<IntroDots> {
    if position_ms >= end_ms {
        let elapsed = position_ms - end_ms;
        return (!reduced && elapsed < INTRO_HANDOFF_MS).then_some(IntroDots {
            fill: [1.0; 3],
            opacity: 1.0 - smoothstep01(elapsed as f32 / INTRO_HANDOFF_MS as f32),
            wake: IntroWake::NextFrame,
        });
    }
    let mut fill = [0.0; 3];
    let mut wake = IntroWake::At(end_ms);
    for (slot, value) in fill.iter_mut().enumerate() {
        let finish = end_ms.saturating_mul(slot as u64 + 1) / 3;
        if position_ms >= finish {
            *value = 1.0;
            continue;
        }
        let start = finish.saturating_sub(INTRO_DOT_FILL_MS);
        wake = if reduced {
            IntroWake::At(finish)
        } else if position_ms < start {
            IntroWake::At(start)
        } else {
            *value = smoothstep01((position_ms - start) as f32 / INTRO_DOT_FILL_MS as f32);
            IntroWake::NextFrame
        };
        break;
    }
    Some(IntroDots { fill, opacity: 1.0, wake })
}

fn render_intro_dots(
    intro: IntroDots,
    anchor_y: f32,
    font: f32,
    line_height: f32,
    text_width: f32,
    alignment: StageLyricAlignment,
) -> gpui::Div {
    use gpui::{Bounds, ContentMask, fill, size};
    let diameter = (font * 0.26).clamp(7.0, 13.0);
    let halo = 3.0;
    let cell = diameter + halo * 2.0;
    let gap = ((diameter * 0.65).clamp(5.0, 8.0) - halo * 2.0).max(0.0);
    let ink_width = cell * 3.0 + gap * 2.0 - halo * 2.0;
    let left = 16.0 - halo + if matches!(alignment, StageLyricAlignment::Center) {
        (text_width - ink_width).max(0.0) * 0.5
    } else {
        0.0
    };
    let mut dots = div()
        .absolute()
        .left(px(left))
        .top(px(anchor_y + 11.0 + (line_height - diameter) * 0.5
            - halo - (1.0 - intro.opacity) * 13.0))
        .h(px(cell))
        .flex()
        .flex_row()
        .gap(px(gap))
        .opacity(intro.opacity);

    for progress in intro.fill {
        dots = dots.child(gpui::canvas(
            |_, _, _| (),
            move |bounds, (), window, _| {
                let radius = px(diameter * 0.5);
                let core = Bounds::new(
                    bounds.origin + point(px(halo), px(halo)),
                    size(px(diameter), px(diameter)),
                );
                // All glow pixels stay INSIDE the larger canvas, even when
                // the renderer creates an opacity layer for the closing row.
                if progress > 0.0 {
                    for (pad, alpha) in [(halo, 0.026), (2.0, 0.036), (1.0, 0.052)] {
                        let glow = Bounds::new(
                            core.origin - point(px(pad), px(pad)),
                            size(px(diameter + pad * 2.0), px(diameter + pad * 2.0)),
                        );
                        window.paint_quad(fill(glow, dark::white(alpha * progress))
                            .corner_radii(radius + px(pad)));
                    }
                }
                // The intact dim circle is independent from the moving fill.
                window.paint_quad(fill(core, dark::white(0.24)).corner_radii(radius));
                if progress >= 1.0 {
                    window.paint_quad(fill(core, dark::white(0.94)).corner_radii(radius));
                } else if progress > 0.0 {
                    let feather = (diameter * 0.30).clamp(2.0, 4.0);
                    let edge = intro_dot_fill_edge(progress, diameter, feather);
                    let steps = 4;
                    let mut from = 0.0;
                    for band in 0..=steps {
                        let to = (edge + feather * band as f32 / steps as f32)
                            .clamp(0.0, diameter);
                        if to > from {
                            let gain = if band == 0 { 1.0 } else {
                                1.0 - smoothstep01((band as f32 - 0.5) / steps as f32)
                            };
                            let clip = Bounds::new(
                                core.origin + point(px(from), px(0.0)),
                                size(px(to - from), px(diameter)),
                            );
                            window.with_content_mask(Some(ContentMask::new(clip)), |window| {
                                window.paint_quad(fill(core, dark::white(0.94 * gain))
                                    .corner_radii(radius));
                            });
                            from = to;
                        }
                    }
                }
            },
        ).flex_none().size(px(cell)));
    }
    dots
}

fn intro_dot_fill_edge(progress: f32, diameter: f32, feather: f32) -> f32 {
    progress.clamp(0.0, 1.0) * (diameter + feather) - feather
}

fn lyric_index_at(lines: &[StageLyricLine], timed: bool, position_ms: u64) -> Option<usize> {
    if lines.is_empty() {
        None
    } else if timed {
        lines.partition_point(|line| line.timestamp_ms <= position_ms).checked_sub(1)
    } else {
        Some(0)
    }
}

fn lyric_seek_area_contains_row(row_top: f32, row_height: f32, viewport_height: f32) -> bool {
    let center = row_top + row_height * 0.5;
    center >= 0.0
        && center <= viewport_height - LYRIC_SEEK_BOTTOM_GUARD_PX
        && playback_stack_viewport_alpha(row_top, row_height, viewport_height)
            > LYRIC_SEEK_MIN_VIEWPORT_ALPHA
}

/// A hover seek chip belongs to a real, currently visible lyric line. Empty
/// instrumental rows and rows faded out at the viewport edge must not leave a
/// floating timestamp over blank stage space.
fn hover_time_label_visible(
    interactive: bool,
    hovered: bool,
    natural_alpha: f32,
    text: &str,
) -> bool {
    interactive && hovered && natural_alpha > LYRIC_SEEK_MIN_VIEWPORT_ALPHA && !text.trim().is_empty()
}

#[allow(clippy::too_many_arguments)]
fn render_lyric_row(
    line: &StageLyricLine,
    content_width_px: f32,
    index: usize,
    active: usize,
    focus_handoff: Option<(usize, f32)>,
    settings: &StageLyricsSettings,
    reading_mode: bool,
    text_id: &'static str,
    hovered: bool,
    interactive: bool,
    active_karaoke_overlay: Option<gpui::AnyElement>,
    measure_height: bool,
    view: WeakEntity<StageLyricsView>,
    parent: WeakEntity<MusicApp>,
) -> gpui::AnyElement {
    let depth = if active == usize::MAX { index.saturating_add(1) } else { index.abs_diff(active) };
    let target_alpha = lyric_focus_alpha(depth as f32);
    let blur_rows = usize::from(settings.lyrics_blur_rows());
    let mut target_blur = lyric_depth_blur(depth, blur_rows, reading_mode || hovered);
    let timestamp = line.timestamp_ms;
    let karaoke_state = if reading_mode {
        KaraokeLineState::Static
    } else if active == usize::MAX {
        KaraokeLineState::Future
    } else if index < active {
        KaraokeLineState::Past
    } else if index == active {
        KaraokeLineState::Active
    } else {
        KaraokeLineState::Future
    };

    if !reading_mode
        && !hovered
        && let Some((from, phase)) = focus_handoff.filter(|(from, _)| *from != active)
    {
        if index == from {
            target_blur = quantize_lyric_blur(target_blur * departing_blur_weight(phase));
        } else if index == active {
            // The new line's depth clears during the first part of its move.
            // Its karaoke paint still starts exactly on the audio cue.
            let old_blur = lyric_depth_blur(index.abs_diff(from), blur_rows, false);
            target_blur = quantize_lyric_blur(old_blur * (1.0 - smoothstep01(phase / 0.38)));
        }
    }
    let natural_alpha = target_alpha;
    let alpha = if hovered {
        1.0
    } else {
        LYRIC_INACTIVE_ALPHA
            + (LYRIC_ACTIVE_ALPHA - LYRIC_INACTIVE_ALPHA)
                * lyric_focus_presence(index, active, focus_handoff)
    };
    let text = lyric_text_layer(
        line,
        karaoke_state,
        active_karaoke_overlay,
        content_width_px,
        target_blur,
        settings,
        text_id,
        index,
    )
    .opacity(alpha);

    let mut row = div()
        .id(ElementId::named_usize("lyric-line", index))
        .relative()
        .w_full()
        .min_w(px(0.0))
        .flex_none()
        .min_h(px(estimated_lyric_row_height_at(
            line,
            content_width_px,
            settings,
        )))
        .pl(px(16.0))
        .py(px(11.0))
        .mb(px(10.0))
        .when(interactive, |row| row.cursor_pointer())
        .child(text);

    // Must be a child of the natural-height, relative row. Attaching this
    // to an absolute row slot instead measured its layout box rather than
    // the height of multiline/karaoke glyphs.
    if measure_height {
        let measure_view = view.clone();
        row = row.child(
            bounds_observer(move |bounds, _window, cx| {
                let height = f32::from(bounds.size.height);
                let _ = measure_view.update(cx, |this, cx| {
                    this.update_row_height(index, height, cx);
                });
            })
            .absolute()
            .inset_0(),
        );
    }

    if interactive {
        let hover_enter = view.clone();
        let hover_leave = view.clone();
        row = row
            .on_mouse_move(move |_: &gpui::MouseMoveEvent, _, cx| {
                let _ = hover_enter.update(cx, |this, cx| {
                    if this.hovered_index != Some(index) {
                        this.hovered_index = Some(index);
                        cx.notify();
                    }
                });
            })
            .on_hover(move |hovered: &bool, _, cx| {
                if *hovered {
                    return;
                }
                let _ = hover_leave.update(cx, |this, cx| {
                    if this.hovered_index == Some(index) {
                        this.hovered_index = None;
                        cx.notify();
                    }
                });
            });
    }

    row = row.children(interactive.then(|| {
        div()
            .id(ElementId::named_usize("lyric-time", index))
            .absolute()
            .right(px(10.0))
            .top(px(13.0))
            .min_w(px(88.0))
            .px_2p5()
            .py_1()
            .rounded_full()
            .flex()
            .items_center()
            .justify_center()
            .opacity(
                if hover_time_label_visible(interactive, hovered, natural_alpha, &line.text) {
                    1.0
                } else {
                    0.0
                },
            )
            .transition(hover_transition())
            .bg(dark::scrim(0.28))
            .text_xs()
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .text_color(dark::white(0.92))
            .child(line.time_label.clone())
    }));

    if !interactive {
        return row.into_any_element();
    }

    let local = view;
    let row = row.on_mouse_down(gpui::MouseButton::Left, move |_, _, cx| {
        cx.stop_propagation();
        let _ = local.update(cx, |this, cx| {
            this.reading_until = None;
            this.hovered_index = None;
            this.position_ms = timestamp;
            this.focus_from_index = this.active_index;
            this.focus_started_at = None;
            this.active_index = Some(index);
            this.active_karaoke_index = None;
            this.active_karaoke_line = None;
            this.karaoke_epoch = this.karaoke_epoch.wrapping_add(1);
            this.reading_center_index = Some(index);
            cx.notify();
        });
        let _ = parent.update(cx, |app, cx| {
            app.seek_to_ms(timestamp, cx);
            app.wake_stage_controls_immediately(cx);
        });
    });

    row.into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn lyric_text_layer(
    line: &StageLyricLine,
    karaoke_state: KaraokeLineState,
    active_karaoke_overlay: Option<gpui::AnyElement>,
    content_width_px: f32,
    blur_sigma: f32,
    settings: &StageLyricsSettings,
    text_id: &'static str,
    index: usize,
) -> gpui::Stateful<gpui::Div> {
    let mut text = div()
        .id(ElementId::named_usize(text_id, index))
        .w(px(content_width_px))
        .min_w(px(0.0))
        .flex()
        .flex_col()
        .gap(px(TRANSLATION_GAP_PX))
        .text_size(px(settings.font_size))
        .line_height(px(settings.line_height()))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_align(match settings.alignment {
            StageLyricAlignment::Left => TextAlign::Left,
            StageLyricAlignment::Center => TextAlign::Center,
        })
        .child(
            div()
                .w_full()
                .min_w(px(0.0))
                // Stable full-line shaping measures the same wrapping in both
                // states. Do not add an active-only spacer before translation.
                .min_h(px(settings.line_height()))
                .child(stage_primary_lyric(line, karaoke_state, settings, active_karaoke_overlay)),
        );

    if let Some(translation) = line.translation.as_ref().filter(|_| settings.show_translation) {
        text = text.child(
            div()
                .w_full()
                .min_w(px(0.0))
                .text_size(px(translation_font_px(settings.font_size)))
                .line_height(px(translation_line_height_px(settings.font_size)))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(dark::text_secondary())
                .child(translation.clone()),
        );
    }

    if blur_sigma >= LYRIC_VIEWPORT_BLUR_MIN_APPLY_PX {
        text = text.filter_blur(px(blur_sigma));
    }
    text
}

#[inline]
fn lyric_animation_instance_id(epoch: u64, index: usize) -> u64 {
    epoch
        .wrapping_mul(0x9e37_79b9_7f4a_7c15)
        .wrapping_add(index as u64)
}

#[inline]
fn smoothstep01(value: f32) -> f32 {
    let t = value.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[inline]
fn smootherstep01(value: f32) -> f32 {
    // Fifth-order eased attack/settle, with no velocity or acceleration jump.
    let t = value.clamp(0.0, 1.0);
    t * t * t * (t * (t * 6.0 - 15.0) + 10.0)
}

fn lyric_departure_gain(elapsed: Duration, duration: Duration) -> f32 {
    if duration.is_zero() || elapsed >= duration {
        return 0.0;
    }
    1.0 - smootherstep01(elapsed.as_secs_f32() / duration.as_secs_f32())
}

fn lyric_focus_presence(index: usize, active: usize, handoff: Option<(usize, f32)>) -> f32 {
    match handoff {
        Some((from, phase)) if from != active && index == active => smoothstep01(phase / 0.75),
        Some((from, phase)) if from != active && index == from => {
            1.0 - smoothstep01((phase - 0.12) / 0.88)
        }
        _ if index == active => 1.0,
        _ => 0.0,
    }
}

fn departing_blur_weight(phase: f32) -> f32 {
    smoothstep01((phase - 0.20) / 0.60)
}

fn lyric_depth_blur(distance: usize, rows: usize, reading: bool) -> f32 {
    if reading || distance == 0 || distance > rows {
        return 0.0;
    }
    // Quantized by index, not by camera position. This avoids reconfiguring
    // the filter on every animation frame and keeps the visual focus sharp.
    let strength = 0.28 + 0.72 * distance as f32 / rows as f32;
    quantize_lyric_blur(LYRIC_VIEWPORT_MAX_BLUR_PX * strength)
}

#[inline]
fn lyric_focus_alpha(distance: f32) -> f32 {
    if distance < 0.5 {
        LYRIC_ACTIVE_ALPHA
    } else {
        LYRIC_INACTIVE_ALPHA
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum KaraokeLineState {
    Static,
    Past,
    Active,
    Future,
}

#[inline]
fn should_render_karaoke_detail(index: usize, active: usize, reading_mode: bool) -> bool {
    !reading_mode && (index == active || index.checked_add(1) == Some(active))
}

fn active_enhanced_word_index(line: &StageLyricLine, position_ms: u64) -> Option<usize> {
    if !line.enhanced_complete {
        return None;
    }
    line.words
        .partition_point(|word| word.timestamp_ms <= position_ms)
        .checked_sub(1)
}

fn next_enhanced_word_timestamp(line: &StageLyricLine, position_ms: u64) -> Option<u64> {
    if !line.enhanced_complete {
        return None;
    }
    line.words
        .get(
            line.words
                .partition_point(|word| word.timestamp_ms <= position_ms),
        )
        .map(|word| word.timestamp_ms)
}

#[inline]
fn karaoke_seek_discontinuity(
    previous_ms: u64,
    position_ms: u64,
    was_scrubbing: bool,
    scrubbing: bool,
) -> bool {
    was_scrubbing != scrubbing || previous_ms.abs_diff(position_ms) > 1_500
}

fn next_karaoke_timestamp(line: &StageLyricLine, position_ms: u64) -> Option<u64> {
    let mut next_timestamp = next_enhanced_word_timestamp(line, position_ms);

    if let Some(word_index) = active_enhanced_word_index(line, position_ms)
        && let Some(word) = line.words.get(word_index)
    {
        if let Some(duration_ms) = word.duration_ms.filter(|duration| *duration > 0) {
            let word_end = word.timestamp_ms.saturating_add(duration_ms);
            if word_end > position_ms {
                next_timestamp =
                    Some(next_timestamp.map_or(word_end, |current| current.min(word_end)));
            }
        }
    }

    next_timestamp
}

fn word_reveal_progress(word: &StageLyricWord, position_ms: u64) -> f32 {
    let Some(duration_ms) = word.duration_ms.filter(|duration| *duration > 0) else {
        return if position_ms >= word.timestamp_ms {
            1.0
        } else {
            0.0
        };
    };
    let elapsed = position_ms
        .saturating_sub(word.timestamp_ms)
        .min(duration_ms);
    (elapsed as f32 / duration_ms as f32).clamp(0.0, 1.0)
}

#[derive(Clone, Copy, Debug, Default)]
struct SustainedWordEmphasis {
    glow_alpha: f32,
    glow_blur_px: f32,
    scale: f32,
    lift_px: f32,
}

#[inline]
fn is_cjk_text(text: &str) -> bool {
    text.chars().any(|ch| {
        matches!(
            ch as u32,
            0x3040..=0x30ff
                | 0x3400..=0x4dbf
                | 0x4e00..=0x9fff
                | 0xac00..=0xd7af
                | 0xf900..=0xfaff
        )
    })
}

/// Long-note emphasis follows sung content only. Punctuation, dashes, ellipses,
/// musical notes and other symbols keep their normal reveal without scaling,
/// glow or glyph-sweep participation.
#[inline]
fn is_lyric_content_char(ch: char) -> bool {
    ch.is_alphanumeric()
}

fn lyric_content_count(text: &str) -> usize {
    text.chars().filter(|ch| is_lyric_content_char(*ch)).count()
}

fn lyric_has_symbols(text: &str) -> bool {
    text.chars()
        .any(|ch| !ch.is_whitespace() && !is_lyric_content_char(ch))
}

#[inline]
fn should_emphasize_sustained_word(word: &StageLyricWord) -> bool {
    let Some(duration_ms) = word.duration_ms else {
        return false;
    };
    if duration_ms < 1_000 {
        return false;
    }

    let text = word.text.trim();
    let content = lyric_content_count(text);
    if content == 0 {
        return false;
    }
    if is_cjk_text(text) {
        return true;
    }

    // AMLL intentionally keeps emphasis on short Latin words/syllables so a long phrase does not
    // scale and glow as one oversized block. Punctuation does not count toward the syllable size.
    (2..=7).contains(&content)
}

#[inline]
fn sustained_time_envelope(word: &StageLyricWord, position_ms: u64) -> f32 {
    let Some(duration_ms) = word.duration_ms.filter(|duration| *duration > 0) else {
        return 0.0;
    };
    let start_ms = word.timestamp_ms;
    if position_ms < start_ms {
        return 0.0;
    }
    let attack_ms = sustained_attack_ms(word)
        .unwrap_or(280)
        .min(duration_ms)
        .max(1);
    if position_ms < start_ms.saturating_add(attack_ms) {
        smootherstep01(position_ms.saturating_sub(start_ms) as f32 / attack_ms as f32)
    } else {
        // Hold the peak until the next authored onset/line takes over. A long
        // note must not visibly shrink back while the syllable is still sung.
        1.0
    }
}

/// The next authored onset bounds the previous note's visible hold.
fn bounded_sustained_word(word: &StageLyricWord, next_start_ms: Option<u64>) -> StageLyricWord {
    let mut visual = word.clone();
    if let Some(next_start_ms) = next_start_ms
        && next_start_ms >= word.timestamp_ms
    {
        let available_ms = next_start_ms - word.timestamp_ms;
        visual.duration_ms = visual.duration_ms.map(|ms| ms.min(available_ms));
    }
    visual
}

/// A long note holds its peak through the next authored onset, then releases as
/// one group. The release window is anchored to the next onset (not the note's
/// own end), so a gap before the next syllable does not shrink the note early.
fn sustained_word_release(
    word: &StageLyricWord,
    next_start_ms: Option<u64>,
    position_ms: u64,
) -> f32 {
    if position_ms < word.timestamp_ms {
        return 0.0;
    }
    let Some(duration_ms) = word.duration_ms.filter(|duration| *duration > 0) else {
        return 1.0;
    };
    let Some(next_start_ms) = next_start_ms else {
        return 1.0;
    };
    let release_start_ms = next_start_ms.max(word.timestamp_ms.saturating_add(duration_ms));
    if position_ms <= release_start_ms {
        return 1.0;
    }
    let elapsed = position_ms - release_start_ms;
    if elapsed >= SUSTAINED_RELEASE_MS {
        return 0.0;
    }
    1.0 - smootherstep01(elapsed as f32 / SUSTAINED_RELEASE_MS as f32)
}

fn sustained_release_needs_frame(
    word: &StageLyricWord,
    next_start_ms: Option<u64>,
    position_ms: u64,
) -> bool {
    if position_ms < word.timestamp_ms {
        return false;
    }
    let (Some(duration_ms), Some(next_start_ms)) =
        (word.duration_ms.filter(|duration| *duration > 0), next_start_ms)
    else {
        return false;
    };
    let release_start_ms = next_start_ms.max(word.timestamp_ms.saturating_add(duration_ms));
    position_ms >= release_start_ms && position_ms < release_start_ms + SUSTAINED_RELEASE_MS
}

#[cfg(test)]
fn sustained_release_frame_delay(word: &StageLyricWord, next_start_ms: Option<u64>, position_ms: u64) -> Option<Duration> {
    sustained_release_needs_frame(word, next_start_ms, position_ms).then_some(SUSTAINED_TRANSITION_FRAME_INTERVAL)
}

/// The note envelope is authored-time driven. Request short invalidations
/// ONLY while the scalar envelope is changing; a steady sustained vowel
/// costs zero scheduled layout frames and retains its GPU word reveal.
#[cfg(test)]
fn sustained_transition_frame_delay(word: &StageLyricWord, position_ms: u64) -> Option<Duration> {
    let duration_ms = word.duration_ms.filter(|duration| *duration > 0)?;
    let attack_ms = sustained_attack_ms(word)?.min(duration_ms);
    let elapsed_ms = position_ms.checked_sub(word.timestamp_ms)?;
    if elapsed_ms >= duration_ms {
        return None;
    }
    (elapsed_ms < attack_ms).then_some(SUSTAINED_TRANSITION_FRAME_INTERVAL)
}

/// A long note is a sequence of stationary glyphs, not a floating word.
/// Keep the authored word as a single non-wrapping flex item and transform only
/// its individual characters. Whitespace and symbols outside the visual envelope.
#[inline]
fn sustained_glyph_count(text: &str) -> usize {
    lyric_content_count(text)
}

/// Apple Music-style long-note motion: a gentle highlight travels across the
/// authored glyphs, while already-sung glyphs retain a small shared lift.
/// The previous implementation dropped each character to scale 1 in less
/// than half a glyph interval, making longer English syllables appear to bounce
/// and leaving only the last letter enlarged at completion.
#[inline]
fn sustained_glyph_focus(progress: f32, index: usize, count: usize) -> f32 {
    if count == 0 || index >= count {
        return 0.0;
    }
    let segment = 1.0 / count as f32;
    let start = index as f32 * segment;
    let progress = progress.clamp(0.0, 1.0);

    // A soft, overlapping attack replaces the sharp per-character pop. Once a
    // glyph has been reached it stays lifted until the whole word releases as
    // one group; a travelling rolloff made the word visibly contract/recover
    // while the note was still being sung.
    smootherstep01((progress - start) / (segment * 0.75)).clamp(0.0, 1.0)
}

#[cfg(test)]
fn sustained_glyph_transition_frame_delay(
    original: &StageLyricWord,
    visual: &StageLyricWord,
    position_ms: u64,
) -> Option<Duration> {
    let count = sustained_glyph_count(original.text.as_str());
    if (1..=12).contains(&count)
        && let Some(duration_ms) = visual.duration_ms
        && position_ms >= visual.timestamp_ms
        && position_ms < visual.timestamp_ms.saturating_add(duration_ms)
    {
        // Only the active karaoke leaf samples on presentation ticks; all other rows are
        // semantic-deadline driven and do not rebuild for each music frame.
        return Some(SUSTAINED_TRANSITION_FRAME_INTERVAL);
    }
    sustained_transition_frame_delay(visual, position_ms)
}

fn sustained_visual_emphasis(
    original: &StageLyricWord,
    visual: &StageLyricWord,
    position_ms: u64,
    is_last_word: bool,
) -> SustainedWordEmphasis {
    let peak = sustained_word_peak_emphasis(original, is_last_word);
    if peak.glow_alpha <= 0.0 {
        return peak;
    }
    let envelope = sustained_time_envelope(visual, position_ms);
    SustainedWordEmphasis {
        glow_alpha: peak.glow_alpha * envelope,
        glow_blur_px: peak.glow_blur_px,
        scale: 1.0 + (peak.scale.clamp(1.0, 1.09) - 1.0) * envelope,
        lift_px: peak.lift_px * envelope,
    }
}

#[cfg(test)]
fn sustained_word_emphasis(
    word: &StageLyricWord,
    position_ms: u64,
    is_current_word: bool,
    is_last_word: bool,
) -> SustainedWordEmphasis {
    if !is_current_word {
        return SustainedWordEmphasis {
            scale: 1.0,
            ..SustainedWordEmphasis::default()
        };
    }

    sustained_visual_emphasis(word, word, position_ms, is_last_word)
}

fn karaoke_reveal_word(
    content: impl IntoElement + 'static,
    word: &StageLyricWord,
    word_index: usize,
    progress: f32,
    position_ms: u64,
    animate: bool,
    karaoke_epoch: u64,
) -> gpui::AnyElement {
    let progress = progress.clamp(0.0, 1.0);
    let (duration, to_progress) = if animate
        && progress < 1.0
        && let Some(remaining) = word_reveal_remaining_duration(word, position_ms)
    {
        (remaining, 1.0)
    } else {
        // Keep future/past/current words on the same AnimationElement type. A zero-duration
        // timeline samples its terminal value immediately, so this is a paint-only static mask
        // while the child keeps its full intrinsic width for flex wrapping.
        (Duration::ZERO, progress)
    };

    // No animation wrapper is necessary for the numerous already-complete
    // or not-yet-started words. This also bounds recursion depth in GPUI's
    // layout, prepaint and retained animation traversal when entering Stage.
    // A 0%-revealed current word must still animate from zero; returning
    // an empty element here made the highlight appear only at the next tick.
    if progress <= 0.0 && !animate {
        return div().into_any_element();
    }
    if progress >= 1.0 {
        return content.into_any_element();
    }

    let animation =
        Animation::from_spec(AnimationSpec::new(duration).ease(Easing::Linear)).with_property(
            AnimationProperty::horizontal_reveal(HorizontalRevealEdge::Left, progress, to_progress),
        );

    content
        .with_animation(
            ElementId::NamedInteger(
                SharedString::new_static("lyric-word-reveal"),
                lyric_animation_instance_id(karaoke_epoch, word_index),
            ),
            animation,
            |element, _| element,
        )
        .into_any_element()
}

fn word_reveal_remaining_duration(word: &StageLyricWord, position_ms: u64) -> Option<Duration> {
    let duration_ms = word.duration_ms.filter(|duration| *duration > 0)?;
    let end_ms = word.timestamp_ms.saturating_add(duration_ms);
    (position_ms < end_ms).then(|| Duration::from_millis(end_ms - position_ms))
}

fn sustained_attack_ms(word: &StageLyricWord) -> Option<u64> {
    let duration_ms = word.duration_ms.filter(|duration| *duration > 0)?;
    Some((duration_ms as f32 * 0.22).clamp(280.0, 440.0) as u64)
}

fn sustained_word_peak_emphasis(
    word: &StageLyricWord,
    is_last_word: bool,
) -> SustainedWordEmphasis {
    if !should_emphasize_sustained_word(word) {
        return SustainedWordEmphasis {
            scale: 1.0,
            ..SustainedWordEmphasis::default()
        };
    }

    let duration_ms = word.duration_ms.unwrap_or(1_000).max(1_000) as f32;
    let amount_ratio = duration_ms / 2_000.0;
    let mut amount = if amount_ratio > 1.0 {
        amount_ratio.sqrt()
    } else {
        amount_ratio.powi(3)
    } * 0.6;

    let blur_ratio = duration_ms / 3_000.0;
    let mut blur = if blur_ratio > 1.0 {
        blur_ratio.sqrt()
    } else {
        blur_ratio.powi(3)
    } * 0.5;

    if is_last_word {
        amount *= 1.6;
        blur *= 1.5;
    }

    amount = amount.min(1.2);
    blur = blur.min(0.8);

    SustainedWordEmphasis {
        glow_alpha: (blur * 0.95).clamp(0.0, 0.78),
        glow_blur_px: 3.0 + blur * 6.0,
        scale: 1.0 + 0.10 * amount,
        lift_px: 0.70 * amount,
    }
}

/// Resolve decorations independently; their sampled effects and the baseline
/// word reveal all use the authored audio clock, never a second moving target.
#[derive(Clone, Copy, Debug, Default)]
struct LyricWordMotion {
    word_lift: bool,
    emphasize: bool,
    glyph_lift: bool,
    frontier: bool,
    cjk_lift: bool,
    tail_glow: bool,
}

fn is_cjk_motion_glyph(c: char) -> bool {
    matches!(c as u32, 0x3041..=0x3096 | 0x30a1..=0x30fa | 0x3400..=0x4dbf
        | 0x4e00..=0x9fff | 0xac00..=0xd7af | 0xf900..=0xfaff | 0x20000..=0x3134a)
}

fn supports_glyph_motion(text: &str, script: impl Fn(char) -> bool) -> bool {
    // Combining marks, complex scripts, mixed runs and long phrases keep
    // their normally shaped text instead of being split into scalar values.
    (1..=12).contains(&text.chars().filter(|c| script(*c)).count())
        && text.chars().all(|c| script(c) || c == ' ' || c.is_ascii_punctuation())
}

fn is_non_cjk_lyric_character(c: char) -> bool {
    c.is_alphanumeric() && !is_cjk_motion_glyph(c)
}

fn has_alphanumeric_rise(word: &StageLyricWord) -> bool {
    word.duration_ms.is_some_and(|duration| duration > 0)
        && word.text.chars().any(is_non_cjk_lyric_character)
}

fn line_has_glyph_hold(line: &StageLyricLine, settings: &StageLyricsSettings, reduced: bool) -> bool {
    (settings.effect_enabled(StageLyricEffect::LatinFloat, reduced)
        && line.words.iter().any(has_alphanumeric_rise))
        || (settings.effect_enabled(StageLyricEffect::CjkLift, reduced)
            && line.words.iter().any(has_cjk_character_rise))
}

fn has_cjk_character_rise(word: &StageLyricWord) -> bool {
    word.duration_ms.is_some_and(|duration| duration > 0)
        && word.text.chars().any(is_cjk_motion_glyph)
}

const GLYPH_RISE_MAX_MS: u64 = 320;

fn glyph_lift_needs_frame(
    line: &StageLyricLine,
    settings: &StageLyricsSettings,
    position_ms: u64,
    reduced: bool,
) -> bool {
    let letters = settings.effect_enabled(StageLyricEffect::LatinFloat, reduced);
    let cjk = settings.effect_enabled(StageLyricEffect::CjkLift, reduced);
    if !letters && !cjk {
        return false;
    }
    let Some(active) = active_enhanced_word_index(line, position_ms) else { return false; };
    for (index, word) in line.words[..=active].iter().enumerate().rev() {
        let next = line.words.get(index + 1).map(|next| next.timestamp_ms);
        if next.is_some_and(|next| next.saturating_add(GLYPH_RISE_MAX_MS) <= position_ms) {
            break;
        }
        let authored_ms = word.duration_ms.unwrap_or(0);
        let duration = next.map_or(authored_ms, |next| authored_ms.min(next.saturating_sub(word.timestamp_ms)));
        if duration != 0
            && position_ms < word.timestamp_ms.saturating_add(duration).saturating_add(GLYPH_RISE_MAX_MS)
            && ((letters && has_alphanumeric_rise(word)) || (cjk && has_cjk_character_rise(word)))
        {
            return true;
        }
    }
    false
}


#[cfg(test)]
fn glyph_lift_frame_delay(line: &StageLyricLine, settings: &StageLyricsSettings, position_ms: u64, reduced: bool) -> Option<Duration> {
    glyph_lift_needs_frame(line, settings, position_ms, reduced).then_some(SUSTAINED_TRANSITION_FRAME_INTERVAL)
}

impl LyricWordMotion {
    fn resolve(settings: &StageLyricsSettings, word: &StageLyricWord, last: bool) -> Self {
        Self::with_reduction(settings, word, last, super::theme::prefers_reduced_motion())
    }

    fn with_reduction(settings: &StageLyricsSettings, word: &StageLyricWord, last: bool, reduce: bool) -> Self {
        let on = |effect| settings.effect_enabled(effect, reduce);
        let latin = supports_glyph_motion(word.text.as_str(), |c| c.is_ascii_alphabetic());
        let duration = word.duration_ms.unwrap_or(0);
        Self {
            word_lift: latin && duration >= 120 && on(StageLyricEffect::LatinWord),
            emphasize: should_emphasize_sustained_word(word) && on(StageLyricEffect::AutoEmphasis),
            glyph_lift: on(StageLyricEffect::LatinFloat) && has_alphanumeric_rise(word),
            frontier: duration >= 100 && on(StageLyricEffect::FrontierWave),
            cjk_lift: on(StageLyricEffect::CjkLift) && has_cjk_character_rise(word),
            tail_glow: last && duration >= 850 && lyric_content_count(word.text.as_str()) != 0
                && on(StageLyricEffect::TailGlow),
        }
    }

    fn sampled_reveal(self) -> bool {
        self.word_lift || self.emphasize || self.glyph_lift || self.frontier || self.cjk_lift || self.tail_glow
    }

    fn needs_sample(self, word: &StageLyricWord, position_ms: u64) -> bool {
        let Some(elapsed) = position_ms.checked_sub(word.timestamp_ms) else { return false; };
        let duration = word.duration_ms.unwrap_or(0);
        duration > 0 && self.sampled_reveal()
            && elapsed < duration.saturating_add(if self.tail_glow { SUSTAINED_RELEASE_MS } else { 0 })
    }
}

/// A bounded, strictly forward highlight wave with hard endpoints.
fn elastic_highlight_progress(phase: f32) -> f32 {
    let p = phase.clamp(0.0, 1.0);
    p + 0.24 * p * (1.0 - p) * (p * std::f32::consts::TAU).sin()
}

fn last_word_glow(word: &StageLyricWord, position_ms: u64) -> f32 {
    let elapsed = position_ms.saturating_sub(word.timestamp_ms);
    let duration = word.duration_ms.unwrap_or(0);
    if duration == 0 || position_ms < word.timestamp_ms { return 0.0; }
    let fade_in = smootherstep01((elapsed as f32 / duration as f32 - 0.58) / 0.42);
    let fade_out = 1.0 - smootherstep01(elapsed.saturating_sub(duration) as f32 / SUSTAINED_RELEASE_MS as f32);
    fade_in * fade_out
}

fn paint_lyric_glyph_run(
    word: &StageLyricWord, index: usize, epoch: u64, progress: f32, motion: LyricWordMotion,
) -> gpui::AnyElement {
    let is_content = |c: char| if motion.cjk_lift { is_cjk_motion_glyph(c) } else { c.is_ascii_alphabetic() };
    let count = word.text.chars().filter(|c| is_content(*c)).count().max(1);
    let mut glyph_index = 0;
    let mut row = div().flex().flex_none().items_end().whitespace_nowrap();
    for (slot, c) in word.text.chars().enumerate() {
        let content = is_content(c);
        let phase = if content {
            (progress * count as f32 - glyph_index as f32).clamp(0.0, 1.0)
        } else { progress };
        let mut glyph = div().flex_none().whitespace_nowrap()
            .text_color(dark::white(0.64 + 0.36 * smootherstep01(phase)))
            .child(c.to_string())
            .transform_origin(TransformOrigin::new(0.5, 0.65));
        if motion.emphasize && content {
            glyph = glyph.scale(1.0 + 0.036 * sustained_glyph_focus(progress, glyph_index, count));
        }
        let id = lyric_animation_instance_id(lyric_animation_instance_id(epoch, index), slot);
        if (motion.glyph_lift || motion.cjk_lift) && content {
            row = row.child(glyph.with_stable_sampled_animation(
                ElementId::NamedInteger(SharedString::new_static("lyric-glyph-lift"), id),
                AnimationProperty::translation(point(px(0.0), px(0.0)), point(px(0.0), px(-2.6))),
                smootherstep01(phase), false,
            ));
        } else {
            row = row.child(glyph);
        }
        if content { glyph_index += 1; }
    }
    row.into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn karaoke_word(
    word: &StageLyricWord, index: usize, next_word_start_ms: Option<u64>, reveal_progress: f32,
    position_ms: u64, is_current_word: bool, is_last_word: bool, karaoke_epoch: u64,
    playback_animating: bool, motion: LyricWordMotion,
) -> gpui::AnyElement {
    let visual = bounded_sustained_word(word, next_word_start_ms);
    let linear = reveal_progress.clamp(0.0, 1.0);
    let progress = if motion.frontier { elastic_highlight_progress(linear) } else { linear };
    let animate = is_current_word && playback_animating && !motion.sampled_reveal()
        && word_reveal_remaining_duration(&visual, position_ms).is_some();
    let emphasis = if !motion.emphasize || progress <= 0.0 {
        SustainedWordEmphasis { scale: 1.0, ..SustainedWordEmphasis::default() }
    } else if is_current_word {
        sustained_visual_emphasis(word, &visual, position_ms, is_last_word)
    } else {
        sustained_word_peak_emphasis(word, is_last_word)
    };
    let glow = if motion.tail_glow && is_current_word {
        (emphasis.glow_alpha + 0.24 * last_word_glow(&visual, position_ms)).min(0.32)
    } else { emphasis.glow_alpha.min(0.14) };
    // Script and user settings determine shaping, never crossing 100%.
    let glyph_run = motion.glyph_lift || motion.cjk_lift;
    let paint = if glyph_run {
        paint_lyric_glyph_run(word, index, karaoke_epoch, progress, motion)
    } else if (progress <= 0.0 && !animate) || progress >= 1.0 {
        let tone = if progress >= 1.0 { 1.0 } else { 0.64 };
        div().whitespace_nowrap().text_color(dark::white(tone)).child(word.text.clone()).into_any_element()
    } else {
        let highlight = karaoke_reveal_word(
            div().whitespace_nowrap().text_color(dark::white(1.0)).child(word.text.clone()),
            &visual, index, progress, position_ms, animate, karaoke_epoch,
        );
        div().relative()
            .child(div().text_color(dark::white(0.64)).child(word.text.clone()))
            .child(div().absolute().inset_0().child(highlight))
            .into_any_element()
    };
    let mut root = div().relative().flex_none().whitespace_nowrap();
    if glow > 0.004 {
        root = root.child(div().absolute().inset_0().opacity(glow)
            .text_color(dark::white(1.0)).filter_blur(px(2.0)).child(word.text.clone()));
    }
    let root = root.child(paint)
        .scale(if glyph_run { 1.0 } else { emphasis.scale.clamp(1.0, 1.06) })
        .transform_origin(TransformOrigin::new(0.5, 0.65));
    if !motion.word_lift { return root.into_any_element(); }
    let p = if is_current_word { linear } else { 0.0 };
    root.with_stable_sampled_animation(
        ElementId::NamedInteger(SharedString::new_static("lyric-latin-word-lift"), lyric_animation_instance_id(karaoke_epoch, index)),
        AnimationProperty::translation(point(px(0.0), px(0.0)), point(px(0.0), px(-2.1))),
        (4.0 * p * (1.0 - p)).powi(2),
        false,
    ).into_any_element()
}

fn karaoke_words_overlay(
    line: &StageLyricLine,
    karaoke_state: KaraokeLineState,
    current_word: Option<usize>,
    position_ms: u64,
    animate: bool,
    karaoke_epoch: u64,
    settings: &StageLyricsSettings,
) -> gpui::Div {
    let mut overlay = div()
        .w_full()
        .flex()
        .flex_wrap()
        .items_center()
        .text_size(px(settings.font_size))
        .line_height(px(settings.line_height()))
        .font_weight(gpui::FontWeight::SEMIBOLD);
    if settings.alignment == StageLyricAlignment::Center {
        overlay = overlay.justify_center();
    }

    let reduced = super::theme::prefers_reduced_motion();
    for (index, source_word) in line.words.iter().enumerate() {
        let progress = match karaoke_state {
            KaraokeLineState::Static | KaraokeLineState::Past => 1.0,
            KaraokeLineState::Future => 0.0,
            KaraokeLineState::Active => match current_word {
                Some(current) if index < current => 1.0,
                Some(current) if index == current => {
                    let next = line.words.get(index + 1).map(|next| next.timestamp_ms);
                    word_reveal_progress(&bounded_sustained_word(source_word, next), position_ms)
                },
                _ => 0.0,
            },
        };

        let rendered = karaoke_word(
            source_word,
            index,
            line.words.get(index + 1).map(|next| next.timestamp_ms),
            progress,
            position_ms,
            karaoke_state == KaraokeLineState::Active && current_word == Some(index),
            index + 1 == line.words.len(),
            karaoke_epoch,
            animate,
            LyricWordMotion::with_reduction(settings, source_word, index + 1 == line.words.len(), reduced),
        );
        // Long notes scale their glyphs up to 6%. Reserve that room in flex
        // layout before the note starts, otherwise the enlarged word paints
        // over its neighbour or loses its top/bottom edge to the row capture.
        let reserve = sustained_word_layout_reserve(source_word);
        overlay = overlay.child(reserve_or_word(reserve, rendered));
    }

    overlay
}

fn reserve_or_word(reserve: f32, word: gpui::AnyElement) -> gpui::AnyElement {
    if reserve <= 0.0 {
        return word;
    }
    div()
        .flex_none()
        .mx(px(reserve))
        .child(word)
        .into_any_element()
}

fn sustained_word_layout_reserve(word: &StageLyricWord) -> f32 {
    if !should_emphasize_sustained_word(word) {
        return 0.0;
    }
    let content_count = sustained_glyph_count(word.text.as_str());
    let has_symbols = lyric_has_symbols(word.text.as_str());
    let per_glyph = content_count > 0
        && (content_count >= 2 || has_symbols)
        && (content_count <= 12 || has_symbols);
    if per_glyph {
        // Per-character scaling stays inside the authored word box and never
        // swaps layout representation, so it does not need external margins.
        return 0.0;
    }
    // The word root scales to at most 1.06 around its centre. Roughly 3% of
    // its width is needed on each side; the character-count estimate is
    // deliberately conservative for CJK and still small for Latin words.
    let estimated_width = word.text.chars().count() as f32 * 18.0;
    (estimated_width * 0.03).clamp(1.0, 6.0)
}

fn stage_primary_lyric(
    line: &StageLyricLine,
    karaoke_state: KaraokeLineState,
    settings: &StageLyricsSettings,
    active_karaoke_overlay: Option<gpui::AnyElement>,
) -> gpui::AnyElement {
    if let Some(active_overlay) = active_karaoke_overlay {
        return div()
            .w_full()
            .min_w(px(0.0))
            .child(active_overlay)
            .into_any_element();
    }

    let base_alpha = match karaoke_state {
        KaraokeLineState::Static | KaraokeLineState::Past | KaraokeLineState::Active => 1.0,
        KaraokeLineState::Future => 0.68,
    };
    div()
        .w_full()
        .min_w(px(0.0))
        .text_size(px(settings.font_size))
        .line_height(px(settings.line_height()))
        .text_align(match settings.alignment {
            StageLyricAlignment::Left => TextAlign::Left,
            StageLyricAlignment::Center => TextAlign::Center,
        })
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(dark::white(base_alpha))
        .child(line.text.clone())
        .into_any_element()
}

/// Convert high-resolution trackpad deltas into bounded logical rows.
/// Positive delta scrolls toward earlier lines; negative toward later ones.
fn take_reading_wheel_steps(remainder: &mut f32, delta: f32) -> isize {
    if !delta.is_finite() {
        return 0;
    }
    let max_delta = READING_WHEEL_STEP_PX * MAX_READING_SCROLL_ROWS_PER_EVENT as f32;
    *remainder = (*remainder + delta.clamp(-max_delta, max_delta)).clamp(-max_delta, max_delta);
    let rows = ((*remainder).abs() / READING_WHEEL_STEP_PX)
        .floor()
        .min(MAX_READING_SCROLL_ROWS_PER_EVENT as f32) as isize;
    if rows == 0 {
        return 0;
    }
    let signed = if *remainder < 0.0 { -rows } else { rows };
    *remainder -= signed as f32 * READING_WHEEL_STEP_PX;
    signed
}

/// Fast first-paint geometry for 28px semibold lyrics.
///
/// This estimate feeds the primary container's min-height, so overestimating
/// a single line as two lines inserts a visible 38px gap before translation.
/// Keep the character advances close to actual glyph widths and let the
/// bounds observer grow genuinely wrapped rows. No per-frame shaping needed.
fn approximate_lyric_lines(text: &str, width_px: f32, font_px: f32) -> usize {
    // The previous 80% width budget plus 0.76em ASCII advance incorrectly
    // classified a one-line lyric as multiline at normal desktop widths.
    // Retain only a small safety margin; actual GPUI layout is authoritative.
    let max_width = (width_px * 0.97).max(font_px);
    let mut lines = 0usize;
    for paragraph in text.split('\n') {
        lines += 1;
        let mut width = 0.0f32;
        for ch in paragraph.chars() {
            let glyph_width = if ch.is_whitespace() {
                font_px * 0.36
            } else if ch.is_ascii() {
                if matches!(ch, 'M' | 'W' | 'm' | 'w' | '@' | '%') {
                    font_px * 0.80
                } else if matches!(
                    ch,
                    'i' | 'l' | 'I' | '1' | '.' | ',' | '\'' | '!' | ':' | ';'
                ) {
                    font_px * 0.30
                } else {
                    font_px * 0.53
                }
            } else {
                font_px
            };
            if width > 0.0 && width + glyph_width > max_width {
                lines += 1;
                width = 0.0;
            }
            width += glyph_width;
        }
    }
    lines.max(1)
}

fn estimated_primary_lyric_height(line: &StageLyricLine, width: f32) -> f32 {
    estimated_primary_lyric_height_at(line, width, 28.0)
}

fn estimated_primary_lyric_height_at(line: &StageLyricLine, width: f32, font_size: f32) -> f32 {
    let line_height = (font_size * 38.0 / 28.0).clamp(26.0, 62.0);
    approximate_lyric_lines(line.text.as_str(), width, font_size) as f32 * line_height
}

fn estimated_lyric_row_height(line: &StageLyricLine, width: f32) -> f32 {
    estimated_lyric_row_height_at(line, width, &StageLyricsSettings::default())
}

fn translation_font_px(primary_font_px: f32) -> f32 {
    (primary_font_px * TRANSLATION_FONT_RATIO).max(12.0)
}

fn translation_line_height_px(primary_font_px: f32) -> f32 {
    (translation_font_px(primary_font_px) * TRANSLATION_LINE_HEIGHT_RATIO).round()
}

fn estimated_lyric_row_height_at(line: &StageLyricLine, width: f32, settings: &StageLyricsSettings) -> f32 {
    let primary = estimated_primary_lyric_height_at(line, width, settings.font_size);
    let translation = line.translation.as_ref().filter(|_| settings.show_translation).map_or(0.0, |text| {
        approximate_lyric_lines(text.as_str(), width, translation_font_px(settings.font_size)) as f32
            * translation_line_height_px(settings.font_size) + TRANSLATION_GAP_PX
    });
    // Keep measured/estimated rows in the same coordinate system. A
    // scaled karaoke leaf can be taller than its initial cached bounds.
    (primary + translation + 52.0).max(PLAYBACK_STACK_DEFAULT_ROW_HEIGHT_PX)
}

/// Resolve the lyric column before measuring wrapped text. Current Taffy
/// 0.11 can otherwise measure at the outer flex width and paint at the
/// actual column width. The time chip is an overlay, not a fixed 104px
/// column; reserve a proportional margin for a stable Apple-like wrap.
#[inline]
fn stage_lyric_content_width(viewport_width: f32, window_width: f32) -> f32 {
    let column_width = if viewport_width > 1.0 {
        viewport_width
    } else {
        window_width * 0.55
    };
    (column_width * 0.85).min(column_width - 32.0).max(1.0)
}

/// Rapidly adapt only cramped columns. Preserve the explicit user font size
/// on roomy layouts and use the same effective size for sizing and paint.
fn fit_lyric_typography(settings: &StageLyricsSettings, content_width: f32) -> StageLyricsSettings {
    let mut fit = settings.clone();
    let limit = (content_width / 10.0).clamp(18.0, 48.0);
    fit.font_size = settings.font_size.min(limit);
    fit
}

/// Keep one measured row outside either endpoint of an interrupted scroll.
#[inline]
fn lyric_row_intersects_viewport(
    from_top: f32,
    to_top: f32,
    row_height: f32,
    viewport_height: f32,
) -> bool {
    let overscan = PLAYBACK_STACK_DEFAULT_ROW_HEIGHT_PX;
    let bottom = from_top.max(to_top) + row_height;
    let top = from_top.min(to_top);
    bottom >= -overscan && top <= viewport_height + overscan
}

#[inline]
fn lyric_stack_scroll_offset(prefix_sum: &[f32], index: usize) -> f32 {
    prefix_sum
        .get(index)
        .copied()
        .unwrap_or(index as f32 * PLAYBACK_STACK_DEFAULT_ROW_HEIGHT_PX)
}

fn portrait_lyric_row_reveal(progress: f32, rows_after_current: usize) -> (f32, f32) {
    let delay = rows_after_current.saturating_sub(1).min(5) as f32 * 0.09;
    let phase = ((progress - delay) / (1.0 - delay)).clamp(0.0, 1.0);
    let eased = smoothstep01(phase);
    (eased, 8.0 * (1.0 - eased))
}

#[inline]
fn playback_stack_row_top(index: usize, active: usize, prefix_sum: &[f32], anchor_y: f32) -> f32 {
    anchor_y + lyric_stack_scroll_offset(prefix_sum, index)
        - lyric_stack_scroll_offset(prefix_sum, active)
}

#[inline]
fn quantize_lyric_blur(blur_px: f32) -> f32 {
    let blur = blur_px.clamp(0.0, LYRIC_VIEWPORT_MAX_BLUR_PX);
    if blur < LYRIC_VIEWPORT_BLUR_MIN_APPLY_PX {
        return 0.0;
    }

    ((blur / LYRIC_VIEWPORT_BLUR_QUANTUM_PX).round() * LYRIC_VIEWPORT_BLUR_QUANTUM_PX)
        .clamp(LYRIC_VIEWPORT_BLUR_MIN_APPLY_PX, LYRIC_VIEWPORT_MAX_BLUR_PX)
}

#[inline]
fn playback_stack_viewport_alpha(row_top: f32, row_height: f32, viewport_height: f32) -> f32 {
    if !viewport_height.is_finite() || viewport_height <= 1.0 {
        return 1.0;
    }

    let y = ((row_top + row_height * 0.5) / viewport_height).clamp(0.0, 1.0);
    (smoothstep01(y / LYRIC_VIEWPORT_FADE_TOP_RATIO.max(0.001))
        * smoothstep01((1.0 - y) / LYRIC_VIEWPORT_FADE_BOTTOM_RATIO.max(0.001)))
        .clamp(0.0, 1.0)
}

fn enhanced_words_cover_primary_text(line: &LyricLine) -> bool {
    if line.words.is_empty() || line.text.is_empty() {
        return false;
    }
    // Timed provider syllables may omit spaces while the display transcript
    // includes them (or vice versa). Compare meaningful characters only;
    // never infer timing or allow mismatched punctuation/letters.
    line.words
        .iter()
        .flat_map(|word| word.text.chars().filter(|ch| !ch.is_whitespace()))
        .eq(line.text.chars().filter(|ch| !ch.is_whitespace()))
}

fn format_lyric_time(ms: u64) -> String {
    let total_secs = ms / 1_000;
    let millis = ms % 1_000;
    let hours = total_secs / 3_600;
    let minutes = (total_secs / 60) % 60;
    let seconds = total_secs % 60;
    if hours > 0 {
        format!("{hours:02}:{minutes:02}:{seconds:02}.{millis:03}")
    } else {
        format!("{minutes:02}:{seconds:02}.{millis:03}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lyrics::LyricWord;

    fn test_lyric_defaults() -> LyricLine {
        LyricLine {
            timestamp_ms: 0,
            end_ms: None,
            text: String::new(),
            translation: None,
            words: Arc::from([]),
            pitch: Arc::from([]),
            kind: Default::default(),
            agent: None,
            background: Arc::from([]),
        }
    }

    #[test]
    fn lyric_seek_rejects_faded_bottom_rows_but_keeps_visible_lyrics() {
        assert!(lyric_seek_area_contains_row(240.0, 82.0, 590.0));
        assert!(lyric_seek_area_contains_row(430.0, 82.0, 590.0));
        assert!(!lyric_seek_area_contains_row(522.0, 82.0, 590.0));
        assert!(!lyric_seek_area_contains_row(580.0, 175.0, 590.0));
    }

    #[test]
    fn enhanced_tokens_allow_spacing_variants_but_not_different_lyrics() {
        let words = ["And", "all", "the", "dreams"]
            .into_iter()
            .enumerate()
            .map(|(index, text)| LyricWord {
                timestamp_ms: index as u64 * 100,
                duration_ms: Some(100),
                text: text.to_owned(),
            })
            .collect::<Vec<_>>();
        let mut line = LyricLine {
            timestamp_ms: 0,
            text: "And all the dreams".to_owned(),
            translation: None,
            words: words.into(),
            ..test_lyric_defaults()
        };
        assert!(enhanced_words_cover_primary_text(&line));
        line.text = "And all the nights".to_owned();
        assert!(!enhanced_words_cover_primary_text(&line));
    }

    #[test]
    fn english_timed_word_spacing_keeps_source_immutable() {
        let words = ["and", "we'll", "get", "it", "right"]
            .into_iter()
            .enumerate()
            .map(|(index, text)| LyricWord {
                timestamp_ms: index as u64 * 100,
                duration_ms: Some(100),
                text: text.into(),
            })
            .collect::<Vec<_>>();
        let line = LyricLine {
            timestamp_ms: 0,
            text: "andwe'llgetitright".to_owned(),
            translation: None,
            words: words.into(),
            ..test_lyric_defaults()
        };
        let stage = StageLyricLine::from_source(&line);
        assert_eq!(stage.text.as_ref(), "and we'll get it right");
        assert_eq!(stage.words[0].text.as_ref(), "and ");
        assert_eq!(line.text, "andwe'llgetitright");
    }

    #[test]
    fn cjk_and_existing_spaces_are_preserved() {
        let words = |parts: &[&str]| {
            parts
                .iter()
                .enumerate()
                .map(|(index, text)| LyricWord {
                    timestamp_ms: index as u64 * 100,
                    duration_ms: Some(100),
                    text: (*text).to_owned(),
                })
                .collect::<Vec<_>>()
        };
        let cjk = words(&["我", "爱"]);
        assert_eq!(display_word_segment(&cjk, 0), "我");
        let english = words(&["I ", "know"]);
        assert_eq!(display_word_segment(&english, 0), "I ");
    }

    #[test]
    fn dense_enhanced_lyrics_fall_back_to_single_text_layout() {
        let words = (0..=MAX_KARAOKE_WORDS_PER_LINE)
            .map(|index| LyricWord {
                timestamp_ms: index as u64 * 10,
                duration_ms: Some(10),
                text: "a".to_string(),
            })
            .collect::<Vec<_>>();
        let line = LyricLine {
            timestamp_ms: 0,
            text: "a".repeat(words.len()),
            translation: None,
            words: words.into(),
            ..test_lyric_defaults()
        };
        assert!(!StageLyricLine::from_source(&line).enhanced_complete);
    }

    #[test]
    fn karaoke_detail_is_limited_to_current_and_previous_rows() {
        let active = 10;
        assert!(should_render_karaoke_detail(10, active, false));
        assert!(should_render_karaoke_detail(9, active, false));
        assert!(!should_render_karaoke_detail(8, active, false));
        assert!(!should_render_karaoke_detail(11, active, false));
        assert!(!should_render_karaoke_detail(10, active, true));
    }

    #[test]
    fn repeated_bilingual_rows_form_one_cue_per_original() {
        let mixed = crate::lyrics::parse_lrc(
            "[00:01.00]Morning light\n[00:01.25]清晨的光\n[00:03.00]Along the river\n[00:03.25]沿着河边\n[00:06.00]All is quiet\n[00:06.25]一切安静",
        );
        let lines = stage_lyric_lines(&mixed);
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[1].timestamp_ms, 3_000);
        assert_eq!(lines[1].text.as_str(), "Along the river");
        assert_eq!(lines[1].translation.as_deref(), Some("沿着河边"));
    }

    #[test]
    fn interleaved_translation_can_follow_halfway_through_the_cue() {
        let mixed = crate::lyrics::parse_lrc(
            "[01:31.614]As luzes brilham\n[01:33.652]灯光闪耀\n[01:36.039]A noite canta\n[01:39.413]夜晚在歌唱\n[01:43.387]Nosso caminho\n[01:49.964]我们的旅程\n[01:53.940]Morning again",
        );
        let lines = stage_lyric_lines(&mixed);
        assert_eq!(lines.len(), 4);
        assert_eq!(lines[1].timestamp_ms, 96_039);
        assert_eq!(lines[1].translation.as_deref(), Some("夜晚在歌唱"));
        assert_eq!(lines[2].translation.as_deref(), Some("我们的旅程"));
        assert!(lines[3].translation.is_none());
    }

    #[test]
    fn translation_typography_scales_with_the_primary_line() {
        assert!((translation_font_px(40.0) - 22.4).abs() < 0.01);
        assert!(translation_line_height_px(40.0) > translation_line_height_px(28.0));
    }

    #[test]
    fn isolated_language_switch_and_timed_vocals_stay_independent() {
        let mixed = crate::lyrics::parse_lrc(
            "[00:01.00]Morning light\n[00:01.25]清晨的光\n[00:03.00]下一句中文",
        );
        assert_eq!(stage_lyric_lines(&mixed).len(), 3);
        let duet = crate::lyrics::parse_lrc(
            "[00:01.00]Morning light\n[00:01.00]<00:01.00>清晨<00:01.30>的光",
        );
        assert_eq!(stage_lyric_lines(&duet).len(), 2);
    }

    #[test]
    fn hiding_translation_removes_only_its_height() {
        let mut line = StageLyricLine::from_plain("The morning takes its time");
        line.translation = Some(SharedString::from("晨光慢慢铺开"));
        let visible = StageLyricsSettings::default();
        let hidden = StageLyricsSettings { show_translation: false, ..visible.clone() };
        assert_eq!(
            estimated_lyric_row_height_at(&line, 500.0, &visible)
                - estimated_lyric_row_height_at(&line, 500.0, &hidden),
            translation_line_height_px(visible.font_size) + TRANSLATION_GAP_PX,
        );
    }

    #[test]
    fn desktop_sunshine_lyrics_keep_translation_close_to_primary() {
        // Regression: a 1115px stage gives the lyric text about 495px.
        // These examples had been allocated 2/2/3 rows despite painting 1/1/2.
        let width = 495.0;
        let first = StageLyricLine::from_plain("Running through this strange life");
        let second = StageLyricLine::from_plain("Chasing all them green lights");
        let third =
            StageLyricLine::from_plain("Throwing off the shade for a little bit of sunshine");
        assert_eq!(approximate_lyric_lines(first.text.as_str(), width, 28.0), 1);
        assert_eq!(
            approximate_lyric_lines(second.text.as_str(), width, 28.0),
            1
        );
        assert_eq!(approximate_lyric_lines(third.text.as_str(), width, 28.0), 2);
        assert_eq!(estimated_primary_lyric_height(&second, width), 38.0);

        let mut translated = second;
        translated.translation = Some(SharedString::from("畅想着通行无阻"));
        let row = estimated_lyric_row_height(&translated, width);
        assert!((row - (38.0 + translation_line_height_px(28.0) + TRANSLATION_GAP_PX + 52.0)).abs() < 0.01);
    }

    #[test]
    fn multiline_english_and_chinese_translation_reserve_distinct_row_space() {
        let mut line = StageLyricLine::from_plain("We were both young when I first saw you");
        line.translation = Some(SharedString::from("第一次见到你的时候我们都还很年轻"));
        let width = 450.0;
        assert!(approximate_lyric_lines(line.text.as_str(), width, 28.0) >= 2);
        let primary = estimated_primary_lyric_height(&line, width);
        let row = estimated_lyric_row_height(&line, width);
        assert!(primary >= 76.0);
        assert!(row >= primary + 25.0 + 40.0);
        let prefix = [0.0, row, row + 82.0];
        let current = playback_stack_row_top(0, 0, &prefix, 310.0);
        let next = playback_stack_row_top(1, 0, &prefix, 310.0);
        assert!(next - current >= row);
    }

    #[test]
    fn active_karaoke_long_english_and_translation_do_not_share_row_space() {
        let mut line = StageLyricLine::from_plain("I'll be waiting all there's left to do is run");
        line.translation = Some(SharedString::from("我会一直等到最后"));
        let width = 380.0;
        let primary = estimated_primary_lyric_height(&line, width);
        let row = estimated_lyric_row_height(&line, width);
        assert!(
            primary >= 76.0,
            "English lyric must reserve at least two lines"
        );
        assert!(row >= primary + 25.0 + 52.0);
        let prefix = [0.0, row, row + 82.0];
        assert!(
            playback_stack_row_top(1, 0, &prefix, 300.0)
                - playback_stack_row_top(0, 0, &prefix, 300.0)
                >= row
        );
    }

    #[test]
    fn long_translations_reserve_multiple_lines() {
        let mut line = StageLyricLine::from_plain("I'll be waiting");
        line.translation = Some(SharedString::from(
            "我会一直在这里等待，直到最后一个夜晚过去，我仍会等着你",
        ));
        let narrow = estimated_lyric_row_height(&line, 215.0);
        let wide = estimated_lyric_row_height(&line, 580.0);
        assert!(narrow > wide);
        assert!(
            approximate_lyric_lines(line.translation.as_ref().unwrap().as_str(), 215.0, translation_font_px(28.0)) >= 2
        );
    }

    #[test]
    fn lyric_width_uses_the_measured_stage_column() {
        assert_eq!(stage_lyric_content_width(700.0, 1200.0), 595.0);
        // The lyric column reserves 120px of inner horizontal padding.
        assert_eq!(stage_lyric_content_width(200.0, 1200.0), 168.0);
    }

    #[test]
    fn moving_lyric_overscan_keeps_entering_rows_and_culls_far_rows() {
        assert!(lyric_row_intersects_viewport(-110.0, 40.0, 82.0, 600.0));
        assert!(lyric_row_intersects_viewport(670.0, 550.0, 82.0, 600.0));
        assert!(!lyric_row_intersects_viewport(900.0, 850.0, 82.0, 600.0));
        assert!(!lyric_row_intersects_viewport(-400.0, -300.0, 82.0, 600.0));
    }

    #[test]
    fn measured_lyric_rows_keep_a_full_line_spacing_floor() {
        // Short compositor/text-only measurements must not collapse absolute
        // row slots below the baseline for ordinary 28px lyric text.
        let baseline = PLAYBACK_STACK_DEFAULT_ROW_HEIGHT_PX;
        assert_eq!(baseline.max(28.0), baseline);
        let heights = [baseline, baseline.max(116.0), baseline];
        let mut prefix = vec![0.0];
        for height in heights {
            prefix.push(prefix.last().copied().unwrap_or_default() + height);
        }
        let top = playback_stack_row_top(1, 1, &prefix, 320.0);
        let next = playback_stack_row_top(2, 1, &prefix, 320.0);
        assert!(next - top >= 116.0);
    }

    #[test]
    fn prefix_sum_geometry_uses_real_row_heights() {
        // `prefix` is the running sum of the row heights [82, 110, 90].
        let prefix = [0.0, 82.0, 192.0, 282.0];
        let anchor = 400.0;

        let active_top = playback_stack_row_top(1, 1, &prefix, anchor);
        let next_top = playback_stack_row_top(2, 1, &prefix, anchor);
        let previous_top = playback_stack_row_top(0, 1, &prefix, anchor);

        assert_eq!(active_top, anchor);
        assert!((next_top - active_top - 110.0).abs() < 0.001);
        assert!((active_top - previous_top - 82.0).abs() < 0.001);
    }

    #[test]
    fn all_rows_move_as_one_continuous_scroll() {
        let prefix = [0.0, 82.0, 206.0, 300.0];
        let now = Instant::now();
        let motion = LyricPlaybackStackHandoff {
            from_scroll_px: prefix[1],
            to_scroll_px: prefix[2],
            first_index: 0,
            last_index: 2,
            started_at: now,
            duration: LYRIC_STACK_SCROLL_DURATION,
            entry_velocity_px_s: None,
        };
        let anchor_y = 300.0;
        let second = playback_stack_row_top(1, 2, &prefix, anchor_y);
        let third = playback_stack_row_top(2, 2, &prefix, anchor_y);
        for time in [
            now,
            now + motion.duration() / 4,
            now + motion.duration() / 2,
            now + motion.duration(),
        ] {
            let offset = motion.to_scroll_px - motion.scroll_px(time);
            let second_visual = second + offset;
            let third_visual = third + offset;
            // Every row keeps its exact spacing through the entire scroll.
            assert!((third_visual - second_visual - (prefix[2] - prefix[1])).abs() < 0.001);
        }
        assert_eq!(motion.scroll_px(now), prefix[1]);
        assert_eq!(motion.scroll_px(now + motion.duration()), prefix[2]);
    }

    #[test]
    fn zero_duration_handoff_is_immediate_for_continuous_wheel_input() {
        let now = Instant::now();
        let motion = LyricPlaybackStackHandoff {
            from_scroll_px: 0.0,
            to_scroll_px: 120.0,
            first_index: 0,
            last_index: 3,
            started_at: now,
            duration: Duration::ZERO,
            entry_velocity_px_s: None,
        };
        assert_eq!(motion.scroll_px(now), 120.0);
        assert!(motion.finished(now));
    }

    #[test]
    fn interrupted_scroll_uses_sampled_pixel_offset() {
        let now = Instant::now();
        let first = LyricPlaybackStackHandoff {
            from_scroll_px: 82.0,
            to_scroll_px: 206.0,
            first_index: 0,
            last_index: 3,
            started_at: now,
            duration: LYRIC_STACK_SCROLL_DURATION,
            entry_velocity_px_s: None,
        };
        let half_time = now + first.duration() / 2;
        let sampled = first.scroll_px(half_time);
        assert!(sampled > 82.0 && sampled < 206.0);
        let second = LyricPlaybackStackHandoff {
            from_scroll_px: sampled,
            to_scroll_px: 300.0,
            first_index: 0,
            last_index: 4,
            started_at: half_time,
            duration: LYRIC_STACK_SCROLL_DURATION,
            entry_velocity_px_s: None,
        };
        assert!((second.scroll_px(half_time) - sampled).abs() < 0.001);
        assert!((second.scroll_px(half_time + second.duration()) - 300.0).abs() < 0.001);
    }

    #[test]
    fn active_lyric_alignment_uses_forty_two_percent_of_local_viewport() {
        let viewport_height = 600.0;
        let prefix = [0.0, 82.0, 164.0];
        let anchor = viewport_height * LYRIC_ANCHOR_RATIO;
        assert_eq!(LYRIC_ANCHOR_RATIO, 0.42);
        assert!((playback_stack_row_top(1, 1, &prefix, anchor) - 252.0).abs() < 0.001);
    }

    #[test]
    fn viewport_edges_fade_independently_from_line_focus() {
        let height = 720.0;
        let center = playback_stack_viewport_alpha(330.0, 82.0, height);
        let top = playback_stack_viewport_alpha(-10.0, 82.0, height);
        let bottom = playback_stack_viewport_alpha(660.0, 82.0, height);
        assert!(center > 0.95);
        assert!(top < 0.4 && bottom < 0.4);
    }

    #[test]
    fn plain_active_lyric_is_not_dimmed_when_word_timing_is_missing() {
        let line = StageLyricLine::from_plain("无逐字时间戳");
        assert!(!line.enhanced_complete);
        assert_eq!(lyric_focus_alpha(0.0), 1.0);
        assert!(lyric_focus_alpha(0.0) > 2.0 * lyric_focus_alpha(1.0));
    }

    #[test]
    fn routine_progress_does_not_restart_karaoke_reveal() {
        assert!(!karaoke_seek_discontinuity(1_000, 1_250, false, false));
        assert!(!karaoke_seek_discontinuity(1_000, 2_000, false, false));
        assert!(karaoke_seek_discontinuity(1_000, 4_000, false, false));
        assert!(karaoke_seek_discontinuity(4_000, 4_000, false, true));
        assert!(karaoke_seek_discontinuity(4_000, 4_000, true, false));
    }

    #[test]
    fn lyric_focus_uses_binary_opacity() {
        assert_eq!(lyric_focus_alpha(0.0), LYRIC_ACTIVE_ALPHA);
        assert_eq!(lyric_focus_alpha(1.0), LYRIC_INACTIVE_ALPHA);
    }

    #[test]
    fn trackpad_scroll_accumulates_without_skipping_rows_on_tiny_events() {
        let mut remainder = 0.0;
        assert_eq!(take_reading_wheel_steps(&mut remainder, -12.0), 0);
        assert_eq!(take_reading_wheel_steps(&mut remainder, -12.0), 0);
        assert_eq!(take_reading_wheel_steps(&mut remainder, -24.0), -1);
        assert_eq!(remainder, 0.0);
        assert_eq!(take_reading_wheel_steps(&mut remainder, 48.0), 1);
        assert_eq!(take_reading_wheel_steps(&mut remainder, -192.0), -4);
        assert_eq!(take_reading_wheel_steps(&mut remainder, -400.0), -8);
    }

    #[test]
    fn playback_rows_start_in_order_and_move_at_the_same_time() {
        let start = Instant::now();
        let wave = LyricCueWave {
            lead_index: 5,
            distance_px: 82.0,
            started_at: start,
            duration: Duration::from_millis(420),
        };
        let offset = |index, ms| wave.remaining_px(index, start + Duration::from_millis(ms));
        assert!(offset(5, 25) < 82.0);
        assert_eq!(offset(6, 25), 82.0);
        assert!(offset(5, 60) > 0.0 && offset(5, 60) < offset(6, 60));
        assert!(offset(6, 60) < 82.0);
        assert_eq!(offset(7, 60), 82.0);
        assert!(offset(7, 100) < 82.0);
        for ms in 0..=420 {
            // Even when the rows have different reserved heights, delayed
            // rows add spacing, never overtake or paint over the earlier row.
            assert!(offset(5, ms) <= offset(6, ms));
            assert!(offset(6, ms) <= offset(7, ms));
        }
        assert_eq!(offset(9, 420), 0.0);
        assert_eq!(offset(30, 200), offset(9, 200));
    }

    #[test]
    fn prelude_ink_feather_enters_and_leaves_without_a_hard_boundary() {
        assert_eq!(intro_dot_fill_edge(0.0, 10.0, 3.0), -3.0);
        assert_eq!(intro_dot_fill_edge(1.0, 10.0, 3.0), 10.0);
        let edge = intro_dot_fill_edge(0.5, 10.0, 3.0);
        assert!(edge > 0.0 && edge + 3.0 < 10.0);
    }

    #[test]
    fn prelude_dots_require_a_real_opening_gap_and_fill_one_at_a_time() {
        assert_eq!(lyric_intro_end(false, 8_000, 60_000), None);
        assert_eq!(lyric_intro_end(true, 6_999, 60_000), None);
        assert_eq!(lyric_intro_end(true, 7_500, 7_000), None);
        assert_eq!(lyric_intro_end(true, 7_500, 60_000), Some(7_500));
        let sample = |position| lyric_intro_frame(9_000, position, false).unwrap().fill;
        assert_eq!(sample(0), [0.0; 3]);
        let [first, second, third] = sample(2_500);
        assert!(first > 0.0 && first < 1.0 && second == 0.0 && third == 0.0);
        assert_eq!(sample(3_000), [1.0, 0.0, 0.0]);
        let [first, second, third] = sample(5_500);
        assert!(first == 1.0 && second > 0.0 && second < 1.0 && third == 0.0);
        assert_eq!(sample(9_000), [1.0; 3]);
        assert!(lyric_intro_frame(9_000, 9_300, false).is_none());
        assert!(lyric_intro_frame(9_000, 9_000, true).is_none());
    }

    #[test]
    fn focus_ramps_with_the_pass_instead_of_snapping_at_the_audio_boundary() {
        let gain = |index, phase| lyric_focus_presence(index, 6, Some((5, phase)));
        assert_eq!(gain(5, 0.0), 1.0);
        assert_eq!(gain(6, 0.0), 0.0);
        assert!(gain(5, 0.4) < 1.0 && gain(5, 0.4) > 0.0);
        assert!(gain(6, 0.4) < 1.0 && gain(6, 0.4) > 0.0);
        assert_eq!(gain(6, 1.0), 1.0);
        assert_eq!(gain(5, 1.0), 0.0);
    }

    #[test]
    fn short_cues_overlap_without_jumping_or_reversing_visible_rows() {
        let start = Instant::now();
        let first = LyricCueWave {
            lead_index: 4,
            distance_px: 82.0,
            started_at: start,
            duration: bounded_lyric_scroll_duration(95),
        };
        let boundary = start + Duration::from_millis(70);
        let second = LyricCueWave {
            lead_index: 5,
            distance_px: 140.0,
            started_at: boundary,
            ..first
        };
        let both = LyricStackMotion::Playback {
            first_index: 0,
            last_index: 10,
            waves: vec![first, second],
        };
        for row in 4..=10 {
            let before = 500.0 + first.remaining_px(row, boundary);
            let after = 360.0 + both.offset_px(row, boundary);
            assert!((after - before).abs() < 0.001);
            let mut last = after;
            for ms in 1..=120 {
                let y = 360.0 + both.offset_px(row, boundary + Duration::from_millis(ms));
                assert!(y <= last + 0.001);
                last = y;
            }
            assert_eq!(last, 360.0);
        }
    }

    #[test]
    fn rapid_lyric_cues_bound_the_scroll_duration() {
        assert_eq!(
            bounded_lyric_scroll_duration(90),
            Duration::from_millis(120)
        );
        assert_eq!(
            bounded_lyric_scroll_duration(300),
            Duration::from_millis(300)
        );
        assert_eq!(
            bounded_lyric_scroll_duration(10_000),
            LYRIC_STACK_SCROLL_DURATION
        );
        assert_eq!(bounded_focus_duration(90), Duration::from_millis(160));
        assert_eq!(bounded_focus_duration(300), Duration::from_millis(300));
        assert_eq!(
            bounded_focus_duration(10_000),
            LYRIC_FOCUS_TRANSITION_DURATION
        );
    }

    #[test]
    fn multiline_height_offsets_every_following_row() {
        let prefix = [0.0, 82.0, 82.0 + 156.0, 82.0 + 156.0 + 92.0];
        let anchor = 260.0;
        let first = playback_stack_row_top(0, 0, &prefix, anchor);
        let second = playback_stack_row_top(1, 0, &prefix, anchor);
        let third = playback_stack_row_top(2, 0, &prefix, anchor);
        assert!((second - first - 82.0).abs() < 0.01);
        assert!((third - second - 156.0).abs() < 0.01);
    }

    #[test]
    fn immersive_lyrics_render_only_a_small_visible_window() {
        let active = 10usize;
        let first = active.saturating_sub(PLAYBACK_STACK_HISTORY_ROWS);
        let last = active.saturating_add(PLAYBACK_STACK_FUTURE_ROWS);
        assert_eq!(first, 6);
        assert_eq!(last, 17);
        assert_eq!(last - first + 1, 12);
    }

    #[test]
    fn long_note_follows_authored_progress_without_fake_letter_wave() {
        assert_eq!(sustained_glyph_count("hello "), 5);
        assert_eq!(sustained_glyph_count("长音高亮"), 4);
        assert_eq!(sustained_glyph_focus(0.0, 0, 4), 0.0);
        assert_eq!(sustained_glyph_focus(0.0, 3, 4), 0.0);
        assert!(sustained_glyph_focus(0.12, 0, 4) > 0.5);
        assert!(sustained_glyph_focus(0.37, 1, 4) > 0.5);
        // Earlier glyphs now hold a subtle lift instead of snapping flat
        // whenever the next letter begins.
        assert_eq!(sustained_glyph_focus(0.5, 0, 4), 1.0);
        assert_eq!(sustained_glyph_focus(1.0, 0, 4), 1.0);
        assert_eq!(sustained_glyph_focus(1.0, 3, 4), 1.0);
        assert_eq!(sustained_glyph_focus(0.5, 7, 4), 0.0);

        let word = StageLyricWord {
            timestamp_ms: 1_000,
            duration_ms: Some(2_000),
            byte_start: 0,
            byte_end: 5,
            text: SharedString::from("hello"),
        };
        // A long syllable needs real intermediate frames while its glyph sweep
        // is still moving; after the authored end the peak holds with no
        // shrink-back tail, so no more animation frames are needed.
        assert_eq!(
            sustained_glyph_transition_frame_delay(&word, &word, 2_000),
            Some(SUSTAINED_TRANSITION_FRAME_INTERVAL),
        );
        assert_eq!(
            sustained_glyph_transition_frame_delay(&word, &word, 3_100),
            None
        );
        assert_eq!(
            sustained_glyph_transition_frame_delay(&word, &word, 3_500),
            None
        );
    }

    #[test]
    fn sustained_glyph_wave_is_continuous_and_settles_as_a_group() {
        let count = 7;
        for glyph in 0..count {
            let mut previous = sustained_glyph_focus(0.0, glyph, count);
            for tick in 1..=1_000 {
                let progress = tick as f32 / 1_000.0;
                let sample = sustained_glyph_focus(progress, glyph, count);
                assert!(
                    (sample - previous).abs() < 0.025,
                    "glyph {glyph} jumped at {progress}"
                );
                assert!(
                    (0.0..=1.0).contains(&sample),
                    "glyph {glyph} sample {sample} at {progress}"
                );
                previous = sample;
            }
        }
        let first = sustained_glyph_focus(1.0, 0, count);
        let last = sustained_glyph_focus(1.0, count - 1, count);
        assert_eq!(first, 1.0);
        assert_eq!(last, 1.0);
        // Completion holds the peak until the next onset; no shrink-back tail.
        let word = StageLyricWord {
            timestamp_ms: 1_000,
            duration_ms: Some(2_000),
            byte_start: 0,
            byte_end: 7,
            text: SharedString::from("whoa-oh"),
        };
        let held = sustained_time_envelope(&word, 3_000);
        let after_completion = sustained_time_envelope(&word, 3_150);
        assert_eq!(held, 1.0);
        assert_eq!(after_completion, 1.0);
    }

    #[test]
    fn sustained_release_holds_through_gaps_then_settles_as_one_group() {
        let word = StageLyricWord {
            timestamp_ms: 1_000,
            duration_ms: Some(2_000),
            byte_start: 0,
            byte_end: 6,
            text: SharedString::from("whoa-oh"),
        };
        assert_eq!(sustained_word_release(&word, Some(3_200), 2_999), 1.0);
        assert_eq!(sustained_word_release(&word, Some(3_200), 3_100), 1.0);
        assert_eq!(sustained_word_release(&word, Some(3_200), 3_200), 1.0);
        let releasing = sustained_word_release(&word, Some(3_200), 3_320);
        assert!(releasing > 0.0 && releasing < 1.0);
        assert_eq!(sustained_word_release(&word, Some(3_200), 3_440), 0.0);
        assert_eq!(
            sustained_release_frame_delay(&word, Some(3_200), 3_100),
            None
        );
        assert_eq!(
            sustained_release_frame_delay(&word, Some(3_200), 3_200),
            Some(SUSTAINED_TRANSITION_FRAME_INTERVAL)
        );
        assert_eq!(
            sustained_release_frame_delay(&word, Some(3_200), 3_320),
            Some(SUSTAINED_TRANSITION_FRAME_INTERVAL)
        );
        assert_eq!(
            sustained_release_frame_delay(&word, Some(3_200), 3_440),
            None
        );

        let mut previous = sustained_word_release(&word, Some(3_200), 3_199);
        for position_ms in 3_200..=3_450 {
            let sample = sustained_word_release(&word, Some(3_200), position_ms);
            assert!(
                (sample - previous).abs() < 0.03,
                "release jumped at {position_ms}: {previous} -> {sample}"
            );
            assert!((0.0..=1.0).contains(&sample));
            previous = sample;
        }
    }

    #[test]
    fn sustained_emphasis_requires_a_genuinely_long_syllable() {
        let short = StageLyricWord {
            timestamp_ms: 1_000,
            duration_ms: Some(900),
            byte_start: 0,
            byte_end: 1,
            text: SharedString::from("啊"),
        };
        let long = StageLyricWord {
            duration_ms: Some(1_800),
            ..short.clone()
        };

        assert!(!should_emphasize_sustained_word(&short));
        assert!(should_emphasize_sustained_word(&long));
    }

    #[test]
    fn overlapping_cue_retargets_without_a_position_jump_or_overshoot() {
        let now = Instant::now();
        let duration = Duration::from_millis(240);
        let first = LyricPlaybackStackHandoff {
            from_scroll_px: 120.0,
            to_scroll_px: 240.0,
            started_at: now,
            duration,
            first_index: 0,
            last_index: 6,
            entry_velocity_px_s: Some(0.0),
        };
        let middle = now + duration / 2;
        let (x, speed) = first.entry_sample(middle);
        let next = LyricPlaybackStackHandoff {
            from_scroll_px: x,
            to_scroll_px: 320.0,
            started_at: middle,
            entry_velocity_px_s: Some(speed),
            ..first
        };
        let (start, velocity) = next.entry_sample(middle);
        assert!((start - x).abs() < 0.001);
        assert!((velocity - speed).abs() < 0.001);
        let mut previous = x;
        for ms in 0..=240 {
            let position = next.scroll_px(middle + Duration::from_millis(ms));
            assert!(position + 0.001 >= previous && position <= 320.001);
            previous = position;
        }
        assert_eq!(next.entry_sample(middle + duration), (320.0, 0.0));
    }

    #[test]
    fn lyric_options_are_independent_and_complex_scripts_stay_shaped() {
        let word = StageLyricWord {
            timestamp_ms: 1_000,
            duration_ms: Some(1_200),
            byte_start: 0,
            byte_end: "music".len(),
            text: "music".into(),
        };
        let mut config = StageLyricsSettings::default();
        let original = LyricWordMotion::with_reduction(&config, &word, true, false);
        assert!(original.emphasize && original.glyph_lift);
        config.effects.toggle(StageLyricEffect::AutoEmphasis);
        let changed = LyricWordMotion::with_reduction(&config, &word, true, false);
        assert!(!changed.emphasize && changed.glyph_lift);
        assert!(!LyricWordMotion::with_reduction(&config, &word, true, true).sampled_reveal());
        assert!(!supports_glyph_motion("ábc", |c| c.is_ascii_alphabetic()));
        assert!(!supports_glyph_motion("日本語 and", is_cjk_motion_glyph));
        assert!(supports_glyph_motion("日本語", is_cjk_motion_glyph));
    }

    #[test]
    fn lyric_frontier_is_monotonic_and_tail_fades_out() {
        let mut last = 0.0;
        for step in 0..=1000 {
            let p = elastic_highlight_progress(step as f32 / 1000.0);
            assert!(p >= last && p <= 1.0);
            last = p;
        }
        assert_eq!(last, 1.0);
        let word = StageLyricWord {
            timestamp_ms: 1_000,
            duration_ms: Some(1_200),
            byte_start: 0,
            byte_end: "music".len(),
            text: "music".into(),
        };
        assert_eq!(last_word_glow(&word, 1300), 0.0);
        assert_eq!(last_word_glow(&word, 2200), 1.0);
        assert_eq!(last_word_glow(&word, 2200 + SUSTAINED_RELEASE_MS), 0.0);
    }

    #[test]
    fn each_drawer_open_moves_immediately_in_one_continuous_pass() {
        let start = Instant::now();
        let prefix = [0.0, 82.0, 164.0, 246.0, 328.0, 410.0];
        for opened_at in [start, start + Duration::from_secs(1)] {
            let mut entry = StageOpeningCatchup { origin: 4, motion: None };
            assert_eq!(entry.first_index(), 0);
            let mut previous = entry.offset(opened_at, &prefix, 4, 600.0);
            assert_eq!(previous, 328.0);
            for ms in (16..=320).step_by(16) {
                let sample = entry.offset(opened_at + Duration::from_millis(ms), &prefix, 4, 600.0);
                assert!(sample >= 0.0 && sample < previous, "offset has a dead phase at {ms}ms");
                previous = sample;
            }
            let end = entry.end().unwrap();
            assert_eq!(entry.offset(end, &prefix, 4, 600.0), 0.0);
            assert!(entry.finished(end));
        }
    }

    #[test]
    fn cue_during_drawer_entry_reuses_the_visible_scroll_position() {
        let start = Instant::now();
        let prefix = [0.0, 82.0, 164.0, 246.0, 328.0, 410.0];
        let mut entry = StageOpeningCatchup { origin: 4, motion: None };
        entry.offset(start, &prefix, 4, 600.0);
        let changed = start + Duration::from_millis(170);
        let old_scroll = prefix[4] - entry.offset(changed, &prefix, 4, 600.0);
        let new_scroll = prefix[5] - entry.offset(changed, &prefix, 5, 600.0);
        assert!((new_scroll - old_scroll).abs() < 0.001);
        let end = entry.end().unwrap();
        assert_eq!(entry.offset(end, &prefix, 5, 600.0), 0.0);
    }

    #[test]
    fn hover_time_chip_requires_a_visible_non_empty_line() {
        assert!(hover_time_label_visible(true, true, 1.0, "歌词"));
        assert!(!hover_time_label_visible(true, true, 1.0, "   "));
        assert!(!hover_time_label_visible(true, true, 0.0, "歌词"));
        assert!(!hover_time_label_visible(true, false, 1.0, "歌词"));
        assert!(!hover_time_label_visible(false, true, 1.0, "歌词"));
    }

    #[test]
    fn cramped_column_fits_primary_translation_and_preserves_configured_font() {
        let settings = StageLyricsSettings { font_size: 36.0, ..Default::default() };
        let narrow = fit_lyric_typography(&settings, 240.0);
        let wide = fit_lyric_typography(&settings, 520.0);
        assert_eq!(narrow.font_size, 24.0);
        assert_eq!(wide.font_size, 36.0);
        assert!(translation_font_px(narrow.font_size) < translation_font_px(wide.font_size));
        assert_eq!(settings.font_size, 36.0);
    }

    #[test]
    fn stage_font_size_changes_reserved_primary_height() {
        let line = StageLyricLine::from_plain("font size preview");
        let normal = estimated_primary_lyric_height_at(&line, 300.0, 28.0);
        let large = estimated_primary_lyric_height_at(&line, 300.0, 42.0);
        assert!(large > normal);
    }

    #[test]
    fn long_note_layout_reserve_is_precomputed_and_bounded() {
        let short = StageLyricWord {
            timestamp_ms: 1_000,
            duration_ms: Some(900),
            byte_start: 0,
            byte_end: 1,
            text: SharedString::from("啊"),
        };
        let long = StageLyricWord {
            duration_ms: Some(1_800),
            ..short.clone()
        };
        let per_glyph = StageLyricWord {
            text: SharedString::from("持续很久"),
            ..long.clone()
        };

        assert_eq!(sustained_word_layout_reserve(&short), 0.0);
        assert!(sustained_word_layout_reserve(&long) > 0.0);
        assert_eq!(sustained_word_layout_reserve(&per_glyph), 0.0);
    }

    #[test]
    fn sustained_emphasis_uses_authored_word_time_not_reveal_state() {
        let word = StageLyricWord {
            timestamp_ms: 1_000,
            duration_ms: Some(2_000),
            byte_start: 0,
            byte_end: 1,
            text: SharedString::from("啊"),
        };

        assert_eq!(sustained_time_envelope(&word, 999), 0.0);
        assert_eq!(sustained_time_envelope(&word, 1_000), 0.0);

        let attack = sustained_time_envelope(&word, 1_180);
        let sustain = sustained_time_envelope(&word, 2_000);
        let completed = sustained_time_envelope(&word, 3_000);
        let release = sustained_time_envelope(&word, 3_200);

        assert!(attack > 0.0 && attack < 1.0);
        assert_eq!(sustain, 1.0);
        assert_eq!(completed, 1.0);
        assert_eq!(release, 1.0);
        assert_eq!(sustained_time_envelope(&word, 3_400), 1.0);
    }

    #[test]
    fn sustained_emphasis_ignores_symbol_only_words() {
        let symbol_only = StageLyricWord {
            timestamp_ms: 1_000,
            duration_ms: Some(2_000),
            byte_start: 0,
            byte_end: 3,
            text: SharedString::from("——…"),
        };
        let mixed = StageLyricWord {
            text: SharedString::from("Oh..."),
            ..symbol_only.clone()
        };
        assert!(!should_emphasize_sustained_word(&symbol_only));
        assert_eq!(sustained_glyph_count(symbol_only.text.as_str()), 0);
        assert!(should_emphasize_sustained_word(&mixed));
        assert_eq!(sustained_glyph_count(mixed.text.as_str()), 2);
    }

    #[test]
    fn sustained_animation_samples_only_the_attack() {
        let word = StageLyricWord {
            timestamp_ms: 1_000,
            duration_ms: Some(2_000),
            byte_start: 0,
            byte_end: 3,
            text: SharedString::from("啊"),
        };
        assert_eq!(sustained_transition_frame_delay(&word, 999), None);
        assert_eq!(
            sustained_transition_frame_delay(&word, 1_000),
            Some(SUSTAINED_TRANSITION_FRAME_INTERVAL)
        );
        assert_eq!(
            sustained_transition_frame_delay(&word, 1_180),
            Some(SUSTAINED_TRANSITION_FRAME_INTERVAL)
        );
        // The attack ends at +440ms; the note then holds without frame churn.
        assert_eq!(sustained_transition_frame_delay(&word, 1_500), None);
        assert_eq!(sustained_transition_frame_delay(&word, 2_000), None);
        assert_eq!(sustained_transition_frame_delay(&word, 2_850), None);
        assert_eq!(sustained_transition_frame_delay(&word, 3_000), None);
        assert_eq!(sustained_transition_frame_delay(&word, 3_200), None);
        assert_eq!(sustained_transition_frame_delay(&word, 3_400), None);
    }

    #[test]
    fn sustained_envelope_is_continuous_at_each_phase_boundary() {
        let word = StageLyricWord {
            timestamp_ms: 1_000,
            duration_ms: Some(2_000),
            byte_start: 0,
            byte_end: 3,
            text: SharedString::from("啊"),
        };
        let attack = sustained_attack_ms(&word).unwrap();
        let attack_end = word.timestamp_ms + attack;
        let word_end = word.timestamp_ms + 2_000;
        let times = [(attack_end - 1, attack_end), (word_end - 1, word_end)];
        for (before, after) in times {
            let previous = sustained_time_envelope(&word, before);
            let current = sustained_time_envelope(&word, after);
            assert!(
                (current - previous).abs() < 0.002,
                "envelope jumps between {before}ms and {after}ms"
            );
        }
    }

    #[test]
    fn overlapping_syllables_hold_until_next_onset_without_moving_mask() {
        let original = StageLyricWord {
            timestamp_ms: 1_000,
            duration_ms: Some(3_000),
            byte_start: 0,
            byte_end: 3,
            text: SharedString::from("啊"),
        };
        let visual = bounded_sustained_word(&original, Some(2_600));
        assert_eq!(visual.duration_ms, Some(1_600));
        assert_eq!(sustained_time_envelope(&visual, 2_500), 1.0);
        assert_eq!(sustained_time_envelope(&visual, 2_600), 1.0);
        // Completion keeps the authored peak; there is no shrink-back tail.
        let at_completion = sustained_visual_emphasis(&original, &visual, 2_600, false);
        let after_completion = sustained_visual_emphasis(&original, &visual, 2_800, false);
        assert!((at_completion.scale - after_completion.scale).abs() < 0.0001);
        assert!((at_completion.glow_alpha - after_completion.glow_alpha).abs() < 0.0001);
        assert!(at_completion.scale > 1.0);
        assert!(at_completion.glow_alpha > 0.0);
        // The original timed-word reveal still uses its source duration.
        assert!((word_reveal_progress(&original, 2_500) - 0.5).abs() < 0.001);

        let short = bounded_sustained_word(&original, Some(1_600));
        assert!(!should_emphasize_sustained_word(&short));
        assert!(sustained_visual_emphasis(&original, &short, 1_600, false).scale > 1.0);
        assert_eq!(
            bounded_sustained_word(&original, None).duration_ms,
            Some(3_000)
        );
    }

    #[test]
    fn sustained_scale_holds_the_peak_after_completion() {
        let word = StageLyricWord {
            timestamp_ms: 1_000,
            duration_ms: Some(4_000),
            byte_start: 0,
            byte_end: 3,
            text: SharedString::from("啊"),
        };
        let attack = sustained_attack_ms(&word).unwrap();
        let early = sustained_word_emphasis(&word, 1_000 + attack / 4, true, true);
        let middle = sustained_word_emphasis(&word, 1_000 + attack / 2, true, true);
        let late = sustained_word_emphasis(&word, 1_000 + attack * 3 / 4, true, true);
        let held = sustained_word_emphasis(&word, 3_000, true, true);
        assert!(1.0 < early.scale && early.scale < middle.scale);
        assert!(middle.scale < late.scale && late.scale < held.scale);

        let expected_peak = sustained_word_peak_emphasis(&word, true)
            .scale
            .clamp(1.0, 1.09);
        assert!((held.scale - expected_peak).abs() < 0.0001);

        // At and after the authored end the current word keeps the peak; the
        // next onset/line removes it instead of a shrink-back animation.
        let completed = sustained_word_emphasis(&word, 5_000, true, true);
        let after_completion = sustained_word_emphasis(&word, 5_400, true, true);
        assert!((completed.scale - held.scale).abs() < 0.0001);
        assert!((after_completion.scale - held.scale).abs() < 0.0001);
        assert!((after_completion.glow_alpha - held.glow_alpha).abs() < 0.0001);
    }

    #[test]
    fn sustained_emphasis_stays_visible_through_completion() {
        let word = StageLyricWord {
            timestamp_ms: 5_000,
            duration_ms: Some(3_000),
            byte_start: 0,
            byte_end: 1,
            text: SharedString::from("啊"),
        };

        let middle = sustained_word_emphasis(&word, 6_500, true, false);
        let near_end = sustained_word_emphasis(&word, 7_900, true, false);
        let completed = sustained_word_emphasis(&word, 8_000, true, false);
        let after_completion = sustained_word_emphasis(&word, 8_500, true, false);

        assert!(middle.glow_alpha > 0.0);
        assert!(middle.scale > 1.0);
        assert_eq!(near_end.glow_alpha, middle.glow_alpha);
        assert_eq!(completed.scale, middle.scale);
        assert_eq!(after_completion.glow_alpha, middle.glow_alpha);
        assert_eq!(after_completion.scale, middle.scale);
    }

    #[test]
    fn sustained_completion_holds_without_a_shrink_back() {
        let word = StageLyricWord {
            timestamp_ms: 1_000,
            duration_ms: Some(2_000),
            byte_start: 0,
            byte_end: 3,
            text: SharedString::from("啊"),
        };
        let attack_ms = sustained_attack_ms(&word).unwrap();
        let attack_end = 1_000 + attack_ms;
        let end_ms = 3_000;

        for (before, after) in [(attack_end - 1, attack_end), (end_ms - 1, end_ms)] {
            let first = sustained_word_emphasis(&word, before, true, true);
            let second = sustained_word_emphasis(&word, after, true, true);
            assert!((first.scale - second.scale).abs() < 0.0001);
            assert!((first.glow_alpha - second.glow_alpha).abs() < 0.0001);
        }
        let held = sustained_word_emphasis(&word, end_ms, true, true);
        assert!(
            (held.scale - sustained_word_emphasis(&word, end_ms + 600, true, true).scale).abs()
                < 0.0001
        );
        assert!((smootherstep01(0.5) - 0.5).abs() < 0.0001);
        assert!(smootherstep01(0.1) < smoothstep01(0.1));
        assert!(smootherstep01(0.9) > smoothstep01(0.9));
    }

    #[test]
    fn sustained_emphasis_is_disabled_after_current_word_advances() {
        let word = StageLyricWord {
            timestamp_ms: 0,
            duration_ms: Some(2_000),
            byte_start: 0,
            byte_end: 1,
            text: SharedString::from("啊"),
        };
        let profile = sustained_word_emphasis(&word, 1_000, false, false);
        assert_eq!(profile.glow_alpha, 0.0);
        assert_eq!(profile.scale, 1.0);
        assert_eq!(profile.lift_px, 0.0);
    }

    #[test]
    fn precise_lyric_time_keeps_subsecond_timing() {
        assert_eq!(format_lyric_time(62_345), "01:02.345");
        assert_eq!(format_lyric_time(3_662_007), "01:01:02.007");
    }

    #[test]
    fn departing_lyric_glow_eases_out_without_leaking_past_the_release() {
        let release = Duration::from_millis(SUSTAINED_RELEASE_MS);
        assert_eq!(lyric_departure_gain(Duration::ZERO, release), 1.0);
        assert!((lyric_departure_gain(release / 2, release) - 0.5).abs() < 0.001);
        assert_eq!(lyric_departure_gain(release, release), 0.0);
        assert_eq!(lyric_departure_gain(Duration::ZERO, Duration::ZERO), 0.0);
    }

    #[test]
    fn blur_tracks_surrounding_lines_and_never_the_playing_line() {
        assert_eq!(lyric_depth_blur(0, 3, false), 0.0);
        assert!(lyric_depth_blur(1, 3, false) > 0.0);
        assert!(lyric_depth_blur(2, 3, false) > lyric_depth_blur(1, 3, false));
        assert_eq!(lyric_depth_blur(3, 3, false), LYRIC_VIEWPORT_MAX_BLUR_PX);
        assert_eq!(lyric_depth_blur(4, 3, false), 0.0);
        assert_eq!(lyric_depth_blur(1, 0, false), 0.0);
        assert_eq!(lyric_depth_blur(1, 3, true), 0.0);
        assert_eq!(departing_blur_weight(0.20), 0.0);
        assert!((departing_blur_weight(0.50) - 0.5).abs() < 0.001);
        assert_eq!(departing_blur_weight(0.80), 1.0);
        assert_eq!(quantize_lyric_blur(0.20), 0.0);
        assert_eq!(quantize_lyric_blur(8.0), LYRIC_VIEWPORT_MAX_BLUR_PX);
    }

    #[test]
    fn incomplete_enhanced_lrc_falls_back_to_full_line() {
        let complete = LyricLine {
            timestamp_ms: 1_000,
            text: "你好 世界".into(),
            translation: None,
            words: Arc::from([
                LyricWord {
                    timestamp_ms: 1_000,
                    duration_ms: None,
                    text: "你好 ".into(),
                },
                LyricWord {
                    timestamp_ms: 1_500,
                    duration_ms: None,
                    text: "世界".into(),
                },
            ]),
            ..test_lyric_defaults()
        };
        assert!(enhanced_words_cover_primary_text(&complete));

        let incomplete = LyricLine {
            timestamp_ms: 1_000,
            text: "前缀你好".into(),
            translation: None,
            words: Arc::from([LyricWord {
                timestamp_ms: 1_200,
                duration_ms: None,
                text: "你好".into(),
            }]),
            ..test_lyric_defaults()
        };
        assert!(!enhanced_words_cover_primary_text(&incomplete));
    }

    #[test]
    fn active_enhanced_word_uses_cached_semantic_boundary() {
        let source = LyricLine {
            timestamp_ms: 1_000,
            text: "你好 世界".into(),
            translation: None,
            words: Arc::from([
                LyricWord {
                    timestamp_ms: 1_000,
                    duration_ms: None,
                    text: "你好 ".into(),
                },
                LyricWord {
                    timestamp_ms: 1_500,
                    duration_ms: None,
                    text: "世界".into(),
                },
            ]),
            ..test_lyric_defaults()
        };
        let line = StageLyricLine::from_source(&source);
        assert_eq!(active_enhanced_word_index(&line, 999), None);
        assert_eq!(active_enhanced_word_index(&line, 1_000), Some(0));
        assert_eq!(active_enhanced_word_index(&line, 1_499), Some(0));
        assert_eq!(active_enhanced_word_index(&line, 1_500), Some(1));
        assert_eq!(next_enhanced_word_timestamp(&line, 999), Some(1_000));
        assert_eq!(next_enhanced_word_timestamp(&line, 1_000), Some(1_500));
        assert_eq!(next_enhanced_word_timestamp(&line, 1_499), Some(1_500));
        assert_eq!(next_enhanced_word_timestamp(&line, 1_500), None);
        assert_eq!(line.words[0].duration_ms, Some(500));
        assert_eq!(line.words[1].duration_ms, None);
        assert_eq!(line.words[0].byte_start, 0);
        assert_eq!(line.words[0].byte_end, "你好 ".len());
        assert_eq!(line.words[1].byte_start, "你好 ".len());
        assert_eq!(line.words[1].byte_end, line.text.len());
        assert_eq!(line.words[0].text.as_ref(), "你好 ");
    }

    #[test]
    fn karaoke_leaf_owns_word_boundaries_and_end_deadlines() {
        let line = StageLyricLine {
            timestamp_ms: 1_000,
            text: SharedString::from("啊好"),
            translation: None,
            words: Arc::from([
                StageLyricWord {
                    timestamp_ms: 1_000,
                    duration_ms: Some(2_000),
                    byte_start: 0,
                    byte_end: 3,
                    text: SharedString::from("啊"),
                },
                StageLyricWord {
                    timestamp_ms: 3_000,
                    duration_ms: Some(400),
                    byte_start: 3,
                    byte_end: 6,
                    text: SharedString::from("好"),
                },
            ]),
            enhanced_complete: true,
            time_label: SharedString::new_static(""),
        };

        assert_eq!(next_karaoke_timestamp(&line, 1_100), Some(3_000));
        assert_eq!(next_karaoke_timestamp(&line, 2_999), Some(3_000));
        assert_eq!(next_karaoke_timestamp(&line, 3_100), Some(3_400));
        assert_eq!(next_karaoke_timestamp(&line, 3_400), None);
    }

    #[test]
    fn authored_word_duration_drives_continuous_reveal_progress() {
        let source = LyricLine {
            timestamp_ms: 1_000,
            text: "ABC".into(),
            translation: None,
            words: Arc::from([LyricWord {
                timestamp_ms: 1_000,
                duration_ms: Some(300),
                text: "ABC".into(),
            }]),
            ..test_lyric_defaults()
        };
        let line = StageLyricLine::from_source(&source);
        let word = &line.words[0];
        assert_eq!(word_reveal_progress(word, 999), 0.0);
        assert_eq!(word_reveal_progress(word, 1_000), 0.0);
        assert!((word_reveal_progress(word, 1_150) - 0.5).abs() < 0.001);
        assert_eq!(word_reveal_progress(word, 1_300), 1.0);
    }
}
