use base64::{engine::general_purpose::STANDARD, Engine as _};
use flat_core::{PresetKind, Project, Slide, SubtitleEntry, SubtitleStyle};
use flat_output::SubtitleFormat;
use flat_render::BackendPreference;
use flat_studio::{
    engine::StudioEngine,
    whisper::{LiveSubtitleState, WhisperConfig, WhisperMode},
    whisper_models::{validate_whisper_download_url, TransportResponse},
};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Cursor, Read, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, Sender},
        Barrier,
    },
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const TINY_FILE: &str = "ggml-tiny.bin";
const TINY_MIN: u64 = 70_000_000;
const WAIT: Duration = Duration::from_secs(8);

#[allow(unused_mut)]
fn engine_with_models(models: &Path) -> StudioEngine {
    let mut engine = StudioEngine::new();
    engine.set_whisper_models_dir(models.to_path_buf());
    engine
}

#[allow(unused_mut)]
fn engine_with_exports(exports: &Path) -> StudioEngine {
    let mut engine = StudioEngine::new();
    engine.set_subtitle_export_dir(exports.to_path_buf());
    engine
}

fn contents(dir: &Path) -> Vec<PathBuf> {
    match fs::read_dir(dir) {
        Ok(entries) => {
            let mut paths: Vec<_> = entries.map(|entry| entry.unwrap().path()).collect();
            paths.sort();
            paths
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(error) => panic!("failed to read {}: {error}", dir.display()),
    }
}

fn body(reader: impl Read + Send + 'static, content_length: Option<u64>) -> TransportResponse {
    TransportResponse {
        status: 200,
        location: None,
        content_length,
        body: Box::new(reader),
    }
}

fn redirect(status: u16, location: &str) -> TransportResponse {
    TransportResponse {
        status,
        location: Some(location.into()),
        content_length: None,
        body: Box::new(io::empty()),
    }
}

// Stop just before the second read so the first chunk has been written and
// the engine has had a chance to publish its progress.
struct PausedBody {
    remaining: u64,
    first_read: bool,
    gate: Option<(Sender<()>, Receiver<()>)>,
}

impl Read for PausedBody {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        let max_read = if self.first_read {
            self.first_read = false;
            output.len().min(4)
        } else {
            if let Some((reached, resume)) = self.gate.take() {
                reached.send(()).map_err(io::Error::other)?;
                resume.recv_timeout(WAIT).map_err(io::Error::other)?;
            }
            output.len()
        };
        let amount = self.remaining.min(max_read as u64) as usize;
        output[..amount].fill(0x5a);
        self.remaining -= amount as u64;
        Ok(amount)
    }
}

#[test]
fn captions_theme4_download_url_policy_enforces_https_port_443_and_hf_allowlist() {
    for host in [
        "huggingface.co",
        "cdn-lfs.huggingface.co",
        "cdn-lfs-us-1.huggingface.co",
        "cdn-lfs-eu-1.huggingface.co",
        "cdn-lfs.hf.co",
        "cdn-lfs-us-1.hf.co",
        "cdn-lfs-eu-1.hf.co",
        "cas-bridge.xethub.hf.co",
        "transfer.xethub.hf.co",
        "cas-server.xethub.hf.co",
    ] {
        for port in ["", ":443"] {
            let url = validate_whisper_download_url(&format!("https://{host}{port}/model?token=x"))
                .unwrap();
            assert_eq!(url.host_str(), Some(host));
            assert_eq!(url.port_or_known_default(), Some(443));
        }
    }
    for url in [
        "http://huggingface.co/model",
        "file:///tmp/model",
        "https://huggingface.co:8443/model",
        "https://huggingface.co:80/model",
        "https://user@huggingface.co/model",
        "https://user:pass@huggingface.co/model",
        "https://huggingface.co/model#hash",
        "https://127.0.0.1/model",
        "https://[::1]/model",
        "https://huggingface.co.evil.test/model",
        "https://example.test/model",
        "https://huggingface.co./model",
        "https://huggingface.co/model name",
        "https://huggingface.co/mo\tdel",
        "https://huggingface.co/model\\name",
    ] {
        assert!(validate_whisper_download_url(url).is_err(), "{url:?}");
    }

    let tmp = tempfile::tempdir().unwrap();
    let models = tmp.path().join("models");
    let engine = engine_with_models(&models);
    let origin = "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-tiny.bin";
    let lfs = "https://cdn-lfs.hf.co/model";
    let xet = "https://cas-bridge.xethub.hf.co/asset";
    for bad_location in ["http://huggingface.co/model", "https://example.test/model"] {
        let mut visits = Vec::new();
        let result = engine.download_whisper_model_with_for_test("tiny", (4, 8), |url| {
            visits.push(url.to_owned());
            Ok(match visits.len() {
                1 => redirect(301, lfs),
                2 => redirect(307, xet),
                3 => redirect(308, bad_location),
                _ => panic!("unapproved redirect was fetched: {url}"),
            })
        });
        assert!(result.is_err(), "{bad_location}");
        assert_eq!(visits, [origin, lfs, xet]);
        assert!(contents(&models).is_empty());
    }

    let mut visits = Vec::new();
    let result = engine.download_whisper_model_with_for_test("tiny", (4, 8), |url| {
        visits.push(url.to_owned());
        assert!(visits.len() <= 6, "followed more than five redirects");
        Ok(redirect(302, &format!("/redirect-{}", visits.len())))
    });
    assert!(result.is_err());
    assert_eq!(visits[0], origin);
    assert_eq!(visits.len(), 6);
    for (index, url) in visits[1..].iter().enumerate() {
        assert_eq!(
            url,
            &format!("https://huggingface.co/redirect-{}", index + 1)
        );
    }
    assert!(contents(&models).is_empty());
}

#[test]
fn captions_theme4_model_catalog_rejects_unknown_and_traversal_ids() {
    let tmp = tempfile::tempdir().unwrap();
    let models = tmp.path().join("models");
    let engine = engine_with_models(&models);
    for id in [
        "",
        "TINY",
        "large",
        "../tiny",
        "ggml-tiny.bin",
        "tiny\x01",
        "tin\ny",
        " tiny",
        "tiny ",
        "tiny/base",
        "tiny\\base",
    ] {
        assert!(
            engine.download_whisper_model(id).is_err(),
            "download accepted {id:?}"
        );
        assert!(
            engine.delete_whisper_model(id).is_err(),
            "delete accepted {id:?}"
        );
        assert!(
            contents(tmp.path()).is_empty(),
            "invalid ID touched disk: {id:?}"
        );
    }
}

#[test]
fn captions_theme4_model_download_reports_progress_publishes_atomically_and_deletes() {
    let tmp = tempfile::tempdir().unwrap();
    let models = tmp.path().join("models");
    let target = models.join(TINY_FILE);
    let engine = engine_with_models(&models);
    let (reached, reached_rx) = mpsc::channel();
    let (resume, resume_rx) = mpsc::channel();
    thread::scope(|scope| {
        let worker = scope.spawn(|| {
            let mut gate = Some((reached, resume_rx));
            engine.download_whisper_model_with_for_test("tiny", (TINY_MIN, 85_000_000), |_| {
                Ok(body(
                    PausedBody {
                        remaining: TINY_MIN,
                        first_read: true,
                        gate: gate.take(),
                    },
                    Some(TINY_MIN),
                ))
            })
        });
        reached_rx
            .recv_timeout(WAIT)
            .expect("download did not reach the second read");
        let listing = engine.list_whisper_models().unwrap();
        let tiny = listing.iter().find(|model| model.id == "tiny").unwrap();
        assert!(tiny.downloading);
        assert!(tiny.downloaded_bytes > 0 && tiny.downloaded_bytes < TINY_MIN);
        assert_eq!(tiny.total_bytes, Some(TINY_MIN));
        assert!(!tiny.installed);
        assert_eq!(tiny.model_path, None);
        assert!(!target.exists());
        let staging = contents(&models);
        assert_eq!(staging.len(), 1);
        assert!(staging[0]
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with(".ggml-download-"));
        assert_eq!(staging[0].extension().unwrap(), "part");

        resume.send(()).unwrap();
        let published = worker.join().unwrap().unwrap();
        assert!(published.installed);
        assert!(!published.downloading);
        assert_eq!(published.installed_bytes, Some(TINY_MIN));
        assert_eq!(published.model_path.as_deref(), target.to_str());
    });
    assert_eq!(contents(&models), [target.clone()]);
    assert_eq!(fs::metadata(&target).unwrap().len(), TINY_MIN);
    let mut first = [0; 16];
    File::open(&target).unwrap().read_exact(&mut first).unwrap();
    assert_eq!(first, [0x5a; 16]);
    let tiny = engine
        .list_whisper_models()
        .unwrap()
        .into_iter()
        .find(|model| model.id == "tiny")
        .unwrap();
    assert!(tiny.installed);
    assert!(!tiny.downloading);
    engine.delete_whisper_model("tiny").unwrap();
    assert!(contents(&models).is_empty());
    let tiny = engine
        .list_whisper_models()
        .unwrap()
        .into_iter()
        .find(|model| model.id == "tiny")
        .unwrap();
    assert!(!tiny.installed && tiny.model_path.is_none() && tiny.installed_bytes.is_none());
}

#[test]
fn captions_theme4_model_download_rejects_truncated_and_oversized_streams_and_cleans_temp_files() {
    let tmp = tempfile::tempdir().unwrap();
    let models = tmp.path().join("models");
    let engine = engine_with_models(&models);
    for (name, length, declared) in [
        ("shorter than minimum", 7, None),
        ("shorter than Content-Length", 12, Some(16)),
        ("oversized Content-Length", 33, Some(33)),
        ("oversized without Content-Length", 64, None),
        ("oversized despite plausible Content-Length", 64, Some(16)),
    ] {
        let result = engine.download_whisper_model_with_for_test("tiny", (8, 32), |_| {
            Ok(body(Cursor::new(vec![0x5a; length]), declared))
        });
        assert!(result.is_err(), "{name}");
        assert!(
            contents(&models).is_empty(),
            "{name} left a target or staging file"
        );
        let tiny = engine
            .list_whisper_models()
            .unwrap()
            .into_iter()
            .find(|model| model.id == "tiny")
            .unwrap();
        assert_eq!(
            (
                tiny.installed,
                tiny.downloading,
                tiny.downloaded_bytes,
                tiny.total_bytes
            ),
            (false, false, 0, None),
            "{name}"
        );
    }

    engine
        .download_whisper_model_with_for_test("tiny", (8, 32), |_| {
            Ok(body(Cursor::new(b"complete model"), Some(14)))
        })
        .unwrap();
    assert_eq!(contents(&models), [models.join(TINY_FILE)]);
    assert_eq!(fs::read(models.join(TINY_FILE)).unwrap(), b"complete model");
}

fn cli_config(model: &Path) -> WhisperConfig {
    // No audio is fed to these sessions. The current test executable provides
    // an existing local binary path, with no Whisper installation required.
    WhisperConfig {
        mode: WhisperMode::Cli,
        binary_path: Some(std::env::current_exe().unwrap().to_str().unwrap().into()),
        model_path: Some(model.to_str().unwrap().into()),
        ..WhisperConfig::default()
    }
}

fn refuse_fetch(_url: &str) -> Result<TransportResponse, String> {
    panic!("fetch ran despite a conflicting filesystem entry")
}

#[test]
fn captions_theme4_model_manager_preserves_symlinks_rejects_in_use_delete_and_serializes_conflicts()
{
    let tmp = tempfile::tempdir().unwrap();
    let models = tmp.path().join("models");
    let target = models.join(TINY_FILE);
    let engine = engine_with_models(&models);

    fs::write(&models, b"parent sentinel").unwrap();
    assert!(engine
        .download_whisper_model_with_for_test("tiny", (4, 8), refuse_fetch)
        .is_err());
    assert!(engine.delete_whisper_model("tiny").is_err());
    assert_eq!(fs::read(&models).unwrap(), b"parent sentinel");
    fs::remove_file(&models).unwrap();

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let outside = tmp.path().join("outside");
        fs::create_dir(&outside).unwrap();
        let outside_model = outside.join(TINY_FILE);
        File::create(&outside_model)
            .unwrap()
            .set_len(TINY_MIN)
            .unwrap();
        for source in [&outside, &tmp.path().join("missing-parent")] {
            symlink(source, &models).unwrap();
            assert!(engine
                .download_whisper_model_with_for_test("tiny", (4, 8), refuse_fetch)
                .is_err());
            assert!(engine.delete_whisper_model("tiny").is_err());
            assert_eq!(fs::read_link(&models).unwrap(), *source);
            assert_eq!(contents(&outside), [outside_model.clone()]);
            fs::remove_file(&models).unwrap();
        }

        fs::create_dir(&models).unwrap();
        for source in [&outside_model, &tmp.path().join("missing-model")] {
            symlink(source, &target).unwrap();
            let tiny = engine
                .list_whisper_models()
                .unwrap()
                .into_iter()
                .find(|model| model.id == "tiny")
                .unwrap();
            assert!(!tiny.installed, "symlink reported as installed: {source:?}");
            assert!(engine
                .download_whisper_model_with_for_test("tiny", (4, 8), refuse_fetch)
                .is_err());
            assert!(engine.delete_whisper_model("tiny").is_err());
            assert_eq!(fs::read_link(&target).unwrap(), *source);
            assert_eq!(fs::metadata(&outside_model).unwrap().len(), TINY_MIN);
            assert_eq!(contents(&models), [target.clone()]);
            fs::remove_file(&target).unwrap();
        }
        fs::remove_dir(&models).unwrap();
    }

    fs::create_dir(&models).unwrap();
    fs::create_dir(&target).unwrap();
    let marker = target.join("sentinel");
    fs::write(&marker, b"directory sentinel").unwrap();
    assert!(engine
        .download_whisper_model_with_for_test("tiny", (4, 8), refuse_fetch)
        .is_err());
    assert!(engine.delete_whisper_model("tiny").is_err());
    assert_eq!(fs::read(marker).unwrap(), b"directory sentinel");
    fs::remove_dir_all(&target).unwrap();

    let mut model = File::create(&target).unwrap();
    model.write_all(b"regular file sentinel").unwrap();
    model.set_len(TINY_MIN).unwrap();
    drop(model);
    assert!(engine
        .download_whisper_model_with_for_test("tiny", (4, 8), refuse_fetch)
        .is_err());
    assert_eq!(fs::metadata(&target).unwrap().len(), TINY_MIN);
    let mut prefix = [0; 21];
    File::open(&target)
        .unwrap()
        .read_exact(&mut prefix)
        .unwrap();
    assert_eq!(&prefix, b"regular file sentinel");

    let status = engine
        .start_whisper_subtitles(cli_config(&models.join(".").join(TINY_FILE)))
        .unwrap();
    assert!(status.running);
    assert_eq!(status.mode, Some(WhisperMode::Cli));
    assert!(engine.delete_whisper_model("tiny").is_err());
    assert_eq!(fs::metadata(&target).unwrap().len(), TINY_MIN);
    assert!(!engine.stop_whisper_subtitles().running);
    engine.delete_whisper_model("tiny").unwrap();
    assert!(contents(&models).is_empty());

    let (reached, reached_rx) = mpsc::channel();
    let (resume, resume_rx) = mpsc::channel();
    thread::scope(|scope| {
        let worker = scope.spawn(|| {
            let mut gate = Some((reached, resume_rx));
            engine.download_whisper_model_with_for_test("tiny", (4, 32), |_| {
                Ok(body(
                    PausedBody {
                        remaining: 14,
                        first_read: true,
                        gate: gate.take(),
                    },
                    Some(14),
                ))
            })
        });
        reached_rx.recv_timeout(WAIT).unwrap();
        assert!(engine
            .download_whisper_model_with_for_test("tiny", (4, 32), refuse_fetch)
            .is_err());
        assert!(engine.delete_whisper_model("tiny").is_err());
        assert!(!target.exists());
        assert_eq!(contents(&models).len(), 1);
        resume.send(()).unwrap();
        worker.join().unwrap().unwrap();
    });
    assert_eq!(contents(&models), [target.clone()]);
    assert_eq!(fs::read(target).unwrap(), [0x5a; 14]);
}

fn epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

fn subtitle(text: &str, start_ms: u64) -> SubtitleEntry {
    SubtitleEntry {
        id: text.chars().take(24).collect(),
        start_ms,
        end_ms: start_ms + 5_000,
        text: text.into(),
        language: Some("ja".into()),
        translation: None,
        speaker: None,
    }
}

fn exported_text(engine: &StudioEngine, expected_count: usize) -> String {
    let result = engine.export_subtitles(SubtitleFormat::Srt, None).unwrap();
    assert_eq!(result.cue_count, expected_count);
    fs::read_to_string(result.path).unwrap()
}

fn preview_pixels(engine: &StudioEngine) -> image::RgbImage {
    let preview = engine.render_preview_frame(false).unwrap();
    let jpeg = preview
        .data_url
        .strip_prefix("data:image/jpeg;base64,")
        .unwrap();
    image::load_from_memory(&STANDARD.decode(jpeg).unwrap())
        .unwrap()
        .into_rgb8()
}

#[test]
fn captions_theme4_subtitle_history_survives_clear_stop_and_live_style_change_and_resets_on_project_replace(
) {
    let tmp = tempfile::tempdir().unwrap();
    let engine = engine_with_exports(tmp.path());
    engine.select_renderer_backend(BackendPreference::ForceSoftware);
    let mut project = Project::default();
    project.canvas_width = 320;
    project.canvas_height = 180;
    project.dual_canvas.landscape.width = 320;
    project.dual_canvas.landscape.height = 180;
    let mut slide = Slide::new("caption", "Caption");
    slide.background = "#ded8c4".into();
    project.slides = vec![slide];
    let project_json = project.to_json().unwrap();
    engine.import_project_json(&project_json).unwrap();

    // Bracket the public calls with the same wall clock used to timestamp
    // native cues. Retry only if a tick interrupted the setup.
    let kept = "同じミリ秒の字幕";
    let mut same_millisecond = false;
    for _ in 0..128 {
        let input = subtitle(kept, 0);
        let before = epoch_ms();
        let pushed = engine.push_subtitle(SubtitleEntry {
            start_ms: before,
            end_ms: before + 5_000,
            ..input
        });
        engine.clear_subtitle();
        if epoch_ms() == before && pushed.start_ms == before {
            same_millisecond = true;
            break;
        }
        engine.import_project_json(&project_json).unwrap();
    }
    assert!(
        same_millisecond,
        "could not exercise push and clear in a single millisecond"
    );
    assert!(exported_text(&engine, 1).contains(kept));

    let model = tmp.path().join(TINY_FILE);
    File::create(&model).unwrap().set_len(TINY_MIN).unwrap();
    assert!(
        engine
            .start_whisper_subtitles(cli_config(&model))
            .unwrap()
            .running
    );
    let second = "書き出しまで残る字幕";
    engine.push_subtitle(subtitle(second, epoch_ms()));
    let classic = preview_pixels(&engine);
    assert_eq!(
        engine.set_subtitle_style(SubtitleStyle::Cinema).unwrap(),
        SubtitleStyle::Cinema
    );
    assert_eq!(engine.get_project().subtitle_style, SubtitleStyle::Cinema);
    let cinema = preview_pixels(&engine);
    assert_eq!(classic.dimensions(), cinema.dimensions());
    assert!(
        classic.as_raw() != cinema.as_raw(),
        "live style selection did not change preview pixels"
    );
    assert!(
        matches!(engine.get_whisper_status().live_subtitle, LiveSubtitleState::Live { entry } if entry.text == second)
    );
    let after_style = exported_text(&engine, 2);
    assert!(after_style.contains(kept) && after_style.contains(second));
    assert!(!engine.stop_whisper_subtitles().running);
    let after_stop = exported_text(&engine, 2);
    assert!(after_stop.contains(kept) && after_stop.contains(second));

    engine.import_project_json(&project_json).unwrap();
    assert!(engine.export_subtitles(SubtitleFormat::Srt, None).is_err());
    engine.push_subtitle(subtitle("preset replacement", epoch_ms()));
    assert!(exported_text(&engine, 1).contains("preset replacement"));
    engine.apply_preset(PresetKind::TalkCamera).unwrap();
    assert!(engine.export_subtitles(SubtitleFormat::Srt, None).is_err());
}

fn explicit_export(engine: &StudioEngine, path: &Path) -> Result<(), String> {
    engine
        .export_subtitles(SubtitleFormat::Srt, Some(path.to_str().unwrap().into()))
        .map(|_| ())
}

#[test]
fn captions_theme4_export_subtitles_rejects_empty_history_and_protects_existing_and_concurrent_targets(
) {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let engine = engine_with_exports(dir);
    let explicit = dir.join("explicit.srt");
    for text in [None, Some("  \r\n\t\u{0001}\u{0085} ")] {
        if let Some(text) = text {
            engine.push_subtitle(subtitle(text, epoch_ms()));
            engine.clear_subtitle();
        }
        assert!(explicit_export(&engine, &explicit).is_err());
        assert!(engine.export_subtitles(SubtitleFormat::Vtt, None).is_err());
        assert!(contents(dir).is_empty());
    }

    let start = 1_796_000_000_000;
    let mut entry = subtitle("字幕 & <猫>", start);
    entry.translation = Some("English --> translation".into());
    engine.push_subtitle(entry);
    for path in [
        dir.join("wrong.vtt"),
        dir.join("missing").join("file.srt"),
        dir.join("control\x01.srt"),
    ] {
        assert!(explicit_export(&engine, &path).is_err(), "{path:?}");
        assert!(contents(dir).is_empty());
    }
    assert!(engine
        .export_subtitles(SubtitleFormat::Srt, Some(" ".into()))
        .is_err());
    assert!(contents(dir).is_empty());

    let existing = dir.join("existing.srt");
    let directory = dir.join("directory.srt");
    fs::write(&existing, b"keep these bytes").unwrap();
    fs::create_dir(&directory).unwrap();
    fs::write(directory.join("child"), b"keep this child").unwrap();
    let before = contents(dir);
    assert!(explicit_export(&engine, &existing).is_err());
    assert!(explicit_export(&engine, &directory).is_err());
    assert_eq!(fs::read(&existing).unwrap(), b"keep these bytes");
    assert_eq!(
        fs::read(directory.join("child")).unwrap(),
        b"keep this child"
    );
    assert_eq!(contents(dir), before);

    #[cfg(unix)]
    {
        let dangling = dir.join("dangling.srt");
        let missing = dir.join("symlink-target");
        std::os::unix::fs::symlink(&missing, &dangling).unwrap();
        let before = contents(dir);
        assert!(explicit_export(&engine, &dangling).is_err());
        assert_eq!(fs::read_link(dangling).unwrap(), missing);
        assert!(!missing.exists());
        assert_eq!(contents(dir), before);
    }

    let mut published = Vec::new();
    for (format, extension, header, cue) in [
        (
            SubtitleFormat::Srt,
            "srt",
            "1\n00:00:00,000 --> ",
            "\n字幕 & <猫>\nEnglish --> translation\n\n",
        ),
        (
            SubtitleFormat::Vtt,
            "vtt",
            "WEBVTT\n\n00:00:00.000 --> ",
            "\n字幕 &amp; &lt;猫&gt;\nEnglish --&gt; translation\n\n",
        ),
    ] {
        for _ in 0..2 {
            let result = engine.export_subtitles(format.clone(), None).unwrap();
            let path = PathBuf::from(result.path);
            assert_eq!(result.cue_count, 1);
            assert_eq!(path.parent(), Some(dir));
            assert_eq!(path.extension().unwrap(), extension);
            assert!(path
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with("subtitles-"));
            assert!(published.iter().all(|(prior, _)| prior != &path));
            let bytes = fs::read_to_string(&path).unwrap();
            assert!(
                bytes.starts_with(header) && bytes.ends_with(cue),
                "{bytes:?}"
            );
            published.push((path, bytes));
        }
    }
    for (path, bytes) in published {
        assert_eq!(fs::read_to_string(path).unwrap(), bytes);
    }

    // Observe the staged file before creating the competitor. Several attempts
    // allow for the scheduler missing the short create-to-publish window.
    engine.push_subtitle(subtitle(
        &"race caption payload ".repeat(450_000),
        start + 1_000,
    ));
    let race = dir.join("race");
    fs::create_dir(&race).unwrap();
    let target = race.join("competing.srt");
    let mut competed_during_staging = false;
    for _ in 0..8 {
        let done = AtomicBool::new(false);
        let ready = Barrier::new(2);
        let (result, claimed) = thread::scope(|scope| {
            let competitor = scope.spawn(|| {
                ready.wait();
                while !done.load(Ordering::Acquire) {
                    if contents(&race).iter().any(|path| path != &target) {
                        match OpenOptions::new()
                            .write(true)
                            .create_new(true)
                            .open(&target)
                        {
                            Ok(mut file) => {
                                file.write_all(b"concurrent writer").unwrap();
                                return true;
                            }
                            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                                return false
                            }
                            Err(error) => panic!("competing write failed: {error}"),
                        }
                    }
                    thread::yield_now();
                }
                false
            });
            ready.wait();
            let result = explicit_export(&engine, &target);
            done.store(true, Ordering::Release);
            (result, competitor.join().unwrap())
        });
        if claimed {
            assert!(result.is_err(), "export replaced the competing destination");
            assert_eq!(fs::read(&target).unwrap(), b"concurrent writer");
            assert_eq!(contents(&race), [target.clone()]);
            competed_during_staging = true;
            break;
        }
        result.expect("export failed without a competing writer");
        assert_eq!(contents(&race), [target.clone()]);
        fs::remove_file(&target).unwrap();
    }
    assert!(
        competed_during_staging,
        "could not schedule the competing write during staging"
    );
}
