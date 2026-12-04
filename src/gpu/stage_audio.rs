use gpui::{Bounds, Pixels, point, size};

use crate::audio::visualizer::{VISUALIZER_BANDS, VisualizerFrame};

use super::{SHADER_EXTRA_COLUMNS, ShaderParams16};

pub(crate) fn stage_audio_params(
    frame: VisualizerFrame,
    cover: Bounds<Pixels>,
    viewport: Bounds<Pixels>,
    spectrum: bool,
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
    let color = if spectrum {
        [0.96, 0.25, 0.36]
    } else {
        [0.98, 0.36, 0.52]
    };
    let mut extra = [[0.0; 4]; SHADER_EXTRA_COLUMNS];
    extra[0] = [frame.low, frame.mid, frame.high, 0.0];
    extra[1] = [center.x, center.y, size.width, size.height];
    for column in 0..6 {
        let base = column * 4;
        extra[2 + column] = [
            frame.bands.get(base).copied().unwrap_or(0.0),
            frame.bands.get(base + 1).copied().unwrap_or(0.0),
            frame.bands.get(base + 2).copied().unwrap_or(0.0),
            frame.bands.get(base + 3).copied().unwrap_or(0.0),
        ];
    }
    debug_assert_eq!(VISUALIZER_BANDS, 24);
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
            true,
        );
        assert!((params.extra()[1][0] - 0.2).abs() < 0.001);
        assert!((params.extra()[1][1] - 0.3).abs() < 0.001);
        assert!((params.extra()[1][2] - 0.2).abs() < 0.001);
        assert_eq!(params.extra()[2][0], 0.9);
        assert_eq!(params.extra()[7][3], 0.1);
    }
}
