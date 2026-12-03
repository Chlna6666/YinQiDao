//! Native shaped lyric layout and glyph painting.
//!
//! The whole lyric line is shaped once by GPUI's text system and painted from
//! the resulting glyph records. Highlight, sustain and focus are paint-time
//! parameters; they never reflow or reshape the text.

use std::{cell::RefCell, collections::HashMap, sync::Arc};

use gpui::{
    App, AvailableSpace, Bounds, Element, ElementId, FontId, GlobalElementId, GlyphTransform,
    IntoElement, LayoutId, Pixels, Radians, ShapedGlyph, ShapedGlyphPaint, SharedString, Style,
    TextRun, Window, div, point, prelude::*, px, size,
};

use super::{
    StageLyricWord, dark, should_emphasize_sustained_word, smoothstep01, sustained_glyph_focus,
    sustained_word_emphasis, word_reveal_progress,
};

const HIGHLIGHT_FEATHER: f32 = 0.10;
const LAYOUT_CACHE_CAPACITY: usize = 160;

#[derive(Clone, Copy)]
pub(super) struct ShapedTextStyle {
    pub font_size: f32,
    pub line_height: f32,
    pub weight: gpui::FontWeight,
    pub active_alpha: f32,
    pub inactive_alpha: f32,
}

pub(super) const PRIMARY_STYLE: ShapedTextStyle = ShapedTextStyle {
    font_size: 28.0,
    line_height: 38.0,
    weight: gpui::FontWeight::SEMIBOLD,
    active_alpha: 0.98,
    inactive_alpha: 0.55,
};

pub(super) const AUXILIARY_STYLE: ShapedTextStyle = ShapedTextStyle {
    font_size: 15.0,
    line_height: 21.0,
    weight: gpui::FontWeight::NORMAL,
    active_alpha: 0.72,
    inactive_alpha: 0.52,
};

/// Background/harmony vocals are source-authored text, not a dimmed duplicate
/// of the lead line. Keep them visually subordinate but still independently
/// timed and highlighted.
pub(super) const BACKGROUND_STYLE: ShapedTextStyle = ShapedTextStyle {
    font_size: 16.0,
    line_height: 22.0,
    weight: gpui::FontWeight::NORMAL,
    active_alpha: 0.66,
    inactive_alpha: 0.38,
};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum LyricProgress {
    Complete,
    Pending,
    At(u64),
}

#[derive(Clone)]
struct GlyphRecord {
    font_id: FontId,
    shaped: ShapedGlyph,
    byte_index: usize,
    x: f32,
    y: f32,
    advance: f32,
    line_index: usize,
}

#[derive(Clone, Copy, Default)]
struct GlyphWord {
    word_index: Option<usize>,
    glyph_in_word: usize,
}

/// Geometry of one word inside a shaped line. This deliberately carries no
/// timing: the same chorus text can be shaped once while each occurrence
/// supplies its own authored word timestamps.
#[derive(Clone)]
struct WordGeometry {
    byte_start: usize,
    byte_end: usize,
    line_index: usize,
    x_start: f32,
    x_end: f32,
    glyph_count: usize,
    rtl: bool,
}

pub struct ShapedLyricLayout {
    width: f32,
    height: f32,
    ascent: f32,
    descent: f32,
    line_height: f32,
    glyphs: Vec<GlyphRecord>,
}

/// A shaped line bound to the current lyric occurrence's word timing.
pub struct PaintLyricLayout {
    shaped: Arc<ShapedLyricLayout>,
    words: Vec<WordGeometry>,
    glyph_words: Vec<GlyphWord>,
    /// Per-word high-note weight derived from source-authored pitch. Empty when
    /// the lyrics source carried no pitch data.
    high_notes: Vec<f32>,
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct LayoutKey {
    text: SharedString,
    width_q: u32,
    font_size_q: u32,
    line_height_q: u32,
    family: SharedString,
    weight_q: u32,
}

thread_local! {
    static LAYOUT_CACHE: RefCell<HashMap<LayoutKey, Arc<ShapedLyricLayout>>> =
        RefCell::new(HashMap::new());
}

/// One stable shaped line, shared by future/active/past/reading states.
pub(super) struct ShapedLyricElement {
    text: SharedString,
    words: Arc<[StageLyricWord]>,
    pitch: Arc<[Option<i32>]>,
    progress: LyricProgress,
    animate: bool,
    style: ShapedTextStyle,
}

pub(super) fn element(
    text: SharedString,
    words: Arc<[StageLyricWord]>,
    progress: LyricProgress,
    animate: bool,
) -> impl IntoElement {
    element_with_pitch(text, words, Arc::from([]), progress, animate, PRIMARY_STYLE)
}

pub(super) fn element_with_pitch(
    text: SharedString,
    words: Arc<[StageLyricWord]>,
    pitch: Arc<[Option<i32>]>,
    progress: LyricProgress,
    animate: bool,
    style: ShapedTextStyle,
) -> impl IntoElement {
    text_element(text, words, pitch, progress, animate, style)
}

pub(super) fn auxiliary_element(text: SharedString, progress: LyricProgress) -> impl IntoElement {
    text_element(
        text,
        Arc::<[StageLyricWord]>::from([]),
        Arc::from([]),
        progress,
        false,
        AUXILIARY_STYLE,
    )
}

pub(super) fn background_element(
    text: SharedString,
    words: Arc<[StageLyricWord]>,
    pitch: Arc<[Option<i32>]>,
    progress: LyricProgress,
    animate: bool,
) -> impl IntoElement {
    text_element(text, words, pitch, progress, animate, BACKGROUND_STYLE)
}

fn text_element(
    text: SharedString,
    words: Arc<[StageLyricWord]>,
    pitch: Arc<[Option<i32>]>,
    progress: LyricProgress,
    animate: bool,
    style: ShapedTextStyle,
) -> impl IntoElement {
    div()
        .w_full()
        .min_w(px(0.0))
        .text_size(px(style.font_size))
        .line_height(px(style.line_height))
        .font_weight(style.weight)
        .child(ShapedLyricElement {
            text,
            words,
            pitch,
            progress,
            animate,
            style,
        })
}

impl IntoElement for ShapedLyricElement {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for ShapedLyricElement {
    type RequestLayoutState = ();
    type PrepaintState = Option<PaintLyricLayout>;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::diagnostics::inspector::InspectorElementId>,
        window: &mut Window,
        _cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let text = self.text.clone();
        let style = self.style;
        let layout_id = window.request_measured_layout(
            Style::default(),
            move |known, available, window, _cx| {
                let width = known.width.or(match available.width {
                    AvailableSpace::Definite(width) => Some(width),
                    _ => None,
                });
                let width = width.unwrap_or(px(720.0)).max(px(1.0));
                let layout = layout_for(&text, width, style, window);
                size(width, px(layout.height))
            },
        );
        (layout_id, ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::diagnostics::inspector::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        _cx: &mut App,
    ) -> Self::PrepaintState {
        let width = f32::from(bounds.size.width).max(1.0);
        let shaped = layout_for(&self.text, px(width), self.style, window);
        let (words, glyph_words) = build_word_geometry(&shaped.glyphs, &self.words);
        let high_notes = high_note_emphasis(&self.pitch);
        Some(PaintLyricLayout {
            shaped,
            words,
            glyph_words,
            high_notes,
        })
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::diagnostics::inspector::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        _cx: &mut App,
    ) {
        let Some(paint) = prepaint.as_ref() else {
            return;
        };
        let layout = &paint.shaped;
        let origin = bounds.origin;
        let baseline_offset = ((layout.line_height - layout.ascent) / 2.0).max(0.0) + layout.ascent;
        let mut main_glyphs = Vec::with_capacity(layout.glyphs.len());
        let mut glow_glyphs = Vec::new();
        for (glyph_index, glyph) in layout.glyphs.iter().enumerate() {
            let glyph_word = paint
                .glyph_words
                .get(glyph_index)
                .copied()
                .unwrap_or_default();
            let (highlight, scale, lift, glow) = glyph_visual(
                &paint.words,
                &self.words,
                &paint.high_notes,
                glyph,
                glyph_word,
                self.progress,
                self.animate,
            );
            let alpha = self.style.inactive_alpha
                + (self.style.active_alpha - self.style.inactive_alpha) * highlight;
            let baseline = origin
                + point(
                    px(glyph.x + f32::from(glyph.shaped.render_offset.x)),
                    px(glyph.y + baseline_offset + f32::from(glyph.shaped.render_offset.y)),
                );
            let pivot = point(px(0.0), px(-f32::from(glyph.shaped.font_size) * 0.35));
            let mut entry =
                ShapedGlyphPaint::new(glyph.font_id, &glyph.shaped, baseline, dark::white(alpha));
            if scale != 1.0 || lift != 0.0 {
                entry = entry.transform(GlyphTransform {
                    pivot,
                    translation: point(px(0.0), px(-lift)),
                    scale,
                    rotation: Radians(0.0),
                });
            }
            if glow > 0.01 && self.animate {
                let glow_color = dark::white(1.0);
                for (dx, dy) in [(-1.1, 0.0), (1.1, 0.0), (0.0, -1.1), (0.0, 1.1)] {
                    glow_glyphs.push(
                        ShapedGlyphPaint::new(glyph.font_id, &glyph.shaped, baseline, glow_color)
                            .opacity((glow * 0.16).clamp(0.0, 0.28))
                            .transform(GlyphTransform {
                                pivot,
                                translation: point(px(dx), px(-lift + dy)),
                                scale,
                                rotation: Radians(0.0),
                            }),
                    );
                }
            }
            main_glyphs.push(entry);
        }
        if !glow_glyphs.is_empty() {
            let _ = window.paint_shaped_glyphs(&glow_glyphs);
        }
        if !main_glyphs.is_empty() {
            let _ = window.paint_shaped_glyphs(&main_glyphs);
        }
    }
}

fn layout_for(
    text: &SharedString,
    width: Pixels,
    style: ShapedTextStyle,
    window: &mut Window,
) -> Arc<ShapedLyricLayout> {
    let text_style = window.text_style();
    let font_size = px(style.font_size);
    let line_height = px(style.line_height);
    let mut font = text_style.font();
    font.weight = style.weight;
    let key = LayoutKey {
        text: text.clone(),
        width_q: quantize(width),
        font_size_q: quantize(font_size),
        line_height_q: quantize(line_height),
        family: font.family.clone(),
        weight_q: quantize(px(font.weight.0)),
    };
    if let Some(layout) = LAYOUT_CACHE.with_borrow(|cache| cache.get(&key).cloned()) {
        return layout;
    }
    let layout = Arc::new(shape_layout(
        text,
        width,
        font_size,
        line_height,
        font,
        window,
    ));
    LAYOUT_CACHE.with_borrow_mut(|cache| {
        if cache.len() >= LAYOUT_CACHE_CAPACITY {
            cache.clear();
        }
        cache.insert(key, layout.clone());
    });
    layout
}

fn shape_layout(
    text: &SharedString,
    width: Pixels,
    font_size: Pixels,
    line_height: Pixels,
    font: gpui::Font,
    window: &mut Window,
) -> ShapedLyricLayout {
    let run = TextRun {
        len: text.len(),
        font,
        color: dark::white(1.0),
        background_color: None,
        background_corner_radius: None,
        background_padding: None,
        underline: None,
        strikethrough: None,
    };
    let wrapped =
        window
            .text_system()
            .shape_text(text.clone(), font_size, &[run], Some(width), None);
    let Ok(wrapped) = wrapped else {
        return ShapedLyricLayout {
            width: f32::from(width),
            height: f32::from(line_height),
            ascent: f32::from(font_size) * 0.8,
            descent: f32::from(font_size) * 0.2,
            line_height: f32::from(line_height),
            glyphs: Vec::new(),
        };
    };

    let mut glyphs = Vec::new();
    let mut byte_offset = 0usize;
    let mut line_offset = 0usize;
    let mut ascent = f32::from(font_size) * 0.8;
    let mut descent = f32::from(font_size) * 0.2;
    for wrapped_line in &wrapped {
        let wraps = wrapped_line.wrap_boundaries();
        let runs = wrapped_line.runs();
        ascent = f32::from(wrapped_line.ascent()).max(ascent);
        descent = f32::from(wrapped_line.descent()).max(descent);
        let mut wrap_index = 0usize;
        let mut wrap_line = 0usize;
        let mut wrap_start_x = 0.0f32;
        let mut previous_x = 0.0f32;
        for (run_index, run) in runs.iter().enumerate() {
            for (glyph_index, glyph) in run.glyphs.iter().enumerate() {
                if wraps.get(wrap_index).is_some_and(|boundary| {
                    boundary.run_ix == run_index && boundary.glyph_ix == glyph_index
                }) {
                    wrap_index += 1;
                    wrap_line += 1;
                    wrap_start_x = f32::from(glyph.position.x);
                    previous_x = wrap_start_x;
                }
                let x = f32::from(glyph.position.x) - wrap_start_x;
                let advance = f32::from(glyph.position.x) - previous_x;
                previous_x = f32::from(glyph.position.x);
                glyphs.push(GlyphRecord {
                    font_id: run.font_id,
                    shaped: glyph.clone(),
                    byte_index: byte_offset + glyph.index,
                    x,
                    y: (line_offset + wrap_line) as f32 * f32::from(line_height),
                    advance: advance.max(0.0),
                    line_index: line_offset + wrap_line,
                });
            }
        }
        line_offset += wraps.len() + 1;
        byte_offset += wrapped_line.text.len() + 1;
    }

    for index in 0..glyphs.len() {
        let current_x = glyphs[index].x;
        let current_line = glyphs[index].line_index;
        let fallback = (f32::from(glyphs[index].shaped.font_size) * 0.5).max(1.0);
        let advance = glyphs
            .get(index + 1)
            .filter(|next| next.line_index == current_line)
            .map_or(fallback, |next| next.x - current_x);
        glyphs[index].advance = advance.max(1.0);
    }

    let visual_lines = line_offset.max(1);
    ShapedLyricLayout {
        width: f32::from(width),
        height: visual_lines as f32 * f32::from(line_height),
        ascent,
        descent,
        line_height: f32::from(line_height),
        glyphs,
    }
}

fn build_word_geometry(
    glyphs: &[GlyphRecord],
    words: &[StageLyricWord],
) -> (Vec<WordGeometry>, Vec<GlyphWord>) {
    let mut word_geometry: Vec<WordGeometry> = words
        .iter()
        .map(|word| WordGeometry {
            byte_start: word.byte_start,
            byte_end: word.byte_end,
            line_index: 0,
            x_start: 0.0,
            x_end: 0.0,
            glyph_count: 0,
            rtl: false,
        })
        .collect();
    let mut glyph_words = vec![GlyphWord::default(); glyphs.len()];
    for (word_index, geometry) in word_geometry.iter_mut().enumerate() {
        let mut first_line = None;
        let mut x_start = f32::MAX;
        let mut x_end = f32::MIN;
        let mut first_visual_x = None;
        let mut last_visual_x = None;
        let mut count = 0usize;
        for (glyph_index, glyph) in glyphs.iter().enumerate() {
            if glyph.byte_index < geometry.byte_start || glyph.byte_index >= geometry.byte_end {
                continue;
            }
            first_visual_x.get_or_insert(glyph.x);
            last_visual_x = Some(glyph.x);
            if first_line.is_none() {
                first_line = Some(glyph.line_index);
            }
            if first_line == Some(glyph.line_index) {
                x_start = x_start.min(glyph.x);
                x_end = x_end.max(glyph.x + glyph.advance.max(1.0));
            }
            glyph_words[glyph_index] = GlyphWord {
                word_index: Some(word_index),
                glyph_in_word: count,
            };
            count += 1;
        }
        geometry.glyph_count = count;
        if count > 0 {
            geometry.line_index = first_line.unwrap_or(0);
            geometry.x_start = x_start;
            geometry.x_end = x_end.max(x_start + 1.0);
            geometry.rtl = last_visual_x
                .zip(first_visual_x)
                .is_some_and(|(last, first)| last < first);
        }
    }
    (word_geometry, glyph_words)
}

/// Convert source pitch into a bounded high-note weight relative to the
/// current line's median. No pitch data produces no effect; the renderer never
/// estimates pitch from audio or text.
pub(super) fn high_note_emphasis(pitch: &[Option<i32>]) -> Vec<f32> {
    let mut values = pitch.iter().flatten().copied().collect::<Vec<_>>();
    if values.is_empty() {
        return Vec::new();
    }
    values.sort_unstable();
    let median = values[values.len() / 2];
    pitch
        .iter()
        .map(|value| {
            let Some(midi_centi) = value else {
                return 0.0;
            };
            let semitones = (midi_centi.saturating_sub(median)) as f32 / 100.0;
            ((semitones - 1.0) / 12.0).clamp(0.0, 1.0)
        })
        .collect()
}

fn glyph_visual(
    word_geometry: &[WordGeometry],
    source_words: &[StageLyricWord],
    high_notes: &[f32],
    glyph: &GlyphRecord,
    glyph_word: GlyphWord,
    progress: LyricProgress,
    animate: bool,
) -> (f32, f32, f32, f32) {
    let position_ms = match progress {
        LyricProgress::Complete => return (1.0, 1.0, 0.0, 0.0),
        LyricProgress::Pending => return (0.0, 1.0, 0.0, 0.0),
        LyricProgress::At(position_ms) => position_ms,
    };
    let word_index = glyph_word.word_index.or_else(|| {
        word_geometry
            .iter()
            .rposition(|word| word.byte_start <= glyph.byte_index)
    });
    let Some(word_index) = word_index else {
        return (0.0, 1.0, 0.0, 0.0);
    };
    let Some(geometry) = word_geometry.get(word_index) else {
        return (0.0, 1.0, 0.0, 0.0);
    };
    let Some(source_word) = source_words.get(word_index) else {
        return (0.0, 1.0, 0.0, 0.0);
    };
    if position_ms < source_word.timestamp_ms {
        return (0.0, 1.0, 0.0, 0.0);
    }
    let word_progress = word_reveal_progress(source_word, position_ms);
    let highlight = glyph_highlight(geometry, glyph, glyph_word.glyph_in_word, word_progress);
    if !animate {
        return (highlight, 1.0, 0.0, 0.0);
    }
    let next_start = source_words
        .get(word_index + 1)
        .map(|next| next.timestamp_ms);
    let is_current = next_start.is_none_or(|next| position_ms < next);
    let is_last_word = word_index + 1 == source_words.len();
    let rapid = word_is_rapid(source_words, word_index);
    let (mut base_scale, mut base_lift, mut base_glow) = if rapid {
        (1.0, 0.0, 0.0)
    } else if should_emphasize_sustained_word(source_word) {
        if is_current {
            let visual_word = match next_start {
                Some(next_start) => super::bounded_sustained_word(source_word, Some(next_start)),
                None => source_word.clone(),
            };
            let emphasis = sustained_word_emphasis(&visual_word, position_ms, true, is_last_word);
            (emphasis.scale, emphasis.lift_px, emphasis.glow_alpha)
        } else {
            // After the next onset the completed note releases from its peak
            // as a group instead of snapping back to neutral.
            let release = super::sustained_word_release(source_word, next_start, position_ms);
            let peak = super::sustained_word_peak_emphasis(source_word, is_last_word);
            (
                1.0 + (peak.scale - 1.0) * release,
                peak.lift_px * release,
                peak.glow_alpha * release,
            )
        }
    } else {
        let accent = word_accent_envelope(source_words, word_index, position_ms);
        (1.0 + 0.035 * accent, 0.65 * accent, 0.10 * accent)
    };
    if !rapid && is_current {
        let high_note = high_notes.get(word_index).copied().unwrap_or(0.0);
        // High notes lift slightly and carry a little more glow. The amount is
        // bounded so a real register jump remains legible instead of turning
        // into a second, competing animation.
        base_scale += 0.04 * high_note;
        base_lift += 1.0 * high_note;
        base_glow += 0.08 * high_note;
    }
    let focus = sustained_glyph_focus(
        word_progress,
        glyph_word.glyph_in_word,
        geometry.glyph_count.max(1),
    );
    // Quantize raster sizes so a continuously animating scale cannot grow
    // the glyph atlas without bound while remaining visually continuous.
    let scale = (1.0 + (base_scale.clamp(1.0, 1.15) - 1.0) * focus) * 50.0;
    let scale = (scale.round() / 50.0).max(1.0);
    let lift = base_lift.max(0.0) * focus;
    let glow = base_glow.max(0.0) * focus;
    (highlight, scale, lift, glow)
}

fn word_is_rapid(words: &[StageLyricWord], index: usize) -> bool {
    let Some(word) = words.get(index) else {
        return false;
    };
    let Some(duration) = word.duration_ms.filter(|duration| *duration > 0) else {
        return false;
    };
    if duration > 180 {
        return false;
    }
    words
        .get(index + 1)
        .is_some_and(|next| next.timestamp_ms.saturating_sub(word.timestamp_ms) <= 240)
}

/// A short syllable carrying a clear onset is a rhythmic accent. This is
/// authored-time driven; it never pretends to know pitch or loudness.
fn word_accent_envelope(words: &[StageLyricWord], index: usize, position_ms: u64) -> f32 {
    let Some(word) = words.get(index) else {
        return 0.0;
    };
    let Some(duration) = word
        .duration_ms
        .filter(|duration| (80..=320).contains(duration))
    else {
        return 0.0;
    };
    if position_ms < word.timestamp_ms {
        return 0.0;
    }
    let previous = index.checked_sub(1).and_then(|index| words.get(index));
    let gap = previous.map_or(0, |previous| {
        let previous_end = previous
            .timestamp_ms
            .saturating_add(previous.duration_ms.unwrap_or(0));
        word.timestamp_ms.saturating_sub(previous_end)
    });
    let contrast = previous
        .and_then(|previous| previous.duration_ms)
        .is_some_and(|previous| previous >= duration.saturating_mul(2));
    if gap < 120 && !contrast {
        return 0.0;
    }
    let attack = 70u64.min(duration).max(1);
    let end = word.timestamp_ms.saturating_add(duration);
    let attack_env = smoothstep01((position_ms - word.timestamp_ms) as f32 / attack as f32);
    let release_env = if position_ms <= end {
        1.0
    } else {
        1.0 - smoothstep01(((position_ms - end) as f32 / 160.0).min(1.0))
    };
    (attack_env * release_env).clamp(0.0, 1.0)
}

fn glyph_highlight(
    word: &WordGeometry,
    glyph: &GlyphRecord,
    glyph_in_word: usize,
    progress: f32,
) -> f32 {
    if progress >= 1.0 {
        return 1.0;
    }
    if word.glyph_count <= 1 || glyph.line_index != word.line_index {
        return smoothstep01(
            ((progress + HIGHLIGHT_FEATHER
                - glyph_in_word as f32 / word.glyph_count.max(1) as f32)
                / (2.0 * HIGHLIGHT_FEATHER))
                .clamp(0.0, 1.0),
        );
    }
    let local = ((glyph.x + glyph.advance * 0.5 - word.x_start)
        / (word.x_end - word.x_start).max(1.0))
    .clamp(0.0, 1.0);
    smoothstep01(
        ((progress + HIGHLIGHT_FEATHER - local) / (2.0 * HIGHLIGHT_FEATHER)).clamp(0.0, 1.0),
    )
}

fn quantize(value: Pixels) -> u32 {
    (f32::from(value) * 4.0).round().max(0.0) as u32
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::GlyphId;

    fn word(start: usize, end: usize) -> WordGeometry {
        WordGeometry {
            byte_start: start,
            byte_end: end,
            line_index: 0,
            x_start: 0.0,
            x_end: 100.0,
            glyph_count: 4,
            rtl: false,
        }
    }

    fn glyph(byte: usize, x: f32, advance: f32) -> GlyphRecord {
        GlyphRecord {
            font_id: FontId(0),
            shaped: ShapedGlyph {
                id: GlyphId::from_native(0),
                position: point(px(x), px(0.0)),
                render_offset: point(px(0.0), px(0.0)),
                font_size: px(28.0),
                index: byte,
                is_emoji: false,
                is_cjk: false,
            },
            byte_index: byte,
            x,
            y: 0.0,
            advance,
            line_index: 0,
        }
    }

    #[test]
    fn glyph_highlight_sweeps_across_glyph_positions() {
        let word = word(0, 4);
        let first = glyph(0, 0.0, 20.0);
        let last = glyph(3, 80.0, 20.0);

        assert_eq!(glyph_highlight(&word, &first, 0, 0.0), 0.0);
        assert!(glyph_highlight(&word, &first, 0, 0.25) > 0.9);
        assert!(glyph_highlight(&word, &last, 3, 0.25) < 0.1);
        assert_eq!(glyph_highlight(&word, &last, 3, 1.0), 1.0);
    }

    #[test]
    fn repeated_lyric_text_uses_the_current_occurrence_timing() {
        let first_words = [StageLyricWord {
            timestamp_ms: 0,
            duration_ms: Some(1_000),
            byte_start: 0,
            byte_end: 4,
            text: SharedString::from("word"),
        }];
        let second_words = [StageLyricWord {
            timestamp_ms: 100_000,
            duration_ms: Some(1_000),
            byte_start: 0,
            byte_end: 4,
            text: SharedString::from("word"),
        }];
        let glyphs = [
            glyph(0, 0.0, 25.0),
            glyph(1, 25.0, 25.0),
            glyph(2, 50.0, 25.0),
            glyph(3, 75.0, 25.0),
        ];
        // The shaped geometry is cached once; the timing is rebound from the
        // occurrence being painted.
        let (geometry, glyph_words) = build_word_geometry(&glyphs, &first_words);
        let current = glyph_visual(
            &geometry,
            &second_words,
            &[],
            &glyphs[0],
            glyph_words[0],
            LyricProgress::At(100_000),
            false,
        );
        assert!(current.0 < 0.1, "second occurrence must start unlit");

        let later = glyph_visual(
            &geometry,
            &second_words,
            &[],
            &glyphs[0],
            glyph_words[0],
            LyricProgress::At(100_500),
            false,
        );
        assert!(later.0 > 0.9);
    }

    fn source_word(at: u64, duration: u64, byte_start: usize) -> StageLyricWord {
        StageLyricWord {
            timestamp_ms: at,
            duration_ms: Some(duration),
            byte_start,
            byte_end: byte_start + 4,
            text: SharedString::from("word"),
        }
    }

    #[test]
    fn high_notes_come_only_from_source_pitch() {
        assert!(high_note_emphasis(&[]).is_empty());
        assert!(high_note_emphasis(&[None, None]).is_empty());
        let relative = high_note_emphasis(&[Some(6_000), Some(6_400), Some(7_200)]);
        assert_eq!(relative.len(), 3);
        assert_eq!(relative[0], 0.0);
        assert_eq!(relative[1], 0.0);
        assert!((relative[2] - 7.0 / 12.0).abs() < 0.001);
    }

    #[test]
    fn rapid_words_suppress_transient_emphasis() {
        let words = [
            source_word(0, 120, 0),
            source_word(120, 120, 5),
            source_word(240, 120, 10),
        ];
        assert!(word_is_rapid(&words, 0));
        assert!(word_is_rapid(&words, 1));

        let long = [source_word(0, 500, 0), source_word(520, 500, 5)];
        assert!(!word_is_rapid(&long, 0));
    }

    #[test]
    fn authored_high_note_adds_bounded_lift_and_glow() {
        let words = [source_word(0, 1_000, 0)];
        let glyphs = [
            glyph(0, 0.0, 25.0),
            glyph(1, 25.0, 25.0),
            glyph(2, 50.0, 25.0),
            glyph(3, 75.0, 25.0),
        ];
        let (geometry, glyph_words) = build_word_geometry(&glyphs, &words);
        let neutral = glyph_visual(
            &geometry,
            &words,
            &[0.0],
            &glyphs[0],
            glyph_words[0],
            LyricProgress::At(200),
            true,
        );
        let high = glyph_visual(
            &geometry,
            &words,
            &[1.0],
            &glyphs[0],
            glyph_words[0],
            LyricProgress::At(200),
            true,
        );
        assert!(high.1 > neutral.1);
        assert!(high.2 > neutral.2);
        assert!(high.3 > neutral.3);
        assert!(high.1 <= 1.15);
    }

    #[test]
    fn short_onset_after_contrast_gets_a_quick_accent() {
        let words = [source_word(0, 800, 0), source_word(1_000, 200, 5)];
        assert_eq!(word_accent_envelope(&words, 1, 999), 0.0);
        assert!(word_accent_envelope(&words, 1, 1_100) > 0.9);
        assert!(word_accent_envelope(&words, 1, 1_320) < 0.5);
        assert_eq!(word_accent_envelope(&words, 1, 1_400), 0.0);
    }

    #[test]
    fn sustained_word_releases_after_the_next_onset() {
        let words = [source_word(0, 2_000, 0), source_word(2_000, 200, 5)];
        let glyphs = [
            glyph(0, 0.0, 25.0),
            glyph(1, 25.0, 25.0),
            glyph(2, 50.0, 25.0),
            glyph(3, 75.0, 25.0),
        ];
        let (geometry, glyph_words) = build_word_geometry(&glyphs, &words);
        let releasing = glyph_visual(
            &geometry,
            &words,
            &[],
            &glyphs[0],
            glyph_words[0],
            LyricProgress::At(2_100),
            true,
        );
        assert!(releasing.1 > 1.0);
        assert!(releasing.3 > 0.0);

        let settled = glyph_visual(
            &geometry,
            &words,
            &[],
            &glyphs[0],
            glyph_words[0],
            LyricProgress::At(2_300),
            true,
        );
        assert_eq!(settled.1, 1.0);
        assert_eq!(settled.3, 0.0);
    }

    #[test]
    fn glyph_highlight_uses_byte_order_for_wrapped_words() {
        let mut word = word(0, 4);
        word.line_index = 0;
        let mut last = glyph(3, 80.0, 20.0);
        last.line_index = 1;

        assert!(glyph_highlight(&word, &last, 3, 0.25) < 0.1);
        assert!(glyph_highlight(&word, &last, 3, 0.9) > 0.9);
    }
}
