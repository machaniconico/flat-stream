use std::{
    io::Read,
    process::{Command, Stdio},
    sync::mpsc,
    thread,
    time::Duration,
};

pub fn apply_no_window(cmd: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    #[cfg(not(windows))]
    let _ = cmd;
}

pub const DEFAULT_TIMEOUT: Duration = Duration::from_millis(800);
pub const DSHOW_TIMEOUT: Duration = Duration::from_secs(4);

pub fn probe(program: &str, args: &[&str], stderr: bool) -> Option<String> {
    probe_with_timeout(program, args, stderr, DEFAULT_TIMEOUT)
}

// Drain only the relevant pipe concurrently. A descendant holding the pipe open
// must not prevent the caller from returning, even after the probe exits.
pub fn probe_with_timeout(
    program: &str,
    args: &[&str],
    stderr: bool,
    timeout: Duration,
) -> Option<String> {
    let mut cmd = Command::new(program);
    apply_no_window(&mut cmd);
    let mut child = cmd
        .args(args)
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(if stderr {
            Stdio::null()
        } else {
            Stdio::piped()
        })
        .stderr(if stderr {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .spawn()
        .ok()?;
    let stdout = child.stdout.take();
    let errors = child.stderr.take();
    let (tx, rx) = mpsc::channel();
    let reader = thread::Builder::new().spawn(move || {
        const LIMIT: u64 = 4 * 1024 * 1024;
        let mut bytes = Vec::new();
        let result = match (stdout, errors) {
            (Some(pipe), _) => pipe.take(LIMIT + 1).read_to_end(&mut bytes),
            (_, Some(pipe)) => pipe.take(LIMIT + 1).read_to_end(&mut bytes),
            _ => return,
        };
        if result.is_ok() && bytes.len() <= LIMIT as usize {
            let _ = tx.send(bytes);
        }
    });
    let bytes = reader.ok().and_then(|_| rx.recv_timeout(timeout).ok());
    // FFmpeg exits unsuccessfully for the dummy input even on successful discovery.
    let _ = child.kill();
    let _ = child.wait();
    bytes.map(|data| String::from_utf8_lossy(&data).into_owned())
}

pub const DSHOW_ARGS: &[&str] = &[
    "-hide_banner",
    "-list_devices",
    "true",
    "-f",
    "dshow",
    "-i",
    "dummy",
];

pub fn valid_dshow_selector(name: &str) -> bool {
    !name.is_empty()
        && name.trim() == name
        && !name.starts_with('-')
        && !name.contains([':', '"'])
        && !name.contains(char::is_control)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum DshowKind {
    Audio,
    Video,
}

pub struct DshowDevice<'a> {
    pub name: &'a str,
    pub selector: &'a str,
    pub alternative_name: Option<String>,
    pub ambiguous: bool,
}

pub fn dshow_devices(stderr: &str, kind: DshowKind) -> Vec<DshowDevice<'_>> {
    use std::collections::{HashMap, HashSet};
    use DshowKind::*;
    let mut section = None;
    let mut entries = Vec::new();
    let mut counts = HashMap::new();
    let mut lines = stderr
        .lines()
        .map(|line| {
            let line = line.trim();
            if let Some((prefix, rest)) = line.split_once(']') {
                if prefix.starts_with("[dshow @")
                    || prefix.starts_with("[in#") && prefix.contains(" @")
                {
                    return rest.trim();
                }
            }
            line
        })
        .peekable();
    while let Some(line) = lines.next() {
        if line.starts_with("DirectShow video devices") {
            section = Some(Video);
            continue;
        }
        if line.starts_with("DirectShow audio devices") {
            section = Some(Audio);
            continue;
        }
        let Some((name, suffix)) = line.strip_prefix('"').and_then(|s| s.rsplit_once('"')) else {
            continue;
        };
        let matches = match suffix.trim() {
            "(video)" => kind == Video,
            "(audio)" => kind == Audio,
            "(video, audio)" | "(video,audio)" => true,
            "" => section == Some(kind),
            _ => false,
        };
        if !matches || name.trim().is_empty() || name.contains(char::is_control) {
            continue;
        }
        let alt = lines
            .peek()
            .and_then(|s| s.strip_prefix("Alternative name "))
            .map(str::trim)
            .and_then(|s| s.strip_prefix('"')?.strip_suffix('"'))
            .filter(|s| valid_dshow_selector(s));
        let count = counts.entry(name).or_insert(0usize);
        // A bare friendly name always opens the first instance. Later devices
        // without an alternative cannot be addressed independently.
        if *count == 0 || alt.is_some() {
            entries.push((name, alt));
        }
        *count += 1;
    }
    let mut seen = HashSet::new();
    entries
        .into_iter()
        .filter_map(|(name, alt)| {
            let ambiguous = counts[name] > 1;
            let selector = if !valid_dshow_selector(name) {
                alt?
            } else if ambiguous {
                alt.unwrap_or(name)
            } else {
                name
            };
            seen.insert(selector).then_some(DshowDevice {
                name,
                selector,
                alternative_name: alt.map(str::to_owned),
                ambiguous,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_dshow_program_is_nonfatal() {
        assert!(probe_with_timeout(
            "flat-stream-missing-ffmpeg",
            DSHOW_ARGS,
            true,
            DSHOW_TIMEOUT
        )
        .is_none());
    }

    #[cfg(unix)]
    #[test]
    fn dshow_allows_slow_initialization_but_still_times_out() {
        let args = ["-c", "sleep 1; printf camera >&2; exit 1"];
        assert_eq!(
            probe_with_timeout("sh", &args, true, DSHOW_TIMEOUT).as_deref(),
            Some("camera")
        );
        assert!(probe_with_timeout("sleep", &["10"], true, Duration::from_millis(50)).is_none());
    }

    #[test]
    fn friendly_names_can_be_display_only() {
        let log = concat!(
            "\"Cam: USB\" (video, audio)\nAlternative name \"@A\"\n",
            "\" Cam \" (video, audio)\nAlternative name \"@B\"\n",
            "\"Bad: USB\" (video, audio)\nAlternative name \"bad:alt\"\n",
            "\"Mic\" (video, audio)\nAlternative name \"@C\"\n",
        );
        for kind in [DshowKind::Video, DshowKind::Audio] {
            let devices = dshow_devices(log, kind);
            assert_eq!(
                devices
                    .iter()
                    .map(|d| (d.name, d.selector, d.alternative_name.as_deref()))
                    .collect::<Vec<_>>(),
                [
                    ("Cam: USB", "@A", Some("@A")),
                    (" Cam ", "@B", Some("@B")),
                    ("Mic", "Mic", Some("@C"))
                ]
            );
        }
    }

    #[test]
    fn duplicates_without_distinct_selectors_are_manual_only() {
        let log = concat!(
            "\"Mic\" (audio)\r\nAlternative name \"@1\"\r\n",
            "\"Mic\" (audio)\nAlternative name \"bad:video=x\"\n",
            "\"Mic\" (audio)\nAlternative name \"@2\"\n",
            "\"USB\" (audio)\n\"USB\" (audio)\n",
        );
        let devices = dshow_devices(log, DshowKind::Audio);
        assert!(devices.iter().all(|d| d.ambiguous));
        assert_eq!(
            devices.iter().map(|d| d.selector).collect::<Vec<_>>(),
            ["@1", "@2", "USB"]
        );
    }

    #[test]
    fn mixed_dshow_logs_keep_alternatives_local_to_each_kind() {
        let log = concat!(
            "[in#0 @ abc] \"機器 (1)/A\" (video, audio)\r\n",
            "[in#0 @ abc]   Alternative name \"@one\"\r\n",
            "[dshow @ 1] \"機器 (1)/A\" (video)\nAlternative name \"@two\"\n",
            "DirectShow audio devices\n\"Mic\"\nDirectShow video devices\n\"Cam\"\n",
            "\"none\" (none)\nAlternative name \"@noise\"\n\"diagnostic\" error\n",
            "\"bad:audio=x\" (video)\n\"-bad\" (video)\n",
        );
        let selectors = |kind| {
            dshow_devices(log, kind)
                .into_iter()
                .map(|d| d.selector)
                .collect::<Vec<_>>()
        };
        assert_eq!(selectors(DshowKind::Video), ["@one", "@two", "Cam"]);
        assert_eq!(selectors(DshowKind::Audio), ["機器 (1)/A", "Mic"]);
        assert!(dshow_devices("", DshowKind::Video).is_empty());
    }
}
