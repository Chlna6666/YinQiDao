//! Application-owned catalog and persisted interface language.
use std::{
    collections::HashMap,
    sync::{
        OnceLock,
        atomic::{AtomicBool, Ordering},
    },
};

use egpui::{I18nCatalog, I18nService, LocaleDirection, MessageArguments, manifest::LocaleId};
use gpui::{App, SharedString};
use serde::{Deserialize, Serialize};

const NAMESPACE: &str = "yinqidao";
const ZH: &str = include_str!("../assets/i18n/zh.ftl");
const EN: &str = include_str!("../assets/i18n/en.ftl");

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Language {
    #[default]
    System,
    #[serde(rename = "zh-CN")]
    Chinese,
    #[serde(rename = "en")]
    English,
}

static APP: OnceLock<I18nService> = OnceLock::new();
static ENGLISH: AtomicBool = AtomicBool::new(false);
static STATIC_EN: OnceLock<HashMap<&'static str, String>> = OnceLock::new();

pub(crate) fn catalog() -> anyhow::Result<I18nService> {
    let source = LocaleId::new("zh")?;
    let service = I18nService::new(source.clone(), source);
    for (tag, text) in [("zh", ZH), ("en", EN)] {
        service.register_catalog(I18nCatalog {
            namespace: NAMESPACE.into(),
            locale: LocaleId::new(tag)?,
            direction: LocaleDirection::LeftToRight,
            source: text.into(),
        })?;
    }
    Ok(service)
}

pub(crate) fn apply(language: Language) -> anyhow::Result<()> {
    if APP.get().is_none() {
        let _ = APP.set(catalog()?);
    }
    let service = APP.get().expect("locale initialized");
    match language {
        Language::System => service.use_system_locale()?,
        Language::Chinese => service.set_locale(LocaleId::new("zh")?)?,
        Language::English => service.set_locale(LocaleId::new("en")?)?,
    }
    ENGLISH.store(
        service.snapshot()?.locale.as_str().split('-').next() == Some("en"),
        Ordering::Relaxed,
    );
    Ok(())
}

pub(crate) fn locale_tag() -> &'static str {
    if ENGLISH.load(Ordering::Relaxed) {
        "en"
    } else {
        "zh-CN"
    }
}

pub(crate) fn service() -> I18nService {
    APP.get().expect("locale initialized before UI").clone()
}

pub(crate) fn localized(locale: &I18nService, key: &str) -> String {
    locale
        .format(NAMESPACE, key, &MessageArguments::new())
        .unwrap_or_else(|error| {
            tracing::warn!(%error, key, "missing interface translation");
            key.into()
        })
}

pub(crate) fn format_dynamic(
    key: &str,
    args: &MessageArguments,
    fallback: impl FnOnce() -> String,
) -> String {
    APP.get()
        .and_then(|locale| locale.format(NAMESPACE, key, args).ok())
        .unwrap_or_else(fallback)
}

pub(crate) fn artist(value: &str) -> &str {
    // Library metadata uses this sentinel for missing tags. Never change
    // the track identity or stored tag when the interface language changes.
    if value.trim().is_empty() || value == "未知艺术家" {
        text("tray-unknown-artist", "未知艺术家")
    } else {
        value
    }
}

pub(crate) fn count(key: &str, count: usize, fallback: impl FnOnce() -> String) -> String {
    APP.get()
        .and_then(|locale| {
            locale
                .format(
                    NAMESPACE,
                    key,
                    &MessageArguments::new().with("count", count as f64),
                )
                .ok()
        })
        .unwrap_or_else(fallback)
}

pub(crate) fn label(_cx: &App, key: &str, fallback: &'static str) -> SharedString {
    text(key, fallback).into()
}

/// Borrow a preformatted static label, keeping retained views allocation-free.
pub(crate) fn text(key: &str, fallback: &'static str) -> &'static str {
    if !ENGLISH.load(Ordering::Relaxed) {
        return fallback;
    }
    STATIC_EN
        .get_or_init(|| {
            let catalog = catalog().expect("valid embedded Fluent resources");
            catalog
                .set_locale(LocaleId::new("en").unwrap())
                .expect("English is registered");
            EN.lines()
                .filter_map(|line| {
                    let (key, _) = line.split_once(" = ")?;
                    if !key.as_bytes().first().is_some_and(u8::is_ascii_alphabetic) {
                        return None;
                    }
                    catalog
                        .format(NAMESPACE, key, &MessageArguments::new())
                        .ok()
                        .map(|value| (key, value))
                })
                .collect()
        })
        .get(key)
        .map(String::as_str)
        .unwrap_or(fallback)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn catalogs_have_matching_message_keys() {
        fn keys(source: &str) -> BTreeSet<&str> {
            source
                .lines()
                .filter_map(|line| {
                    let (key, _) = line.split_once(" = ")?;
                    key.as_bytes()
                        .first()
                        .is_some_and(u8::is_ascii_alphabetic)
                        .then_some(key)
                })
                .collect()
        }
        assert_eq!(keys(ZH), keys(EN));
        let service = catalog().unwrap();
        for locale in ["zh-CN", "en-GB", "fr-FR"] {
            service.use_preferred_locales([locale]).unwrap();
            for key in keys(ZH) {
                assert!(
                    !service
                        .format(
                            NAMESPACE,
                            key,
                            &MessageArguments::new()
                                .with("count", 3_i64)
                                .with("rate", 48_000_i64)
                                .with("channels", 2_i64)
                                .with("format", "F32")
                                .with("max-rate", 48_000_i64)
                                .with("max-channels", 2_i64)
                                .with("provider", "Catalog test provider")
                        )
                        .unwrap_or_else(|error| panic!("{locale}: {key}: {error}"))
                        .is_empty(),
                    "{locale}: {key}"
                );
            }
        }
    }
}
