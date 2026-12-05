use gpui::{Bounds, Pixels, point, size};

use crate::{
    artwork::ArtworkPalette,
    audio::visualizer::{VISUALIZER_BANDS, VisualizerFrame},
    settings::normalize_stage_effect_strength,
};

use super::{SHADER_EXTRA_COLUMNS, ShaderParams16};

/// One shared color for both audio-reactive layers. Unset follows the current
/// cover palette and lifts very dark artwork enough to remain visible.
pub(crate) fn stage_effect_color(
    palette: Option<&ArtworkPalette>,
    custom: Option<[u8; 3]>,
) -> [f32; 3] {
    if let Some([red, green, blue]) = custom {
        return [red, green, blue].map(|channel| f32::from(channel) / 255.0);
    }
    let Some(palette) = palette else {
        return [0.95, 0.91, 0.84];
    };
    let dominant = palette
        .dominant_rgb
        .map(|channel| f32::from(channel) / 255.0);
    let secondary = palette
        .secondary_rgb
        .map(|channel| f32::from(channel) / 255.0);
    let mut color = [
        dominant[0] * 0.72 + secondary[0] * 0.28,
        dominant[1] * 0.72 + secondary[1] * 0.28,
        dominant[2] * 0.72 + secondary[2] * 0.28,
    ];
    let luminance = color[0] * 0.2126 + color[1] * 0.7152 + color[2] * 0.0722;
    if luminance < 0.45 {
        let lift = ((0.45 - luminance) / 0.45 * 0.62).clamp(0.0, 0.62);
        color = [
            color[0] + (1.0 - color[0]) * lift,
            color[1] + (1.0 - color[1]) * lift,
            color[2] + (1.0 - color[2]) * lift,
        ];
    }
    color
}

pub(crate) fn stage_audio_params(
    frame: VisualizerFrame,
    cover: Bounds<Pixels>,
    viewport: Bounds<Pixels>,
    color: [f32; 3],
    intensity: f32,
    spectrum_layout: [f32; 5],
) -> ShaderParams16 {
    let width = f32::from(viewport.size.width).max(1.0);
    let height = f32::from(viewport.size.height).max(1.0);
    let center = point(
        (f32::from(cover.origin.x) + f32::from(cover.size.width) * 0.5) / width,
        (f32::from(cover.origin.y) + f32::from(cover.size.height) * 0.5) / height,
    );
    let size = size(
        f32::from(cover.size.width) / width,
        f32::from(cover.size.height) / height,
    );
    let mut extra = [[0.0; 4]; SHADER_EXTRA_COLUMNS];
    extra[0] = [frame.low, frame.mid, frame.high, normalize_stage_effect_strength(intensity)];
    extra[1] = [center.x, center.y, size.width, size.height];
    extra[18] = [
        spectrum_layout[0].max(0.0),
        spectrum_layout[1].max(1.0),
        spectrum_layout[2],
        spectrum_layout[3].clamp(0.0, 64.0),
    ];
    extra[19] = [spectrum_layout[4].clamp(0.0, 2.0), 0.0, 0.0, 0.0];
    for column in 0..16 {
        let base = column * 4;
        extra[2 + column] = [
            frame.bands.get(base).copied().unwrap_or(0.0),
            frame.bands.get(base + 1).copied().unwrap_or(0.0),
            frame.bands.get(base + 2).copied().unwrap_or(0.0),
            frame.bands.get(base + 3).copied().unwrap_or(0.0),
        ];
    }
    debug_assert_eq!(VISUALIZER_BANDS, 64);
    ShaderParams16::from_columns([
        [color[0], color[1], color[2], 1.0],
        [0.0; 4],
        [0.0; 4],
        [0.0; 4],
    ])
    .with_extra(extra)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::visualizer::VisualizerFrame;
    use gpui::px;

    #[test]
    fn audio_params_pack_cover_rect_and_bands() {
        let mut frame = VisualizerFrame::default();
        frame.low = 0.7;
        frame.mid = 0.5;
        frame.high = 0.2;
        frame.bands[0] = 0.9;
        frame.bands[23] = 0.1;
        let params = stage_audio_params(
            frame,
            Bounds::new(point(px(100.0), px(50.0)), size(px(200.0), px(200.0))),
            Bounds::new(point(px(0.0), px(0.0)), size(px(1_000.0), px(500.0))),
            [0.96, 0.25, 0.36],
            2.7,
            [16.0, 40.0, 0.0, 48.0, 1.0],
        );
        assert!((params.extra()[1][0] - 0.2).abs() < 0.001);
        assert!((params.extra()[1][1] - 0.3).abs() < 0.001);
        assert!((params.extra()[1][2] - 0.2).abs() < 0.001);
        assert_eq!(params.extra()[0][3], 2.7);
        assert_eq!(params.extra()[18], [16.0, 40.0, 0.0, 48.0]);
        assert_eq!(params.extra()[19][0], 1.0);
        assert_eq!(params.extra()[2][0], 0.9);
        assert_eq!(params.extra()[7][3], 0.1);
        assert_eq!(params.extra()[1], [0.2, 0.3, 0.2, 0.4]);
    }

    #[test]
    fn custom_color_overrides_palette_and_dark_cover_is_lifted() {
        let custom = stage_effect_color(None, Some([12, 140, 220]));
        assert!((custom[0] - 12.0 / 255.0).abs() < 0.001);
        assert!((custom[2] - 220.0 / 255.0).abs() < 0.001);

        let palette = ArtworkPalette {
            dominant_rgb: [4, 6, 12],
            secondary_rgb: [10, 8, 20],
            ..ArtworkPalette::default()
        };
        let lifted = stage_effect_color(Some(&palette), None);
        let luminance = lifted[0] * 0.2126 + lifted[1] * 0.7152 + lifted[2] * 0.0722;
        assert!(luminance > 0.18);
    }
}
