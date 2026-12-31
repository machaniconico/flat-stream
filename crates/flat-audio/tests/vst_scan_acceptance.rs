#![forbid(unsafe_code)]

use flat_audio::{
    scan_audio_plugin_roots, standard_audio_plugin_scan_roots, AudioMixer, AudioPluginCatalog,
    AudioPluginFailure, AudioPluginScanPlatform as Platform, AudioPluginScanRoot,
    AudioPluginSlotState, MAX_AUDIO_PLUGIN_SCAN_DEPTH, MAX_AUDIO_PLUGIN_SCAN_ENTRIES,
    MAX_AUDIO_PLUGIN_SCAN_ROOTS, MAX_DISCOVERED_AUDIO_PLUGINS,
};
use flat_core::{
    audio_plugin_protocol::valid_id, AudioPluginFormat, AudioPluginFormat::*, AudioPluginSlot,
    AudioSourceConfig, AudioSourceKind, DspPreset,
};
use std::{
    fs,
    io::ErrorKind,
    path::{Path, PathBuf, MAIN_SEPARATOR_STR},
    sync::atomic::{AtomicUsize, Ordering},
};

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        loop {
            let path = std::env::temp_dir().join(format!(
                "flat-vst-scan-s7-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match builder.create(&path) {
                Ok(()) => {
                    let mut owned = Self(path);
                    owned.0 = owned.0.canonicalize().unwrap();
                    return owned;
                }
                Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("could not create scan fixture: {error}"),
            }
        }
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn root(format: AudioPluginFormat, path: impl Into<PathBuf>) -> AudioPluginScanRoot {
    AudioPluginScanRoot {
        format,
        path: path.into(),
    }
}

fn file(path: impl AsRef<Path>) {
    let path = path.as_ref();
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, []).unwrap();
}

fn completed(catalog: &AudioPluginCatalog, truncated: bool) {
    assert!(catalog.available);
    assert!(catalog.scanned);
    assert_eq!(catalog.truncated, truncated);
}

fn rows(catalog: &AudioPluginCatalog) -> Vec<(&str, AudioPluginFormat)> {
    catalog
        .plugins
        .iter()
        .map(|row| (row.name.as_str(), row.format))
        .collect()
}

#[cfg(windows)]
fn directory_link(target: &Path, link: &Path) {
    use std::{os::windows::process::CommandExt, process::Command};

    if std::os::windows::fs::symlink_dir(target, link).is_ok() {
        return;
    }

    // Junctions allow the directory cases to run without symlink privileges.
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
fn standard_roots_match_the_ordered_platform_table() {
    let fixture = TempDir::new();
    let home = fixture.path().join("home");
    let common = fixture.path().join("common");
    let local = fixture.path().join("local");
    let system = Path::new(MAIN_SEPARATOR_STR);
    let mac_system = system.join("Library").join("Audio").join("Plug-Ins");
    let mac_home = home.join("Library").join("Audio").join("Plug-Ins");
    let linux_lib = system.join("usr").join("lib");
    let linux_local_lib = system.join("usr").join("local").join("lib");
    let mac_fixed = vec![
        (Vst3, mac_system.join("VST3")),
        (Clap, mac_system.join("CLAP")),
    ];
    let linux_fixed = vec![
        (Vst3, linux_lib.join("vst3")),
        (Vst3, linux_local_lib.join("vst3")),
        (Clap, linux_lib.join("clap")),
        (Clap, linux_local_lib.join("clap")),
    ];

    for (platform, full, fixed) in [
        (
            Platform::Windows,
            vec![
                (Vst3, common.join("VST3")),
                (Clap, common.join("CLAP")),
                (Vst3, local.join("Programs").join("Common").join("VST3")),
                (Clap, local.join("Programs").join("Common").join("CLAP")),
            ],
            vec![],
        ),
        (
            Platform::MacOs,
            [
                mac_fixed.as_slice(),
                &[(Vst3, mac_home.join("VST3")), (Clap, mac_home.join("CLAP"))],
            ]
            .concat(),
            mac_fixed,
        ),
        (
            Platform::Linux,
            vec![
                (Vst3, linux_lib.join("vst3")),
                (Vst3, linux_local_lib.join("vst3")),
                (Vst3, home.join(".vst3")),
                (Clap, linux_lib.join("clap")),
                (Clap, linux_local_lib.join("clap")),
                (Clap, home.join(".clap")),
            ],
            linux_fixed,
        ),
        (Platform::Unsupported, vec![], vec![]),
    ] {
        let paths = |home, common, local| {
            standard_audio_plugin_scan_roots(platform, home, common, local)
                .into_iter()
                .map(|root| (root.format, root.path))
                .collect::<Vec<_>>()
        };
        assert_eq!(paths(Some(&home), Some(&common), Some(&local)), full);
        assert_eq!(paths(None, None, None), fixed);
        for invalid in [Path::new(""), Path::new("relative")] {
            assert_eq!(paths(Some(invalid), Some(invalid), Some(invalid)), fixed);
        }
    }

    let expected = match std::env::consts::OS {
        "windows" => Platform::Windows,
        "macos" => Platform::MacOs,
        "linux" => Platform::Linux,
        _ => Platform::Unsupported,
    };
    assert_eq!(Platform::current(), expected);
}

#[test]
fn scan_matches_metadata_only_vst3_and_clap_layouts() {
    let fixture = TempDir::new();
    let vst3 = fixture.path().join("vst3");
    let clap = fixture.path().join("clap");
    file(vst3.join("Nested").join("Echo.vst3"));
    fs::write(vst3.join("Alpha.VST3"), [0xff, 0, 0x80]).unwrap();
    fs::create_dir(vst3.join("Bundle.VsT3")).unwrap();
    file(vst3.join("Suite.vst3").join("Contents").join("Hidden.vst3"));
    file(vst3.join("Mismatched.clap").join("Hidden.vst3"));
    for excluded in ["Wrong.clap", ".vst3", "Other.dll", "Echo.vst3.bak"] {
        file(vst3.join(excluded));
    }
    file(clap.join("Tape.ClAp"));
    file(clap.join("Shell.CLAP").join("Hidden.clap"));
    file(clap.join("Wrong.vst3"));

    let roots = [root(Vst3, vst3), root(Clap, clap)];
    for platform in [Platform::MacOs, Platform::Windows, Platform::Linux] {
        let catalog = scan_audio_plugin_roots(platform, &roots);
        completed(&catalog, false);
        let mut expected = [
            ("Alpha", Vst3),
            ("Bundle", Vst3),
            ("Echo", Vst3),
            ("Suite", Vst3),
        ]
        .to_vec();
        if platform == Platform::MacOs {
            expected.push(("Shell", Clap));
        }
        expected.push(("Tape", Clap));
        assert_eq!(rows(&catalog), expected, "{platform:?}");
    }
}

#[test]
fn scan_rejects_links_and_out_of_root_paths() {
    let fixture = TempDir::new();
    let inside = fixture.path().join("inside");
    let outside = fixture.path().join("outside");
    let aliased = fixture.path().join("alias");
    file(inside.join("Valid.vst3"));
    file(outside.join("Outside.vst3"));
    file(outside.join("nested").join("Ancestor.vst3"));
    fs::create_dir(outside.join("Bundle.vst3")).unwrap();

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        symlink(outside.join("Outside.vst3"), inside.join("Linked.vst3")).unwrap();
        symlink(outside.join("missing"), inside.join("Broken.vst3")).unwrap();
        symlink(
            outside.join("Bundle.vst3"),
            inside.join("LinkedBundle.vst3"),
        )
        .unwrap();
        symlink(&outside, inside.join("NestedOutside")).unwrap();
        symlink("Loop", inside.join("Loop")).unwrap();
        symlink(&outside, &aliased).unwrap();
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::symlink_file;

        directory_link(&outside, &aliased);
        directory_link(&outside, &inside.join("NestedOutside"));
        directory_link(&inside, &inside.join("Loop"));
        directory_link(
            &outside.join("Bundle.vst3"),
            &inside.join("LinkedBundle.vst3"),
        );
        for (target, link) in [("Outside.vst3", "Linked.vst3"), ("missing", "Broken.vst3")] {
            match symlink_file(outside.join(target), inside.join(link)) {
                Ok(()) => {}
                Err(error) if matches!(error.raw_os_error(), Some(5 | 1314)) => {}
                Err(error) => panic!("could not create file link: {error}"),
            }
        }
    }

    // Build from native components without allowing a verbatim Windows join to normalize "..".
    let mut parent_dir_root = inside.as_os_str().to_owned();
    parent_dir_root.push(format!("{MAIN_SEPARATOR_STR}..{MAIN_SEPARATOR_STR}outside"));
    let catalog = scan_audio_plugin_roots(
        Platform::Linux,
        &[
            root(Vst3, inside),
            root(Vst3, aliased.join("nested")),
            root(Vst3, aliased),
            root(Vst3, "relative"),
            root(Vst3, PathBuf::from(parent_dir_root)),
        ],
    );
    completed(&catalog, false);
    assert_eq!(rows(&catalog), [("Valid", Vst3)]);
}

#[test]
fn scan_has_stable_order_ids_and_overlap_deduplication() {
    let fixture = TempDir::new();
    let inventory = |parent: &str, reverse: bool| {
        let first = fixture.path().join(parent).join("first");
        let second = fixture.path().join(parent).join("second");
        let room = first.join("Room");
        let mut files = [
            first.join("Tape.vst3"),
            room.join("Echo.VST3"),
            second.join("Tape.vst3"),
        ];
        if reverse {
            files.reverse();
        }
        for candidate in files {
            file(candidate);
        }
        scan_audio_plugin_roots(
            Platform::Linux,
            &[
                root(Vst3, &first),
                root(Vst3, second),
                root(Vst3, &first),
                root(Vst3, room),
            ],
        )
    };
    let original = inventory("original", false);
    completed(&original, false);
    assert_eq!(
        rows(&original),
        [("Echo", Vst3), ("Tape", Vst3), ("Tape", Vst3)]
    );
    let ids = |catalog: &AudioPluginCatalog| {
        catalog
            .plugins
            .iter()
            .map(|p| p.plugin_id.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        ids(&original),
        [
            "vst3-a37f253cd591a602",
            "vst3-7d384724b19fb9bb",
            "vst3-68b064ec0a66df28",
        ]
    );
    assert_eq!(original, inventory("relocated", true));
    assert!(original.plugins.iter().all(|p| valid_id(&p.plugin_id, 128)));

    let cases = fixture.path().join("case-variants");
    file(cases.join("Tape.vst3"));
    let has_distinct_spellings = match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(cases.join("tape.VST3"))
    {
        Ok(_) => true,
        Err(error) if error.kind() == ErrorKind::AlreadyExists => false,
        Err(error) => panic!("could not create case variant: {error}"),
    };
    if has_distinct_spellings {
        let catalog = scan_audio_plugin_roots(Platform::Linux, &[root(Vst3, cases)]);
        completed(&catalog, false);
        assert_eq!(rows(&catalog), [("Tape", Vst3), ("tape", Vst3)]);
        assert_eq!(
            ids(&catalog),
            ["vst3-7d384724b19fb9bb", "vst3-7d384724b19fb9bb-2"]
        );
        assert!(catalog.plugins.iter().all(|p| valid_id(&p.plugin_id, 128)));
    }
}

#[test]
fn scan_enforces_root_depth_and_candidate_limits() {
    assert_eq!(MAX_AUDIO_PLUGIN_SCAN_ROOTS, 32);
    assert_eq!(MAX_AUDIO_PLUGIN_SCAN_DEPTH, 8);
    assert_eq!(MAX_AUDIO_PLUGIN_SCAN_ENTRIES, 4096);
    assert_eq!(MAX_DISCOVERED_AUDIO_PLUGINS, 256);

    let fixture = TempDir::new();
    let roots: Vec<_> = (0..33)
        .map(|i| root(Vst3, fixture.path().join(format!("root-{i:02}"))))
        .collect();
    file(roots[31].path.join("Last.vst3"));
    file(roots[32].path.join("TooLate.vst3"));
    let catalog = scan_audio_plugin_roots(Platform::Linux, &roots);
    completed(&catalog, true);
    assert_eq!(rows(&catalog), [("Last", Vst3)]);

    for with_depth_nine in [true, false] {
        let depth = TempDir::new();
        let mut parent = depth.path().to_owned();
        for i in 1..8 {
            parent.push(format!("level-{i}"));
        }
        file(parent.join("AtEight.vst3"));
        if with_depth_nine {
            file(parent.join("level-8").join("AtNine.vst3"));
        }
        let catalog = scan_audio_plugin_roots(Platform::Linux, &[root(Vst3, depth.path())]);
        completed(&catalog, with_depth_nine);
        assert_eq!(rows(&catalog), [("AtEight", Vst3)]);
    }

    let candidates = TempDir::new();
    let roots = [root(Vst3, candidates.path())];
    let expected: Vec<_> = (0..256).map(|i| format!("p{i:03}")).collect();
    for name in expected.iter().rev() {
        file(candidates.path().join(format!("{name}.vst3")));
    }
    let exact = scan_audio_plugin_roots(Platform::Linux, &roots);
    completed(&exact, false);
    assert_eq!(
        rows(&exact),
        expected
            .iter()
            .map(|name| (name.as_str(), Vst3))
            .collect::<Vec<_>>(),
    );
    file(candidates.path().join("p256.vst3"));
    let over = scan_audio_plugin_roots(Platform::Linux, &roots);
    completed(&over, true);
    assert_eq!(over.plugins, exact.plugins);
}

#[test]
fn scan_entry_budget_discards_the_incomplete_directory_batch() {
    let fixture = TempDir::new();
    let first = fixture.path().join("first");
    let cutoff = fixture.path().join("cutoff");
    let last = fixture.path().join("last");
    file(first.join("First.vst3"));
    file(last.join("Last.vst3"));
    let names: Vec<_> = std::iter::once("Cutoff.vst3".to_owned())
        .chain((0..MAX_AUDIO_PLUGIN_SCAN_ENTRIES - 2).map(|i| format!("irrelevant-{i:04}.txt")))
        .collect();
    let roots = [root(Vst3, first), root(Vst3, &cutoff), root(Vst3, last)];

    for name in &names {
        file(cutoff.join(name));
    }
    let forward = scan_audio_plugin_roots(Platform::Linux, &roots);
    completed(&forward, true);
    assert_eq!(rows(&forward), [("First", Vst3)]);

    fs::remove_dir_all(&cutoff).unwrap();
    for name in names.iter().rev() {
        file(cutoff.join(name));
    }
    assert_eq!(scan_audio_plugin_roots(Platform::Linux, &roots), forward);

    fs::remove_file(cutoff.join(&names[1])).unwrap();
    let within_budget = scan_audio_plugin_roots(Platform::Linux, &roots[..2]);
    completed(&within_budget, false);
    assert_eq!(rows(&within_budget), [("First", Vst3), ("Cutoff", Vst3)]);
}

#[test]
fn scan_uses_safe_names_and_skips_invalid_or_missing_roots() {
    let fixture = TempDir::new();
    let profile = fixture.path().join("home").join("profile-scan-sentinel");
    let valid = profile.join("plugins");
    file(valid.join("Tone.vst3"));
    file(valid.join("  Trim Me  .vst3"));
    file(valid.join(format!("{}.vst3", "Z".repeat(129))));
    let regular_file = profile.join("regular-file");
    file(&regular_file);
    let legacy = profile.join("legacy");
    file(legacy.join("Legacy.vst3"));

    #[cfg(unix)]
    file(valid.join(r"X-profile\Users\sentinel.vst3"));

    #[cfg(target_os = "linux")]
    {
        use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
        let invalid_utf8 = OsStr::from_bytes(b"non-utf8-\xff");
        file(valid.join(invalid_utf8).join("Hidden.vst3"));
    }

    let invalid = [
        root(Vst3, profile.join("missing")),
        root(Vst3, regular_file),
        root(Vst2, legacy),
    ];
    let roots = [vec![root(Vst3, valid)], invalid.to_vec()].concat();
    let catalog = scan_audio_plugin_roots(Platform::Linux, &roots);
    completed(&catalog, false);
    let plugins = &catalog.plugins;
    let expected_count = if cfg!(unix) { 4 } else { 3 };
    assert_eq!(plugins.len(), expected_count);
    assert_eq!(plugins[0].name, "Trim Me");
    assert_eq!(plugins[1].name, "Tone");
    #[cfg(unix)]
    assert_eq!(plugins[2].name, plugins[2].plugin_id);
    let long = plugins.last().unwrap();
    assert_eq!(long.name, long.plugin_id);
    assert!(plugins
        .iter()
        .all(|p| p.format == Vst3 && valid_id(&p.plugin_id, 128)));
    assert!(!format!("{catalog:?}").contains("profile-scan-sentinel"));

    #[cfg(target_os = "linux")]
    assert!(plugins.iter().all(|p| p.name != "Hidden"));

    let empty = scan_audio_plugin_roots(Platform::Linux, &invalid);
    completed(&empty, false);
    assert!(empty.plugins.is_empty());
    assert_eq!(
        scan_audio_plugin_roots(Platform::Unsupported, &roots),
        AudioPluginCatalog {
            available: false,
            scanned: false,
            truncated: false,
            plugins: vec![],
        }
    );
}

#[test]
fn discovered_slot_is_dry_on_the_existing_mixer_path() {
    let fixture = TempDir::new();
    file(fixture.path().join("Tone.vst3"));
    let catalog = scan_audio_plugin_roots(Platform::Linux, &[root(Vst3, fixture.path())]);
    completed(&catalog, false);
    assert_eq!(rows(&catalog), [("Tone", Vst3)]);
    let plugin = &catalog.plugins[0];

    let source = AudioSourceConfig {
        kind: AudioSourceKind::Virtual,
        dsp_preset: DspPreset::Off,
        gain_db: 0.0,
        limiter_enabled: false,
        ..AudioSourceConfig::new("tone", "Test tone")
    };
    let mut dry = AudioMixer::new(48_000, 2);
    dry.add_source(source.clone()).unwrap();
    let mut with_slot = AudioMixer::new(48_000, 2);
    with_slot
        .add_source(AudioSourceConfig {
            plugin_chain: vec![AudioPluginSlot {
                id: "slot-a".into(),
                plugin_id: plugin.plugin_id.clone(),
                name: plugin.name.clone(),
                format: plugin.format,
                enabled: true,
                bypass_on_error: true,
                state_b64: None,
            }],
            ..source
        })
        .unwrap();

    let input = [0.125, -0.25, 0.375, -0.5];
    let dry_output = dry.process_source("tone", &input).unwrap();
    assert_eq!(dry_output, input);
    assert_eq!(
        with_slot.process_source("tone", &input).unwrap(),
        dry_output
    );
    let status = with_slot
        .audio_plugin_status()
        .slots
        .into_iter()
        .find(|row| row.source_id == "tone" && row.slot_id == "slot-a")
        .unwrap();
    assert_eq!(status.state, AudioPluginSlotState::Unavailable);
    assert_eq!(status.failure, Some(AudioPluginFailure::PluginUnavailable));
}
