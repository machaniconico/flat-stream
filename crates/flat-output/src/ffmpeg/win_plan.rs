//! Windows output policy, independent of Win32 and the host filesystem.
use crate::OutputError;
use flat_core::RecordFormat;
use std::time::Duration;

pub fn audio_pipe_name(pid: u32, seq: u64, nonce: u64) -> String {
    format!(r"\\.\pipe\flat-stream-audio-{pid}-{seq}-{nonce:016x}")
}
pub fn audio_input_args(pipe_path: &str) -> Vec<String> {
    pipe_input_args(format!("file:{pipe_path}"))
}
pub(super) fn pipe_input_args(input: String) -> Vec<String> {
    vec!["-seekable".into(), "0".into(), "-i".into(), input]
}
pub fn output_supported(family: &str) -> bool {
    matches!(family, "unix" | "windows")
}

pub fn validate_record_path(path: &str) -> Result<(), OutputError> {
    let invalid = || OutputError::InvalidConfig("invalid Windows recording path".into());
    let normalized = path.replace('/', "\\").to_ascii_uppercase();
    let extended = normalized.strip_prefix(r"\\?\");
    let path = extended.unwrap_or(&normalized);
    let drive =
        path.as_bytes().first().is_some_and(u8::is_ascii_alphabetic) && path[1..].starts_with(":");
    let rest = if drive {
        if extended.is_some() && !path[2..].starts_with('\\') {
            return Err(invalid());
        }
        &path[2..]
    } else if let Some(unc) = if extended.is_some() {
        path.strip_prefix(r"UNC\")
    } else {
        path.strip_prefix(r"\\")
    } {
        let mut parts = unc.split('\\');
        let server = parts.next().unwrap_or_default();
        let share = parts.next().unwrap_or_default();
        if matches!(server, "" | "." | "..")
            || matches!(share, "" | "PIPE")
            || parts.next().is_none()
        {
            return Err(invalid());
        }
        unc
    } else if extended.is_some() {
        return Err(invalid());
    } else {
        path
    };
    if rest.is_empty()
        || rest.ends_with('\\')
        || rest.contains([':', '?', '*', '"', '<', '>', '|'])
        || rest.chars().any(|c| c < ' ')
    {
        return Err(invalid());
    }
    let mut parts = rest.split('\\').peekable();
    while let Some(part) = parts.next() {
        if matches!(part, "." | "..") && parts.peek().is_some() {
            continue;
        }
        let stem = part
            .split('.')
            .next()
            .unwrap_or_default()
            .trim_end_matches(' ');
        if part.ends_with(['.', ' '])
            || matches!(stem, "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
            || matches!(
                stem.strip_prefix("COM")
                    .or_else(|| stem.strip_prefix("LPT")),
                Some("1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³")
            )
        {
            return Err(invalid());
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PipeOp {
    Connect,
    Write,
    Cancel,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PipeOutcome {
    Connected,
    Pending,
    PeerClosed,
    Cancelled,
    NothingToCancel,
    Fatal(u32),
}
pub fn classify(op: PipeOp, win32_code: u32) -> PipeOutcome {
    use PipeOutcome::*;
    match (op, win32_code) {
        (PipeOp::Connect, 535) => Connected,
        (PipeOp::Connect | PipeOp::Write, 997) => Pending,
        (PipeOp::Connect | PipeOp::Write, 109 | 232 | 233) => PeerClosed,
        (_, 995) => Cancelled,
        (PipeOp::Cancel, 1168) => NothingToCancel,
        (_, n) => Fatal(n),
    }
}
pub fn accept_client(client_pid: u32, child_pid: u32, in_job: bool) -> bool {
    client_pid != 0 && (client_pid == child_pid || in_job)
}
/// Budget for writer and stderr thread joins after FFmpeg exits.
pub const STALL_TIMEOUT: Duration = Duration::from_secs(10);
/// Budget for the job to exit after it is terminated.
pub const REAP_TIMEOUT: Duration = Duration::from_secs(5);
#[derive(Debug, Clone, Copy)]
pub struct Deadlines {
    pub connect: Duration,
    pub stall: Duration,
    pub stream_finish: Duration,
    pub probe: Duration,
    pub reap: Duration,
}
impl Default for Deadlines {
    fn default() -> Self {
        let ten = Duration::from_secs(10);
        Self {
            connect: ten,
            stall: STALL_TIMEOUT,
            stream_finish: super::STREAM_FINISH_TIMEOUT,
            probe: ten,
            reap: REAP_TIMEOUT,
        }
    }
}
pub fn record_finish_deadline(format: RecordFormat, output_bytes: u64) -> Duration {
    if format == RecordFormat::Mp4 {
        Duration::from_secs_f64((60.0 + output_bytes as f64 / 16_777_216.0).min(1800.0))
    } else {
        Duration::from_secs(60)
    }
}
pub fn encoder_allowed(name: &str, family: &str) -> bool {
    family != "windows" || !(name.ends_with("_vaapi") || name.ends_with("_videotoolbox"))
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileIdentity {
    pub volume: u64,
    pub id: u128,
}
pub fn may_delete_on_rollback(
    created: bool,
    recorded: Option<FileIdentity>,
    current: Option<FileIdentity>,
    len: u64,
) -> bool {
    created && len == 0 && recorded.is_some() && recorded == current
}
