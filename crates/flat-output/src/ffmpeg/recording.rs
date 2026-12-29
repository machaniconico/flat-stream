use super::*;
use crate::RecordingFileResult;
use std::time::Duration;

#[derive(Clone)]
pub struct RecordingTarget {
    path: PathBuf,
    pub(super) id: Option<RecordingId>,
}

impl RecordingTarget {
    pub fn targets_file(&self, candidate: &Path) -> bool {
        targets_recording(&self.path, self.id, candidate)
    }

    pub(super) fn unchanged(&self) -> bool {
        let Ok(meta) = self.path.symlink_metadata() else {
            return false;
        };
        if !meta.is_file() {
            return false;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            self.id == Some((meta.dev(), meta.ino()))
        }
        #[cfg(windows)]
        {
            self.id.is_some()
                && std::fs::File::open(&self.path)
                    .ok()
                    .and_then(|f| windows::identity(&f))
                    == self.id
        }
    }

    pub fn remove_if_empty(&self) {
        #[cfg(windows)]
        windows::rollback(&self.path, self.id, true);
        #[cfg(unix)]
        if self.unchanged() && self.path.metadata().is_ok_and(|m| m.len() == 0) {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Own the empty part until FFmpeg has started. Dropping an unused
/// reservation rolls it back only if it still names the file we created.
pub struct RecordingReservation {
    pub(super) target: RecordingTarget,
    #[cfg(target_os = "linux")]
    pub(super) file: File,
    rollback: bool,
}

impl RecordingReservation {
    pub fn create(path: &Path) -> io::Result<Self> {
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)?;
        #[cfg(unix)]
        let id = {
            use std::os::unix::fs::MetadataExt;
            let meta = file.metadata()?;
            Some((meta.dev(), meta.ino()))
        };
        #[cfg(windows)]
        let id = windows::identity(&file);
        Ok(Self {
            target: RecordingTarget {
                path: path.into(),
                id,
            },
            #[cfg(target_os = "linux")]
            file,
            rollback: true,
        })
    }

    pub fn target(&self) -> RecordingTarget {
        self.target.clone()
    }

    pub fn start(mut self, config: FfmpegConfig) -> Result<FfmpegOutput, OutputError> {
        config.check_extension(&self.target.path)?;
        let output = FfmpegOutput::new_filtered(
            config,
            OutputTarget::File(self.target.path.clone()),
            None,
            Some(&self),
        )?;
        self.rollback = false;
        Ok(output)
    }
}

impl Drop for RecordingReservation {
    fn drop(&mut self) {
        if self.rollback {
            self.target.remove_if_empty();
        }
    }
}

impl FfmpegOutput {
    pub fn recording_target(&self) -> Option<RecordingTarget> {
        match &self.target {
            OutputTarget::File(path) => Some(RecordingTarget {
                path: path.clone(),
                id: self.file_id,
            }),
            _ => None,
        }
    }

    pub fn record_file_exclusive(
        config: FfmpegConfig,
        path: impl AsRef<Path>,
    ) -> Result<Self, OutputError> {
        RecordingReservation::create(path.as_ref())
            .map_err(|source| OutputError::Io {
                stream: "output file",
                source,
            })?
            .start(config)
    }
}

pub fn remux_to_mp4(source: impl AsRef<Path>, ffmpeg_bin: &str) -> RecordingFileResult {
    let source = source.as_ref();
    let mut result = RecordingFileResult {
        path: source.to_string_lossy().into_owned(),
        ..Default::default()
    };
    match remux(source, ffmpeg_bin) {
        Ok(path) => result.remux_path = Some(path.to_string_lossy().into_owned()),
        Err(error) => {
            result.warning = Some(format!(
                "MP4 への変換に失敗しました ({}): {error}",
                source.display()
            ))
        }
    }
    result
}

fn remux(source: &Path, bin: &str) -> io::Result<PathBuf> {
    let parent = source
        .parent()
        .ok_or_else(|| io::Error::other("Missing parent directory"))?;
    let destination = source.with_extension("mp4");
    if !source.is_file() || destination == source || destination.symlink_metadata().is_ok() {
        return Err(io::Error::other(
            "Invalid source or MP4 destination already exists",
        ));
    }
    let temp = tempfile::Builder::new()
        .prefix(".flat-remux-")
        .suffix(".mp4")
        .tempfile_in(parent)?
        .into_temp_path();
    let mut cmd = Command::new(bin);
    cmd.args(["-hide_banner", "-loglevel", "error", "-nostdin", "-y", "-i"])
        .arg(source)
        .args([
            "-c",
            "copy",
            "-map",
            "0",
            "-f",
            "mp4",
            "-movflags",
            "+faststart",
        ]);
    // The MOV muxer reads handler_name, whereas Matroska stores title.
    let mut probe = Command::new("ffprobe");
    probe
        .args([
            "-v",
            "error",
            "-select_streams",
            "a",
            "-show_entries",
            "stream_tags=title",
            "-of",
            "default",
            "-i",
        ])
        .arg(source);
    if let Ok(tags) = run_bounded("ffprobe", &mut probe, Duration::from_secs(10)) {
        for (index, stream) in tags.split("[STREAM]").skip(1).enumerate() {
            if let Some(title) = stream.lines().find_map(|s| s.strip_prefix("TAG:title=")) {
                cmd.arg(format!("-metadata:s:a:{index}"))
                    .arg(format!("handler_name={title}"));
            }
        }
    }
    cmd.arg(&temp);
    let timeout = win_plan::record_finish_deadline(RecordFormat::Mp4, source.metadata()?.len());
    run_bounded(bin, &mut cmd, timeout)?;
    if temp.metadata()?.len() == 0 {
        return Err(io::Error::other("Empty MP4 output"));
    }
    temp.persist_noclobber(&destination).map_err(|e| e.error)?;
    Ok(destination)
}

#[cfg(windows)]
fn run_bounded(bin: &str, cmd: &mut Command, timeout: Duration) -> io::Result<String> {
    windows::run_bounded(bin, cmd, timeout).map_err(io::Error::other)
}

#[cfg(unix)]
fn drain(mut pipe: impl Read + Send + 'static) -> io::Result<mpsc::Receiver<String>> {
    let (tx, rx) = mpsc::channel();
    thread::Builder::new().spawn(move || {
        let mut bytes = Vec::new();
        let _ = (&mut pipe).take(65536).read_to_end(&mut bytes);
        let _ = io::copy(&mut pipe, &mut io::sink());
        let _ = tx.send(String::from_utf8_lossy(&bytes).into_owned());
    })?;
    Ok(rx)
}

#[cfg(unix)]
fn run_bounded(_bin: &str, cmd: &mut Command, timeout: Duration) -> io::Result<String> {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let result: io::Result<_> = (|| {
        let stdout = drain(child.stdout.take().unwrap())?;
        let stderr = drain(child.stderr.take().unwrap())?;
        let start = std::time::Instant::now();
        loop {
            if let Some(status) = child.try_wait()? {
                return Ok((status, stdout, stderr));
            }
            if start.elapsed() >= timeout {
                return Err(io::ErrorKind::TimedOut.into());
            }
            thread::sleep(Duration::from_millis(20));
        }
    })();
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    let (status, stdout, stderr) = result?;
    if status.success() {
        stdout
            .recv_timeout(Duration::from_secs(1))
            .map_err(io::Error::other)
    } else {
        let detail = stderr
            .recv_timeout(Duration::from_secs(1))
            .unwrap_or_default();
        Err(io::Error::other(format!("{status} {}", detail.trim())))
    }
}
