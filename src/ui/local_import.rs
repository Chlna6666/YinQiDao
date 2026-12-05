//! Native per-file picker and background indexing shared by startup and library.
use anyhow::{Context, Result};

use crate::library::{Library, ScanReport, supported_extensions};

pub(crate) async fn pick_audio_files(library: Library) -> Result<Option<ScanReport>> {
    let english = crate::i18n::locale_tag() == "en";
    let title = if english {
        "Choose audio files"
    } else {
        "选择音频文件"
    };
    let filter = if english {
        "Audio files"
    } else {
        "音频文件"
    };
    let Some(files) = rfd::AsyncFileDialog::new()
        .set_title(title)
        .add_filter(filter, supported_extensions())
        .pick_files()
        .await
    else {
        return Ok(None);
    };
    let paths: Vec<_> = files
        .into_iter()
        .map(|file| file.path().to_path_buf())
        .collect();
    Ok(Some(
        tokio::task::spawn_blocking(move || library.import_files(&paths))
            .await
            .context("audio file import task stopped")??,
    ))
}
