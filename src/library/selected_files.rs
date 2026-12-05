//! Explicit file selection. A picked file is never promoted to a directory root.
use std::{
    collections::HashSet,
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

use anyhow::{Context, Result, anyhow};
use rusqlite::{OptionalExtension, params};

use super::{
    Library, SUPPORTED_EXTENSIONS, ScanReport, is_supported_audio_path, normalize_path, now_unix,
    read_track, upsert_track,
};

pub(crate) fn supported_extensions() -> &'static [&'static str] {
    SUPPORTED_EXTENSIONS
}

impl Library {
    /// Index the chosen audio files in place, and persist successful selections.
    /// This does not scan neighboring files, set up a directory watcher, or
    /// copy anything into the library database directory.
    pub fn import_files(&self, files: &[PathBuf]) -> Result<ScanReport> {
        let mut report = ScanReport::new(PathBuf::new());
        let mut unique = HashSet::new();
        let mut selected = Vec::with_capacity(files.len());
        for file in files {
            let path = canonical_selection(file);
            match path {
                Ok(path) if unique.insert(path.clone()) => selected.push(path),
                Ok(_) => {}
                Err(error) if unique.insert(file.clone()) => {
                    report.discovered += 1;
                    report.failed += 1;
                    report.errors.push(format!("{}: {error:#}", file.display()));
                }
                Err(_) => {}
            }
        }
        self.scan_file_selection(selected, true, &mut report)?;
        Ok(report)
    }

    pub fn has_imported_files(&self) -> Result<bool> {
        self.with_connection(|connection| {
            Ok(
                connection.query_row("SELECT EXISTS(SELECT 1 FROM library_files)", [], |row| {
                    row.get::<_, bool>(0)
                })?,
            )
        })
    }

    pub(super) fn scan_selected_files(&self) -> Result<Option<ScanReport>> {
        let files = self.with_connection(|connection| {
            let mut statement =
                connection.prepare("SELECT path FROM library_files ORDER BY path")?;
            let files: Vec<PathBuf> = statement
                .query_map([], |row| row.get::<_, String>(0).map(PathBuf::from))?
                .collect::<rusqlite::Result<_>>()?;
            Ok(files)
        })?;
        if files.is_empty() {
            return Ok(None);
        }
        let mut report = ScanReport::new(PathBuf::new());
        self.scan_file_selection(files, false, &mut report)?;
        Ok(Some(report))
    }

    fn scan_file_selection(
        &self,
        files: Vec<PathBuf>,
        pin: bool,
        report: &mut ScanReport,
    ) -> Result<()> {
        let _guard = self
            .scan_gate
            .lock()
            .map_err(|_| anyhow!("歌库扫描锁已损坏"))?;
        report.discovered += files.len();

        self.with_connection(|connection| {
            for file in files {
                let path = normalize_path(&file);
                let metadata = match fs::metadata(&file) {
                    Ok(metadata) if metadata.is_file() && is_supported_audio_path(&file) => metadata,
                    Ok(_) => {
                        report.failed += 1;
                        report.errors.push(format!("{}: not a supported audio file", file.display()));
                        continue;
                    }
                    Err(error) => {
                        report.failed += 1;
                        report.errors.push(format!("{}: {error}", file.display()));
                        if !pin && error.kind() == ErrorKind::NotFound {
                            // Leave the explicit selection to recover when the
                            // file or external drive is restored.
                            report.removed += connection.execute("DELETE FROM tracks WHERE path = ?1", [&path])?;
                        }
                        continue;
                    }
                };
                let size = metadata.len() as i64;
                let mtime = metadata.modified().ok().and_then(|modified| {
                    modified.duration_since(UNIX_EPOCH).ok()
                }).map_or(0, |modified| modified.as_secs() as i64);
                let indexed: Option<(i64, i64)> = connection.query_row(
                    "SELECT COALESCE(file_size, 0), COALESCE(modified_at, 0) FROM tracks WHERE path = ?1",
                    [&path],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                ).optional()?;
                if size > 0 && indexed == Some((size, mtime)) {
                    if pin {
                        connection.execute("INSERT OR IGNORE INTO library_files(path) VALUES (?1)", [&path])?;
                    }
                    continue;
                }

                // Do not hold a write transaction during media metadata parsing.
                match read_track(&file) {
                    Ok(track) => {
                        let transaction = connection.transaction()?;
                        upsert_track(&transaction, &track, size, mtime)?;
                        transaction.execute("DELETE FROM scan_errors WHERE path = ?1", [&path])?;
                        if pin {
                            transaction.execute("INSERT OR IGNORE INTO library_files(path) VALUES (?1)", [&path])?;
                        }
                        transaction.commit()?;
                        report.imported += 1;
                    }
                    Err(error) => {
                        report.failed += 1;
                        let message = format!("{}: {error:#}", file.display());
                        connection.execute(
                            "INSERT INTO scan_errors(path, error, scanned_at) VALUES (?1, ?2, ?3)
                             ON CONFLICT(path) DO UPDATE SET error=excluded.error, scanned_at=excluded.scanned_at",
                            params![path, message, now_unix()],
                        )?;
                        report.errors.push(message);
                    }
                }
            }
            Ok(())
        })?;
        self.refresh_playlist_summaries()?;
        Ok(())
    }
}

/// Canonicalization deduplicates symlinks and relative input. On Windows the
/// ordinary local and UNC path spelling must match directory scans and the
/// database's forward-slash normalized representation.
fn canonical_selection(file: &Path) -> Result<PathBuf> {
    anyhow::ensure!(is_supported_audio_path(file), "unsupported audio format");
    let canonical = fs::canonicalize(file).context("could not open the selected file")?;
    let path = canonical.to_str().context("path is not valid Unicode")?;
    #[cfg(windows)]
    {
        if let Some(path) = path.strip_prefix(r"\\?\UNC\") {
            return Ok(PathBuf::from(format!(r"\\{path}")));
        }
        if let Some(path) = path.strip_prefix(r"\\?\")
            && path.as_bytes().get(1) == Some(&b':')
        {
            return Ok(PathBuf::from(path));
        }
    }
    let _ = path;
    Ok(canonical)
}

#[cfg(test)]
mod tests {
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::*;

    fn wav(path: &Path) {
        let mut data = b"RIFF".to_vec();
        data.extend_from_slice(&4_036_u32.to_le_bytes());
        data.extend_from_slice(b"WAVEfmt ");
        data.extend_from_slice(&16_u32.to_le_bytes());
        data.extend_from_slice(&1_u16.to_le_bytes());
        data.extend_from_slice(&1_u16.to_le_bytes());
        data.extend_from_slice(&8_000_u32.to_le_bytes());
        data.extend_from_slice(&16_000_u32.to_le_bytes());
        data.extend_from_slice(&2_u16.to_le_bytes());
        data.extend_from_slice(&16_u16.to_le_bytes());
        data.extend_from_slice(b"data");
        data.extend_from_slice(&4_000_u32.to_le_bytes());
        data.resize(4_044, 0);
        fs::write(path, data).unwrap();
    }

    #[test]
    fn exact_import_survives_rebuild_without_scanning_siblings_or_copying() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root =
            std::env::temp_dir().join(format!("yinqidao-selected-{}-{stamp}", std::process::id()));
        fs::create_dir_all(root.join("music")).unwrap();
        let selected = root.join("music/chosen.wav");
        let sibling = root.join("music/sibling.wav");
        wav(&selected);
        wav(&sibling);
        let db = root.join("library.db");
        let library = Library::new(db.clone()).unwrap();
        let report = library
            .import_files(&[selected.clone(), selected.clone()])
            .unwrap();
        assert_eq!(
            (report.discovered, report.imported, report.failed),
            (1, 1, 0)
        );
        let tracks = library.tracks(Some("chosen")).unwrap();
        assert_eq!(tracks.len(), 1);
        assert_eq!(
            fs::canonicalize(&tracks[0].path).unwrap(),
            fs::canonicalize(&selected).unwrap()
        );
        assert!(library.tracks(Some("sibling")).unwrap().is_empty());
        assert!(library.roots().unwrap().is_empty());

        let library = Library::new(db).unwrap();
        assert!(library.has_imported_files().unwrap());
        assert_eq!(library.scan_all(&[]).unwrap()[0].imported, 0);
        library.reset_index().unwrap();
        assert_eq!(library.scan_all(&[]).unwrap()[0].imported, 1);
        assert_eq!(library.tracks(None).unwrap().len(), 1);

        fs::remove_file(&selected).unwrap();
        assert_eq!(library.scan_all(&[]).unwrap()[0].removed, 1);
        assert!(library.has_imported_files().unwrap());
        wav(&selected);
        assert_eq!(library.scan_all(&[]).unwrap()[0].imported, 1);
        assert!(sibling.exists());
        // Fixture-only directory created inside the OS temp directory.
        fs::remove_dir_all(root).unwrap();
    }
}
