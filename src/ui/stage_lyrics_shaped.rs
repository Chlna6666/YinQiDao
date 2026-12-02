//! Native shaped lyric layout and glyph painting.
//!
//! The whole lyric line is shaped once by GPUI's text system and painted from
//! the resulting glyph records. Highlight, sustain and focus are paint-time
//! parameters; they never reflow or reshape the text.

use std::{cell::RefCell, collections::HashMap, sync::Arc};

use gpui::{
    App, AvailableSpace, Bounds, Element, ElementId, FontId, GlobalElementId, GlyphId, Hsla,
    IntoElement, LayoutId, Pixels, SharedString, Style, TextRun, Window, div, point, prelude::*,
    px, size,
};

use super::{
    StageLyricWord, dark, smoothstep01, sustained_glyph_focus, sustained_word_emphasis,
    word_reveal_progress,
};

const LYRIC_FONT_SIZE: f32 = 28.0;
const LYRIC_LINE_HEIGHT: f32 = 38.0;
const LYRIC_INACTIVE_ALPHA: f32 = 0.55;
const LYRIC_ACTIVE_ALPHA: f32 = 0.98;
const HIGHLIGHT_FEATHER: f32 = 0.10;
const LAYOUT_CACHE_CAPACITY: usize = 160;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum LyricProgress {
    Complete,
    Pending,
    At(u64),
}

#[derive(Clone, Copy)]
struct GlyphRecord {
    font_id: FontId,
    glyph_id: GlyphId,
    byte_index: usize,
    x: f32,
    y: f32,
    advance: f32,
    font_size: f32,
    is_cjk: bool,
    line_index: usize,
    word_index: Option<usize>,
    glyph_in_word: usize,
}

#[derive(Clone)]
struct WordGeometry {
    byte_start: usize,
    byte_end: usize,
    timestamp_ms: u64,
    duration_ms: Option<u64>,
    text: SharedString,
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
    words: Vec<WordGeometry>,
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct LayoutKey {
    text: SharedString,
    width_q: u32,
    font_size_q: u32,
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
    progress: LyricProgress,
    animate: bool,
}

pub(super) fn element(
    text: SharedString,
    words: Arc<[StageLyricWord]>,
    progress: LyricProgress,
    animate: bool,
) -> impl IntoElement {
    div()
        .w_full()
        .min_w(px(0.0))
        .text_size(px(LYRIC_FONT_SIZE))
        .line_height(px(LYRIC_LINE_HEIGHT))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .child(ShapedLyricElement {
            text,
            words,
            progress,
            animate,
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
    type PrepaintState = Option<Arc<ShapedLyricLayout>>;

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
        let words = self.words.clone();
        let layout_id = window.request_measured_layout(
            Style::default(),
            move |known, available, window, _cx| {
                let width = known.width.or(match available.width {
                    AvailableSpace::Definite(width) => Some(width),
                    _ => None,
                });
                let width = width.unwrap_or(px(720.0)).max(px(1.0));
                let layout = layout_for(&text, &words, width, window);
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
        Some(layout_for(&self.text, &self.words, px(width), window))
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
        let Some(layout) = prepaint.as_ref() else {
            return;
        };
        let origin = bounds.origin;
        let baseline_offset = ((layout.line_height - layout.ascent) / 2.0).max(0.0) + layout.ascent;
        for glyph in &layout.glyphs {
            let (highlight, scale, lift, glow) =
                glyph_visual(layout, glyph, self.progress, self.animate);
            let alpha =
                LYRIC_INACTIVE_ALPHA + (LYRIC_ACTIVE_ALPHA - LYRIC_INACTIVE_ALPHA) * highlight;
            let color: Hsla = dark::white(alpha);
            let x = glyph.x - glyph.advance * (scale - 1.0) * 0.5;
            let baseline = px(glyph.y + baseline_offset - lift);
            let font_size = px(glyph.font_size * scale);
            if glow > 0.01 && self.animate {
                let glow_color: Hsla = dark::white((glow * 0.16).clamp(0.0, 0.28));
                for (dx, dy) in [(-1.1, 0.0), (1.1, 0.0), (0.0, -1.1), (0.0, 1.1)] {
                    let _ = window.paint_glyph(
                        origin + point(px(x + dx), baseline + px(dy)),
                        glyph.font_id,
                        glyph.glyph_id,
                        font_size,
                        glow_color,
                        glyph.is_cjk,
                    );
                }
            }
            let _ = window.paint_glyph(
                origin + point(px(x), baseline),
                glyph.font_id,
                glyph.glyph_id,
                font_size,
                color,
                glyph.is_cjk,
            );
        }
    }
}

fn layout_for(
    text: &SharedString,
    words: &[StageLyricWord],
    width: Pixels,
    window: &mut Window,
) -> Arc<ShapedLyricLayout> {
    let style = window.text_style();
    let font_size = px(LYRIC_FONT_SIZE);
    let line_height = px(LYRIC_LINE_HEIGHT);
    let mut font = style.font();
    font.weight = gpui::FontWeight::SEMIBOLD;
    let key = LayoutKey {
        text: text.clone(),
        width_q: quantize(width),
        font_size_q: quantize(font_size),
        family: font.family.clone(),
        weight_q: quantize(px(font.weight.0)),
    };
    if let Some(layout) = LAYOUT_CACHE.with_borrow(|cache| cache.get(&key).cloned()) {
        return layout;
    }
    let layout = Arc::new(shape_layout(
        text,
        words,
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
    words: &[StageLyricWord],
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
            words: Vec::new(),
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
                    glyph_id: glyph.id,
                    byte_index: byte_offset + glyph.index,
                    x,
                    y: (line_offset + wrap_line) as f32 * f32::from(line_height),
                    advance: advance.max(0.0),
                    font_size: f32::from(glyph.font_size),
                    is_cjk: glyph.is_cjk,
                    line_index: line_offset + wrap_line,
                    word_index: None,
                    glyph_in_word: 0,
                });
            }
        }
        line_offset += wraps.len() + 1;
        byte_offset += wrapped_line.text.len() + 1;
    }

    for index in 0..glyphs.len() {
        let current_x = glyphs[index].x;
        let current_line = glyphs[index].line_index;
        let fallback = (glyphs[index].font_size * 0.5).max(1.0);
        let advance = glyphs
            .get(index + 1)
            .filter(|next| next.line_index == current_line)
            .map_or(fallback, |next| next.x - current_x);
        glyphs[index].advance = advance.max(1.0);
    }

    let mut word_geometry: Vec<WordGeometry> = words
        .iter()
        .map(|word| WordGeometry {
            byte_start: word.byte_start,
            byte_end: word.byte_end,
            timestamp_ms: word.timestamp_ms,
            duration_ms: word.duration_ms,
            text: word.text.clone(),
            line_index: 0,
            x_start: 0.0,
            x_end: 0.0,
            glyph_count: 0,
            rtl: false,
        })
        .collect();

    for (word_index, geometry) in word_geometry.iter_mut().enumerate() {
        let mut first_line = None;
        let mut x_start = f32::MAX;
        let mut x_end = f32::MIN;
        let mut first_visual_x = None;
        let mut last_visual_x = None;
        let mut count = 0usize;
        for glyph in &mut glyphs {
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
            glyph.word_index = Some(word_index);
            glyph.glyph_in_word = count;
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

    let visual_lines = line_offset.max(1);
    ShapedLyricLayout {
        width: f32::from(width),
        height: visual_lines as f32 * f32::from(line_height),
        ascent,
        descent,
        line_height: f32::from(line_height),
        glyphs,
        words: word_geometry,
    }
}

fn glyph_visual(
    layout: &ShapedLyricLayout,
    glyph: &GlyphRecord,
    progress: LyricProgress,
    animate: bool,
) -> (f32, f32, f32, f32) {
    let word_index = glyph.word_index.or_else(|| {
        layout
            .words
            .iter()
            .rposition(|word| word.byte_start <= glyph.byte_index)
    });
    let Some(word_index) = word_index else {
        return match progress {
            LyricProgress::Complete => (1.0, 1.0, 0.0, 0.0),
            _ => (0.0, 1.0, 0.0, 0.0),
        };
    };
    let geometry = &layout.words[word_index];
    let position_ms = match progress {
        LyricProgress::Complete => return (1.0, 1.0, 0.0, 0.0),
        LyricProgress::Pending => return (0.0, 1.0, 0.0, 0.0),
        LyricProgress::At(position_ms) => position_ms,
    };
    if position_ms < geometry.timestamp_ms {
        return (0.0, 1.0, 0.0, 0.0);
    }
    let word_progress = word_reveal_progress(
        &super::StageLyricWord {
            timestamp_ms: geometry.timestamp_ms,
            duration_ms: geometry.duration_ms,
            byte_start: geometry.byte_start,
            byte_end: geometry.byte_end,
            text: geometry.text.clone(),
        },
        position_ms,
    );
    let highlight = glyph_highlight(geometry, glyph, word_progress);
    if !animate {
        return (highlight, 1.0, 0.0, 0.0);
    }
    let next_start = layout
        .words
        .get(word_index + 1)
        .map(|next| next.timestamp_ms);
    let is_current = next_start.is_none_or(|next| position_ms < next);
    let is_last_word = word_index + 1 == layout.words.len();
    let mut word = super::StageLyricWord {
        timestamp_ms: geometry.timestamp_ms,
        duration_ms: geometry.duration_ms,
        byte_start: geometry.byte_start,
        byte_end: geometry.byte_end,
        text: geometry.text.clone(),
    };
    if let Some(next_start) = next_start {
        word = super::bounded_sustained_word(&word, Some(next_start));
    }
    let emphasis = sustained_word_emphasis(&word, position_ms, is_current, is_last_word);
    let focus = sustained_glyph_focus(
        word_progress,
        glyph.glyph_in_word,
        geometry.glyph_count.max(1),
    );
    // Quantize raster sizes so a continuously animating scale cannot grow
    // the glyph atlas without bound while remaining visually continuous.
    let scale = (1.0 + (emphasis.scale.clamp(1.0, 1.15) - 1.0) * focus) * 50.0;
    let scale = (scale.round() / 50.0).max(1.0);
    let lift = emphasis.lift_px.max(0.0) * focus;
    let glow = emphasis.glow_alpha.max(0.0) * focus;
    (highlight, scale, lift, glow)
}

fn glyph_highlight(word: &WordGeometry, glyph: &GlyphRecord, progress: f32) -> f32 {
    if progress >= 1.0 {
        return 1.0;
    }
    if word.glyph_count <= 1 || glyph.line_index != word.line_index {
        return smoothstep01(
            ((progress + HIGHLIGHT_FEATHER
                - glyph.glyph_in_word as f32 / word.glyph_count.max(1) as f32)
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

    fn word(start: usize, end: usize, at: u64, duration: u64) -> WordGeometry {
        WordGeometry {
            byte_start: start,
            byte_end: end,
            timestamp_ms: at,
            duration_ms: Some(duration),
            text: SharedString::from("word"),
            line_index: 0,
            x_start: 0.0,
            x_end: 100.0,
            glyph_count: 4,
            rtl: false,
        }
    }

    fn glyph(byte: usize, x: f32, advance: f32, in_word: usize) -> GlyphRecord {
        GlyphRecord {
            font_id: FontId(0),
            glyph_id: GlyphId::from_native(0),
            byte_index: byte,
            x,
            y: 0.0,
            advance,
            font_size: 28.0,
            is_cjk: false,
            line_index: 0,
            word_index: Some(0),
            glyph_in_word: in_word,
        }
    }

    #[test]
    fn glyph_highlight_sweeps_across_glyph_positions() {
        let word = word(0, 4, 0, 1_000);
        let first = glyph(0, 0.0, 20.0, 0);
        let last = glyph(3, 80.0, 20.0, 3);

        assert_eq!(glyph_highlight(&word, &first, 0.0), 0.0);
        assert!(glyph_highlight(&word, &first, 0.25) > 0.9);
        assert!(glyph_highlight(&word, &last, 0.25) < 0.1);
        assert_eq!(glyph_highlight(&word, &last, 1.0), 1.0);
    }

    #[test]
    fn glyph_highlight_uses_byte_order_for_wrapped_words() {
        let mut word = word(0, 4, 0, 1_000);
        word.line_index = 0;
        let mut last = glyph(3, 80.0, 20.0, 3);
        last.line_index = 1;

        assert!(glyph_highlight(&word, &last, 0.25) < 0.1);
        assert!(glyph_highlight(&word, &last, 0.9) > 0.9);
    }
}
