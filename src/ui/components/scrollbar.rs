/// Overlay scrollbar geometry shared by the sidebar and content lists.
///
/// Scroll offsets use the GPUI convention where scrolling down is negative;
/// callers that need a positive "scroll top" (for example `ListState`) can
/// convert with `progress * max_offset`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ScrollbarGeometry {
    pub thumb_top: f32,
    pub thumb_height: f32,
    pub track_height: f32,
    pub max_offset: f32,
}

pub(crate) fn scrollbar_geometry(
    viewport_height: f32,
    max_offset: f32,
    offset: f32,
    track_inset: f32,
    min_thumb: f32,
) -> Option<ScrollbarGeometry> {
    let track_height = viewport_height - track_inset * 2.0;
    if !viewport_height.is_finite()
        || !max_offset.is_finite()
        || !offset.is_finite()
        || max_offset <= 0.5
        || track_height <= 0.0
    {
        return None;
    }
    let min_thumb = min_thumb.min(track_height);
    let thumb_height = (track_height * viewport_height / (viewport_height + max_offset))
        .clamp(min_thumb, track_height);
    let progress = (-offset).clamp(0.0, max_offset) / max_offset;
    Some(ScrollbarGeometry {
        thumb_top: progress * (track_height - thumb_height),
        thumb_height,
        track_height,
        max_offset,
    })
}

/// Pointer progress (0..=1) along the rail after preserving the grab point
/// inside the thumb. The caller maps it to its own offset convention.
pub(crate) fn scrollbar_progress_for_pointer(
    pointer_local_y: f32,
    track_height: f32,
    thumb_height: f32,
    grab_offset: f32,
) -> Option<f32> {
    let travel = track_height - thumb_height;
    if !pointer_local_y.is_finite() || !travel.is_finite() || travel <= 0.0 {
        return None;
    }
    let thumb_top = (pointer_local_y - grab_offset).clamp(0.0, travel);
    Some(thumb_top / travel)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn geometry_requires_overflow() {
        assert!(scrollbar_geometry(400.0, 0.0, 0.0, 6.0, 36.0).is_none());
        assert!(scrollbar_geometry(400.0, 0.5, 0.0, 6.0, 36.0).is_none());
        assert!(scrollbar_geometry(0.0, 800.0, 0.0, 6.0, 36.0).is_none());
        assert!(scrollbar_geometry(400.0, 800.0, 0.0, 6.0, 36.0).is_some());
    }

    #[test]
    fn thumb_tracks_scroll_edges() {
        let viewport = 400.0;
        let max = 800.0;
        let inset = 6.0;
        let track = viewport - inset * 2.0;
        let top = scrollbar_geometry(viewport, max, 0.0, inset, 36.0).expect("overflow");
        let middle = scrollbar_geometry(viewport, max, -max / 2.0, inset, 36.0).expect("overflow");
        let bottom = scrollbar_geometry(viewport, max, -max, inset, 36.0).expect("overflow");

        assert!((top.thumb_top - 0.0).abs() < 0.01);
        assert!(middle.thumb_top > 0.0 && middle.thumb_top < track - top.thumb_height);
        assert!((bottom.thumb_top - (track - bottom.thumb_height)).abs() < 0.01);
        assert_eq!(top.thumb_height, bottom.thumb_height);
        assert!((top.thumb_height - track * viewport / (viewport + max)).abs() < 0.01);
        assert_eq!(top.track_height, track);
    }

    #[test]
    fn thumb_clamps_overscroll_and_minimum() {
        let inset = 6.0;
        let track = 400.0 - inset * 2.0;
        let huge = scrollbar_geometry(400.0, 100_000.0, 0.0, inset, 36.0).expect("overflow");
        assert_eq!(huge.thumb_height, 36.0);

        let overscrolled =
            scrollbar_geometry(400.0, 800.0, -10_000.0, inset, 36.0).expect("overflow");
        assert!((overscrolled.thumb_top - (track - overscrolled.thumb_height)).abs() < 0.01);
    }

    #[test]
    fn pointer_maps_thumb_travel() {
        let track = 380.0;
        let thumb = 100.0;
        let center = thumb / 2.0;
        assert_eq!(
            scrollbar_progress_for_pointer(0.0, track, thumb, center),
            Some(0.0)
        );
        assert_eq!(
            scrollbar_progress_for_pointer(track, track, thumb, center),
            Some(1.0)
        );
        assert_eq!(
            scrollbar_progress_for_pointer(track / 2.0, track, thumb, center),
            Some(0.5)
        );
        assert_eq!(
            scrollbar_progress_for_pointer(100.0, track, track, center),
            None
        );
        assert_eq!(
            scrollbar_progress_for_pointer(f32::NAN, track, thumb, center),
            None
        );
    }

    #[test]
    fn pointer_preserves_grab_offset() {
        // Grabbing 80px into a 100px thumb and moving to y=150 keeps that
        // grab point under the cursor: thumb_top = 70, travel = 280.
        assert_eq!(
            scrollbar_progress_for_pointer(150.0, 380.0, 100.0, 80.0),
            Some(0.25)
        );
    }
}

pub(crate) fn scrollbar_geometry_with_thumb_limit(viewport: f32, max_offset: f32, offset: f32, inset: f32, min_thumb: f32, max_thumb: f32) -> Option<ScrollbarGeometry> {
    let mut result = scrollbar_geometry(viewport, max_offset, offset, inset, min_thumb)?;
    result.thumb_height = result.thumb_height.min(max_thumb.max(min_thumb));
    result.thumb_top = (-offset / max_offset).clamp(0.0,1.0) * (result.track_height - result.thumb_height);
    Some(result)
}
