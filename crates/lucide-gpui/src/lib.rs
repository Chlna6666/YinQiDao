use anyhow::anyhow;
use gpui::{AssetSource, Hsla, Result, SharedString, Styled, Svg, px, svg};
use std::{
    borrow::Cow,
    collections::HashMap,
    sync::{Arc, Mutex, OnceLock},
};

pub struct StaticAsset {
    pub path: &'static str,
    pub bytes: &'static [u8],
}

impl StaticAsset {
    #[must_use]
    pub const fn new(path: &'static str, bytes: &'static [u8]) -> Self {
        Self { path, bytes }
    }
}

static ASSETS: OnceLock<&'static [StaticAsset]> = OnceLock::new();

pub fn install_assets(assets: &'static [StaticAsset]) {
    let _ = ASSETS.set(assets);
}

fn assets() -> &'static [StaticAsset] {
    ASSETS.get().copied().unwrap_or(&[])
}

fn asset(path: &str) -> Option<&'static StaticAsset> {
    let assets = assets();
    assets
        .binary_search_by(|asset| asset.path.cmp(path))
        .ok()
        .map(|index| &assets[index])
}

type FilledByteCache = Mutex<HashMap<String, Arc<[u8]>>>;

static FILLED_CACHE: OnceLock<FilledByteCache> = OnceLock::new();

/// Return the original Lucide SVG with only its root `fill="none"` switched to
/// `fill="currentColor"`, so the same path can be painted as a filled glyph via
/// GPUI `text_color`. The shape is never redrawn or replaced by a custom icon.
///
/// Only successful rewrites are cached, so calling this before assets are
/// installed cannot permanently pin a missing icon. Icons without a root
/// `fill="none"` return `None`; callers should keep the normal outline asset.
#[must_use]
pub fn filled_svg(path: &str) -> Option<Arc<[u8]>> {
    let cache = FILLED_CACHE.get_or_init(Default::default);
    let mut cache = cache.lock().ok()?;
    if let Some(cached) = cache.get(path) {
        return Some(cached.clone());
    }

    let filled: Option<Arc<[u8]>> = asset(path).and_then(|asset| {
        let source = std::str::from_utf8(asset.bytes).ok()?;
        let filled = source.replacen("fill=\"none\"", "fill=\"currentColor\"", 1);
        (filled != source).then(|| Arc::from(filled.into_bytes().into_boxed_slice()))
    });
    if let Some(filled) = &filled {
        cache.insert(path.to_owned(), filled.clone());
    }
    filled
}

/// Render the same Lucide asset as a filled glyph using GPUI `text_color`.
///
/// This is the shared implementation for product surfaces that need an active
/// (filled) icon state; callers do not own or duplicate the SVG path. Icons
/// whose SVG cannot inherit a fill fall back to the original stroked asset.
#[must_use]
pub fn filled_icon(path: &str, size: f32, color: Hsla) -> Svg {
    let icon = match filled_svg(path) {
        Some(data) => svg().data(data),
        None => svg().path(SharedString::from(path.to_owned())),
    };
    icon.size(px(size)).text_color(color).flex_none()
}

pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        Ok(asset(path).map(|asset| Cow::Borrowed(asset.bytes)))
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        if path.is_empty() || path == "lucide" || path == "lucide/" {
            return Ok(assets()
                .iter()
                .map(|asset| SharedString::from(asset.path))
                .collect());
        }

        if asset(path).is_some() {
            return Ok(vec![SharedString::from(path.to_owned())]);
        }

        if path.starts_with("lucide/") || path == "lucide" {
            return Err(anyhow!("could not find asset at path \"{path}\""));
        }

        Ok(Vec::new())
    }
}

#[macro_export]
macro_rules! icon {
    ($name:ident) => {
        concat!("lucide/", stringify!($name), ".svg")
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_SVG: &[u8] =
        br#"<svg xmlns="http://www.w3.org/2000/svg" fill="none"><path d="M0 0h1"/></svg>"#;
    static TEST_ASSETS: &[StaticAsset] = &[StaticAsset::new("lucide/test-filled.svg", TEST_SVG)];

    #[test]
    fn filled_svg_rewrites_only_fill_inheritance() {
        install_assets(TEST_ASSETS);
        let filled = filled_svg("lucide/test-filled.svg").expect("fillable root");
        let text = std::str::from_utf8(&filled).expect("utf8 svg");
        assert!(text.contains(r#"fill="currentColor""#));
        assert!(text.contains(r#"d="M0 0h1""#));
        assert!(filled_svg("lucide/missing.svg").is_none());
    }
}
