#![forbid(unsafe_code)]

use flat_audio::{
    AudioPluginEditorMode as Mode, AudioPluginEditorState as Editor, AudioPluginHostOptions,
    AudioPluginParamDescriptor as Descriptor, AudioPluginParamSnapshot, AudioPluginSlotState,
};
use flat_core::{
    AudioPluginFormat, AudioPluginSlot, AudioSourceConfig, AudioSourceKind, BusRouting, DspPreset,
};
use flat_studio::engine::StudioEngine;
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::mpsc::{self, Receiver},
    thread,
    time::{Duration, Instant},
};

const WAIT: Duration = Duration::from_secs(5);
const GAIN_MINUS_12: &str = "RlMzR8AoAAAAAAAA";
const GAIN_ZERO: &str = "RlMzRwAAAAAAAAAA";
const GAIN_SIX: &str = "RlMzR0AYAAAAAAAA";
const MIX_QUARTER: &str = "RlMzTT/QAAAAAAAA";
const LEGACY: &str = "Zg==";
const FLOATING: Editor = Editor::Floating {
    width: 640,
    height: 480,
};
const EMBEDDED: Editor = Editor::Embedded {
    width: 480,
    height: 320,
};
const MISSING: &str = "Audio plugin slot not found";
const UNAVAILABLE: &str = "Audio plugin host unavailable";
const INVALID: &str = "Invalid audio plugin parameter";
const UNSUPPORTED: &str = "Audio plugin editor unsupported";
const FAILED: &str = "Audio plugin control failed";
const HOSTILE: &str = "/home/fixture-private/VST3/Secret.vst3 0xBADFACE RlMzR8AoAAAAAAAA";

fn host_binary() -> PathBuf {
    static HOST: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

    let executable = if let Some(path) = std::env::var_os("FLAT_STREAM_S7_VST_HOST") {
        PathBuf::from(path)
    } else {
        HOST.get_or_init(|| {
            // Always ask Cargo: it rebuilds stale hosts and reports the real output path.
            let test_binary = std::env::current_exe().expect("locate the test executable");
            let profile = test_binary
                .ancestors()
                .nth(2)
                .and_then(|dir| dir.file_name())
                .and_then(|name| name.to_str());
            let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
            let mut command = std::process::Command::new(cargo);
            command
                .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap())
                .args([
                    "build",
                    "--locked",
                    "-p",
                    "flat-audio",
                    "--bin",
                    "flat_vst_host",
                    "--message-format=json-render-diagnostics",
                ]);
            match profile {
                Some("debug") => {}
                Some("release") => {
                    command.arg("--release");
                }
                Some(other) => {
                    command.args(["--profile", other]);
                }
                None => panic!("unsupported Cargo profile directory: {test_binary:?}"),
            }
            let output = command.output().expect("run Cargo to build flat_vst_host");
            assert!(
                output.status.success(),
                "building flat_vst_host failed: {}\n{}",
                output.status,
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8_lossy(&output.stdout)
                .lines()
                .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
                .filter(|message| {
                    message["reason"] == "compiler-artifact"
                        && message["target"]["name"] == "flat_vst_host"
                })
                .find_map(|message| message["executable"].as_str().map(PathBuf::from))
                .expect("Cargo reported no flat_vst_host executable")
        })
        .clone()
    };
    assert!(
        executable.is_absolute() && executable.is_file(),
        "{executable:?}"
    );
    executable
}

fn fixture_engine(root: &Path, executable: PathBuf) -> StudioEngine {
    let engine = StudioEngine::new_with_audio_plugin_host_options(AudioPluginHostOptions {
        executable: Some(executable),
        temp_root: root.to_owned(),
        block_timeout: Duration::from_millis(100),
        initial_backoff: Duration::from_millis(400),
        max_backoff: Duration::from_millis(400),
        ..AudioPluginHostOptions::default()
    })
    .unwrap();
    for source in engine.get_project().audio_sources {
        engine.remove_audio_source(&source.id).unwrap();
    }
    engine
}

fn until<T>(mut check: impl FnMut() -> Option<T>) -> T {
    let start = Instant::now();
    loop {
        if let Some(value) = check() {
            return value;
        }
        assert!(start.elapsed() < WAIT, "studio transition did not complete");
        thread::sleep(Duration::from_millis(3));
    }
}

fn slot(id: &str, plugin_id: &str, state_b64: Option<&str>) -> AudioPluginSlot {
    AudioPluginSlot {
        id: id.into(),
        plugin_id: plugin_id.into(),
        name: id.into(),
        format: AudioPluginFormat::Vst3,
        enabled: true,
        bypass_on_error: true,
        state_b64: state_b64.map(str::to_owned),
    }
}

fn tone(id: &str, plugin_chain: Vec<AudioPluginSlot>) -> AudioSourceConfig {
    AudioSourceConfig {
        kind: AudioSourceKind::Virtual,
        dsp_preset: DspPreset::Off,
        limiter_enabled: false,
        buses: BusRouting::all(),
        record_tracks: 0b11,
        plugin_chain,
        ..AudioSourceConfig::new(id, id)
    }
}

fn gain(value: f64) -> Descriptor {
    Descriptor {
        id: "gain_db".into(),
        name: "Gain".into(),
        min: -24.0,
        max: 24.0,
        default_value: 0.0,
        value,
        unit: "dB".into(),
    }
}

fn mix(value: f64) -> Descriptor {
    Descriptor {
        id: "mix".into(),
        name: "Mix".into(),
        min: 0.0,
        max: 1.0,
        default_value: 1.0,
        value,
        unit: String::new(),
    }
}

fn snapshot(value: f64, state_b64: &str) -> AudioPluginParamSnapshot {
    AudioPluginParamSnapshot {
        param: gain(value),
        state_b64: state_b64.into(),
    }
}

fn params(engine: &StudioEngine, source: &str, id: &str) -> Vec<Descriptor> {
    until(|| match engine.get_audio_plugin_params(source, id) {
        Ok(params) => Some(params),
        Err(error) if error == UNAVAILABLE => None,
        Err(error) => panic!("{error}"),
    })
}

fn state(engine: &StudioEngine, source: &str, id: &str) -> Editor {
    engine.get_audio_plugin_editor_state(source, id).unwrap()
}

fn source(engine: &StudioEngine, id: &str) -> AudioSourceConfig {
    engine
        .get_audio_state()
        .into_iter()
        .find(|source| source.id == id)
        .unwrap()
}

fn project_json(engine: &StudioEngine) -> Value {
    serde_json::from_str(&engine.export_project_json().unwrap()).unwrap()
}

fn json_source<'a>(project: &'a Value, id: &str) -> &'a Value {
    project["audio_sources"]
        .as_array()
        .unwrap()
        .iter()
        .find(|source| source["id"] == id)
        .unwrap()
}

fn assert_source(engine: &StudioEngine, expected: &AudioSourceConfig) {
    let project = engine.get_project();
    let saved = project
        .audio_sources
        .iter()
        .find(|entry| entry.id == expected.id)
        .unwrap();
    assert_eq!(json!(saved), json!(expected));
    assert_eq!(json!(source(engine, &expected.id)), json!(expected));
    assert_eq!(
        json_source(&project_json(engine), &expected.id),
        &json!(expected)
    );
}

fn assert_sparse(project: &Value) {
    let allowed = [
        "id",
        "plugin_id",
        "name",
        "format",
        "enabled",
        "bypass_on_error",
        "state_b64",
    ];
    for source in project["audio_sources"].as_array().unwrap() {
        if let Some(chain) = source.get("plugin_chain") {
            for slot in chain.as_array().unwrap() {
                assert!(
                    slot.as_object()
                        .unwrap()
                        .keys()
                        .all(|key| allowed.contains(&key.as_str())),
                    "{slot}"
                );
            }
        }
    }
    for key in [
        "editor",
        "editor_state",
        "editor_mode",
        "geometry",
        "params",
        "param_descriptors",
        "draft",
        "busy",
        "handle",
        "hwnd",
        "ns_view",
    ] {
        assert!(!has_key(project, key), "runtime key {key}: {project}");
    }
}

fn has_key(value: &Value, key: &str) -> bool {
    match value {
        Value::Object(fields) => {
            fields.contains_key(key) || fields.values().any(|value| has_key(value, key))
        }
        Value::Array(items) => items.iter().any(|value| has_key(value, key)),
        _ => false,
    }
}

fn active_meter(engine: &StudioEngine, source: &str, slot: &str) {
    until(|| {
        let levels = engine.poll_audio_meters().unwrap();
        let level = &levels.sources[source];
        assert!(level.peak_db.is_finite());
        engine
            .get_audio_plugin_status()
            .slots
            .iter()
            .any(|row| {
                row.source_id == source
                    && row.slot_id == slot
                    && row.state == AudioPluginSlotState::Active
                    && level.rms_db.is_finite()
                    && level.rms_db > -60.0
            })
            .then_some(())
    });
}

#[test]
fn studio_set_param_persists_target_slot_without_respawning_editor() {
    let root = tempfile::tempdir().unwrap();
    let engine = fixture_engine(root.path(), host_binary());
    engine
        .add_audio_source(tone(
            "target",
            vec![
                slot("shared", "mock.gain", None),
                slot("legacy", "mock.stateful", Some(LEGACY)),
            ],
        ))
        .unwrap();
    engine
        .add_audio_source(tone(
            "sibling",
            vec![slot("shared", "mock.gain", Some(GAIN_MINUS_12))],
        ))
        .unwrap();
    let mut expected = source(&engine, "target");
    let sibling = source(&engine, "sibling");
    assert_eq!(params(&engine, "target", "shared"), vec![gain(0.0)]);
    assert_eq!(params(&engine, "sibling", "shared"), vec![gain(-12.0)]);
    assert_eq!(
        engine.open_audio_plugin_editor("target", "shared", Mode::Embedded),
        Ok(EMBEDDED)
    );
    assert_eq!(
        engine.set_audio_plugin_param("target", "shared", "gain_db", 6.0),
        Ok(snapshot(6.0, GAIN_SIX))
    );
    expected.plugin_chain[0].state_b64 = Some(GAIN_SIX.into());
    assert_source(&engine, &expected);
    assert_source(&engine, &sibling);
    assert_eq!(state(&engine, "target", "shared"), EMBEDDED);
    assert_eq!(state(&engine, "sibling", "shared"), Editor::Closed);

    expected.gain_db = -5.0;
    assert_eq!(
        json!(engine.update_audio_source(expected.clone()).unwrap()),
        json!(expected)
    );
    assert_eq!(state(&engine, "target", "shared"), EMBEDDED);
    assert_eq!(params(&engine, "target", "shared"), vec![gain(6.0)]);
    assert_source(&engine, &expected);
    assert_source(&engine, &sibling);
}

#[test]
fn studio_restart_and_project_reload_restore_params_with_closed_editors() {
    let first = tempfile::tempdir().unwrap();
    let second = tempfile::tempdir().unwrap();
    let engine = fixture_engine(first.path(), host_binary());
    engine
        .add_audio_source(tone("gain", vec![slot("fx", "mock.gain", None)]))
        .unwrap();
    engine
        .add_audio_source(tone(
            "mix",
            vec![
                slot("fx", "mock.stateful", None),
                slot("dry-state", "mock.invert", None),
            ],
        ))
        .unwrap();
    engine.add_audio_source(tone("empty", vec![])).unwrap();
    assert_eq!(params(&engine, "gain", "fx"), vec![gain(0.0)]);
    assert_eq!(params(&engine, "mix", "fx"), vec![mix(1.0)]);
    assert_eq!(
        engine.set_audio_plugin_param("gain", "fx", "gain_db", -12.0),
        Ok(snapshot(-12.0, GAIN_MINUS_12))
    );
    assert_eq!(
        engine.set_audio_plugin_param("mix", "fx", "mix", 0.25),
        Ok(AudioPluginParamSnapshot {
            param: mix(0.25),
            state_b64: MIX_QUARTER.into(),
        })
    );
    assert_eq!(
        engine.open_audio_plugin_editor("gain", "fx", Mode::Floating),
        Ok(FLOATING)
    );
    assert_eq!(
        engine.open_audio_plugin_editor("mix", "fx", Mode::Embedded),
        Ok(EMBEDDED)
    );
    active_meter(&engine, "gain", "fx");
    active_meter(&engine, "mix", "fx");
    engine.restart_audio_plugin_host("gain", "fx").unwrap();
    assert_eq!(params(&engine, "gain", "fx"), vec![gain(-12.0)]);
    assert_eq!(state(&engine, "gain", "fx"), Editor::Closed);
    assert_eq!(state(&engine, "mix", "fx"), EMBEDDED);
    assert_eq!(params(&engine, "mix", "fx"), vec![mix(0.25)]);

    let export = engine.export_project_json().unwrap();
    let saved: Value = serde_json::from_str(&export).unwrap();
    assert_sparse(&saved);
    assert_eq!(
        json_source(&saved, "gain")["plugin_chain"][0]["state_b64"],
        GAIN_MINUS_12
    );
    assert_eq!(
        json_source(&saved, "mix")["plugin_chain"][0]["state_b64"],
        MIX_QUARTER
    );
    assert!(json_source(&saved, "mix")["plugin_chain"][1]
        .get("state_b64")
        .is_none());
    assert!(json_source(&saved, "empty").get("plugin_chain").is_none());
    let reloaded = fixture_engine(second.path(), host_binary());
    reloaded.import_project_json(&export).unwrap();
    for (source, expected) in [("gain", gain(-12.0)), ("mix", mix(0.25))] {
        assert_eq!(params(&reloaded, source, "fx"), vec![expected]);
        assert_eq!(state(&reloaded, source, "fx"), Editor::Closed);
        assert_eq!(
            json_source(&project_json(&reloaded), source),
            json_source(&saved, source)
        );
    }
    assert_sparse(&project_json(&reloaded));
}

#[test]
fn studio_controls_return_fixed_errors_for_invalid_unavailable_and_unsupported_slots() {
    let root = tempfile::tempdir().unwrap();
    let engine = fixture_engine(root.path(), host_binary());
    let mut disabled = slot("disabled", "mock.gain", Some(GAIN_ZERO));
    disabled.enabled = false;
    engine
        .add_audio_source(tone(
            "one",
            vec![
                slot("gain", "mock.gain", Some(GAIN_MINUS_12)),
                disabled,
                slot("scanned", "vst3-0123456789abcdef", Some(LEGACY)),
                slot("invert", "mock.invert", None),
            ],
        ))
        .unwrap();
    assert_eq!(params(&engine, "one", "gain"), vec![gain(-12.0)]);
    assert_eq!(params(&engine, "one", "invert"), vec![]);
    let before = source(&engine, "one");
    for (source_id, slot_id) in [("absent", "gain"), ("one", HOSTILE)] {
        assert_eq!(
            engine.get_audio_plugin_editor_state(source_id, slot_id),
            Err(MISSING.into())
        );
        assert_eq!(
            engine.get_audio_plugin_params(source_id, slot_id),
            Err(MISSING.into())
        );
        assert_eq!(
            engine.set_audio_plugin_param(source_id, slot_id, "gain_db", 6.0),
            Err(MISSING.into())
        );
        assert_eq!(
            engine.open_audio_plugin_editor(source_id, slot_id, Mode::Embedded),
            Err(MISSING.into())
        );
        assert_eq!(
            engine.close_audio_plugin_editor(source_id, slot_id),
            Err(MISSING.into())
        );
    }
    for slot_id in ["disabled", "scanned"] {
        assert_eq!(state(&engine, "one", slot_id), Editor::Unavailable);
        assert_eq!(
            engine.get_audio_plugin_params("one", slot_id),
            Err(UNAVAILABLE.into())
        );
        assert_eq!(
            engine.set_audio_plugin_param("one", slot_id, "gain_db", 6.0),
            Err(UNAVAILABLE.into())
        );
        assert_eq!(
            engine.open_audio_plugin_editor("one", slot_id, Mode::Floating),
            Err(UNAVAILABLE.into())
        );
        assert_eq!(
            engine.close_audio_plugin_editor("one", slot_id),
            Err(UNAVAILABLE.into())
        );
    }
    assert_eq!(state(&engine, "one", "invert"), Editor::Unsupported);
    assert_eq!(
        engine.open_audio_plugin_editor("one", "invert", Mode::Floating),
        Err(UNSUPPORTED.into())
    );
    assert_eq!(
        engine.close_audio_plugin_editor("one", "invert"),
        Err(UNSUPPORTED.into())
    );
    for (id, value) in [
        ("gain_db", f64::NAN),
        ("gain_db", f64::INFINITY),
        ("gain_db", 24.01),
        ("unknown", 0.0),
        (HOSTILE, 0.0),
    ] {
        assert_eq!(
            engine.set_audio_plugin_param("one", "gain", id, value),
            Err(INVALID.into())
        );
        assert_eq!(params(&engine, "one", "gain"), vec![gain(-12.0)]);
        assert_source(&engine, &before);
    }
    assert_source(&engine, &before);

    let script = Script::new("hostile");
    let hostile_engine = script.engine();
    hostile_engine
        .add_audio_source(tone(
            "target",
            vec![slot("fx", "mock.gain", Some(GAIN_MINUS_12))],
        ))
        .unwrap();
    assert_eq!(params(&hostile_engine, "target", "fx"), vec![gain(-12.0)]);
    let before = source(&hostile_engine, "target");
    let error = hostile_engine
        .set_audio_plugin_param("target", "fx", "gain_db", 6.0)
        .unwrap_err();
    assert_eq!(error, FAILED);
    for private in HOSTILE.split_whitespace() {
        assert!(!error.contains(private));
    }
    assert_source(&hostile_engine, &before);
}

const PEER: &str = r####"
#![forbid(unsafe_code)]

use std::{
    fs::{self, File, OpenOptions},
    io::{self, BufRead, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

const MINUS_12: &str = "RlMzR8AoAAAAAAAA";
const ZERO: &str = "RlMzRwAAAAAAAAAA";
const SIX: &str = "RlMzR0AYAAAAAAAA";
const OK: &str = r#"{"ok":true}"#;

fn field<'a>(line: &'a str, key: &str) -> &'a str {
    line.split_once(&format!("\"{key}\":")).unwrap().1.trim_start()
}

fn number<'a>(line: &'a str, key: &str) -> &'a str {
    field(line, key).split([',', '}']).next().unwrap().trim()
}

fn string(line: &str, key: &str) -> String {
    let mut value = String::new();
    let mut escaped = false;
    for ch in field(line, key).strip_prefix('"').unwrap().chars() {
        if escaped {
            assert!(matches!(ch, '"' | '\\' | '/'));
            value.push(ch);
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == '"' {
            return value;
        } else {
            value.push(ch);
        }
    }
    panic!("unterminated fixture input");
}

fn log(home: &Path, event: &str) {
    let mut file = OpenOptions::new().create(true).append(true).open(home.join("events")).unwrap();
    file.write_all(format!("{} {event}\n", std::process::id()).as_bytes()).unwrap();
}

fn gate(home: &Path) {
    let start = Instant::now();
    while !home.join("release").exists() {
        assert!(start.elapsed() < Duration::from_secs(5), "missing release marker");
        thread::sleep(Duration::from_millis(2));
    }
}

fn main() {
    assert_eq!(std::env::args().nth(1).as_deref(), Some("--stdio"));
    let exe = std::env::current_exe().unwrap();
    let home = exe.parent().unwrap();
    let scenario = fs::read_to_string(home.join("scenario")).unwrap();
    let mut plugin = String::new();
    let mut saved = String::new();
    let mut gain = 0.0_f64;
    let mut editor = r#"{"state":"closed"}"#;
    let mut ring = None;
    for line in io::stdin().lock().lines() {
        let line = line.unwrap();
        let id = number(&line, "id");
        let method = string(&line, "method");
        let result = match method.as_str() {
            "Hello" => r#"{"protocol_version":1}"#.into(),
            "LoadPlugin" => {
                plugin = string(&line, "plugin_id");
                let path = PathBuf::from(string(&line, "shm_path"));
                ring = Some(OpenOptions::new().read(true).write(true).open(path).unwrap());
                log(home, &format!("load {plugin}"));
                OK.into()
            }
            "SetState" => {
                saved = string(&line, "state_b64");
                gain = match saved.as_str() {
                    MINUS_12 => -12.0,
                    SIX => 6.0,
                    "" | ZERO | "Zg==" => 0.0,
                    _ => panic!("unexpected fixture restore"),
                };
                log(home, &format!("restore {plugin} {saved}"));
                OK.into()
            }
            "GetState" => {
                log(home, &format!("capture {plugin} {saved}"));
                if plugin == "mock.gain" && matches!(scenario.as_str(), "malformed" | "late" | "concurrent" | "stale-project")
                    && OpenOptions::new().write(true).create_new(true).open(home.join("entered")).is_ok()
                {
                    if scenario == "malformed" {
                        println!(r#"{{"jsonrpc":"2.0","id":{id},"result":{{"state_b64":false}}}}"#);
                        io::stdout().flush().unwrap();
                        continue;
                    }
                    gate(home);
                }
                format!(r#"{{"state_b64":"{saved}"}}"#)
            }
            "SetParam" => {
                assert_eq!(plugin, "mock.gain");
                assert_eq!(string(&line, "param_id"), "gain_db");
                gain = number(&line, "value").parse().unwrap();
                log(home, &format!("set {plugin} {gain}"));
                if scenario == "hostile" {
                    println!(r#"{{"jsonrpc":"2.0","id":{id},"error":{{"code":-32602,"message":"/home/fixture-private/VST3/Secret.vst3 0xBADFACE RlMzR8AoAAAAAAAA"}}}}"#);
                    io::stdout().flush().unwrap();
                    continue;
                }
                saved = match gain {
                    -12.0 => MINUS_12,
                    0.0 => ZERO,
                    6.0 => SIX,
                    _ => panic!("unexpected fixture gain"),
                }.into();
                OK.into()
            }
            "ListParams" if plugin == "mock.gain" => {
                log(home, &format!("list {plugin} {gain}"));
                format!(r#"{{"params":[{{"id":"gain_db","name":"Gain","min":-24,"max":24,"default_value":0,"value":{gain},"unit":"dB"}}]}}"#)
            }
            "ListParams" => r#"{"params":[]}"#.into(),
            "GetEditorState" if plugin == "mock.invert" => r#"{"editor":{"state":"unsupported"}}"#.into(),
            "GetEditorState" => format!(r#"{{"editor":{editor}}}"#),
            "OpenEditor" => {
                editor = match string(&line, "mode").as_str() {
                    "floating" => r#"{"state":"floating","width":640,"height":480}"#,
                    "embedded" => r#"{"state":"embedded","width":480,"height":320}"#,
                    _ => panic!("unexpected editor mode"),
                };
                log(home, &format!("open {plugin} {editor}"));
                if scenario == "stale-editor"
                    && OpenOptions::new().write(true).create_new(true).open(home.join("entered")).is_ok()
                {
                    gate(home);
                }
                format!(r#"{{"editor":{editor}}}"#)
            }
            "CloseEditor" => {
                editor = r#"{"state":"closed"}"#;
                format!(r#"{{"editor":{editor}}}"#)
            }
            "ProcessBlock" => {
                let seq = number(&line, "seq");
                let frames = number(&line, "frames");
                process(ring.as_mut().unwrap(), frames.parse().unwrap(), &plugin, gain);
                log(home, &format!("pcm {plugin}"));
                format!(r#"{{"seq":{seq},"frames":{frames}}}"#)
            }
            "UnloadPlugin" | "Ping" | "Shutdown" => OK.into(),
            _ => panic!("unexpected fixture method {method}"),
        };
        println!(r#"{{"jsonrpc":"2.0","id":{id},"result":{result}}}"#);
        io::stdout().flush().unwrap();
        if method == "Shutdown" {
            break;
        }
    }
}

fn process(ring: &mut File, frames: usize, plugin: &str, gain: f64) {
    let mut header = [0; 48];
    ring.seek(SeekFrom::Start(0)).unwrap();
    ring.read_exact(&mut header).unwrap();
    let channels = usize::from(u16::from_le_bytes(header[12..14].try_into().unwrap()));
    let input = u64::from_le_bytes(header[32..40].try_into().unwrap());
    let output = u64::from_le_bytes(header[40..48].try_into().unwrap());
    let mut pcm = vec![0; frames * channels * 4];
    ring.seek(SeekFrom::Start(input)).unwrap();
    ring.read_exact(&mut pcm).unwrap();
    for word in pcm.chunks_exact_mut(4) {
        let value = f32::from_le_bytes((&*word).try_into().unwrap());
        let scalar = match plugin {
            "mock.invert" => -1.0,
            "mock.gain" => 10.0_f32.powf(gain as f32 / 20.0),
            _ => 1.0,
        };
        word.copy_from_slice(&(value * scalar).to_le_bytes());
    }
    ring.seek(SeekFrom::Start(output)).unwrap();
    ring.write_all(&pcm).unwrap();
    header[20..24].copy_from_slice(&2_u32.to_le_bytes());
    ring.seek(SeekFrom::Start(0)).unwrap();
    ring.write_all(&header).unwrap();
    ring.flush().unwrap();
}
"####;

struct Script {
    root: tempfile::TempDir,
    executable: PathBuf,
}

impl Script {
    fn new(scenario: &str) -> Self {
        let root = tempfile::tempdir().unwrap();
        let src = root.path().join("control_peer.rs");
        let executable = root
            .path()
            .join(format!("control_peer{}", std::env::consts::EXE_SUFFIX));
        fs::write(&src, PEER).unwrap();
        fs::write(root.path().join("scenario"), scenario).unwrap();
        let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
        let status = Command::new(rustc)
            .arg("--edition=2021")
            .arg(src)
            .arg("-o")
            .arg(&executable)
            .status()
            .unwrap();
        assert!(status.success(), "could not build control peer");
        Self { root, executable }
    }

    fn engine(&self) -> StudioEngine {
        fixture_engine(self.root.path(), self.executable.clone())
    }

    fn entered(&self) {
        until(|| self.root.path().join("entered").exists().then_some(()));
    }

    fn release(&self) {
        fs::write(self.root.path().join("release"), b"").unwrap();
    }

    fn processes(&self, event: &str) -> Vec<String> {
        fs::read_to_string(self.root.path().join("events"))
            .unwrap_or_default()
            .lines()
            .filter_map(|line| {
                let (pid, observed) = line.split_once(' ')?;
                (event == observed).then(|| pid.to_owned())
            })
            .collect()
    }
}

fn send<'scope, T: Send + 'scope>(
    scope: &'scope thread::Scope<'scope, '_>,
    work: impl FnOnce() -> T + Send + 'scope,
) -> Receiver<T> {
    let (tx, rx) = mpsc::channel();
    // Worker lifetime is bounded by the test-owned peer and its own watchdog.
    scope.spawn(move || {
        tx.send(work()).ok();
    });
    rx
}

fn receive<T>(rx: Receiver<T>) -> T {
    rx.recv_timeout(WAIT).expect("worker did not complete")
}

#[test]
fn studio_failed_state_capture_keeps_saved_bytes_and_recovers() {
    for scenario in ["malformed", "late"] {
        let script = Script::new(scenario);
        let engine = script.engine();
        engine
            .add_audio_source(tone(
                "target",
                vec![slot("fx", "mock.gain", Some(GAIN_MINUS_12))],
            ))
            .unwrap();
        engine
            .add_audio_source(tone("sibling", vec![slot("fx", "mock.invert", None)]))
            .unwrap();
        assert_eq!(params(&engine, "target", "fx"), vec![gain(-12.0)]);
        assert_eq!(
            engine.open_audio_plugin_editor("target", "fx", Mode::Embedded),
            Ok(EMBEDDED)
        );
        let before = source(&engine, "target");
        let sibling_before = source(&engine, "sibling");
        let before_json = project_json(&engine);
        let child = script.processes("load mock.gain")[0].clone();

        thread::scope(|scope| {
            let started = Instant::now();
            let set = send(scope, || {
                engine.set_audio_plugin_param("target", "fx", "gain_db", 6.0)
            });
            script.entered();
            if scenario == "late" {
                assert_source(&engine, &before);
                active_meter(&engine, "sibling", "fx");
            }
            assert_eq!(receive(set), Err(FAILED.into()));
            if scenario == "late" {
                assert!(started.elapsed() >= Duration::from_millis(250));
            }
            script.release();
        });

        assert_eq!(script.processes("set mock.gain 6"), [child.clone()]);
        assert_eq!(
            script.processes(&format!("capture mock.gain {GAIN_SIX}")),
            [child.clone()]
        );
        assert_eq!(project_json(&engine), before_json);
        assert_source(&engine, &before);
        assert_source(&engine, &sibling_before);
        assert_eq!(params(&engine, "target", "fx"), vec![gain(-12.0)]);
        assert_eq!(state(&engine, "target", "fx"), Editor::Closed);
        let loads = script.processes("load mock.gain");
        assert_eq!(loads.len(), 2);
        assert_eq!(loads[0], child);
        assert_ne!(loads[0], loads[1]);
        assert_eq!(
            script.processes(&format!("restore mock.gain {GAIN_MINUS_12}")),
            loads
        );
        active_meter(&engine, "sibling", "fx");
        assert!(!script.processes("pcm mock.invert").is_empty());
    }
}

#[test]
fn studio_stale_control_cannot_cross_project_or_slot_generation() {
    for scenario in ["stale-project", "stale-editor"] {
        let script = Script::new(scenario);
        let engine = script.engine();
        let prior = engine
            .add_audio_source(tone(
                "target",
                vec![slot("fx", "mock.gain", Some(GAIN_MINUS_12))],
            ))
            .unwrap();
        assert_eq!(params(&engine, "target", "fx"), vec![gain(-12.0)]);
        active_meter(&engine, "target", "fx");
        let mut replacement = prior.clone();
        replacement.plugin_chain[0].state_b64 = Some(GAIN_ZERO.into());
        let mut incoming = project_json(&engine);
        incoming["audio_sources"] = json!([replacement]);
        let incoming = incoming.to_string();

        thread::scope(|scope| {
            if scenario == "stale-project" {
                let set = send(scope, || {
                    engine.set_audio_plugin_param("target", "fx", "gain_db", 6.0)
                });
                script.entered();
                let replaced = send(scope, || engine.import_project_json(&incoming));
                receive(replaced).unwrap();
                script.release();
                assert_eq!(receive(set), Err(UNAVAILABLE.into()));
            } else {
                let opening = send(scope, || {
                    engine.open_audio_plugin_editor("target", "fx", Mode::Floating)
                });
                script.entered();
                let restarted = send(scope, || engine.restart_audio_plugin_host("target", "fx"));
                receive(restarted).unwrap();
                script.release();
                assert_eq!(receive(opening), Err(UNAVAILABLE.into()));
                replacement = prior;
            }
        });

        let expected = if scenario == "stale-project" {
            0.0
        } else {
            -12.0
        };
        assert_eq!(params(&engine, "target", "fx"), vec![gain(expected)]);
        assert_eq!(state(&engine, "target", "fx"), Editor::Closed);
        assert_source(&engine, &replacement);
        let loads = script.processes("load mock.gain");
        assert_eq!(loads.len(), 2);
        assert_ne!(loads[0], loads[1]);
        assert_eq!(
            engine.set_audio_plugin_param("target", "fx", "gain_db", 6.0),
            Ok(snapshot(6.0, GAIN_SIX))
        );
        replacement.plugin_chain[0].state_b64 = Some(GAIN_SIX.into());
        assert_source(&engine, &replacement);
        assert_eq!(state(&engine, "target", "fx"), Editor::Closed);
        assert_eq!(script.processes("load mock.gain"), loads);
    }
}

#[test]
fn studio_control_commit_preserves_concurrent_source_edits_and_sparse_json() {
    let script = Script::new("concurrent");
    let engine = script.engine();
    let mut expected = engine
        .add_audio_source(tone(
            "target",
            vec![
                slot("fx", "mock.gain", Some(GAIN_MINUS_12)),
                slot("legacy", "mock.stateful", Some(LEGACY)),
            ],
        ))
        .unwrap();
    assert_eq!(params(&engine, "target", "fx"), vec![gain(-12.0)]);
    assert_eq!(
        engine.open_audio_plugin_editor("target", "fx", Mode::Embedded),
        Ok(EMBEDDED)
    );

    thread::scope(|scope| {
        let set = send(scope, || {
            engine.set_audio_plugin_param("target", "fx", "gain_db", 6.0)
        });
        script.entered();
        assert_source(&engine, &expected);
        expected.gain_db = -9.0;
        assert_eq!(
            json!(engine.update_audio_source(expected.clone()).unwrap()),
            json!(expected)
        );
        assert_source(&engine, &expected);
        assert!(
            matches!(set.try_recv(), Err(mpsc::TryRecvError::Empty)),
            "set resolved while capture was gated"
        );
        script.release();
        assert_eq!(receive(set), Ok(snapshot(6.0, GAIN_SIX)));
    });

    expected.plugin_chain[0].state_b64 = Some(GAIN_SIX.into());
    assert_source(&engine, &expected);
    assert_eq!(state(&engine, "target", "fx"), EMBEDDED);
    assert_eq!(params(&engine, "target", "fx"), vec![gain(6.0)]);
    let loads = script.processes("load mock.gain");
    assert_eq!(loads.len(), 1);
    assert_eq!(script.processes("restore mock.stateful Zg==").len(), 1);
    assert_sparse(&project_json(&engine));

    expected.plugin_chain[0].state_b64 = Some(GAIN_ZERO.into());
    engine.update_audio_source(expected.clone()).unwrap();
    assert_eq!(params(&engine, "target", "fx"), vec![gain(0.0)]);
    assert_eq!(state(&engine, "target", "fx"), Editor::Closed);
    assert_source(&engine, &expected);
    assert_eq!(script.processes("load mock.gain").len(), 2);
    assert_eq!(script.processes("restore mock.stateful Zg==").len(), 1);
    assert_sparse(&project_json(&engine));
    check_fixture_hash();
}

fn check_fixture_hash() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../src/test/fixtures/rust-core.json");
    let bytes = fs::read(path).unwrap();
    let actual = sha256(&bytes).map(|word| format!("{word:08x}")).concat();
    assert_eq!(
        actual,
        "67d323ecdfc581dded765cf729b3c9df0f3aeb2bab44e66502b2f0bcdb58468c"
    );
}

// FIPS 180-4 SHA-256 for the locked fixture, using std on all three test platforms.
fn sha256(bytes: &[u8]) -> [u32; 8] {
    const ROUND: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut hash: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let mut padded = bytes.to_vec();
    padded.push(0x80);
    let zeros = (56 + 64 - padded.len() % 64) % 64;
    padded.resize(padded.len() + zeros, 0);
    padded.extend_from_slice(&(bytes.len() as u64 * 8).to_be_bytes());
    for block in padded.chunks_exact(64) {
        let mut words = [0_u32; 64];
        for (word, raw) in words.iter_mut().zip(block.chunks_exact(4)) {
            *word = u32::from_be_bytes(raw.try_into().unwrap());
        }
        for index in 16..64 {
            let x = words[index - 15];
            let y = words[index - 2];
            let start = x.rotate_right(7) ^ x.rotate_right(18) ^ (x >> 3);
            let end = y.rotate_right(17) ^ y.rotate_right(19) ^ (y >> 10);
            words[index] = words[index - 16]
                .wrapping_add(start)
                .wrapping_add(words[index - 7])
                .wrapping_add(end);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = hash;
        for (word, constant) in words.into_iter().zip(ROUND) {
            let sum_e = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let choose = (e & f) ^ (!e & g);
            let first = h
                .wrapping_add(sum_e)
                .wrapping_add(choose)
                .wrapping_add(constant)
                .wrapping_add(word);
            let sum_a = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let majority = (a & b) ^ (a & c) ^ (b & c);
            [a, b, c, d, e, f, g, h] = [
                first.wrapping_add(sum_a).wrapping_add(majority),
                a,
                b,
                c,
                d.wrapping_add(first),
                e,
                f,
                g,
            ];
        }
        for (word, computed) in hash.iter_mut().zip([a, b, c, d, e, f, g, h]) {
            *word = word.wrapping_add(computed);
        }
    }
    hash
}
