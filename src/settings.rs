use std::{collections::HashSet, fs, path::{Path, PathBuf}, sync::Arc};

use anyhow::{Context, Result, bail};
use directories::{ProjectDirs, UserDirs};
use serde::{Deserialize, Serialize};

use crate::model::{
    EqSettings, RepeatMode, SmartAudioSettings, SpatialSettings, Track, TrackData, TrackId,
    TrackTransitionSettings,
};

/// Schema versions are reserved for breaking configuration changes only.
/// Adding fields with serde defaults is backward-compatible and keeps the existing version.
pub const CURRENT_CONFIG_SCHEMA_VERSION: u32 = 2;

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DesktopLyricsAlignment {
    Left,
    #[default]
    Center,
    Right,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StageLyricAlignment {
    #[default]
    Left,
    Center,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StageLyricMotion {
    #[default]
    Full,
    Simplified,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SpectrumStyle {
    /// Stepped bars, one per analysed band.
    #[default]
    Bars,
    /// Smooth interpolated curve across the same bands.
    Curve,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SpectrumAlignment {
    Left,
    #[default]
    Center,
    Right,
}

/// Optional lyric accents are separate from synchronized text and translation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum StageLyricEffect {
    DrawerEntry,
    LineFollow,
    LatinWord,
    AutoEmphasis,
    LatinFloat,
    FrontierWave,
    FrontierGlow,
    CjkLift,
    TailGlow,
}

impl StageLyricEffect {
    pub(crate) const ALL: [Self; 9] = [
        Self::DrawerEntry,
        Self::LineFollow,
        Self::LatinWord,
        Self::AutoEmphasis,
        Self::LatinFloat,
        Self::FrontierWave,
        Self::FrontierGlow,
        Self::CjkLift,
        Self::TailGlow,
    ];

    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::DrawerEntry => "stage-lyric-drawer-entry",
            Self::LineFollow => "stage-lyric-line-follow",
            Self::LatinWord => "stage-lyric-latin-word",
            Self::AutoEmphasis => "stage-lyric-auto-emphasis",
            Self::LatinFloat => "stage-lyric-latin-float",
            Self::FrontierWave => "stage-lyric-frontier-wave",
            Self::FrontierGlow => "stage-lyric-frontier-glow",
            Self::CjkLift => "stage-lyric-cjk-lift",
            Self::TailGlow => "stage-lyric-tail-glow",
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::DrawerEntry => crate::i18n::text("stage-lyric-drawer-entry", "抽屉展开追赶"),
            Self::LineFollow => crate::i18n::text("stage-lyric-line-follow", "换行平滑跟随"),
            Self::LatinWord => crate::i18n::text("stage-lyric-latin-word", "西文按词律动"),
            Self::AutoEmphasis => crate::i18n::text("stage-lyric-auto-emphasis", "自动检测长音强调"),
            Self::LatinFloat => crate::i18n::text("stage-lyric-latin-float", "西文长词逐字飘动"),
            Self::FrontierWave => crate::i18n::text("stage-lyric-frontier-wave", "高亮边界弹性波"),
            Self::FrontierGlow => crate::i18n::text("stage-lyric-frontier-glow", "扫光高光"),
            Self::CjkLift => crate::i18n::text("stage-lyric-cjk-lift", "中日韩逐字抬升"),
            Self::TailGlow => crate::i18n::text("stage-lyric-tail-glow", "末词尾音整词渐亮"),
        }
    }

    pub(crate) fn description(self) -> &'static str {
        match self {
            Self::DrawerEntry => crate::i18n::text("stage-lyric-drawer-entry-description", "抽屉打开时，歌词逐行追到播放位置。"),
            Self::LineFollow => crate::i18n::text("stage-lyric-line-follow-description", "换行时平滑滚动；关闭后仍自动定位到当前行。"),
            Self::LatinWord => crate::i18n::text("stage-lyric-latin-word-description", "当前西文单词轻抬，字距和换行不变。"),
            Self::AutoEmphasis => crate::i18n::text("stage-lyric-auto-emphasis-description", "按歌词时间戳识别长音，添加柔和放大和高光。"),
            Self::LatinFloat => crate::i18n::text("stage-lyric-latin-float-description", "长音单词按字母错峰抬起，不拆复杂文字。"),
            Self::FrontierWave => crate::i18n::text("stage-lyric-frontier-wave-description", "逐字高亮边缘柔和加减速，不回退或越过词尾。"),
            Self::FrontierGlow => crate::i18n::text(
                "stage-lyric-frontier-glow-description",
                "柔和高光跟随演唱进度，与弹性波和尾音发光独立。",
            ),
            Self::CjkLift => crate::i18n::text("stage-lyric-cjk-lift-description", "有逐字时间的歌词依次抬起，已唱过的字保持抬升，到换行时落回。"),
            Self::TailGlow => crate::i18n::text("stage-lyric-tail-glow-description", "末词有足够尾音时整词淡入发光，离开时淡出。"),
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub(crate) struct StageLyricEffects {
    drawer_entry: bool,
    line_follow: bool,
    latin_word: bool,
    auto_emphasis: bool,
    latin_float: bool,
    frontier_wave: bool,
    frontier_glow: bool,
    cjk_lift: bool,
    tail_glow: bool,
}

impl Default for StageLyricEffects {
    fn default() -> Self {
        Self {
            drawer_entry: true,
            line_follow: true,
            latin_word: false,
            auto_emphasis: true,
            latin_float: true,
            frontier_wave: false,
            frontier_glow: true,
            cjk_lift: true,
            tail_glow: false,
        }
    }
}

impl StageLyricEffects {
    pub(crate) fn enabled(self, effect: StageLyricEffect) -> bool {
        match effect {
            StageLyricEffect::DrawerEntry => self.drawer_entry,
            StageLyricEffect::LineFollow => self.line_follow,
            StageLyricEffect::LatinWord => self.latin_word,
            StageLyricEffect::AutoEmphasis => self.auto_emphasis,
            StageLyricEffect::LatinFloat => self.latin_float,
            StageLyricEffect::FrontierWave => self.frontier_wave,
            StageLyricEffect::FrontierGlow => self.frontier_glow,
            StageLyricEffect::CjkLift => self.cjk_lift,
            StageLyricEffect::TailGlow => self.tail_glow,
        }
    }

    pub(crate) fn toggle(&mut self, effect: StageLyricEffect) {
        let value = match effect {
            StageLyricEffect::DrawerEntry => &mut self.drawer_entry,
            StageLyricEffect::LineFollow => &mut self.line_follow,
            StageLyricEffect::LatinWord => &mut self.latin_word,
            StageLyricEffect::AutoEmphasis => &mut self.auto_emphasis,
            StageLyricEffect::LatinFloat => &mut self.latin_float,
            StageLyricEffect::FrontierWave => &mut self.frontier_wave,
            StageLyricEffect::FrontierGlow => &mut self.frontier_glow,
            StageLyricEffect::CjkLift => &mut self.cjk_lift,
            StageLyricEffect::TailGlow => &mut self.tail_glow,
        };
        *value = !*value;
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(default)]
pub struct StageLyricsSettings {
    pub font_size: f32,
    pub alignment: StageLyricAlignment,
    pub motion: StageLyricMotion,
    pub(crate) effects: StageLyricEffects,
    pub show_translation: bool,
    /// Number of surrounding lyric rows eligible for blur. Zero turns it off.
    pub lyrics_blur_rows: u8,
}

impl Default for StageLyricsSettings {
    fn default() -> Self {
        Self {
            font_size: 28.0,
            alignment: StageLyricAlignment::Left,
            motion: StageLyricMotion::Full,
            effects: StageLyricEffects::default(),
            show_translation: true,
            lyrics_blur_rows: 3,
        }
    }
}

impl StageLyricsSettings {
    pub(crate) const MAX_LYRICS_BLUR_ROWS: u8 = 8;

    pub(crate) fn lyrics_blur_rows(&self) -> u8 {
        self.lyrics_blur_rows.min(Self::MAX_LYRICS_BLUR_ROWS)
    }

    pub(crate) fn effect_enabled(&self, effect: StageLyricEffect, reduce_motion: bool) -> bool {
        !reduce_motion && self.motion == StageLyricMotion::Full && self.effects.enabled(effect)
    }

    pub fn line_height(&self) -> f32 {
        (self.font_size * 38.0 / 28.0).clamp(26.0, 62.0)
    }
}

pub const MAX_STAGE_EFFECT_STRENGTH: f32 = 3.0;
const DEFAULT_STAGE_EFFECT_STRENGTH: f32 = 0.80;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StageEffect {
    CoverBreath,
    BottomSpectrum,
    BottomGlow,
    FluidPulse,
}

impl StageEffect {
    pub(crate) const ALL: [Self; 4] = [
        Self::CoverBreath, Self::BottomSpectrum, Self::BottomGlow, Self::FluidPulse,
    ];

    pub(crate) fn strength_label(self) -> &'static str {
        match self {
            Self::CoverBreath => "呼吸强度",
            Self::BottomSpectrum => "频谱强度",
            Self::BottomGlow => "光晕强度",
            Self::FluidPulse => "流体律动强度",
        }
    }
}

pub(crate) fn normalize_stage_effect_strength(value: f32) -> f32 {
    if value.is_finite() {
        value.clamp(0.0, MAX_STAGE_EFFECT_STRENGTH)
    } else {
        DEFAULT_STAGE_EFFECT_STRENGTH
    }
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(default)]
struct StageEffectStrengths {
    #[serde(skip_serializing_if = "Option::is_none")]
    cover_breath: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    bottom_spectrum: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    bottom_glow: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    fluid_pulse: Option<f32>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StageBackground {
    #[default]
    Fluid,
    Mechanical,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(default)]
pub struct StageSettings {
    pub lyrics: StageLyricsSettings,
    pub background: StageBackground,
    /// 0.40..=1.00; 1.0 keeps the fluid at its authored brightness.
    pub background_brightness: f32,
    /// Low-frequency cover halo; mids/highs add a restrained brightness lift.
    #[serde(default)]
    pub cover_breath: bool,
    /// Bottom low-to-high spectrum; lyrics are never displaced by it.
    #[serde(default)]
    pub bottom_spectrum: bool,
    /// Independent colors; `None` follows the current artwork palette.
    #[serde(default)]
    pub fluid_color: Option<[u8; 3]>,
    #[serde(default)]
    pub cover_breath_color: Option<[u8; 3]>,
    #[serde(default)]
    pub spectrum_color: Option<[u8; 3]>,
    #[serde(default)]
    pub bottom_glow_color: Option<[u8; 3]>,
    /// Fallback for settings saved before each visual effect had its own control.
    #[serde(rename = "effect_intensity", skip_serializing_if = "Option::is_none")]
    legacy_effect_intensity: Option<f32>,
    effect_strengths: StageEffectStrengths,
    /// Height of the bottom spectrum layer in logical pixels.
    #[serde(default = "default_stage_spectrum_height")]
    pub spectrum_height: f32,
    /// Bars or a smooth curve.
    #[serde(default)]
    pub spectrum_style: SpectrumStyle,
    /// Horizontal placement of the spectrum group.
    #[serde(default)]
    pub spectrum_alignment: SpectrumAlignment,
    /// Bar thickness / curve sample spacing in logical pixels.
    #[serde(default = "default_stage_spectrum_bar_width")]
    pub spectrum_bar_width: f32,
    /// Number of displayed spectrum bands (16..=64).
    #[serde(default = "default_stage_spectrum_bands")]
    pub spectrum_bands: u32,
    /// Low, soft-edged audio glow along the bottom edge.
    #[serde(default)]
    pub bottom_glow: bool,
    /// Height of the bottom glow layer in logical pixels.
    #[serde(default = "default_stage_glow_height")]
    pub glow_height: f32,
}

impl Default for StageSettings {
    fn default() -> Self {
        Self {
            lyrics: StageLyricsSettings::default(),
            background: StageBackground::Fluid,
            background_brightness: 1.0,
            cover_breath: false,
            bottom_spectrum: false,
            fluid_color: None,
            cover_breath_color: None,
            spectrum_color: None,
            bottom_glow_color: None,
            legacy_effect_intensity: None,
            effect_strengths: StageEffectStrengths::default(),
            spectrum_height: default_stage_spectrum_height(),
            spectrum_style: SpectrumStyle::Bars,
            spectrum_alignment: SpectrumAlignment::Center,
            spectrum_bar_width: default_stage_spectrum_bar_width(),
            spectrum_bands: default_stage_spectrum_bands(),
            bottom_glow: false,
            glow_height: default_stage_glow_height(),
        }
    }
}

impl StageSettings {
    pub(crate) fn effect_strength(&self, effect: StageEffect) -> f32 {
        let strengths = &self.effect_strengths;
        let value = match effect {
            StageEffect::CoverBreath => strengths.cover_breath,
            StageEffect::BottomSpectrum => strengths.bottom_spectrum,
            StageEffect::BottomGlow => strengths.bottom_glow,
            StageEffect::FluidPulse => strengths.fluid_pulse,
        };
        normalize_stage_effect_strength(
            value.or(self.legacy_effect_intensity).unwrap_or(DEFAULT_STAGE_EFFECT_STRENGTH),
        )
    }

    pub(crate) fn set_effect_strength(&mut self, effect: StageEffect, value: f32) {
        let strengths = &mut self.effect_strengths;
        let slot = match effect {
            StageEffect::CoverBreath => &mut strengths.cover_breath,
            StageEffect::BottomSpectrum => &mut strengths.bottom_spectrum,
            StageEffect::BottomGlow => &mut strengths.bottom_glow,
            StageEffect::FluidPulse => &mut strengths.fluid_pulse,
        };
        *slot = Some(normalize_stage_effect_strength(value));
    }

    fn migrate_effect_strengths(&mut self) {
        if self.legacy_effect_intensity.is_some() {
            for effect in StageEffect::ALL {
                self.set_effect_strength(effect, self.effect_strength(effect));
            }
            self.legacy_effect_intensity = None;
        }
    }
}

fn default_stage_spectrum_height() -> f32 {
    104.0
}

fn default_stage_spectrum_bar_width() -> f32 {
    10.0
}

fn default_stage_spectrum_bands() -> u32 {
    48
}

fn default_stage_glow_height() -> f32 {
    132.0
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(default)]
pub struct DesktopLyricsConfig {
    /// Whether the desktop lyric widget should be visible.
    pub visible: bool,
    /// Prevent dragging the desktop widget while keeping its inline toolbar available.
    pub locked: bool,
    /// Keep the desktop widget above normal application surfaces when requested.
    pub always_on_top: bool,
    /// Saved global widget origin. `None` means center it on the primary display.
    pub x: Option<f32>,
    pub y: Option<f32>,
    pub width: f32,
    pub height: f32,
    pub font_size: f32,
    pub active_color: u32,
    pub inactive_color: u32,
    pub translation_color: u32,
    pub background_opacity: f32,
    /// Prefer the OS compositor backdrop when supported.
    #[serde(alias = "desktop_refraction")]
    pub desktop_native_blur: bool,
    pub show_translation: bool,
    pub two_line: bool,
    pub alignment: DesktopLyricsAlignment,
    /// Show the current lyric above the normal bottom player as well.
    pub show_in_player: bool,
}

impl Default for DesktopLyricsConfig {
    fn default() -> Self {
        Self {
            visible: false,
            locked: false,
            always_on_top: true,
            x: None,
            y: None,
            width: 760.0,
            height: 148.0,
            font_size: 30.0,
            active_color: 0xff_3b_5c,
            inactive_color: 0xf2_f2_f7,
            translation_color: 0xb8_c0_cc,
            background_opacity: 0.22,
            desktop_native_blur: true,
            show_translation: true,
            two_line: true,
            alignment: DesktopLyricsAlignment::Center,
            show_in_player: true,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct LyricsShortcutSettings {
    /// System-wide lyric shortcuts are opt-in. They are intentionally disabled by default.
    pub enabled: bool,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, Eq, PartialEq)]
pub struct SavedTrackInfo {
    pub id: TrackId,
    pub path: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub year: Option<i32>,
    pub genre: Option<String>,
    pub duration_ms: u64,
    pub codec: String,
    pub sample_rate: u32,
    pub channels: u16,
    pub artwork_key: Option<String>,
}

impl From<&Track> for SavedTrackInfo {
    fn from(t: &Track) -> Self {
        Self {
            id: t.id,
            path: t.path.to_string_lossy().to_string(),
            title: t.title.clone(),
            artist: t.artist.clone(),
            album: t.album.clone(),
            year: t.year,
            genre: t.genre.clone(),
            duration_ms: t.duration_ms,
            codec: t.codec.clone(),
            sample_rate: t.sample_rate,
            channels: t.channels,
            artwork_key: t.artwork_key.clone(),
        }
    }
}

impl From<SavedTrackInfo> for Track {
    fn from(info: SavedTrackInfo) -> Self {
        Track::new(TrackData {
            id: info.id,
            path: PathBuf::from(info.path),
            title: info.title,
            artist: info.artist,
            album: info.album,
            year: info.year,
            genre: info.genre,
            duration_ms: info.duration_ms,
            codec: info.codec,
            sample_rate: info.sample_rate,
            channels: info.channels,
            artwork_key: info.artwork_key,
        })
    }
}

/// Playlist context is independent of transient audio TrackId values.
/// Persist provider/source identity so an online playlist resumes after restart.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct SavedOnlinePlaylistQueue {
    pub route: crate::plugin::abi::PluginRoute,
    pub playlist_title: String,
    pub tracks: Arc<[crate::plugin::abi::RemoteTrack]>,
    pub current_index: usize,
}

#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
pub struct SavedLikedSource {
    pub plugin_id: String,
    pub provider_id: String,
    pub account_id: String,
    pub source_id: String,
}

/// Metadata required to reopen player-owned online favorites after restart.
/// Does not persist authorization headers, signed URLs or stream credentials.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct SavedOnlineLikedTrack {
    pub route: crate::plugin::abi::PluginRoute,
    pub track: crate::plugin::abi::RemoteTrack,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SavedOnlineQualityPreference {
    pub plugin_id: String,
    pub provider_id: String,
    pub account_id: String,
    pub quality: String,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SidebarMyModule {
    #[default]
    OnlineLiked,
    PlayerFavorites,
    Recent,
    LocalMusic,
    CloudDrive,
    /// Tolerate modules removed from a newer/older build without failing the
    /// whole config load; the sidebar sanitizer drops it.
    #[serde(other)]
    Unknown,
}

fn default_sidebar_my_pinned() -> Vec<SidebarMyModule> {
    vec![
        SidebarMyModule::OnlineLiked,
        SidebarMyModule::PlayerFavorites,
        SidebarMyModule::Recent,
    ]
}

fn default_sidebar_my_collapsed() -> Vec<SidebarMyModule> {
    vec![SidebarMyModule::LocalMusic, SidebarMyModule::CloudDrive]
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct PlayerChromeSettings {
    pub floating_transport: bool,
    pub liquid_glass: bool,
    pub liquid_blur: u8,
    pub frosted_blur: u8,
    pub floating_width_percent: u8,
    pub floating_corner_radius: u8,
}

impl Default for PlayerChromeSettings {
    fn default() -> Self {
        Self {
            floating_transport: false,
            liquid_glass: false,
            liquid_blur: 5,
            frosted_blur: 14,
            floating_width_percent: 100,
            floating_corner_radius: 22,
        }
    }
}

impl PlayerChromeSettings {
    pub const MAX_BLUR: u8 = 32;
    // Half the 72px floating transport height; larger values render the same shape.
    pub const MAX_FLOAT_RADIUS: u8 = 36;

    pub fn floating_corner_radius(self) -> u8 {
        self.floating_corner_radius.min(Self::MAX_FLOAT_RADIUS)
    }

    pub fn floating_radius_from_slider(ratio: f32) -> u8 {
        (ratio.clamp(0.0, 1.0) * f32::from(Self::MAX_FLOAT_RADIUS)).round() as u8
    }

    pub fn floating_width_percent(self) -> u8 {
        self.floating_width_percent.clamp(60, 100)
    }

    pub fn blur(self, liquid: bool) -> u8 {
        if liquid {
            self.liquid_blur
        } else {
            self.frosted_blur
        }
        .min(Self::MAX_BLUR)
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum AppearancePreference {
    #[default]
    System,
    Light,
    Dark,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum OnboardingStatus {
    /// Pre-existing profile without an explicit first-run decision.
    #[default]
    Legacy,
    Pending,
    Finished,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum StorageDirectory {
    Downloads,
    Cache,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct StorageSettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    downloads: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cache: Option<PathBuf>,
}

const MANAGED_CACHE_NAME: &str = "YinQiDao-cache";
const MANAGED_CACHE_MARKER: &str = ".yinqidao-cache-v1";

impl StorageSettings {
    pub(crate) fn download_root(&self, base: &Path) -> PathBuf {
        self.downloads.clone().filter(|p| p.is_absolute()).unwrap_or_else(|| {
            UserDirs::new()
                .and_then(|dirs| dirs.download_dir().map(|p| p.join("YinQiDao")))
                .unwrap_or_else(|| base.join("downloads"))
        })
    }

    pub(crate) fn cache_root(&self, base: &Path) -> PathBuf {
        self.cache.clone().filter(|path| path.is_absolute())
            .unwrap_or_else(|| base.join("cache"))
    }

    pub(crate) fn active_cache_root(&self, base: &Path) -> PathBuf {
        let default = base.join("cache");
        let Some(custom) = self.cache.as_ref().filter(|path| *path != &default) else {
            return default;
        };
        match prepare_managed_cache(custom) {
            Ok(()) => custom.clone(),
            Err(error) => {
                tracing::warn!(%error, "custom cache directory unavailable; using default");
                default
            }
        }
    }

    pub(crate) fn resolve_selection(kind: StorageDirectory, folder: PathBuf, default_cache: &Path) -> Result<PathBuf> {
        if !folder.is_absolute() || !folder.is_dir() {
            bail!("invalid directory");
        }
        match kind {
            StorageDirectory::Downloads => {
                verify_writable_directory(&folder)?;
                Ok(folder)
            }
            StorageDirectory::Cache if folder == default_cache => {
                verify_writable_directory(&folder)?;
                Ok(folder)
            }
            StorageDirectory::Cache => {
                let selected = if folder.file_name().is_some_and(|name| name == MANAGED_CACHE_NAME) {
                    folder
                } else {
                    folder.join(MANAGED_CACHE_NAME)
                };
                prepare_managed_cache(&selected)?;
                Ok(selected)
            }
        }
    }

    pub(crate) fn set_directory(&mut self, kind: StorageDirectory, path: PathBuf, default_cache: &Path) {
        match kind {
            StorageDirectory::Downloads => self.downloads = Some(path),
            StorageDirectory::Cache => self.cache = (path != default_cache).then_some(path),
        }
    }
}

fn verify_writable_directory(directory: &Path) -> Result<()> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static PROBE_ID: AtomicU64 = AtomicU64::new(0);
    for _ in 0..8 {
        let id = PROBE_ID.fetch_add(1, Ordering::Relaxed);
        let path = directory.join(format!(".yinqidao-write-probe-{}-{id}", std::process::id()));
        match fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => {
                drop(file);
                return fs::remove_file(path).context("remove directory write probe");
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error).context("directory is not writable"),
        }
    }
    bail!("could not reserve a directory write probe");
}

fn ordinary_cache_directory(path: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        bail!("cache path is not an ordinary directory");
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x400 != 0 {
            bail!("redirected cache directory");
        }
    }
    Ok(())
}

fn prepare_managed_cache(root: &Path) -> Result<()> {
    if !root.is_absolute() || root.file_name().is_none_or(|name| name != MANAGED_CACHE_NAME) {
        bail!("invalid managed cache directory");
    }
    match fs::create_dir(root) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error).context("create managed cache directory"),
    }
    ordinary_cache_directory(root)?;
    let marker = root.join(MANAGED_CACHE_MARKER);
    match fs::symlink_metadata(&marker) {
        Ok(metadata) if metadata.is_file() && !metadata.file_type().is_symlink() => {}
        Ok(_) => bail!("invalid cache ownership marker"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            if fs::read_dir(root)?.next().is_some() {
                bail!("refusing to use a pre-existing nonempty cache directory");
            }
            fs::OpenOptions::new().write(true).create_new(true).open(marker)?;
        }
        Err(error) => return Err(error).context("check cache ownership marker"),
    }
    for name in ["app", "plugins", "app/images", "app/artwork", "app/playback", "app/playback/entries", "app/playback/lyrics", "plugins/streams"] {
        let directory = root.join(name);
        match fs::create_dir(&directory) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error).context("create cache namespace"),
        }
        ordinary_cache_directory(&directory)?;
    }
    verify_writable_directory(root)
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct AppConfig {
    #[serde(default = "current_schema_version")]
    pub schema_version: u32,
    #[serde(default)]
    pub interface_language: crate::i18n::Language,
    #[serde(default)]
    pub appearance: AppearancePreference,
    #[serde(default)]
    pub onboarding: OnboardingStatus,
    #[serde(default)]
    pub music_dirs: Vec<PathBuf>,
    #[serde(default)]
    pub storage: StorageSettings,
    #[serde(default = "default_volume")]
    pub volume: f32,
    #[serde(default)]
    pub output_device: Option<String>,
    #[serde(default)]
    pub eq: EqSettings,
    #[serde(default)]
    pub spatial: SpatialSettings,
    #[serde(default)]
    pub smart_audio: SmartAudioSettings,
    #[serde(default)]
    pub transition: TrackTransitionSettings,
    #[serde(default)]
    pub desktop_lyrics: DesktopLyricsConfig,
    #[serde(default)]
    pub stage: StageSettings,
    #[serde(default)]
    pub player_chrome: PlayerChromeSettings,
    #[serde(default)]
    pub lyrics_shortcuts: LyricsShortcutSettings,
    #[serde(default)]
    pub repeat: RepeatMode,
    #[serde(default)]
    pub shuffle: bool,
    #[serde(default)]
    pub queue: Arc<Vec<TrackId>>,
    #[serde(default)]
    pub online_playlist_queue: Option<SavedOnlinePlaylistQueue>,
    #[serde(default)]
    pub online_quality_preferences: Vec<SavedOnlineQualityPreference>,
    #[serde(default)]
    pub online_liked_sources: HashSet<SavedLikedSource>,
    #[serde(default)]
    pub online_liked_tracks: Vec<SavedOnlineLikedTrack>,
    /// Filesystem identity survives a local library database ID reassignment.
    #[serde(default)]
    pub local_liked_paths: HashSet<PathBuf>,
    /// Legacy IDs are readable; newly toggled favorites also persist by path.
    #[serde(default)]
    pub local_liked_tracks: HashSet<TrackId>,
    /// "我的" sidebar modules always visible, in user order.
    #[serde(default = "default_sidebar_my_pinned")]
    pub sidebar_my_pinned: Vec<SidebarMyModule>,
    /// "我的" sidebar modules hidden behind 更多/收起, in user order.
    #[serde(default = "default_sidebar_my_collapsed")]
    pub sidebar_my_collapsed: Vec<SidebarMyModule>,
    #[serde(default)]
    pub current_track: Option<TrackId>,
    #[serde(default)]
    pub search_history: Vec<String>,
    #[serde(default)]
    pub last_played_track: Option<SavedTrackInfo>,
    #[serde(default)]
    pub position_ms: u64,
    #[serde(default = "default_dynamic_blur")]
    pub dynamic_blur: bool,
    #[serde(default = "default_blur_radius")]
    pub blur_radius: f32,
    #[serde(default = "default_enabled")]
    pub online_metadata: bool,
    #[serde(default = "default_enabled")]
    pub online_lyrics: bool,
    #[serde(default)]
    pub acoustid_api_key: Option<String>,
    #[serde(default)]
    pub log: LogConfig,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct LogConfig {
    #[serde(default = "default_log_level")]
    pub level: String,
    #[serde(default = "default_enabled")]
    pub file_logging: bool,
    #[serde(default = "default_max_archives")]
    pub max_archives: usize,
}

#[derive(Clone, Debug, Deserialize)]
struct AppConfigV1 {
    #[serde(default)]
    music_dirs: Vec<PathBuf>,
    #[serde(default = "default_volume")]
    volume: f32,
    #[serde(default)]
    output_device: Option<String>,
    #[serde(default)]
    eq: EqSettings,
    #[serde(default)]
    spatial: SpatialSettingsV1,
    #[serde(default)]
    repeat: RepeatMode,
    #[serde(default)]
    shuffle: bool,
    #[serde(default)]
    queue: Arc<Vec<TrackId>>,
    #[serde(default)]
    current_track: Option<TrackId>,
    #[serde(default)]
    position_ms: u64,
    #[serde(default = "default_dynamic_blur")]
    dynamic_blur: bool,
    #[serde(default = "default_blur_radius")]
    blur_radius: f32,
    #[serde(default = "default_enabled")]
    online_metadata: bool,
    #[serde(default = "default_enabled")]
    online_lyrics: bool,
    #[serde(default)]
    acoustid_api_key: Option<String>,
    #[serde(default)]
    log: LogConfig,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default)]
struct SpatialSettingsV1 {
    enabled: bool,
    width: f32,
    depth: f32,
    distance: f32,
    mix: f32,
}

impl Default for SpatialSettingsV1 {
    fn default() -> Self {
        Self {
            enabled: false,
            width: 0.5,
            depth: 0.35,
            distance: 0.2,
            mix: 0.5,
        }
    }
}

impl AppConfigV1 {
    fn migrate(self) -> AppConfig {
        let spatial_defaults = SpatialSettings::default();
        AppConfig {
            schema_version: CURRENT_CONFIG_SCHEMA_VERSION,
            interface_language: crate::i18n::Language::default(),
            appearance: AppearancePreference::System,
            onboarding: OnboardingStatus::Legacy,
            music_dirs: self.music_dirs,
            storage: StorageSettings::default(),
            volume: self.volume,
            output_device: self.output_device,
            eq: self.eq,
            spatial: SpatialSettings {
                enabled: self.spatial.enabled,
                width: self.spatial.width,
                depth: self.spatial.depth,
                distance: self.spatial.distance,
                mix: self.spatial.mix,
                ..spatial_defaults
            },
            smart_audio: SmartAudioSettings::default(),
            transition: TrackTransitionSettings::default(),
            desktop_lyrics: DesktopLyricsConfig::default(),
            stage: StageSettings::default(),
            player_chrome: PlayerChromeSettings::default(),
            lyrics_shortcuts: LyricsShortcutSettings::default(),
            repeat: self.repeat,
            shuffle: self.shuffle,
            queue: self.queue,
            online_playlist_queue: None,
            online_quality_preferences: Vec::new(),
            online_liked_sources: HashSet::new(),
            online_liked_tracks: Vec::new(),
            local_liked_paths: HashSet::new(),
            local_liked_tracks: HashSet::new(),
            sidebar_my_pinned: default_sidebar_my_pinned(),
            sidebar_my_collapsed: default_sidebar_my_collapsed(),
            current_track: self.current_track,
            search_history: Vec::new(),
            last_played_track: None,
            position_ms: self.position_ms,
            dynamic_blur: self.dynamic_blur,
            blur_radius: self.blur_radius,
            online_metadata: self.online_metadata,
            online_lyrics: self.online_lyrics,
            acoustid_api_key: self.acoustid_api_key,
            log: self.log,
        }
    }
}

fn current_schema_version() -> u32 {
    CURRENT_CONFIG_SCHEMA_VERSION
}

fn default_log_level() -> String {
    "info".into()
}

fn default_max_archives() -> usize {
    7
}

impl Default for LogConfig {
    fn default() -> Self {
        Self {
            level: default_log_level(),
            file_logging: true,
            max_archives: default_max_archives(),
        }
    }
}

fn default_volume() -> f32 {
    0.85
}

fn default_dynamic_blur() -> bool {
    true
}

/// A zero-radius mesh is visually identical to "blur off" and previously left
/// the settings slider stuck at a no-op value. Keep the runtime range useful.
pub(crate) const MIN_BLUR_RADIUS: f32 = 2.0;
pub(crate) const MAX_BLUR_RADIUS: f32 = 80.0;

fn default_blur_radius() -> f32 {
    16.0
}

fn default_enabled() -> bool {
    true
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            schema_version: CURRENT_CONFIG_SCHEMA_VERSION,
            interface_language: crate::i18n::Language::default(),
            appearance: AppearancePreference::System,
            onboarding: OnboardingStatus::Pending,
            music_dirs: Vec::new(),
            storage: StorageSettings::default(),
            volume: default_volume(),
            output_device: None,
            eq: EqSettings::default(),
            spatial: SpatialSettings::default(),
            smart_audio: SmartAudioSettings::default(),
            transition: TrackTransitionSettings::default(),
            desktop_lyrics: DesktopLyricsConfig::default(),
            stage: StageSettings::default(),
            player_chrome: PlayerChromeSettings::default(),
            lyrics_shortcuts: LyricsShortcutSettings::default(),
            repeat: RepeatMode::Off,
            shuffle: false,
            queue: Arc::new(Vec::new()),
            online_playlist_queue: None,
            online_quality_preferences: Vec::new(),
            online_liked_sources: HashSet::new(),
            online_liked_tracks: Vec::new(),
            local_liked_paths: HashSet::new(),
            local_liked_tracks: HashSet::new(),
            sidebar_my_pinned: default_sidebar_my_pinned(),
            sidebar_my_collapsed: default_sidebar_my_collapsed(),
            current_track: None,
            search_history: Vec::new(),
            last_played_track: None,
            position_ms: 0,
            dynamic_blur: default_dynamic_blur(),
            blur_radius: default_blur_radius(),
            online_metadata: default_enabled(),
            online_lyrics: default_enabled(),
            acoustid_api_key: None,
            log: LogConfig::default(),
        }
    }
}

fn normalize_visual_config(config: &mut AppConfig) {
    if !config.blur_radius.is_finite() || config.blur_radius < MIN_BLUR_RADIUS {
        config.blur_radius = default_blur_radius();
    } else if config.blur_radius > MAX_BLUR_RADIUS {
        config.blur_radius = MAX_BLUR_RADIUS;
    }
    config.stage.migrate_effect_strengths();
    config.stage.lyrics.lyrics_blur_rows = config.stage.lyrics.lyrics_blur_rows();
    if !config.stage.spectrum_height.is_finite() {
        config.stage.spectrum_height = default_stage_spectrum_height();
    } else {
        config.stage.spectrum_height = config.stage.spectrum_height.clamp(48.0, 220.0);
    }
    if !config.stage.spectrum_bar_width.is_finite() {
        config.stage.spectrum_bar_width = default_stage_spectrum_bar_width();
    } else {
        config.stage.spectrum_bar_width = config.stage.spectrum_bar_width.clamp(2.0, 64.0);
    }
    config.stage.spectrum_bands = config.stage.spectrum_bands.clamp(16, 64);
    if !config.stage.glow_height.is_finite() {
        config.stage.glow_height = default_stage_glow_height();
    } else {
        config.stage.glow_height = config.stage.glow_height.clamp(72.0, 220.0);
    }
}

#[derive(Clone, Debug)]
pub struct ConfigStore {
    path: PathBuf,
    writes: Arc<ConfigWrites>,
}

#[derive(Debug, Default)]
struct ConfigWrites {
    ticket: std::sync::atomic::AtomicU64,
    saved: std::sync::Mutex<u64>,
}

impl ConfigStore {
    pub fn discover() -> Result<Self> {
        let application_name = if cfg!(target_os = "linux") {
            "yinqidao"
        } else {
            "YinQiDao"
        };
        let dirs = ProjectDirs::from("", "", application_name).context("无法定位音栖岛配置目录")?;
        Ok(Self::from_path(dirs.config_dir().join("config.toml")))
    }

    pub fn from_path(path: PathBuf) -> Self {
        Self {
            path,
            writes: Arc::new(ConfigWrites::default()),
        }
    }

    pub fn path(&self) -> &PathBuf {
        &self.path
    }

    pub fn load(&self) -> Result<AppConfig> {
        if !self.path.exists() {
            return Ok(AppConfig::default());
        }
        let content = fs::read_to_string(&self.path)
            .with_context(|| format!("读取配置失败: {}", self.path.display()))?;
        let value: toml::Value = toml::from_str(&content)
            .with_context(|| format!("解析配置版本失败: {}", self.path.display()))?;
        let schema_version = value
            .get("schema_version")
            .and_then(toml::Value::as_integer)
            .map(|version| u32::try_from(version).unwrap_or(u32::MAX))
            .unwrap_or(1);

        match schema_version {
            CURRENT_CONFIG_SCHEMA_VERSION => {
                let mut config: AppConfig = toml::from_str(&content)
                    .with_context(|| format!("解析配置失败: {}", self.path.display()))?;
                normalize_visual_config(&mut config);
                Ok(config)
            }
            1 => {
                // v1 -> v2 changed the spatial configuration structure, so this remains a real
                // breaking migration with backup + rewrite.
                let legacy: AppConfigV1 = toml::from_str(&content)
                    .with_context(|| format!("解析 v1 配置失败: {}", self.path.display()))?;
                let mut migrated = legacy.migrate();
                normalize_visual_config(&mut migrated);
                self.backup_legacy_config(&content, 1)?;
                self.save(&migrated)?;
                Ok(migrated)
            }
            version => {
                tracing::error!(
                    schema_version = version,
                    supported = CURRENT_CONFIG_SCHEMA_VERSION,
                    "检测到当前程序不支持的 config.toml 版本，进入只读配置保护态"
                );
                let mut guarded = AppConfig::default();
                guarded.schema_version = version;
                guarded.onboarding = OnboardingStatus::Legacy;
                Ok(guarded)
            }
        }
    }

    pub fn save(&self, config: &AppConfig) -> Result<()> {
        self.save_reserved(config, self.reserve_write())
    }

    pub(crate) fn reserve_write(&self) -> u64 {
        self.writes.ticket.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1
    }

    pub(crate) fn save_reserved(&self, config: &AppConfig, ticket: u64) -> Result<()> {
        let mut saved = self.writes.saved.lock().map_err(|_| anyhow::anyhow!("config save lock poisoned"))?;
        if ticket <= *saved {
            return Ok(());
        }
        if config.schema_version != CURRENT_CONFIG_SCHEMA_VERSION {
            bail!(
                "拒绝写入 config.toml：运行时配置版本为 v{}，当前程序只允许写入 v{}",
                config.schema_version,
                CURRENT_CONFIG_SCHEMA_VERSION
            );
        }
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("创建配置目录失败: {}", parent.display()))?;
        }
        let content = toml::to_string_pretty(config).context("序列化配置失败")?;
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos());
        let temp = self.path.with_extension(format!("toml.tmp-{}-{nonce}-{ticket}", std::process::id()));
        let mut file = fs::OpenOptions::new().write(true).create_new(true).open(&temp)?;
        use std::io::Write as _;
        let result = file.write_all(content.as_bytes()).and_then(|_| file.sync_all());
        drop(file);
        let result = result.and_then(|()| fs::rename(&temp, &self.path));
        if let Err(error) = result {
            let _ = fs::remove_file(&temp);
            return Err(error).with_context(|| format!("写入配置失败: {}", self.path.display()));
        }
        *saved = ticket;
        Ok(())
    }

    fn backup_legacy_config(&self, content: &str, version: u32) -> Result<()> {
        let file_name = self
            .path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("config.toml");
        let backup_name = format!("{file_name}.v{version}.bak");
        let backup_path = self.path.with_file_name(backup_name);
        if !backup_path.exists() {
            fs::write(&backup_path, content)
                .with_context(|| format!("备份旧配置失败: {}", backup_path.display()))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::{env, fs, time::SystemTime};

    use super::*;
    use crate::model::{SpatialMotionMode, TransitionMode};

    #[test]
    fn stage_sweep_glow_defaults_on_and_preserves_an_explicit_disable() {
        let mut effects: StageLyricEffects =
            toml::from_str("frontier_wave = false\ntail_glow = true").unwrap();
        assert!(effects.enabled(StageLyricEffect::FrontierGlow));
        effects.toggle(StageLyricEffect::FrontierGlow);
        let saved = toml::to_string(&effects).unwrap();
        let restored: StageLyricEffects = toml::from_str(&saved).unwrap();
        assert!(!restored.enabled(StageLyricEffect::FrontierGlow));
        assert!(!restored.enabled(StageLyricEffect::FrontierWave));
        assert!(restored.enabled(StageLyricEffect::TailGlow));
    }

    #[test]
    fn stage_lyric_blur_rows_defaults_and_bounds() {
        let legacy: StageLyricsSettings = toml::from_str("show_translation = false").unwrap();
        assert_eq!(legacy.lyrics_blur_rows(), 3);

        let mut config = AppConfig::default();
        config.stage.lyrics.lyrics_blur_rows = 99;
        normalize_visual_config(&mut config);
        assert_eq!(config.stage.lyrics.lyrics_blur_rows, 8);

        config.stage.lyrics.lyrics_blur_rows = 0;
        let encoded = toml::to_string(&config.stage.lyrics).unwrap();
        let parsed: StageLyricsSettings = toml::from_str(&encoded).unwrap();
        assert_eq!(parsed.lyrics_blur_rows(), 0);
    }

    #[test]
    fn player_glass_blur_defaults_and_bounds() {
        let legacy: PlayerChromeSettings =
            toml::from_str("floating_transport = true\nliquid_glass = true").unwrap();
        assert!(legacy.floating_transport && legacy.liquid_glass);
        assert_eq!((legacy.blur(true), legacy.blur(false)), (5, 14));
        let adjusted = PlayerChromeSettings {
            liquid_blur: 0,
            frosted_blur: 255,
            ..legacy
        };
        let saved = toml::to_string(&adjusted).unwrap();
        let loaded: PlayerChromeSettings = toml::from_str(&saved).unwrap();
        assert_eq!((loaded.blur(true), loaded.blur(false)), (0, 32));
    }

    fn temp_path(name: &str) -> PathBuf {
        let suffix = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        env::temp_dir().join(format!("yinqidao-{name}-{suffix}.toml"))
    }

    #[test]
    fn storage_directory_selection_survives_restart_and_preserves_previous_files() {
        let root = temp_path("storage").with_extension("");
        let base = root.join("profile");
        let old_cache = base.join("cache");
        let downloads = root.join("music exports");
        let cache_parent = root.join("second disk");
        for path in [&old_cache, &downloads, &cache_parent] {
            fs::create_dir_all(path).unwrap();
        }
        let old_marker = old_cache.join("keep");
        fs::write(&old_marker, b"old cache").unwrap();
        let store = ConfigStore::from_path(base.join("config.toml"));
        let mut config = AppConfig::default();
        assert_eq!(config.storage.active_cache_root(&base), old_cache);
        let selected = StorageSettings::resolve_selection(
            StorageDirectory::Cache, cache_parent, &old_cache,
        ).unwrap();
        let export = StorageSettings::resolve_selection(
            StorageDirectory::Downloads, downloads.clone(), &old_cache,
        ).unwrap();
        config.storage.set_directory(StorageDirectory::Downloads, export, &old_cache);
        config.storage.set_directory(StorageDirectory::Cache, selected.clone(), &old_cache);
        store.save(&config).unwrap();

        let reopened = ConfigStore::from_path(base.join("config.toml")).load().unwrap();
        assert_eq!(reopened.storage.download_root(&base), downloads);
        assert_eq!(reopened.storage.active_cache_root(&base), selected);
        assert!(selected.join("app/images").is_dir());
        assert!(selected.join("plugins/streams").is_dir());
        assert_eq!(fs::read(old_marker).unwrap(), b"old cache");
        let offline = root.join("disconnected drive").join(MANAGED_CACHE_NAME);
        let mut storage = reopened.storage;
        storage.set_directory(StorageDirectory::Cache, offline, &old_cache);
        assert_eq!(storage.active_cache_root(&base), old_cache);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn cache_selection_never_adopts_an_unrelated_nonempty_folder() {
        let root = temp_path("storage-conflict").with_extension("");
        let occupied = root.join(MANAGED_CACHE_NAME);
        fs::create_dir_all(&occupied).unwrap();
        let file = occupied.join("unrelated");
        fs::write(&file, b"keep me").unwrap();
        assert!(StorageSettings::resolve_selection(StorageDirectory::Cache, root.clone(),
            &root.join("default-cache")).is_err());
        assert_eq!(fs::read(&file).unwrap(), b"keep me");
        assert!(!occupied.join(MANAGED_CACHE_MARKER).exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn stale_autosave_cannot_revert_directory_change() {
        let path = temp_path("storage-save-order");
        let store = ConfigStore::from_path(path.clone());
        let previous = AppConfig::default();
        let stale = store.reserve_write();
        let mut current = previous.clone();
        current.storage.downloads = Some(env::temp_dir().join("exports"));
        store.save(&previous).unwrap();
        store.save(&current).unwrap();
        store.save_reserved(&previous, stale).unwrap();
        assert_eq!(store.load().unwrap().storage.downloads, current.storage.downloads);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn config_round_trip_restores_professional_audio_preferences() {
        let path = temp_path("config");
        let store = ConfigStore::from_path(path.clone());
        let mut config = AppConfig::default();
        config.volume = 0.42;
        config.queue = Arc::new(vec![3, 8, 13]);
        config.current_track = Some(8);
        config.position_ms = 12_345;
        config.eq.enabled = true;
        config.eq.preamp_db = -2.5;
        config.eq.bands_db[4] = 5.5;
        config.spatial.enabled = true;
        config.spatial.motion_mode = SpatialMotionMode::Orbit360;
        config.spatial.motion_speed_hz = 0.07;
        config.spatial.motion_intensity = 0.9;
        config.smart_audio.enabled = true;
        config.smart_audio.intensity = 0.72;
        config.transition.enabled = true;
        config.transition.mode = TransitionMode::Crossfade;
        config.transition.duration_ms = 4_200;
        config.desktop_lyrics.visible = true;
        config.desktop_lyrics.locked = true;
        config.desktop_lyrics.x = Some(123.0);
        config.desktop_lyrics.y = Some(456.0);
        config.desktop_lyrics.active_color = 0x3a_8d_ff;
        config.desktop_lyrics.font_size = 34.0;
        config.lyrics_shortcuts.enabled = true;
        config.search_history = vec!["alpha".into(), "beta".into()];
        config.stage.lyrics.font_size = 36.0;
        config.stage.lyrics.alignment = StageLyricAlignment::Center;
        config.stage.lyrics.motion = StageLyricMotion::Simplified;
        config.stage.background_brightness = 0.7;
        config.stage.cover_breath = true;
        config.stage.bottom_spectrum = true;
        config.stage.fluid_color = Some([12, 140, 220]);
        config.stage.cover_breath_color = Some([220, 140, 12]);
        config.stage.spectrum_color = Some([12, 220, 140]);
        config.stage.bottom_glow_color = Some([140, 12, 220]);
        config.stage.set_effect_strength(StageEffect::BottomGlow, 2.7);
        config.stage.set_effect_strength(StageEffect::BottomSpectrum, 0.0);
        config.stage.spectrum_height = 150.0;
        config.stage.spectrum_style = SpectrumStyle::Curve;
        config.stage.spectrum_alignment = SpectrumAlignment::Right;
        config.stage.spectrum_bar_width = 22.0;
        config.stage.spectrum_bands = 56;
        config.stage.bottom_glow = true;
        config.stage.glow_height = 160.0;
        store.save(&config).expect("save");

        let restored = store.load().expect("load");
        assert_eq!(restored.schema_version, 2);
        assert!(restored.smart_audio.enabled);
        assert!((restored.smart_audio.intensity - 0.72).abs() < f32::EPSILON);
        assert!(restored.transition.enabled);
        assert_eq!(restored.transition.mode, TransitionMode::Crossfade);
        assert_eq!(restored.transition.duration_ms, 4_200);
        assert_eq!(restored.eq.bands_db[4], 5.5);
        assert_eq!(restored.spatial.motion_mode, SpatialMotionMode::Orbit360);
        assert!(restored.desktop_lyrics.visible);
        assert!(restored.desktop_lyrics.locked);
        assert_eq!(restored.desktop_lyrics.x, Some(123.0));
        assert_eq!(restored.desktop_lyrics.y, Some(456.0));
        assert_eq!(restored.desktop_lyrics.active_color, 0x3a_8d_ff);
        assert_eq!(restored.desktop_lyrics.font_size, 34.0);
        assert!(restored.lyrics_shortcuts.enabled);
        assert_eq!(restored.search_history, vec!["alpha", "beta"]);
        assert_eq!(restored.stage.lyrics.font_size, 36.0);
        assert_eq!(restored.stage.lyrics.alignment, StageLyricAlignment::Center);
        assert_eq!(restored.stage.lyrics.motion, StageLyricMotion::Simplified);
        assert_eq!(restored.stage.background_brightness, 0.7);
        assert!(restored.stage.cover_breath);
        assert!(restored.stage.bottom_spectrum);
        assert_eq!(restored.stage.fluid_color, Some([12, 140, 220]));
        assert_eq!(restored.stage.cover_breath_color, Some([220, 140, 12]));
        assert_eq!(restored.stage.spectrum_color, Some([12, 220, 140]));
        assert_eq!(restored.stage.bottom_glow_color, Some([140, 12, 220]));
        assert_eq!(restored.stage.effect_strength(StageEffect::BottomGlow), 2.7);
        assert_eq!(restored.stage.effect_strength(StageEffect::BottomSpectrum), 0.0);
        assert_eq!(restored.stage.effect_strength(StageEffect::CoverBreath), 0.8);
        assert_eq!(restored.stage.effect_strength(StageEffect::FluidPulse), 0.8);
        assert_eq!(restored.stage.spectrum_height, 150.0);
        assert_eq!(restored.stage.spectrum_style, SpectrumStyle::Curve);
        assert_eq!(restored.stage.spectrum_alignment, SpectrumAlignment::Right);
        assert_eq!(restored.stage.spectrum_bar_width, 22.0);
        assert_eq!(restored.stage.spectrum_bands, 56);
        assert!(restored.stage.bottom_glow);
        assert_eq!(restored.stage.glow_height, 160.0);
        fs::remove_file(path).expect("cleanup");
    }

    #[test]
    fn legacy_stage_gain_seeds_each_effect_and_remains_independent() {
        let mut stage: StageSettings = toml::from_str(
            "effect_intensity = 1.1\n[effect_strengths]\nbottom_spectrum = 2.6\n",
        ).unwrap();
        stage.migrate_effect_strengths();
        assert_eq!(stage.effect_strength(StageEffect::CoverBreath), 1.1);
        assert_eq!(stage.effect_strength(StageEffect::BottomSpectrum), 2.6);
        stage.set_effect_strength(StageEffect::BottomGlow, f32::NAN);
        stage.set_effect_strength(StageEffect::FluidPulse, 9.0);
        assert_eq!(stage.effect_strength(StageEffect::BottomGlow), 0.8);
        assert_eq!(stage.effect_strength(StageEffect::FluidPulse), 3.0);
        assert_eq!(stage.effect_strength(StageEffect::BottomSpectrum), 2.6);
        let saved = toml::to_string(&stage).unwrap();
        assert!(!saved.contains("effect_intensity"));
    }

    #[test]
    fn sidebar_module_layout_round_trips() {
        let path = temp_path("sidebar-modules");
        let store = ConfigStore::from_path(path.clone());
        let mut config = AppConfig::default();
        config.sidebar_my_pinned = vec![SidebarMyModule::Recent, SidebarMyModule::LocalMusic];
        config.sidebar_my_collapsed = vec![
            SidebarMyModule::CloudDrive,
            SidebarMyModule::OnlineLiked,
            SidebarMyModule::PlayerFavorites,
        ];
        store.save(&config).expect("save");

        let restored = store.load().expect("load");
        assert_eq!(restored.sidebar_my_pinned, config.sidebar_my_pinned);
        assert_eq!(restored.sidebar_my_collapsed, config.sidebar_my_collapsed);
        fs::remove_file(path).expect("cleanup");
    }

    #[test]
    fn player_owned_favorites_and_quality_survive_restart() {
        let path = temp_path("favorites");
        let store = ConfigStore::from_path(path.clone());
        let mut config = AppConfig::default();
        let local_path = PathBuf::from("C:/Music/test-album/song.flac");
        config.local_liked_paths.insert(local_path.clone());
        config
            .online_quality_preferences
            .push(SavedOnlineQualityPreference {
                plugin_id: "plugin.qq".into(),
                provider_id: "qqmusic".into(),
                account_id: "account".into(),
                quality: "lossless".into(),
            });
        let route = crate::plugin::abi::PluginRoute {
            plugin_id: "plugin.qq".into(),
            provider_id: "qqmusic".into(),
            account_id: "account".into(),
            priority: 0,
            is_default: true,
        };
        let remote = crate::plugin::abi::RemoteTrack {
            source: crate::plugin::abi::SourceTrackRef {
                provider_id: "qqmusic".into(),
                source_id: "005TrackMid".into(),
            },
            title: "远程歌曲".into(),
            artists: vec!["歌手".into()],
            ..Default::default()
        };
        config.online_liked_sources.insert(SavedLikedSource {
            plugin_id: route.plugin_id.clone(),
            provider_id: route.provider_id.clone(),
            account_id: route.account_id.clone(),
            source_id: remote.source.source_id.clone(),
        });
        config.online_liked_tracks.push(SavedOnlineLikedTrack {
            route,
            track: remote,
        });
        store.save(&config).expect("save");

        let restored = store.load().expect("load");
        assert!(restored.local_liked_paths.contains(&local_path));
        assert_eq!(restored.online_liked_sources.len(), 1);
        assert_eq!(restored.online_liked_tracks.len(), 1);
        assert_eq!(restored.online_liked_tracks[0].track.title, "远程歌曲");
        assert_eq!(restored.online_quality_preferences[0].quality, "lossless");
        fs::remove_file(path).expect("cleanup");
    }

    #[test]
    fn additive_fields_do_not_bump_or_rewrite_v2_config() {
        let path = temp_path("v2-additive");
        let store = ConfigStore::from_path(path.clone());
        let content = r#"schema_version = 2
volume = 0.66
online_metadata = true
online_lyrics = true

[spatial]
enabled = true
width = 0.7
depth = 0.4
distance = 0.2
mix = 0.6
crossfeed = 0.08
room_size = 0.15
immersive_3d = 0.1
motion_mode = "static"
motion_speed_hz = 0.08
motion_radius = 0.65
motion_intensity = 0.0
clockwise = true
"#;
        fs::write(&path, content).expect("v2 write");

        let loaded = store.load().expect("load v2");
        assert_eq!(loaded.schema_version, 2);
        assert_eq!(loaded.spatial.width, 0.7);
        assert!(!loaded.smart_audio.enabled);
        assert!((loaded.smart_audio.intensity - 0.85).abs() < f32::EPSILON);
        assert!(!loaded.transition.enabled);
        assert_eq!(loaded.transition.mode, TransitionMode::Crossfade);
        assert_eq!(loaded.transition.duration_ms, 3_500);
        assert!(!loaded.desktop_lyrics.visible);
        assert!(loaded.desktop_lyrics.always_on_top);
        assert!(loaded.desktop_lyrics.show_in_player);
        assert!(!loaded.lyrics_shortcuts.enabled);
        assert_eq!(fs::read_to_string(&path).expect("unchanged"), content);
        let backup = path.with_file_name(format!(
            "{}.v2.bak",
            path.file_name().and_then(|name| name.to_str()).unwrap()
        ));
        assert!(!backup.exists());
        fs::remove_file(path).expect("cleanup config");
    }

    #[test]
    fn legacy_blur_radius_is_normalized_to_a_useful_range() {
        for (stored, expected) in [(0.0_f32, 16.0_f32), (200.0, MAX_BLUR_RADIUS)] {
            let path = temp_path("blur-normalize");
            let store = ConfigStore::from_path(path.clone());
            let content = format!("schema_version = 2\nblur_radius = {stored}\n");
            fs::write(&path, content).expect("write config");
            let loaded = store.load().expect("load normalized config");
            assert_eq!(loaded.blur_radius, expected);
            fs::remove_file(path).expect("cleanup config");
        }
    }

    #[test]
    fn future_config_version_is_preserved_in_read_only_mode() {
        let path = temp_path("future");
        let store = ConfigStore::from_path(path.clone());
        fs::write(&path, "schema_version = 999\n").expect("future write");
        let guarded = store.load().expect("guarded load");
        assert_eq!(guarded.schema_version, 999);
        assert!(store.save(&guarded).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "schema_version = 999\n");
        fs::remove_file(path).expect("cleanup");
    }
}
