#![forbid(unsafe_code)]

use flat_audio::{
    AudioPluginCatalog, AudioPluginFailure, AudioPluginScanPlatform as Platform,
    AudioPluginScanRoot, AudioPluginSlotState, DiscoveredAudioPlugin,
};
use flat_core::{
    AudioPluginFormat, AudioPluginSlot, AudioSourceConfig, AudioSourceKind, BusRouting,
};
use flat_studio::engine::StudioEngine;
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{mpsc, Barrier},
    thread,
    time::Duration,
};

const CACHE: &str = "audio-plugin-catalog-v1.json";
const MAX_CACHE_BYTES: usize = 262_144;
const WAIT: Duration = Duration::from_secs(15);

struct Fixture {
    _temp: tempfile::TempDir,
    base: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().canonicalize().unwrap();
        Self { _temp: temp, base }
    }
}

fn root(format: AudioPluginFormat, path: &Path) -> AudioPluginScanRoot {
    AudioPluginScanRoot {
        format,
        path: path.to_owned(),
    }
}

fn engine(
    platform: Platform,
    roots: Vec<AudioPluginScanRoot>,
    cache: Option<&Path>,
) -> StudioEngine {
    let engine = StudioEngine::new();
    engine.configure_audio_plugin_scan(platform, roots, cache.map(Path::to_owned));
    engine
}

fn candidate(root: &Path, basename: &str) -> PathBuf {
    fs::create_dir_all(root).unwrap();
    let path = root.join(basename);
    fs::write(&path, []).unwrap();
    path
}

fn row(id: &str, name: &str, format: &str) -> Value {
    json!({ "pluginId": id, "name": name, "format": format })
}

fn completed(plugins: Vec<Value>) -> Value {
    json!({ "available": true, "scanned": true, "truncated": false, "plugins": plugins })
}

fn unscanned(available: bool) -> Value {
    json!({ "available": available, "scanned": false, "truncated": false, "plugins": [] })
}

fn envelope(catalog: &Value) -> Value {
    json!({ "schemaVersion": 1, "catalog": catalog })
}

fn get(engine: &StudioEngine) -> Value {
    serde_json::to_value(engine.get_discovered_audio_plugins().unwrap()).unwrap()
}

fn scan(engine: &StudioEngine) -> Value {
    serde_json::to_value(engine.scan_audio_plugins().unwrap()).unwrap()
}

fn cache_json(cache_dir: &Path) -> Value {
    serde_json::from_slice(&fs::read(cache_dir.join(CACHE)).unwrap()).unwrap()
}

fn assert_only_cache_file(cache_dir: &Path) {
    let entries: Vec<_> = fs::read_dir(cache_dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(entries, [CACHE]);
}

fn first_inventory() -> Value {
    completed(vec![row("vst3-3380e18f71eda737", "First", "vst3")])
}

fn saved_inventory() -> Value {
    completed(vec![row("vst3-0123456789abcdef", "Saved only", "vst3")])
}

#[test]
fn cold_get_is_unscanned_and_explicit_rescan_replaces_the_inventory() {
    let fixture = Fixture::new();
    let vst3 = fixture.base.join("vst3");
    let clap = fixture.base.join("clap");
    let first = candidate(&vst3, "First.vst3");
    let cache = fixture.base.join("cache");
    let engine = engine(
        Platform::Linux,
        vec![
            root(AudioPluginFormat::Vst3, &vst3),
            root(AudioPluginFormat::Clap, &clap),
        ],
        Some(&cache),
    );
    for _ in 0..2 {
        assert_eq!(get(&engine), unscanned(true));
        assert!(!cache.exists());
    }

    let initial = scan(&engine);
    assert_eq!(initial, first_inventory());
    assert_eq!(cache_json(&cache), envelope(&initial));
    assert_only_cache_file(&cache);

    fs::remove_file(first).unwrap();
    let replacement_file = candidate(&clap, "Tape.clap");
    assert_eq!(get(&engine), initial);
    let replacement = scan(&engine);
    assert_eq!(
        replacement,
        completed(vec![row("clap-9a948b5b850a3898", "Tape", "clap")])
    );
    assert_eq!(get(&engine), replacement);
    assert_eq!(cache_json(&cache), envelope(&replacement));
    assert_only_cache_file(&cache);

    fs::remove_file(replacement_file).unwrap();
    let empty = scan(&engine);
    assert_eq!(empty, completed(vec![]));
    assert_eq!(get(&engine), empty);
    assert_eq!(cache_json(&cache), envelope(&empty));
    assert_only_cache_file(&cache);
}

#[test]
fn fresh_engine_loads_cache_then_uses_only_its_memory_snapshot() {
    let fixture = Fixture::new();
    let vst3 = fixture.base.join("vst3");
    let cache = fixture.base.join("cache");
    let first = candidate(&vst3, "First.vst3");
    let roots = vec![root(AudioPluginFormat::Vst3, &vst3)];
    let original = engine(Platform::Linux, roots.clone(), Some(&cache));
    let saved = scan(&original);
    assert_eq!(saved, first_inventory());
    drop(original);
    fs::remove_file(first).unwrap();

    let fresh = engine(Platform::Linux, roots.clone(), Some(&cache));
    assert_eq!(get(&fresh), saved);
    fs::write(cache.join(CACHE), b"not JSON").unwrap();
    assert_eq!(get(&fresh), saved);
    assert_eq!(fs::read(cache.join(CACHE)).unwrap(), b"not JSON");
    let repaired = scan(&fresh);
    assert_eq!(repaired, completed(vec![]));
    assert_eq!(get(&fresh), repaired);
    assert_eq!(cache_json(&cache), envelope(&repaired));

    candidate(&vst3, "First.vst3");
    let memory_only = engine(Platform::Linux, roots, None);
    assert_eq!(get(&memory_only), unscanned(true));
    assert_eq!(scan(&memory_only), saved);
    assert_eq!(get(&memory_only), saved);
    assert_eq!(cache_json(&cache), envelope(&repaired));
    let mut siblings: Vec<_> = fs::read_dir(&fixture.base)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    siblings.sort();
    assert_eq!(siblings, ["cache", "vst3"]);
    assert_only_cache_file(&cache);
}

#[test]
fn cache_rejects_corrupt_oversized_or_unsupported_snapshots_and_recovers() {
    let fixture = Fixture::new();
    let cache = fixture.base.join("cache");
    fs::create_dir(&cache).unwrap();
    let path = cache.join(CACHE);
    let good = envelope(&saved_inventory());
    let mut oversized = serde_json::to_vec(&good).unwrap();
    oversized.resize(MAX_CACHE_BYTES + 1, b' ');
    let mut cases = vec![
        ("malformed JSON", b"{\"schemaVersion\":".to_vec()),
        ("invalid UTF-8", vec![0xff]),
        ("trailing data", format!("{good} x").into_bytes()),
        ("oversized", oversized),
        (
            "duplicate JSON key",
            format!(
                r#"{{"schemaVersion":1,"schemaVersion":1,"catalog":{}}}"#,
                good["catalog"]
            )
            .into_bytes(),
        ),
    ];
    let variants = [
        ("unsupported version", "/schemaVersion", json!(2)),
        ("noninteger version", "/schemaVersion", json!(1.5)),
        ("wrong catalog type", "/catalog", json!([])),
        (
            "duplicate row ID",
            "/catalog/plugins",
            json!([good["catalog"]["plugins"][0], good["catalog"]["plugins"][0],]),
        ),
        (
            "over 256 rows",
            "/catalog/plugins",
            json!((0..257)
                .map(|index| row(&format!("vst3-{index:016x}"), "Candidate", "vst3"))
                .collect::<Vec<_>>()),
        ),
        (
            "bad ID",
            "/catalog/plugins/0/pluginId",
            json!("vst3-0123456789abcdeF"),
        ),
        (
            "format prefix mismatch",
            "/catalog/plugins/0/pluginId",
            json!("clap-0123456789abcdef"),
        ),
        (
            "bad collision suffix",
            "/catalog/plugins/0/pluginId",
            json!("vst3-0123456789abcdef-257"),
        ),
        ("VST2", "/catalog/plugins/0/format", json!("vst2")),
        ("nonstring format", "/catalog/plugins/0/format", json!(3)),
        (
            "unsafe name",
            "/catalog/plugins/0/name",
            json!(r"C:\Users\sentinel\Room EQ"),
        ),
        (
            "untrimmed name",
            "/catalog/plugins/0/name",
            json!(" Room EQ "),
        ),
        ("unscanned with rows", "/catalog/scanned", json!(false)),
        ("unavailable", "/catalog/available", json!(false)),
    ];
    for (label, pointer, replacement) in variants {
        let mut value = good.clone();
        *value.pointer_mut(pointer).unwrap() = replacement;
        cases.push((label, serde_json::to_vec(&value).unwrap()));
    }
    for (label, pointer, key) in [
        ("unknown envelope key", "", "unexpected"),
        ("unknown catalog key", "/catalog", "unexpected"),
        ("unknown row key", "/catalog/plugins/0", "unexpected"),
        ("extra path field", "/catalog/plugins/0", "path"),
    ] {
        let mut value = good.clone();
        value
            .pointer_mut(pointer)
            .unwrap()
            .as_object_mut()
            .unwrap()
            .insert(key.into(), json!("/home/cache-sentinel"));
        cases.push((label, serde_json::to_vec(&value).unwrap()));
    }
    for (pointer, key) in [
        ("", "schemaVersion"),
        ("", "catalog"),
        ("/catalog", "available"),
        ("/catalog", "scanned"),
        ("/catalog", "truncated"),
        ("/catalog", "plugins"),
        ("/catalog/plugins/0", "pluginId"),
        ("/catalog/plugins/0", "name"),
        ("/catalog/plugins/0", "format"),
    ] {
        let mut value = good.clone();
        assert!(value
            .pointer_mut(pointer)
            .unwrap()
            .as_object_mut()
            .unwrap()
            .remove(key)
            .is_some());
        cases.push((key, serde_json::to_vec(&value).unwrap()));
    }

    for (label, bytes) in cases {
        fs::write(&path, &bytes).unwrap();
        let instance = engine(Platform::Linux, vec![], Some(&cache));
        assert_eq!(get(&instance), unscanned(true), "{label}");
        assert_eq!(fs::read(&path).unwrap(), bytes, "{label}");
    }

    let mut at_limit = serde_json::to_vec(&good).unwrap();
    at_limit.resize(MAX_CACHE_BYTES, b' ');
    fs::write(&path, &at_limit).unwrap();
    let supported = engine(Platform::Linux, vec![], Some(&cache));
    assert_eq!(get(&supported), saved_inventory());
    assert_eq!(fs::read(&path).unwrap(), at_limit);
    let unsupported = engine(Platform::Unsupported, vec![], Some(&cache));
    assert_eq!(get(&unsupported), unscanned(false));
    assert_eq!(scan(&unsupported), unscanned(false));
    assert_eq!(fs::read(&path).unwrap(), at_limit);

    let malformed = b"{\"schemaVersion\":";
    fs::write(&path, malformed).unwrap();
    let vst3 = fixture.base.join("vst3");
    candidate(&vst3, "First.vst3");
    let recovering = engine(
        Platform::Linux,
        vec![root(AudioPluginFormat::Vst3, &vst3)],
        Some(&cache),
    );
    assert_eq!(get(&recovering), unscanned(true));
    assert_eq!(fs::read(&path).unwrap(), malformed);
    assert_eq!(scan(&recovering), first_inventory());
    assert_eq!(get(&recovering), first_inventory());
    assert_eq!(cache_json(&cache), envelope(&first_inventory()));
    assert_only_cache_file(&cache);
}

#[cfg(windows)]
fn directory_link(target: &Path, link: &Path) {
    use std::{os::windows::process::CommandExt, process::Command};

    if std::os::windows::fs::symlink_dir(target, link).is_ok() {
        return;
    }

    let dos_path = |path: &Path| {
        let path = path.to_str().unwrap();
        if let Some(unc) = path.strip_prefix(r"\\?\UNC\") {
            format!(r"\\{unc}")
        } else {
            path.strip_prefix(r"\\?\").unwrap_or(path).to_owned()
        }
    };
    let result = Command::new("cmd.exe")
        .args(["/d", "/v:off", "/c"])
        .raw_arg(r#"mklink /J "%FLAT_S7_LINK%" "%FLAT_S7_TARGET%""#)
        .env("FLAT_S7_LINK", dos_path(link))
        .env("FLAT_S7_TARGET", dos_path(target))
        .output()
        .unwrap();
    assert!(result.status.success(), "mklink failed: {result:?}");
}

#[test]
fn cache_refuses_unsafe_destinations_and_keeps_the_in_memory_scan() {
    let fixture = Fixture::new();
    let vst3 = fixture.base.join("vst3");
    candidate(&vst3, "First.vst3");
    let cache = fixture.base.join("cache");
    let blocked = cache.join(CACHE);
    let assert_memory_scan = |dir: &Path| {
        let engine = engine(
            Platform::Linux,
            vec![root(AudioPluginFormat::Vst3, &vst3)],
            Some(dir),
        );
        assert_eq!(get(&engine), unscanned(true));
        assert_eq!(scan(&engine), first_inventory());
        assert_eq!(get(&engine), first_inventory());
    };

    fs::create_dir_all(&blocked).unwrap();
    assert_memory_scan(&cache);
    assert!(fs::symlink_metadata(&blocked).unwrap().file_type().is_dir());

    #[cfg(any(unix, windows))]
    {
        fs::remove_dir(&blocked).unwrap();
        let outside = fixture.base.join("outside");
        let outside_cache = outside.join("cache");
        fs::create_dir_all(&outside_cache).unwrap();
        let target = outside_cache.join(CACHE);
        let saved = serde_json::to_vec(&envelope(&saved_inventory())).unwrap();
        fs::write(&target, &saved).unwrap();
        let alias = fixture.base.join("alias");

        #[cfg(unix)]
        let linked_file = {
            std::os::unix::fs::symlink(&target, &blocked).unwrap();
            std::os::unix::fs::symlink(&outside, &alias).unwrap();
            true
        };
        #[cfg(windows)]
        let linked_file = {
            directory_link(&outside, &alias);
            match std::os::windows::fs::symlink_file(&target, &blocked) {
                Ok(()) => true,
                Err(error) if matches!(error.raw_os_error(), Some(5 | 1314)) => false,
                Err(error) => panic!("could not create cache file link: {error}"),
            }
        };
        if linked_file {
            let original_target = fs::read_link(&blocked).unwrap();
            assert_memory_scan(&cache);
            assert!(fs::symlink_metadata(&blocked)
                .unwrap()
                .file_type()
                .is_symlink());
            assert_eq!(fs::read_link(&blocked).unwrap(), original_target);
            assert_eq!(fs::read(&target).unwrap(), saved);
            assert_only_cache_file(&cache);
        }

        assert_memory_scan(&alias.join("cache"));
        #[cfg(unix)]
        assert!(fs::symlink_metadata(&alias)
            .unwrap()
            .file_type()
            .is_symlink());
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            assert_ne!(
                fs::symlink_metadata(&alias).unwrap().file_attributes() & 0x400,
                0
            );
        }
        assert_eq!(fs::read(&target).unwrap(), saved);
        assert_only_cache_file(&outside_cache);
    }
}

#[test]
fn cache_atomic_replacements_never_publish_partial_json() {
    let fixture = Fixture::new();
    let vst3 = fixture.base.join("vst3");
    let cache = fixture.base.join("cache");
    let path = cache.join(CACHE);
    let mut installed = candidate(&vst3, "Initial.vst3");
    let engine = engine(
        Platform::Linux,
        vec![root(AudioPluginFormat::Vst3, &vst3)],
        Some(&cache),
    );
    let initial = completed(vec![row("vst3-ffd1c414c610e015", "Initial", "vst3")]);
    let alpha = completed(vec![row("vst3-7c52f88e39ebe76d", "Alpha", "vst3")]);
    let beta = completed(vec![row("vst3-e4d74decb0e0d429", "Beta", "vst3")]);
    assert_eq!(scan(&engine), initial);

    let barrier = Barrier::new(2);
    let allowed = [envelope(&initial), envelope(&alpha), envelope(&beta)];
    thread::scope(|scope| {
        let (observed, observations) = mpsc::channel();
        let (finished, finish) = mpsc::channel();
        let barrier = &barrier;
        let allowed = &allowed;
        let path = &path;
        let reader = scope.spawn(move || {
            barrier.wait();
            let mut observed_initial = false;
            let mut after_last_scan = false;
            loop {
                match finish.try_recv() {
                    Ok(()) => after_last_scan = true,
                    Err(mpsc::TryRecvError::Disconnected) => return,
                    Err(_) => {}
                }
                let bytes = match fs::read(path) {
                    Ok(bytes) => bytes,
                    #[cfg(windows)]
                    Err(error) if matches!(error.raw_os_error(), Some(32 | 33)) => {
                        thread::yield_now();
                        continue;
                    }
                    Err(error) => panic!("cache read during replacement failed: {error}"),
                };
                let snapshot: Value = serde_json::from_slice(&bytes).expect("complete cache JSON");
                assert!(
                    allowed.contains(&snapshot),
                    "unexpected snapshot: {snapshot}"
                );
                if after_last_scan || !observed_initial {
                    if observed.send(snapshot).is_err() || after_last_scan {
                        return;
                    }
                    observed_initial = true;
                }
                thread::yield_now();
            }
        });

        barrier.wait();
        assert_eq!(observations.recv_timeout(WAIT).unwrap(), envelope(&initial));
        for (basename, expected) in [("Alpha.vst3", &alpha), ("Beta.vst3", &beta)]
            .into_iter()
            .cycle()
            .take(32)
        {
            fs::remove_file(installed).unwrap();
            installed = candidate(&vst3, basename);
            assert_eq!(&scan(&engine), expected);
        }
        finished.send(()).unwrap();
        let after = observations.recv_timeout(WAIT).unwrap();
        assert!(allowed.contains(&after));
        reader.join().unwrap();
    });

    assert_eq!(scan(&engine), beta);
    assert_eq!(get(&engine), beta);
    assert_eq!(cache_json(&cache), envelope(&beta));
    assert_only_cache_file(&cache);
}

#[test]
fn desktop_scan_and_cache_do_not_publish_profile_paths() {
    let fixture = Fixture::new();
    let vst3 = fixture
        .base
        .join("home")
        .join("profile-scan-sentinel")
        .join("plugins");
    let cache = fixture
        .base
        .join("home")
        .join("profile-cache-sentinel")
        .join("cache");
    candidate(&vst3, "Room EQ.vst3");
    let roots = vec![root(AudioPluginFormat::Vst3, &vst3)];
    let instance = engine(Platform::Linux, roots.clone(), Some(&cache));
    let result = instance.scan_audio_plugins().unwrap();
    let plugin_id = "vst3-fb3af9d7c09502c8";
    assert_eq!(
        serde_json::to_value(&result).unwrap(),
        completed(vec![row(plugin_id, "Room EQ", "vst3")])
    );

    let ipc = serde_json::to_string(&result).unwrap();
    let raw_cache = fs::read_to_string(cache.join(CACHE)).unwrap();
    let diagnostics = instance.export_diagnostic_bundle().unwrap();
    for payload in [&ipc, &raw_cache, &diagnostics] {
        for path in [&vst3, &cache] {
            let spelling = path.to_string_lossy();
            let escaped = serde_json::to_string(spelling.as_ref()).unwrap();
            assert!(!payload.contains(spelling.as_ref()));
            assert!(!payload.contains(&escaped[1..escaped.len() - 1]));
        }
        for sentinel in ["profile-scan-sentinel", "profile-cache-sentinel"] {
            assert!(!payload.contains(sentinel));
        }
    }
    for omitted in ["\"catalog\"", "\"audioPluginCatalog\"", plugin_id] {
        assert!(
            !diagnostics.contains(omitted),
            "diagnostics exposed {omitted}"
        );
    }

    let malformed = envelope(&completed(vec![row(
        plugin_id,
        r"C:\Users\profile-cache-sentinel\Room EQ",
        "vst3",
    )]));
    fs::write(cache.join(CACHE), malformed.to_string()).unwrap();
    let fresh = engine(Platform::Linux, roots, Some(&cache));
    assert_eq!(get(&fresh), unscanned(true));
}

fn virtual_source(id: &str, name: &str, gain_db: f32) -> AudioSourceConfig {
    AudioSourceConfig {
        kind: AudioSourceKind::Virtual,
        gain_db,
        buses: BusRouting::all(),
        ..AudioSourceConfig::new(id, name)
    }
}

fn source(engine: &StudioEngine, id: &str) -> AudioSourceConfig {
    engine
        .get_audio_state()
        .into_iter()
        .find(|source| source.id == id)
        .unwrap()
}

fn exported_source(project: &Value, id: &str) -> Value {
    project["audio_sources"]
        .as_array()
        .unwrap()
        .iter()
        .find(|source| source["id"] == id)
        .unwrap()
        .clone()
}

fn slot(id: &str, plugin: &DiscoveredAudioPlugin) -> AudioPluginSlot {
    AudioPluginSlot {
        id: id.into(),
        plugin_id: plugin.plugin_id.clone(),
        name: plugin.name.clone(),
        format: plugin.format,
        enabled: true,
        bypass_on_error: true,
        state_b64: None,
    }
}

#[test]
fn discovered_slots_persist_and_reconcile_via_update_audio_source() {
    let fixture = Fixture::new();
    let vst3 = fixture.base.join("vst3");
    let clap = fixture.base.join("clap");
    let vst3_file = candidate(&vst3, "First.vst3");
    let clap_file = candidate(&clap, "Tape.clap");
    let instance = engine(
        Platform::Linux,
        vec![
            root(AudioPluginFormat::Vst3, &vst3),
            root(AudioPluginFormat::Clap, &clap),
        ],
        Some(&fixture.base.join("cache")),
    );
    let AudioPluginCatalog { plugins, .. } = instance.scan_audio_plugins().unwrap();
    assert_eq!(plugins.len(), 2);
    assert_eq!(plugins[0].format, AudioPluginFormat::Vst3);
    assert_eq!(plugins[1].format, AudioPluginFormat::Clap);

    let primary = instance
        .add_audio_source(virtual_source("scan-primary", "Primary", -6.0))
        .unwrap();
    let secondary = instance
        .add_audio_source(virtual_source("scan-secondary", "Secondary", -12.0))
        .unwrap();
    let primary_id = primary.id.as_str();
    let secondary_id = secondary.id.as_str();
    let baseline = json!(primary);
    let other_source = json!(secondary);
    let a = slot("slot-a", &plugins[0]);
    let b = slot("slot-b", &plugins[1]);

    let assert_source = |expected: &[AudioPluginSlot], returned: &AudioSourceConfig| {
        let expected_chain = json!(expected);
        let mut expected_source = baseline.clone();
        expected_source["plugin_chain"] = expected_chain.clone();
        assert_eq!(json!(returned), expected_source);
        assert_eq!(json!(source(&instance, primary_id)), expected_source);
        let project: Value =
            serde_json::from_str(&instance.export_project_json().unwrap()).unwrap();
        let mut saved = exported_source(&project, primary_id);
        assert_eq!(
            saved.as_object_mut().unwrap().remove("plugin_chain"),
            Some(expected_chain)
        );
        assert_eq!(saved, baseline);
        assert_eq!(json!(source(&instance, secondary_id)), other_source);
        assert_eq!(exported_source(&project, secondary_id), other_source);
    };
    let host_rows = || {
        let mut rows: Vec<_> = instance
            .get_audio_plugin_status()
            .slots
            .into_iter()
            .filter(|entry| entry.source_id == primary_id)
            .collect();
        rows.sort_by(|a, b| a.slot_id.cmp(&b.slot_id));
        rows
    };

    let mut updated = instance
        .update_audio_source(AudioSourceConfig {
            plugin_chain: vec![a.clone(), b.clone()],
            ..primary.clone()
        })
        .unwrap();
    assert_source(&[a.clone(), b.clone()], &updated);
    let rows = host_rows();
    assert_eq!(
        rows.iter()
            .map(|row| row.slot_id.as_str())
            .collect::<Vec<_>>(),
        ["slot-a", "slot-b"]
    );
    for row in rows {
        assert_eq!(row.state, AudioPluginSlotState::Unavailable);
        assert_eq!(row.failure, Some(AudioPluginFailure::PluginUnavailable));
    }

    updated.plugin_chain.swap(0, 1);
    updated = instance.update_audio_source(updated).unwrap();
    assert_source(&[b.clone(), a.clone()], &updated);
    updated.plugin_chain[1].enabled = false;
    updated = instance.update_audio_source(updated).unwrap();
    let expected = [
        b,
        AudioPluginSlot {
            enabled: false,
            ..a
        },
    ];
    assert_source(&expected, &updated);
    let before = host_rows();
    assert_eq!(before.len(), 2);
    assert_eq!(before[0].slot_id, "slot-a");
    assert_eq!(before[0].state, AudioPluginSlotState::Disabled);
    assert_eq!(before[1].slot_id, "slot-b");
    assert_eq!(before[1].state, AudioPluginSlotState::Unavailable);
    assert_eq!(
        before[1].failure,
        Some(AudioPluginFailure::PluginUnavailable)
    );

    fs::remove_file(vst3_file).unwrap();
    fs::remove_file(clap_file).unwrap();
    assert_eq!(scan(&instance), completed(vec![]));
    assert_source(&expected, &updated);
    assert_eq!(json!(host_rows()), json!(before));

    let imported = StudioEngine::new();
    let project = imported
        .import_project_json(&instance.export_project_json().unwrap())
        .unwrap();
    for id in [primary_id, secondary_id] {
        let saved = project
            .audio_sources
            .iter()
            .find(|source| source.id == id)
            .unwrap();
        assert_eq!(
            json!(saved.plugin_chain),
            json!(source(&instance, id).plugin_chain)
        );
        assert_eq!(
            json!(source(&imported, id).plugin_chain),
            json!(saved.plugin_chain)
        );
    }

    updated.plugin_chain.clear();
    let removed = instance.update_audio_source(updated).unwrap();
    assert!(removed.plugin_chain.is_empty());
    assert!(source(&instance, primary_id).plugin_chain.is_empty());
    let project: Value = serde_json::from_str(&instance.export_project_json().unwrap()).unwrap();
    assert!(exported_source(&project, primary_id)
        .get("plugin_chain")
        .is_none());
    assert!(host_rows().is_empty());

    let nine: Vec<_> = (0..9)
        .map(|i| slot(&format!("slot-{i}"), &plugins[0]))
        .collect();
    let capped = instance
        .update_audio_source(AudioSourceConfig {
            plugin_chain: nine.clone(),
            ..removed
        })
        .unwrap();
    assert_source(&nine[..8], &capped);
}
