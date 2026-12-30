//! Fixed local utilities for game capture. Never evaluate a selector or file
//! name as script, and keep utility output out of user-visible errors.
#![forbid(unsafe_code)]
use crate::{devices::game_window_pid, NativeCaptureTarget};
use std::{
    ffi::OsStr,
    io::Read,
    os::windows::fs::MetadataExt,
    path::Path,
    process::{Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

fn utility(script: &'static str, data: &OsStr, timeout: Duration) -> Option<String> {
    const LIMIT: u64 = 256 * 1024;
    let start = Instant::now();
    let path = Path::new(r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe");
    for part in path.ancestors() {
        let m = part.symlink_metadata().ok()?;
        if m.file_attributes() & 0x400 != 0 || (part == path) != m.is_file() {
            return None;
        }
    }
    let mut cmd = Command::new(path);
    flat_core::probe::apply_no_window(&mut cmd);
    let mut child = cmd
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            script,
        ])
        .env("FLAT_CAPTURE_DATA", data)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let pipe = child.stdout.take();
    let (tx, rx) = mpsc::sync_channel(1);
    let read = thread::Builder::new().spawn(move || {
        let mut bytes = Vec::new();
        if let Some(pipe) = pipe {
            if pipe.take(LIMIT + 1).read_to_end(&mut bytes).is_ok() && bytes.len() <= LIMIT as usize
            {
                let _ = tx.send(bytes);
            }
        }
    });
    let output = read.ok().and_then(|_| {
        rx.recv_timeout(timeout.saturating_sub(start.elapsed()))
            .ok()
    });
    if output.is_some() {
        while start.elapsed() < timeout {
            match child.try_wait() {
                Ok(Some(status)) if status.success() => return String::from_utf8(output?).ok(),
                Ok(None) => thread::sleep(Duration::from_millis(5)),
                _ => break,
            }
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    None
}

pub(crate) fn acl(path: &Path, action: &str) -> bool {
    let Some(path) = path.to_str() else {
        return false;
    };
    let path = path.strip_prefix(r"\\?\").unwrap_or(path);
    if path.as_bytes().get(1) != Some(&b':') || path.contains(['\r', '\n']) {
        return false;
    }
    let input = format!("{action}\n{path}");
    utility(
        include_str!("game_acl.ps1"),
        OsStr::new(&input),
        Duration::from_secs(3),
    )
    .is_some_and(|s| s.trim() == "OK")
}

#[derive(Clone)]
pub struct GameWindowOwner {
    hwnd: u64,
    pid: u32,
    created: Option<u64>,
}
const INVENTORY: &str = r#"
$ErrorActionPreference='Stop'
[Console]::OutputEncoding=[Text.UTF8Encoding]::new($false)
$selected=[uint32]$env:FLAT_CAPTURE_DATA
foreach ($p in (Get-Process)) {
  $ticks=0
  if ($p.Id -eq $selected) { try { $ticks=$p.StartTime.ToUniversalTime().Ticks } catch {} }
  [Console]::WriteLine(('{0} {1} {2}' -f $p.Id,$ticks,$p.ProcessName))
}
"#;
impl GameWindowOwner {
    pub fn pin(
        target: &NativeCaptureTarget,
        selected: &mut Option<String>,
        running: &mut Vec<String>,
    ) -> Option<Self> {
        let NativeCaptureTarget::WgcWindow { hwnd } = *target else {
            return None;
        };
        let pid = game_window_pid(hwnd)?;
        let mut created = None;
        if let Some(rows) = utility(
            INVENTORY,
            OsStr::new(&pid.to_string()),
            Duration::from_millis(750),
        ) {
            for row in rows.lines() {
                let mut fields = row.splitn(3, ' ');
                let (Some(id), Some(ticks), Some(name)) =
                    (fields.next(), fields.next(), fields.next())
                else {
                    continue;
                };
                if id.parse() == Ok(pid) {
                    *selected = Some(name.to_owned());
                    created = ticks.parse().ok().filter(|&n| n != 0);
                }
                running.push(name.to_owned());
            }
        }
        Some(Self { hwnd, pid, created })
    }
    pub fn matches(&self, target: &NativeCaptureTarget) -> bool {
        matches!(target,NativeCaptureTarget::WgcWindow{hwnd} if *hwnd==self.hwnd)
            && game_window_pid(self.hwnd) == Some(self.pid)
    }
    pub fn verify(&self, target: &NativeCaptureTarget) -> bool {
        if !self.matches(target) {
            return false;
        }
        if let Some(created) = self.created {
            let result = utility(
                r#"$ErrorActionPreference='Stop'; (Get-Process -Id ([uint32]$env:FLAT_CAPTURE_DATA)).StartTime.ToUniversalTime().Ticks"#,
                OsStr::new(&self.pid.to_string()),
                Duration::from_millis(750),
            );
            if result
                .and_then(|s| s.trim().parse::<u64>().ok())
                .is_some_and(|t| t != created)
            {
                return false;
            }
        }
        self.matches(target)
    }
}
