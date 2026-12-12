//! Native document picker and background indexing.
use std::{future::Future, path::PathBuf};

use anyhow::{Context, Result};
use gpui::App;

use crate::library::{Library, ScanReport, supported_extensions};

pub(crate) fn select_files(
    cx: &App,
    title: &'static str,
    filter: &'static str,
    extensions: &'static [&'static str],
    multiple: bool,
) -> impl Future<Output = Result<Option<Vec<PathBuf>>>> + Send + use<> {
    #[cfg(target_os = "android")]
    {
        let _ = filter;
        let completion = cx.prompt_for_files(
            gpui::PathPromptOptions {
                files: true,
                directories: false,
                multiple,
                prompt: Some(title.into()),
            },
            extensions,
        );
        async move { completion.await.context("Android document picker closed")? }
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = cx;
        async move {
            let dialog = rfd::AsyncFileDialog::new()
                .set_title(title)
                .add_filter(filter, extensions);
            Ok(if multiple {
                dialog.pick_files().await.map(|files| {
                    files.into_iter().map(|file| file.path().to_path_buf()).collect()
                })
            } else {
                dialog.pick_file().await.map(|file| vec![file.path().to_path_buf()])
            })
        }
    }
}

pub(crate) fn pick_audio_files(
    cx: &App,
    library: Library,
) -> impl Future<Output = Result<Option<ScanReport>>> + Send + use<> {
    let english = crate::i18n::locale_tag() == "en";
    let title = if english { "Choose audio files" } else { "选择音频文件" };
    let filter = if english { "Audio files" } else { "音频文件" };
    let selection = select_files(cx, title, filter, supported_extensions(), true);
    async move {
        let Some(paths) = selection.await? else { return Ok(None) };
        Ok(Some(
            tokio::task::spawn_blocking(move || library.import_files(&paths))
                .await
                .context("audio file import task stopped")??,
        ))
    }
}
