use flat_core::probe::probe;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioTargetKind {
    Application,
    Microphone,
    SystemAudio,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioBackendKind {
    Pulse,
    PipeWire,
    Wasapi,
    Dshow,
    Virtual,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioCaptureTarget {
    pub id: String,
    pub name: String,
    pub kind: AudioTargetKind,
    pub backend: AudioBackendKind,
    pub device_spec: String,
    pub app_name: Option<String>,
    pub pid: Option<u32>,
}

impl AudioCaptureTarget {
    fn new(
        name: &str,
        kind: AudioTargetKind,
        backend: AudioBackendKind,
        device_spec: String,
    ) -> Self {
        Self {
            id: device_spec.clone(),
            name: name.into(),
            kind,
            backend,
            device_spec,
            app_name: None,
            pid: None,
        }
    }
}

fn number(value: &str) -> Option<u32> {
    value
        .bytes()
        .all(|b| b.is_ascii_digit())
        .then(|| value.parse().ok())
        .flatten()
}

pub fn valid_audio_device_name(name: &str) -> bool {
    !name.is_empty()
        && name.trim() == name
        && !name.starts_with('-')
        && !name.contains(char::is_control)
}

#[derive(Default)]
struct Properties<'a> {
    app: Option<&'a str>,
    binary: Option<&'a str>,
    pid: Option<u32>,
    class: Option<&'a str>,
    description: Option<&'a str>,
    node: Option<&'a str>,
}

// Both pactl and pw-cli print a header followed by quoted key/value properties.
fn parse_blocks<T>(
    output: &str,
    prefix: &str,
    target: impl Fn(&str, Properties<'_>) -> Option<T>,
) -> Vec<T> {
    let mut lines = output.lines().map(str::trim).peekable();
    let mut targets = Vec::new();
    while let Some(line) = lines.next() {
        let Some(header) = line.strip_prefix(prefix) else {
            continue;
        };
        let mut props = Properties::default();
        while let Some(line) = lines.next_if(|line| !line.starts_with(prefix)) {
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let Some(value) = value
                .trim()
                .strip_prefix('"')
                .and_then(|v| v.strip_suffix('"'))
            else {
                continue;
            };
            if value.trim().is_empty() || value.contains(char::is_control) {
                continue;
            }
            match key.trim().trim_start_matches('*').trim_start() {
                "application.name" => props.app = Some(value),
                "application.process.binary" => props.binary = Some(value),
                "application.process.id" => props.pid = number(value),
                "media.class" => props.class = Some(value),
                "node.description" => props.description = Some(value),
                "node.name" => props.node = Some(value),
                _ => {}
            }
        }
        if let Some(device) = target(header, props) {
            targets.push(device);
        }
    }
    targets
}

pub fn parse_pactl_sink_inputs(output: &str) -> Vec<AudioCaptureTarget> {
    parse_blocks(output, "Sink Input #", |header, props| {
        let index = number(header)?;
        let app = props.app.or(props.binary);
        let mut target = AudioCaptureTarget::new(
            app.unwrap_or(&format!("Sink Input #{index}")),
            AudioTargetKind::Application,
            AudioBackendKind::Pulse,
            format!("pulse:sink-input:{index}"),
        );
        target.app_name = app.map(String::from);
        target.pid = props.pid;
        Some(target)
    })
}

pub fn parse_pactl_short_sources(output: &str) -> Vec<AudioCaptureTarget> {
    output
        .lines()
        .filter_map(|line| {
            let mut fields = line.split('\t');
            number(fields.next()?)?;
            let name = fields.next()?;
            if !valid_audio_device_name(name) {
                return None;
            }
            let kind = if name.ends_with(".monitor") {
                AudioTargetKind::SystemAudio
            } else {
                AudioTargetKind::Microphone
            };
            Some(AudioCaptureTarget::new(
                name,
                kind,
                AudioBackendKind::Pulse,
                format!("pulse:{name}"),
            ))
        })
        .collect()
}

fn node_id(header: &str) -> Option<u32> {
    let (id, ty) = header.split_once(',')?;
    if ty.trim().split('/').next()? != "type PipeWire:Interface:Node" {
        return None;
    }
    number(id)
}

// PipeWire global IDs and Pulse source indices are distinct namespaces.
// Resolve only a current audio source, never a sink or a playback stream.
pub fn pipewire_source_name(id: u32) -> Option<String> {
    let output = probe("pw-cli", &["ls", "Node"], false)?;
    source_name_for_node(&output, id)
}

fn source_name_for_node(output: &str, id: u32) -> Option<String> {
    parse_blocks(output, "id ", |header, props| {
        if node_id(header)? != id || props.class? != "Audio/Source" {
            return None;
        }
        props
            .node
            .filter(|name| valid_audio_device_name(name))
            .map(String::from)
    })
    .into_iter()
    .next()
}

pub fn parse_pw_cli_nodes(output: &str) -> Vec<AudioCaptureTarget> {
    parse_blocks(output, "id ", |header, props| {
        let id = node_id(header)?;
        let description = props.description.or(props.node);
        let app = props.app.or(props.binary);
        let (kind, name) = match props.class? {
            "Stream/Output/Audio" => (AudioTargetKind::Application, app.or(description)),
            "Audio/Source" => (AudioTargetKind::Microphone, description.or(app)),
            _ => return None,
        };
        let mut target = AudioCaptureTarget::new(
            name.unwrap_or(&format!("PipeWire #{id}")),
            kind,
            AudioBackendKind::PipeWire,
            format!("pipewire:{id}"),
        );
        target.app_name = app.map(String::from);
        target.pid = props.pid;
        Some(target)
    })
}

pub fn parse_ffmpeg_dshow_audio_devices(stderr: &str) -> Vec<AudioCaptureTarget> {
    let mut legacy_audio = false;
    stderr
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            let line = if line.starts_with("[dshow @") {
                line.split_once(']')?.1.trim()
            } else {
                line
            };
            if line.starts_with("DirectShow ") {
                legacy_audio = line.starts_with("DirectShow audio devices");
                return None;
            }
            let (name, suffix) = line.strip_prefix('"')?.rsplit_once('"')?;
            if !valid_audio_device_name(name)
                || name.contains(':')
                || !(suffix.trim() == "(audio)" || (legacy_audio && suffix.trim().is_empty()))
            {
                return None;
            }
            let lower = name.to_ascii_lowercase();
            let kind = if ["stereo mix", "cable output", "loopback"]
                .iter()
                .any(|s| lower.contains(s))
            {
                AudioTargetKind::SystemAudio
            } else {
                AudioTargetKind::Microphone
            };
            Some(AudioCaptureTarget::new(
                name,
                kind,
                AudioBackendKind::Dshow,
                format!("dshow:audio={name}"),
            ))
        })
        .collect()
}

pub fn discover_audio_targets() -> Vec<AudioCaptureTarget> {
    discover_with(std::env::consts::OS, probe)
}

fn discover_with(
    os: &str,
    probe: impl Fn(&str, &[&str], bool) -> Option<String>,
) -> Vec<AudioCaptureTarget> {
    let mut targets = Vec::new();
    if os == "linux" {
        if let Some(output) = probe("pactl", &["list", "sink-inputs"], false) {
            targets.extend(parse_pactl_sink_inputs(&output));
        }
        if let Some(output) = probe("pactl", &["list", "short", "sources"], false) {
            targets.extend(parse_pactl_short_sources(&output));
        }
        if let Some(output) = probe("pw-cli", &["ls", "Node"], false) {
            targets.extend(parse_pw_cli_nodes(&output));
        }
    } else if os == "windows" {
        if let Some(output) = probe(
            "ffmpeg",
            &[
                "-hide_banner",
                "-list_devices",
                "true",
                "-f",
                "dshow",
                "-i",
                "dummy",
            ],
            true,
        ) {
            targets.extend(parse_ffmpeg_dshow_audio_devices(&output));
        }
    }
    let mut seen = HashSet::new();
    targets.retain(|t| seen.insert(t.device_spec.clone()));
    targets
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pulse_streams_keep_unicode_and_reset_properties_between_blocks() {
        let targets = parse_pactl_sink_inputs(
            r#"
Sink Input #21
    Properties:
        application.process.binary = "player"
        application.name = "音楽プレーヤー 🎧"
        application.process.id = "420"
Sink Input #+9
    application.name = "invalid"
Sink Input #22
    application.process.binary = "browser"
    application.process.id = "4294967296"
Sink Input #23
    application.name = ""
"#,
        );
        assert_eq!(targets.len(), 3);
        assert_eq!(targets[0].kind, AudioTargetKind::Application);
        assert_eq!(targets[0].backend, AudioBackendKind::Pulse);
        assert_eq!(targets[0].device_spec, "pulse:sink-input:21");
        assert_eq!(targets[0].name, "音楽プレーヤー 🎧");
        assert_eq!(targets[0].app_name.as_deref(), Some("音楽プレーヤー 🎧"));
        assert_eq!(targets[0].pid, Some(420));
        assert_eq!(targets[1].name, "browser");
        assert_eq!(targets[1].pid, None);
        assert_eq!(targets[2].name, "Sink Input #23");
        assert_eq!(targets[2].app_name, None);
    }

    #[test]
    fn pulse_short_sources_require_a_valid_index_and_name() {
        let targets = parse_pactl_short_sources(
            "1\talsa_output.usb.monitor\tPipeWire\tRUNNING\r\n2\talsa_input.usb\tPulseAudio\n3\t\n4\t-args\n5\tbad\0name\nbad\tname\n6",
        );
        assert_eq!(targets.len(), 2);
        assert_eq!(targets[0].device_spec, "pulse:alsa_output.usb.monitor");
        assert_eq!(targets[0].kind, AudioTargetKind::SystemAudio);
        assert_eq!(targets[1].backend, AudioBackendKind::Pulse);
        assert_eq!(targets[1].kind, AudioTargetKind::Microphone);
        assert_eq!(targets[1].name, "alsa_input.usb");
    }

    #[test]
    fn pipewire_selects_output_streams_and_microphones_only() {
        let output = r#"
    id 41, type PipeWire:Interface:Node/3
        application.process.id = "123"
        node.name = "player"
        media.class = "Stream/Output/Audio"
        application.name = "ラジオ"
    id 42, type PipeWire:Interface:Node
        node.name = "usb.1"
        node.description = "Desk Mic"
        media.class = "Audio/Source"
    id 43, type PipeWire:Interface:Node/3
        media.class = "Video/Source"
    id 44, type PipeWire:Interface:Port/3
        media.class = "Audio/Source"
    id 45, type PipeWire:Interface:Node/3
        media.class = "Audio/Sink"
    id -1, type PipeWire:Interface:Node/3
        media.class = "Audio/Source"
    id 46, type PipeWire:Interface:Node/3
        media.class = "Audio/Source"
        node.name = "usb.2"
"#;
        assert_eq!(source_name_for_node(output, 42).as_deref(), Some("usb.1"));
        assert_eq!(source_name_for_node(output, 41), None);
        assert_eq!(source_name_for_node(output, 99), None);
        let targets = parse_pw_cli_nodes(output);
        assert_eq!(targets.len(), 3);
        assert_eq!(targets[0].kind, AudioTargetKind::Application);
        assert_eq!(targets[0].device_spec, "pipewire:41");
        assert_eq!(targets[0].backend, AudioBackendKind::PipeWire);
        assert_eq!(targets[0].app_name.as_deref(), Some("ラジオ"));
        assert_eq!(targets[0].pid, Some(123));
        assert_eq!(targets[1].kind, AudioTargetKind::Microphone);
        assert_eq!(targets[1].name, "Desk Mic");
        assert_eq!(targets[1].pid, None);
        assert_eq!(targets[2].name, "usb.2");
    }

    #[test]
    fn dshow_modern_ignores_video_and_alternative_names() {
        let targets = parse_ffmpeg_dshow_audio_devices(
            r#"
[dshow @ abc] "Camera" (video)
[dshow @ abc] "マイク (USB)" (audio)
[dshow @ abc]   Alternative name "@device_cm_123"
[dshow @ abc] "Stereo Mix (Realtek)" (audio)
[dshow @ abc] "-invalid" (audio)
[dshow @ abc] "" (audio)
"#,
        );
        assert_eq!(targets.len(), 2);
        assert_eq!(targets[0].backend, AudioBackendKind::Dshow);
        assert_eq!(targets[0].kind, AudioTargetKind::Microphone);
        assert_eq!(targets[0].device_spec, "dshow:audio=マイク (USB)");
        assert_eq!(targets[1].kind, AudioTargetKind::SystemAudio);
    }

    #[test]
    fn dshow_legacy_tracks_sections_and_loopbacks() {
        let targets = parse_ffmpeg_dshow_audio_devices(
            r#"
[dshow @ 1] DirectShow video devices (some may be both video and audio devices)
[dshow @ 1]   "Webcam"
[dshow @ 1] DirectShow audio devices
[dshow @ 1]   "cable OUTPUT"
[dshow @ 1]   Alternative name "@device_cm_123"
[dshow @ 1]   "USB LOOPback"
[dshow @ 1] DirectShow video devices
[dshow @ 1]   "Camera"
"#,
        );
        assert_eq!(targets.len(), 2);
        assert!(targets
            .iter()
            .all(|t| t.kind == AudioTargetKind::SystemAudio));
        assert_eq!(targets[1].device_spec, "dshow:audio=USB LOOPback");
    }

    #[test]
    fn discovery_selects_platform_probes_and_keeps_the_first_spec() {
        let targets = discover_with("linux", |program, args, stderr| {
            assert!(!stderr);
            match (program, args) {
                ("pactl", ["list", "short", "sources"]) => Some("1\tmic\n2\tmic".into()),
                ("pactl", ["list", "sink-inputs"]) => Some("Sink Input #1".into()),
                ("pw-cli", ["ls", "Node"]) => None,
                _ => panic!("unexpected probe"),
            }
        });
        assert_eq!(targets.len(), 2);
        assert_eq!(targets[0].device_spec, "pulse:sink-input:1");
        assert_eq!(targets[1].device_spec, "pulse:mic");

        let targets = discover_with("windows", |program, args, stderr| {
            assert_eq!(program, "ffmpeg");
            assert_eq!(
                args,
                [
                    "-hide_banner",
                    "-list_devices",
                    "true",
                    "-f",
                    "dshow",
                    "-i",
                    "dummy"
                ]
            );
            assert!(stderr);
            Some("[dshow @ 1] \"Mic\" (audio)\n[dshow @ 1] \"Mic\" (audio)".into())
        });
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].device_spec, "dshow:audio=Mic");
        assert!(discover_with("linux", |_, _, _| None).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn probe_reads_failed_command_stderr_and_terminates_stalled_commands() {
        assert_eq!(
            probe("sh", &["-c", "printf mic >&2; exit 1"], true).as_deref(),
            Some("mic")
        );
        let start = std::time::Instant::now();
        assert!(probe("sleep", &["10"], false).is_none());
        assert!(start.elapsed() < std::time::Duration::from_secs(5));
    }

    #[test]
    fn missing_probe_is_nonfatal() {
        assert!(probe("flat-stream-nonexistent-probe", &[], false).is_none());
    }
}
