//! Stable whole-line shaping, with karaoke paint independent of layout.
use gpui::{
    Bounds, ContentMask, GlyphTransform, ShapedGlyphPaint, StyledText, TextLayout, Window, canvas,
};
use std::{cell::RefCell, rc::Rc};
use unicode_segmentation::UnicodeSegmentation;

use super::*;

pub(super) fn render(
    line: &StageLyricLine,
    current_word: Option<usize>,
    position_ms: u64,
    settings: &StageLyricsSettings,
) -> gpui::Div {
    render_line(line, PaintMode::Active(current_word), position_ms, settings)
}

pub(super) fn render_departing(
    line: &StageLyricLine,
    position_ms: u64,
    settings: &StageLyricsSettings,
    release_gain: f32,
    next_onset_ms: u64,
) -> gpui::Div {
    render_line(
        line,
        PaintMode::Departing {
            gain: release_gain.clamp(0.0, 1.0),
            next_onset_ms,
        },
        position_ms,
        settings,
    )
}

#[derive(Clone, Copy)]
enum PaintMode {
    Active(Option<usize>),
    Departing { gain: f32, next_onset_ms: u64 },
}

fn render_line(
    line: &StageLyricLine,
    mode: PaintMode,
    position_ms: u64,
    settings: &StageLyricsSettings,
) -> gpui::Div {
    let styled = StyledText::new(line.text.clone());
    let layout = styled.layout().clone();
    let line = line.clone();
    let settings = settings.clone();
    let center = settings.alignment == StageLyricAlignment::Center;
    let font_size = settings.font_size;
    let line_height = settings.line_height();
    let reduced = super::super::theme::prefers_reduced_motion();
    let words = word_paint(&line, mode, position_ms, &settings, reduced);
    let sigma = words
        .iter()
        .filter_map(|word| (word.glow > 0.004 || word.moving_glow).then_some(word.glow_sigma))
        .fold(0.0_f32, f32::max);
    let has_sweep_halo = words.iter().any(|word| word.moving_glow);
    let source = Rc::new(PaintSource {
        layout,
        line,
        words,
        settings,
        batches: RefCell::new(None),
    });
    let front = source.clone();
    let foreground = canvas(
        |_, _, _| (),
        move |_, _, window, _| {
            front.with_batches(window, |window, batch| {
                batch.paint_foreground(window);
            });
        },
    )
    .absolute()
    .inset_0();
    let mut root = div()
        .relative()
        .w_full()
        .text_size(px(font_size))
        .line_height(px(line_height))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_align(if center {
            TextAlign::Center
        } else {
            TextAlign::Left
        })
        .child(div().w_full().opacity(0.0).child(styled));
    if has_sweep_halo {
        let wide = source.clone();
        root = root.child(
            canvas(
                |_, _, _| (),
                move |_, _, window, _| {
                    wide.with_batches(window, |window, batch| {
                        let _ = window.paint_shaped_glyphs(&batch.wide_halos);
                    });
                },
            )
            .absolute()
            .inset_0()
            .filter_blur(px((font_size * 0.17).clamp(4.3, 7.0))),
        );
    }
    if sigma > 0.0 {
        root = root.child(
            canvas(
                |_, _, _| (),
                move |_, _, window, _| {
                    source.with_batches(window, |window, batch| {
                        let _ = window.paint_shaped_glyphs(&batch.halos);
                    });
                },
            )
            .absolute()
            .inset_0()
            .filter_blur(px(sigma)),
        );
    }
    root.child(foreground)
}

#[derive(Default)]
struct GlyphBatches {
    foreground: Vec<ShapedGlyphPaint>,
    halos: Vec<ShapedGlyphPaint>,
    wide_halos: Vec<ShapedGlyphPaint>,
    slices: Vec<(usize, GlyphSweep)>,
}

impl GlyphBatches {
    fn paint_foreground(&self, window: &mut Window) {
        let mut start = 0;
        for (index, sweep) in &self.slices {
            let _ = window.paint_shaped_glyphs(&self.foreground[start..*index]);
            sweep.paint(window, self.foreground[*index]);
            start = *index + 1;
        }
        let _ = window.paint_shaped_glyphs(&self.foreground[start..]);
    }
}

struct GlyphSweep {
    x: f32,
    feather: f32,
    feather_steps: u8,
    reverse: bool,
    scale: f32,
}

const UPCOMING_INK: f32 = 0.50;

impl GlyphSweep {
    fn paint(&self, window: &mut Window, ink: ShapedGlyphPaint) {
        // Distinct, device-aligned scissors reuse the same atlas glyph. No
        // background-colored overlay, reshaping, duplicate edge or word clip.
        let viewport = window.content_mask().bounds;
        let right = f32::from(viewport.origin.x + viewport.size.width);
        let rtl = self.reverse;
        let mut from = f32::from(viewport.origin.x);
        let steps = self.feather_steps.max(1);
        for band in 0..=steps + 1 {
            let (edge, gain) = if band == 0 {
                (0.0, 1.0)
            } else if band > steps {
                (2.0, 0.0)
            } else {
                let end = f32::from(band) / f32::from(steps);
                (end, 1.0 - smoothstep01(end - 0.5 / f32::from(steps)))
            };
            let to = if edge > 1.0 {
                right
            } else {
                ((self.x + (edge - 0.5) * self.feather) * self.scale).round() / self.scale
            }
            .clamp(from, right);
            if to > from {
                let bounds = Bounds::new(
                    point(px(from), viewport.origin.y),
                    gpui::size(px(to - from), viewport.size.height),
                );
                let gain = if rtl { 1.0 - gain } else { gain };
                window.with_content_mask(Some(ContentMask::new(bounds)), |window| {
                    let _ = window.paint_shaped_glyphs(&[ink.opacity(ink_alpha(gain))]);
                });
                from = to;
            }
        }
    }
}

fn ink_alpha(progress: f32) -> f32 {
    UPCOMING_INK + (1.0 - UPCOMING_INK) * progress
}

struct PaintSource {
    layout: TextLayout,
    line: StageLyricLine,
    words: Vec<WordPaint>,
    settings: StageLyricsSettings,
    batches: RefCell<Option<(gpui::Bounds<gpui::Pixels>, f32, GlyphBatches)>>,
}

impl PaintSource {
    fn with_batches(&self, window: &mut Window, paint: impl FnOnce(&mut Window, &GlyphBatches)) {
        let bounds = self.layout.bounds();
        let scale = window.scale_factor();
        let mut cache = self.batches.borrow_mut();
        // The sibling canvases share placement only at the same origin and
        // scale. A retained lyric view can move without rendering again.
        if cache
            .as_ref()
            .is_none_or(|entry| entry.0 != bounds || entry.1 != scale)
        {
            *cache = Some((
                bounds,
                scale,
                place_glyphs(&self.layout, &self.line, &self.words, &self.settings, scale),
            ));
        }
        if let Some((_, _, batch)) = cache.as_ref() {
            paint(window, batch);
        }
    }
}

#[derive(Clone, Copy)]
struct WordPaint {
    progress: f32,
    lift_elapsed_ms: Option<u64>,
    lift_duration_ms: u64,
    lift_scale_peak: f32,
    frontier: bool,
    cjk_lift: bool,
    glyph_lift: bool,
    letter_hold: f32,
    sustain: Option<SustainedGlyphMotion>,
    lift: f32,
    scale: f32,
    glow: f32,
    moving_glow: bool,
    glow_sigma: f32,
}

/// Phrase-scale motion, distinct from the quick per-letter swell on short
/// syllables. Grow through the authored note and release to neutral ink.
#[derive(Clone, Copy)]
struct SustainedGlyphMotion {
    phase: f32,
    gain: f32,
    strength: f32,
}

impl SustainedGlyphMotion {
    fn pose(self, fill_start: f32, cjk: bool) -> (f32, f32) {
        let grow = smootherstep01(
            (self.phase - fill_start) / (1.0 - fill_start).max(0.12),
        );
        let amount = self.strength * grow * self.gain;
        if cjk {
            (2.8 * amount, 0.075 * amount)
        } else {
            (4.5 * amount, 0.125 * amount)
        }
    }
}

fn word_paint(
    line: &StageLyricLine,
    mode: PaintMode,
    position_ms: u64,
    settings: &StageLyricsSettings,
    reduced: bool,
) -> Vec<WordPaint> {
    line.words
        .iter()
        .enumerate()
        .map(|(index, word)| {
            let last = index + 1 == line.words.len();
            let motion = LyricWordMotion::with_reduction(settings, word, last, reduced);
            let next = line.words.get(index + 1).map(|next| next.timestamp_ms);
            let visual = bounded_sustained_word(word, next);
            let (current, linear, release, tail) = match mode {
                PaintMode::Active(Some(current)) if current == index => (
                    true,
                    word_reveal_progress(&visual, position_ms),
                    1.0,
                    motion.tail_glow,
                ),
                PaintMode::Active(Some(current)) if index < current => (
                    false,
                    1.0,
                    sustained_word_release(word, next, position_ms),
                    false,
                ),
                PaintMode::Active(_) => (false, 0.0, 0.0, false),
                PaintMode::Departing { gain, .. } => (
                    false,
                    1.0,
                    if last { gain } else { 0.0 },
                    last && motion.tail_glow,
                ),
            };
            let emphasis = if motion.emphasize && linear > 0.0 && release > 0.0 {
                sustained_visual_emphasis(word, &visual, position_ms, last)
            } else {
                SustainedWordEmphasis {
                    scale: 1.0,
                    ..Default::default()
                }
            };
            let lift = if motion.word_lift && !motion.glyph_lift && current {
                2.1 * (4.0 * linear * (1.0 - linear)).powi(2)
            } else {
                0.0
            };
            let sustain = visual.duration_ms
                .filter(|_| motion.emphasize && should_emphasize_sustained_word(&visual))
                .filter(|_| release > 0.0 && position_ms >= word.timestamp_ms)
                .map(|duration| SustainedGlyphMotion {
                    phase: (position_ms.saturating_sub(word.timestamp_ms) as f32 / duration as f32)
                        .clamp(0.0, 1.0),
                    gain: release,
                    strength: (duration as f32 / 2000.0).sqrt().clamp(0.70, 1.12),
                });
            let bloom_gain = sustain.map_or(1.0, |note| 0.24 + 0.76 * smoothstep01(note.phase));
            WordPaint {
                progress: if motion.frontier && sustain.is_none() {
                    elastic_highlight_progress(linear)
                } else {
                    linear
                },
                lift_elapsed_ms: match mode {
                    PaintMode::Active(_) => position_ms.checked_sub(word.timestamp_ms),
                    // A short final syllable can cross the line boundary before
                    // reaching peak size. Keep its clock moving while the line
                    // fades, but never start unsung glyphs on the outgoing line.
                    PaintMode::Departing { next_onset_ms, .. } if word.timestamp_ms < next_onset_ms =>
                        position_ms.checked_sub(word.timestamp_ms),
                    PaintMode::Departing { .. } => None,
                },
                lift_duration_ms: visual.duration_ms.unwrap_or(0),
                lift_scale_peak: if motion.emphasize { 0.23 } else { 0.18 },
                frontier: motion.frontier,
                cjk_lift: motion.cjk_lift,
                glyph_lift: motion.glyph_lift,
                letter_hold: match mode {
                    PaintMode::Active(_) => 1.0,
                    PaintMode::Departing { gain, .. } => gain,
                },
                sustain,
                lift: lift + emphasis.lift_px * release,
                scale: 1.0 + (emphasis.scale.clamp(1.0, 1.06) - 1.0) * release,
                glow: release * bloom_gain
                    * if tail {
                        (emphasis.glow_alpha + 0.24 * last_word_glow(&visual, position_ms))
                            .min(0.32)
                    } else {
                        emphasis.glow_alpha.min(0.14)
                    },
                moving_glow: current
                    && linear > 0.0
                    && linear < 1.0
                    && settings.effect_enabled(StageLyricEffect::FrontierGlow, reduced),
                glow_sigma: if current
                    && settings.effect_enabled(StageLyricEffect::FrontierGlow, reduced)
                {
                    2.8
                } else {
                    emphasis.glow_blur_px.clamp(2.8, 6.0)
                },
            }
        })
        .collect()
}

fn place_glyphs(
    text: &TextLayout,
    line: &StageLyricLine,
    words: &[WordPaint],
    settings: &StageLyricsSettings,
    scale: f32,
) -> GlyphBatches {
    let bounds = text.bounds();
    let line_height = text.line_height();
    let center = settings.alignment == StageLyricAlignment::Center;
    let mut offset = 0;
    let mut y = bounds.origin.y;
    let mut batches = GlyphBatches::default();

    // Map each shaped glyph to its user-perceived character without reshaping.
    // Combining marks and emoji sequences keep their original cluster geometry.
    let mut lift_units = Vec::new();
    let lift_ranges: Vec<_> = line
        .words
        .iter()
        .zip(words)
        .map(|(word, paint)| {
            let first = lift_units.len();
            if paint.cjk_lift || paint.glyph_lift || paint.sustain.is_some() {
                lift_units.extend(motion_units(word.text.trim_end()));
            }
            first..lift_units.len()
        })
        .collect();

    for paragraph in line.text.split('\n') {
        let start = offset;
        offset += paragraph.len() + 1;
        let Some(wrapped) = text.line_layout_at(start) else {
            break;
        };
        let shaped = &wrapped.unwrapped_layout;
        let baseline_offset = (line_height + shaped.ascent - shaped.descent) / 2.0;
        let mut wraps = wrapped.wrap_boundaries.iter().peekable();
        let boundary_x = |boundary: &gpui::WrapBoundary| {
            shaped.runs[boundary.run_ix].glyphs[boundary.glyph_ix]
                .position
                .x
        };
        let mut row_left = px(0.0);
        let mut row_right = wraps
            .peek()
            .map_or(shaped.width, |boundary| boundary_x(boundary));

        for (run_ix, run) in shaped.runs.iter().enumerate() {
            for (glyph_ix, glyph) in run.glyphs.iter().enumerate() {
                if wraps
                    .peek()
                    .is_some_and(|wrap| wrap.run_ix == run_ix && wrap.glyph_ix == glyph_ix)
                {
                    wraps.next();
                    row_left = glyph.position.x;
                    row_right = wraps
                        .peek()
                        .map_or(shaped.width, |boundary| boundary_x(boundary));
                    y += line_height;
                }
                let aligned_x = bounds.origin.x
                    + if center {
                        (bounds.size.width - (row_right - row_left)) / 2.0
                    } else {
                        px(0.0)
                    };
                let baseline = point(
                    aligned_x + glyph.position.x - row_left + glyph.render_offset.x,
                    px((f32::from(y + baseline_offset) * scale).round() / scale)
                        + glyph.render_offset.y,
                );
                let glyph_byte = start + glyph.index;
                let word_index = line
                    .words
                    .partition_point(|word| word.byte_end <= glyph_byte);
                let mut alpha = UPCOMING_INK;
                let mut sweep = None;
                let mut glow = 0.0;
                let mut wide_glow = 0.0;
                let mut transform = GlyphTransform::default();
                if let Some(word) = line
                    .words
                    .get(word_index)
                    .filter(|word| word.byte_start <= glyph_byte)
                {
                    let visual = words[word_index];
                    // Logical byte ownership is independent of visual glyph order, so fallback
                    // scripts, ligatures and marks stay shaped as a single cluster.
                    let start_x =
                        f32::from(shaped.x_for_index(word.byte_start.saturating_sub(start)));
                    let end_byte = word.byte_start + word.text.trim_end().len();
                    let end_x = f32::from(shaped.x_for_index(end_byte.saturating_sub(start)));
                    let width = (end_x - start_x).abs().max(1.0);
                    let next_byte = paragraph
                        .get(glyph.index..)
                        .and_then(|tail| tail.chars().next())
                        .map_or(glyph.index, |ch| glyph.index + ch.len_utf8());
                    let glyph_x = f32::from(glyph.position.x);
                    let advance = (f32::from(shaped.x_for_index(next_byte)) - glyph_x)
                        .abs()
                        .max(1.0);
                    let relative = ((glyph_x - start_x) + advance * 0.5)
                        * if end_x >= start_x { 1.0 } else { -1.0 };
                    let onset = (relative / width).clamp(0.0, 1.0);
                    let fade_width = if visual.frontier {
                        (advance * 1.35).max(8.0)
                    } else {
                        advance.max(2.0)
                    };
                    let reveal = frontier_gain(visual.progress, onset, fade_width / width);
                    alpha = ink_alpha(reveal);
                    let units = &lift_units[lift_ranges[word_index].clone()];
                    let character_index = units
                        .partition_point(|(offset, _)| *offset <= glyph_byte - word.byte_start)
                        .checked_sub(1)
                        .filter(|&index| {
                            !glyph.is_emoji
                                && (visual.cjk_lift && is_cjk_motion_glyph(units[index].1)
                                    || visual.glyph_lift
                                        && is_non_cjk_lyric_character(units[index].1)
                                    || visual.sustain.is_some() && is_lyric_content_char(units[index].1))
                        });
                    let cjk = character_index.is_some_and(|index| is_cjk_motion_glyph(units[index].1));
                    let cluster = character_index.map(|index| {
                        let cluster_start = word.byte_start + units[index].0;
                        let cluster_end = units.get(index + 1)
                            .map_or(end_byte, |&(offset, _)| word.byte_start + offset);
                        (
                            f32::from(shaped.x_for_index(cluster_start.saturating_sub(start))),
                            f32::from(shaped.x_for_index(cluster_end.saturating_sub(start))),
                        )
                    });
                    let feather = (settings.font_size * 0.14).clamp(3.0, 8.0);
                    let fill_start = cluster.map(|(x0, x1)| {
                        glyph_sweep_start(start_x, end_x, x0, x1, feather)
                    });
                    let (rise, swell) = fill_start.zip(visual.lift_elapsed_ms)
                        .filter(|_| visual.sustain.is_none())
                        .map_or((0.0, 0.0), |(start, elapsed)| {
                            let (age, slot) = glyph_age_from_fill(
                                start, visual.progress, elapsed, visual.lift_duration_ms, units.len(),
                            );
                            glyph_motion_for_age(age, slot, cjk)
                        });
                    let height = if cjk {
                        (settings.font_size * 0.078).clamp(1.8, 3.2)
                    } else {
                        (settings.font_size * 0.128).clamp(3.0, 5.5)
                    };
                    let glyph_lift = height * rise * visual.letter_hold;
                    let scale_delta =
                        glyph_scale_delta(swell, visual.lift_scale_peak, cjk, visual.letter_hold);
                    let left = f32::from(row_left);
                    let midpoint = cluster.map_or((start_x + end_x) * 0.5, |(x0, x1)| {
                        (x0 + x1) * 0.5
                    }).clamp(left, f32::from(row_right).max(left));
                    transform.pivot = point(
                        aligned_x + px(midpoint) - row_left - baseline.x,
                        px(-settings.font_size * 0.29) - glyph.render_offset.y,
                    );
                    let shared_lift = if visual.glyph_lift || visual.cjk_lift || glyph.is_emoji {
                        0.0
                    } else {
                        visual.lift
                    };
                    let sustained_pose = visual.sustain.map(|note| {
                        fill_start.map_or((0.0, 0.0), |start| note.pose(start, cjk))
                    });
                    let offset = sustained_pose.map_or(shared_lift + glyph_lift, |(lift, _)| lift);
                    transform.translation = point(px(0.0), px(-offset));
                    transform.scale = if let Some((_, scale_delta)) = sustained_pose {
                        1.0 + scale_delta
                    } else if glyph.is_emoji {
                        1.0
                    } else if visual.glyph_lift || visual.cjk_lift {
                        1.0 + scale_delta
                    } else {
                        visual.scale
                    };
                    // Fill the atlas glyph itself on both platforms. Only
                    // glyphs touching the moving edge need masked slices;
                    // completed and not-yet-sung glyphs remain one draw.
                    if !glyph.is_emoji && visual.progress > 0.0 && visual.progress < 1.0 {
                        let direction = if end_x >= start_x { 1.0 } else { -1.0 };
                        let edge = sweep_edge(start_x, end_x, feather, visual.progress);
                        // Include the glyph's side bearings and visual zoom.
                        let overhang = settings.font_size
                            * (0.32 + (transform.scale - 1.0).max(0.0) * 0.6);
                        let first = glyph_x - overhang;
                        let last = glyph_x + advance + overhang;
                        if last < edge - feather * 0.5 {
                            alpha = ink_alpha(if direction > 0.0 { 1.0 } else { 0.0 });
                        } else if first > edge + feather * 0.5 {
                            alpha = ink_alpha(if direction > 0.0 { 0.0 } else { 1.0 });
                        } else {
                            sweep = Some(GlyphSweep {
                                x: f32::from(aligned_x - row_left) + edge,
                                feather,
                                feather_steps: if cfg!(target_os = "android") { 4 } else { 6 },
                                reverse: direction < 0.0,
                                scale,
                            });
                        }
                    }
                    glow = if glyph.is_emoji {
                        0.0
                    } else {
                        let moving = if visual.moving_glow {
                            let halo = frontier_halo(visual.progress, onset, advance / width);
                            wide_glow = 0.88 * halo;
                            0.98 * halo
                        } else {
                            0.0
                        };
                        (visual.glow * reveal + moving).min(0.92)
                    };
                }
                let ink = ShapedGlyphPaint::new(run.font_id, glyph, baseline, dark::white(1.0))
                    .opacity(alpha)
                    .transform(transform);
                if let Some(sweep) = sweep {
                    batches.slices.push((batches.foreground.len(), sweep));
                }
                batches.foreground.push(ink);
                if glow > 0.004 {
                    // Both halo passes use the same positioned glyph mask as the sharp ink.
                    batches.halos.push(ink.opacity(glow));
                }
                if wide_glow > 0.004 {
                    batches.wide_halos.push(ink.opacity(wide_glow));
                }
            }
        }
        y += line_height;
    }
    batches
}

/// Phase at which the front edge of the same feather used to paint ink
/// reaches this cluster's leading side. Shaping, not character count,
/// determines the onset (so e.g. i and W do not get equally spaced lifts).
fn glyph_sweep_start(start: f32, end: f32, x0: f32, x1: f32, feather: f32) -> f32 {
    let (leading, direction) = if end >= start {
        (x0.min(x1), 1.0)
    } else {
        (x0.max(x1), -1.0)
    };
    ((leading - start) * direction / ((end - start).abs() + feather).max(1.0)).clamp(0.0, 1.0)
}

fn glyph_age_from_fill(
    onset: f32,
    fill_phase: f32,
    elapsed_ms: u64,
    word_ms: u64,
    clusters: usize,
) -> (f32, f32) {
    let duration = word_ms as f32;
    let travel_ms = (fill_phase - onset) * duration;
    let release_tail_ms = elapsed_ms.saturating_sub(word_ms) as f32;
    ((travel_ms + release_tail_ms).max(0.0), duration / clusters.max(1) as f32)
}

fn sweep_edge(start: f32, end: f32, feather: f32, progress: f32) -> f32 {
    let direction = if end >= start { 1.0 } else { -1.0 };
    start - direction * feather * 0.5 + (end - start + direction * feather) * progress
}

fn motion_units(text: &str) -> impl Iterator<Item = (usize, char)> + '_ {
    text.grapheme_indices(true)
        .map(|(offset, cluster)| (offset, cluster.chars().next().unwrap_or_default()))
}

/// A damped-looking, monotonic rise on its own clock. Fast syllables and
/// narrow letters still get several frames; passing the highlight boundary
/// never changes the target or ends the rise early.
#[cfg(test)]
fn character_motion(elapsed_ms: u64, word_ms: u64, index: usize, count: usize) -> (f32, f32) {
    character_motion_for_script(elapsed_ms, word_ms, index, count, false)
}

fn glyph_scale_delta(swell: f32, latin_peak: f32, cjk: bool, line_gain: f32) -> f32 {
    // Keep dense Han glyphs from bouncing out of the line. The outgoing
    // emphasis must also return to 1.0 before the static row takes over.
    let peak = if cjk { latin_peak * 0.32 * line_gain } else { latin_peak };
    swell * peak
}

#[cfg(test)]
fn character_motion_for_script(elapsed_ms: u64, word_ms: u64, index: usize, count: usize, cjk: bool) -> (f32, f32) {
    if word_ms == 0 || count == 0 {
        return (0.0, 0.0);
    }
    let slot_ms = word_ms as f32 / count as f32;
    let start = ((index as f32 + 0.5) * slot_ms - (slot_ms * 0.55).min(72.0)).max(0.0);
    glyph_motion_for_age((elapsed_ms as f32 - start).max(0.0), slot_ms, cjk)
}

fn glyph_motion_for_age(age: f32, slot_ms: f32, cjk: bool) -> (f32, f32) {
    if slot_ms <= 0.0 {
        return (0.0, 0.0);
    }
    let rise_ms = if cjk {
        (slot_ms * 0.40 + 155.0).clamp(182.0, 242.0)
    } else {
        (slot_ms * 0.40 + 140.0).clamp(160.0, 220.0)
    };
    let t = (age / rise_ms).min(1.0);
    let rise = if t == 1.0 {
        1.0
    } else {
        1.0 - (1.0 - t).powi(3) * (1.0 + 3.0 * t)
    };

    // The highlight can pass early on a real fast lyric. Keep the glyph visibly
    // enlarged across several rendered frames, then settle its size only.
    let grow_ms = if cjk {
        (slot_ms * 0.22 + 102.0).clamp(112.0, 142.0)
    } else {
        (slot_ms * 0.24 + 78.0).clamp(90.0, 130.0)
    };
    let hold_until = grow_ms + if cjk { 18.0 } else { 50.0 };
    let end = (hold_until + 140.0).min(GLYPH_RISE_MAX_MS as f32);
    let swell = if age <= grow_ms {
        smootherstep01(age / grow_ms)
    } else if age <= hold_until {
        1.0
    } else if age < end {
        smootherstep01((end - age) / (end - hold_until))
    } else {
        0.0
    };
    (rise, swell)
}

fn frontier_halo(progress: f32, center: f32, relative_width: f32) -> f32 {
    let distance = progress - center;
    let footprint = if distance >= 0.0 { 2.4 } else { 1.28 };
    let signed_extent = (relative_width * footprint).clamp(0.06, 0.78);
    let band = 1.0 - smootherstep01(distance.abs() / signed_extent);
    band * smootherstep01(progress / 0.062) * smootherstep01((1.0 - progress) / 0.10)
}

fn frontier_gain(progress: f32, onset: f32, width: f32) -> f32 {
    if progress <= 0.0 {
        return 0.0;
    }
    if progress >= 1.0 {
        return 1.0;
    }
    let half = width.clamp(0.015, 1.0) * 0.5;
    // The band clips to the word's timing bounds, not its drawing bounds.
    let lo = (onset - half).max(0.0);
    let hi = (onset + half).min(1.0);
    smootherstep01((progress - lo) / (hi - lo).max(0.001))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn timed_cjk_line() -> StageLyricLine {
        let mut line = StageLyricLine::from_plain("月光，沿着水面");
        line.enhanced_complete = true;
        line.words = [
            ("月光，", 0, Some(440)),
            ("沿", "月光，".len(), Some(80)),
            ("着水面", "月光，沿".len(), None),
        ]
        .into_iter()
        .enumerate()
        .map(|(index, (text, start, duration_ms))| StageLyricWord {
            timestamp_ms: [0, 460, 580][index],
            duration_ms,
            byte_start: start,
            byte_end: start + text.len(),
            text: text.into(),
        })
        .collect::<Vec<_>>()
        .into();
        line
    }

    #[test]
    fn timed_cjk_stays_raised_after_advancing_to_the_next_token() {
        let line = timed_cjk_line();
        let config = StageLyricsSettings::default();
        assert!(line_has_glyph_hold(&line, &config, false));
        let playing = word_paint(&line, PaintMode::Active(Some(0)), 220, &config, false);
        assert!(playing[0].cjk_lift && playing[1].cjk_lift && !playing[2].cjk_lift);
        let first = character_motion(220, 440, 0, 3).0;
        let second = character_motion(220, 440, 1, 3).0;
        assert!(first > 0.99 && first > second);
        let later = word_paint(&line, PaintMode::Active(Some(1)), 500, &config, false);
        assert!(later[0].cjk_lift);
        assert_eq!(later[0].lift_elapsed_ms, Some(500));
        assert_eq!(later[0].letter_hold, 1.0);
        assert_eq!(later[1].lift_elapsed_ms, Some(40));
        let departure = word_paint(
            &line,
            PaintMode::Departing {
                gain: 0.5,
                next_onset_ms: 620,
            },
            800,
            &config,
            false,
        );
        assert_eq!(departure[0].lift_elapsed_ms, Some(800));
        assert!(departure[0].cjk_lift && departure[1].cjk_lift);
        assert_eq!(departure[0].letter_hold, 0.5);
    }

    #[test]
    fn short_last_glyph_swell_completes_across_line_change_in_both_scripts() {
        let settings = StageLyricsSettings::default();
        for text in ["沿", "I"] {
            let mut line = StageLyricLine::from_plain(text);
            line.enhanced_complete = true;
            line.words = [StageLyricWord {
                timestamp_ms: 1_000,
                duration_ms: Some(50),
                byte_start: 0,
                byte_end: text.len(),
                text: text.into(),
            }].to_vec().into();
            let mode = PaintMode::Departing { gain: 0.7, next_onset_ms: 1_050 };
            let sample = |ms| {
                let visual = word_paint(&line, mode, ms, &settings, false)[0];
                assert!(visual.cjk_lift || visual.glyph_lift);
                character_motion(visual.lift_elapsed_ms.unwrap(), visual.lift_duration_ms, 0, 1)
            };
            assert!(sample(1_060).1 < sample(1_110).1);
            assert!(sample(1_110).1 > sample(1_215).1);
            assert_eq!(sample(1_315), (1.0, 0.0));
        }
    }

    #[test]
    fn cjk_hold_respects_setting_and_reduced_motion() {
        let line = timed_cjk_line();
        let mut config = StageLyricsSettings::default();
        assert!(!line_has_glyph_hold(&line, &config, true));
        assert!(!word_paint(&line, PaintMode::Active(Some(0)), 220, &config, true)[0].cjk_lift);
        config.effects.toggle(StageLyricEffect::CjkLift);
        assert!(!line_has_glyph_hold(&line, &config, false));
        assert!(!word_paint(&line, PaintMode::Active(Some(0)), 220, &config, false)[0].cjk_lift);
    }

    #[test]
    fn sweep_advances_inside_one_glyph_in_both_directions() {
        assert_eq!(sweep_edge(10.0, 30.0, 4.0, 0.25), 14.0);
        assert_eq!(sweep_edge(10.0, 30.0, 4.0, 0.50), 20.0);
        assert_eq!(sweep_edge(10.0, 30.0, 4.0, 0.75), 26.0);
        assert_eq!(sweep_edge(30.0, 10.0, 4.0, 0.25), 26.0);
        assert_eq!(sweep_edge(30.0, 10.0, 4.0, 0.75), 14.0);
    }

    #[test]
    fn short_syllables_still_have_visible_intermediate_frames() {
        let samples: Vec<_> = (0..=320)
            .step_by(8)
            .map(|ms| character_motion(ms, 42, 0, 1).0)
            .collect();
        assert_eq!(samples[0], 0.0);
        assert!(
            samples
                .iter()
                .copied()
                .filter(|v| *v > 0.1 && *v < 0.9)
                .count()
                >= 7
        );
        assert!(samples.windows(2).all(|w| w[0] <= w[1]));
        assert_eq!(samples[40], 1.0);
        assert!(character_motion(120, 400, 0, 4).0 > character_motion(120, 400, 1, 4).0);
        assert_eq!(character_motion(120, 400, 2, 4).0, 0.0);
        assert_eq!(character_motion(620, 400, 3, 4).0, 1.0);
    }

    #[test]
    fn cjk_swell_uses_a_lighter_gentler_attack_than_latin() {
        assert!((glyph_scale_delta(1.0, 0.18, true, 1.0) - 0.0576).abs() < 1e-6);
        assert!(glyph_scale_delta(1.0, 0.23, true, 0.2) < 0.02);
        assert_eq!(glyph_scale_delta(1.0, 0.23, true, 0.0), 0.0);
        assert_eq!(glyph_scale_delta(1.0, 0.23, false, 1.0), 0.23);
        let sample = |ms| character_motion_for_script(ms, 60, 0, 1, true);
        assert!(sample(45).1 < character_motion(45, 60, 0, 1).1);
        assert_eq!(sample(120).1, 1.0);
        assert!(sample(218).1 > sample(275).1);
        assert_eq!(sample(320), (1.0, 0.0));
    }

    #[test]
    fn shaped_glyph_lift_starts_at_its_actual_ink_frontier_and_outlives_short_tokens() {
        let start = glyph_sweep_start(0.0, 70.0, 35.0, 57.0, 5.0);
        assert!((start - 35.0 / 75.0).abs() < 0.0001);
        assert_eq!(start, glyph_sweep_start(70.0, 0.0, 13.0, 35.0, 5.0));
        let (age, slot) = glyph_age_from_fill(start, start, 120, 300, 3);
        assert_eq!(glyph_motion_for_age(age, slot, true), (0.0, 0.0));
        let (age, slot) = glyph_age_from_fill(start, start + 0.08, 143, 300, 3);
        let (rise, swell) = glyph_motion_for_age(age, slot, true);
        assert!(rise > 0.0 && swell > 0.0);
        let (on_end, _) = glyph_age_from_fill(start, 1.0, 80, 80, 3);
        let (after, _) = glyph_age_from_fill(start, 1.0, 130, 80, 3);
        assert_eq!(after, on_end + 50.0);
    }

    #[test]
    fn held_vowel_spreads_to_later_glyphs_without_peaking_at_the_start() {
        let note = |phase, gain| SustainedGlyphMotion { phase, gain, strength: 1.0 };
        assert_eq!(note(0.0, 1.0).pose(0.2, false), (0.0, 0.0));
        let first = note(0.45, 1.0).pose(0.20, false);
        assert!(first.0 > 0.0 && first.1 > 0.0);
        assert_eq!(note(0.45, 1.0).pose(0.74, false), (0.0, 0.0));
        assert!(note(0.80, 1.0).pose(0.74, false).1 > 0.0);
        assert!(note(0.85, 1.0).pose(0.20, false).1 > first.1);
        assert!(note(1.0, 1.0).pose(0.2, true).1 < note(1.0, 1.0).pose(0.2, false).1);
        assert_eq!(note(1.0, 0.0).pose(0.2, false), (0.0, 0.0));
    }

    #[test]
    fn glyph_swell_returns_to_normal_size_without_losing_height() {
        let at_start = character_motion(0, 60, 0, 1);
        let in_flight = character_motion(110, 60, 0, 1);
        let still_visible = character_motion(140, 60, 0, 1);
        let easing_out = character_motion(205, 60, 0, 1);
        let held = character_motion(330, 60, 0, 1);
        assert_eq!(at_start, (0.0, 0.0));
        assert_eq!(in_flight.1, 1.0);
        assert_eq!(still_visible.1, 1.0);
        assert!(easing_out.1 > 0.4 && easing_out.1 < in_flight.1);
        assert!(easing_out.0 > in_flight.0);
        assert_eq!(held, (1.0, 0.0));
        assert_eq!(character_motion(1_200, 60, 0, 1), held);
    }

    #[test]
    fn motion_units_keep_combining_marks_and_joined_symbols_together() {
        let text = "e\u{301}中Я7👩‍🎤";
        let units: Vec<_> = motion_units(text).collect();
        assert_eq!(
            units.iter().map(|&(_, ch)| ch).collect::<Vec<_>>(),
            ['e', '中', 'Я', '7', '👩']
        );
        assert_eq!(units[1].0, "e\u{301}".len());
        assert!(is_non_cjk_lyric_character(units[2].1) && is_non_cjk_lyric_character(units[3].1));
        assert!(is_cjk_motion_glyph(units[1].1));
    }

    #[test]
    fn render_is_scheduled_past_last_short_token_then_idles() {
        let line = timed_cjk_line();
        let config = StageLyricsSettings::default();
        assert!(glyph_lift_frame_delay(&line, &config, 590, false).is_some());
        assert!(glyph_lift_frame_delay(&line, &config, 590, true).is_none());
        assert!(glyph_lift_frame_delay(&line, &config, 860, false).is_none());
    }

    #[test]
    fn glow_trails_the_frontier_without_lighting_the_entire_word() {
        assert!(frontier_halo(0.50, 0.50, 0.12) > 0.98);
        assert!(frontier_halo(0.50, 0.35, 0.12) > frontier_halo(0.50, 0.65, 0.12));
        assert_eq!(frontier_halo(0.50, 0.82, 0.12), 0.0);
        assert_eq!(frontier_halo(1.0, 0.90, 0.12), 0.0);
    }

    #[test]
    fn frontier_has_exact_endpoints_and_never_moves_backward() {
        for onset in [0.0, 0.24, 0.72, 1.0] {
            let samples: Vec<_> = (0..=100)
                .map(|i| frontier_gain(i as f32 / 100.0, onset, 0.18))
                .collect();
            assert_eq!(samples[0], 0.0);
            assert_eq!(samples[100], 1.0);
            assert!(samples.windows(2).all(|w| w[0] <= w[1]));
            assert!(samples.iter().any(|&value| value > 0.0 && value < 1.0));
        }
    }
}
