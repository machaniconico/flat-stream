use crate::engine::{epoch_ms, err, lock, StudioEngine, StudioResult};
use flat_output::{format_session_subtitles, SubtitleFormat};
use std::{
    fs,
    io::{ErrorKind, Write},
    path::PathBuf,
};

#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SubtitleExportResult {
    pub path: String,
    pub cue_count: usize,
}

impl StudioEngine {
    pub fn set_subtitle_export_dir(&self, dir: PathBuf) {
        let _ = self.subtitle_export_dir.set(dir);
    }

    pub fn export_subtitles(
        &self,
        format: SubtitleFormat,
        path: Option<String>,
    ) -> StudioResult<SubtitleExportResult> {
        let cues: Vec<_> = lock(&self.scene).subtitle_history.iter().cloned().collect();
        let ext = format.extension();
        let (payload, cue_count) = format_session_subtitles(&cues, format);
        if cue_count == 0 {
            return Err("書き出せる字幕がありません".into());
        }

        let explicit = path.is_some();
        let stamp = epoch_ms();
        let mut dest = if let Some(raw) = path {
            if raw.trim().is_empty() || raw.chars().any(char::is_control) {
                return Err("Invalid subtitle path".into());
            }
            let dest = PathBuf::from(raw);
            if !dest
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case(ext))
                || !dest
                    .parent()
                    .is_some_and(|p| fs::metadata(p).is_ok_and(|m| m.is_dir()))
                || dest.symlink_metadata().is_ok()
            {
                return Err(format!("Choose a new .{ext} file in an existing directory"));
            }
            dest
        } else {
            let dir = self
                .subtitle_export_dir
                .get()
                .ok_or("Downloads directory unavailable")?;
            let meta = dir.symlink_metadata().map_err(err)?;
            if !meta.is_dir() || crate::whisper_models::is_link(&meta) {
                return Err("Invalid downloads directory".into());
            }
            dir.join(format!("subtitles-{stamp}.{ext}"))
        };
        let mut temp =
            tempfile::NamedTempFile::new_in(dest.parent().ok_or("Invalid path")?).map_err(err)?;
        temp.write_all(payload.as_bytes()).map_err(err)?;
        temp.as_file().sync_all().map_err(err)?;
        for suffix in 2u64.. {
            match temp.persist_noclobber(&dest) {
                Ok(_) => break,
                Err(e) if !explicit && e.error.kind() == ErrorKind::AlreadyExists => {
                    temp = e.file;
                    dest.set_file_name(format!("subtitles-{stamp}-{suffix}.{ext}"));
                }
                Err(e) => return Err(err(e.error)),
            }
        }
        Ok(SubtitleExportResult {
            path: dest.to_string_lossy().into_owned(),
            cue_count,
        })
    }
}
