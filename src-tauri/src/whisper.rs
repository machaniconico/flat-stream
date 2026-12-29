use crate::{
    chat::loopback_authority,
    engine::{epoch_ms, err, lock, StudioResult, StudioState},
};
use flat_core::SubtitleEntry;
use serde::{Deserialize, Serialize};
use std::{
    io::{Read, Seek, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{sync_channel, SyncSender},
        Arc, Mutex, OnceLock,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WhisperMode {
    Cli,
    Server,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TranslationProvider {
    #[default]
    Off,
    OpenAiCompatible,
    DeepL,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct TranslationConfig {
    pub provider: TranslationProvider,
    pub target_language: String,
    pub endpoint_url: Option<String>,
    pub model: Option<String>,
    #[serde(skip_serializing)]
    pub api_key: Option<String>,
    pub timeout_ms: u64,
}

impl std::fmt::Debug for TranslationConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TranslationConfig")
            .field("provider", &self.provider)
            .field("timeout_ms", &self.timeout_ms)
            .finish_non_exhaustive()
    }
}

impl Default for TranslationConfig {
    fn default() -> Self {
        Self {
            provider: TranslationProvider::Off,
            target_language: "en".into(),
            endpoint_url: None,
            model: None,
            api_key: None,
            timeout_ms: 5000,
        }
    }
}

impl TranslationConfig {
    fn validate(&mut self) -> StudioResult<()> {
        self.timeout_ms = self.timeout_ms.clamp(500, 15_000);
        if !(2..=10).contains(&self.target_language.len())
            || !self
                .target_language
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-')
        {
            return Err("Invalid translation language".into());
        }
        let default_url = match self.provider {
            TranslationProvider::Off => return Ok(()),
            TranslationProvider::OpenAiCompatible => {
                if self.model.as_deref().is_none_or(|m| m.trim().is_empty()) {
                    self.model = Some("llama3.2".into());
                }
                "http://127.0.0.1:11434/v1/chat/completions"
            }
            TranslationProvider::DeepL => "https://api-free.deepl.com/v2/translate",
        };
        let url = self.endpoint_url.as_deref().unwrap_or(default_url);
        let invalid = "Invalid translation endpoint";
        if url.contains(['\\', '#']) || url.chars().any(|c| c.is_control() || c.is_whitespace()) {
            return Err(invalid.into());
        }
        let parsed = tauri::Url::parse(url).map_err(|_| invalid)?;
        if !parsed.username().is_empty() || parsed.password().is_some() || !parsed.has_host() {
            return Err(invalid.into());
        }
        self.endpoint_url = Some(if let Some(rest) = url.strip_prefix("http://") {
            let authority = rest.split(['/', '?']).next().unwrap_or_default();
            let host = match authority {
                "localhost" | "127.0.0.1" | "[::1]" => format!("{authority}:80"),
                _ => authority.to_owned(),
            };
            let local = loopback_authority(&host).ok_or(invalid)?;
            format!("http://{local}{}", &rest[authority.len()..])
        } else if url.starts_with("https://") && !url.starts_with("https:///") {
            parsed.into()
        } else {
            return Err(invalid.into());
        });
        if self
            .api_key
            .as_deref()
            .is_some_and(|s| s.chars().any(char::is_control))
        {
            return Err("Invalid translation API key".into());
        }
        Ok(())
    }
}

fn translate_text(
    config: &TranslationConfig,
    text: &str,
    send: impl FnOnce(ureq::Request, &[u8]) -> StudioResult<ureq::Response>,
) -> StudioResult<Option<String>> {
    use serde_json::json;
    let (body, auth, path) = match config.provider {
        TranslationProvider::Off => return Ok(None),
        TranslationProvider::OpenAiCompatible => (
            json!({
                "model": config.model,
                "stream": false,
                "messages": [
                    {"role":"system","content":format!("Translate the subtitle into {}. Return only the translation.", config.target_language)},
                    {"role":"user","content":text}
                ]
            }),
            "Bearer",
            "/choices/0/message/content",
        ),
        TranslationProvider::DeepL => (
            json!({"text":[text], "target_lang":config.target_language.to_ascii_uppercase()}),
            "DeepL-Auth-Key",
            "/translations/0/text",
        ),
    };
    let agent = ureq::AgentBuilder::new()
        .redirects(0)
        .try_proxy_from_env(false)
        .timeout(Duration::from_millis(config.timeout_ms))
        .build();
    let mut request = agent
        .post(
            config
                .endpoint_url
                .as_deref()
                .ok_or("Missing translation endpoint")?,
        )
        .set("Content-Type", "application/json");
    let key = config.api_key.as_deref().filter(|s| !s.is_empty());
    if let Some(key) = key {
        request = request.set("Authorization", &format!("{auth} {key}"));
    }
    // Transport errors and provider bodies can echo credentials.
    let response =
        send(request, body.to_string().as_bytes()).map_err(|_| "Translation request failed")?;
    if !(200..300).contains(&response.status()) {
        return Err("Translation request failed".into());
    }
    let invalid = "Invalid translation response";
    let data: serde_json::Value =
        serde_json::from_reader(response.into_reader().take(1024 * 1024)).map_err(|_| invalid)?;
    let raw = data.pointer(path).and_then(|v| v.as_str()).ok_or(invalid)?;
    if key.is_some_and(|key| raw.contains(key)) {
        return Err(invalid.into());
    }
    let mut line = raw.trim();
    for (open, close) in [('"', '"'), ('\'', '\''), ('「', '」'), ('『', '』'), ('“', '”')] {
        if let Some(inner) = line.strip_prefix(open).and_then(|s| s.strip_suffix(close)) {
            if !inner.contains([open, close]) {
                line = inner;
                break;
            }
        }
    }
    let line = line.split_whitespace().collect::<Vec<_>>().join(" ");
    Ok((!line.is_empty()).then_some(line))
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct WhisperConfig {
    pub mode: WhisperMode,
    pub binary_path: Option<String>,
    pub model_path: Option<String>,
    pub server_url: Option<String>,
    pub language: String,
    pub speaker: Option<String>,
    pub segment_seconds: f32,
    pub vad_threshold_db: f32,
    #[serde(default)]
    pub translation: Option<TranslationConfig>,
}

impl Default for WhisperConfig {
    fn default() -> Self {
        Self {
            mode: WhisperMode::Cli,
            binary_path: None,
            model_path: None,
            server_url: None,
            language: "ja".into(),
            speaker: Some("配信者".into()),
            segment_seconds: 3.0,
            vad_threshold_db: -45.0,
            translation: None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "lowercase")]
pub enum LiveSubtitleState {
    #[default]
    Slide,
    Live {
        entry: SubtitleEntry,
    },
    Cleared,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WhisperStatus {
    pub running: bool,
    pub mode: Option<WhisperMode>,
    pub language: String,
    pub last_transcript: Option<String>,
    #[serde(default)]
    pub last_translation: Option<String>,
    #[serde(default)]
    pub translation_error: Option<String>,
    #[serde(default)]
    pub translation_target_language: Option<String>,
    pub segments_processed: u64,
    pub last_error: Option<String>,
    pub cli_available: bool,
    #[serde(default)]
    pub live_subtitle: LiveSubtitleState,
}

fn local_url(url: &str) -> Option<String> {
    if url.contains(['\\', '#']) || url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return None;
    }
    let rest = url.strip_prefix("http://")?;
    let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
    let (_, port) = authority.rsplit_once(':')?;
    if !port.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(format!("http://{}/{path}", loopback_authority(authority)?))
}

impl WhisperConfig {
    fn validate(&mut self) -> StudioResult<()> {
        if !(2..=8).contains(&self.language.len())
            || !self.language.bytes().all(|b| b.is_ascii_alphabetic())
        {
            return Err("Invalid Whisper language".into());
        }
        if !self.segment_seconds.is_finite() || !self.vad_threshold_db.is_finite() {
            return Err("Invalid Whisper audio settings".into());
        }
        self.segment_seconds = self.segment_seconds.clamp(1.5, 15.0);
        self.vad_threshold_db = self.vad_threshold_db.clamp(-80.0, -5.0);
        self.speaker = self
            .speaker
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        if let Some(translation) = &mut self.translation {
            translation.validate()?;
        }
        match self.mode {
            WhisperMode::Cli => {
                let model = self.model_path.as_deref().unwrap_or_default();
                if model.trim().is_empty()
                    || model.chars().any(char::is_control)
                    || !Path::new(model).is_file()
                {
                    return Err("Whisper requires an existing model file".into());
                }
                if let Some(binary) = &self.binary_path {
                    if binary.trim().is_empty() || binary.chars().any(char::is_control) {
                        return Err("Invalid Whisper executable".into());
                    }
                }
            }
            WhisperMode::Server => {
                self.server_url = Some(
                    self.server_url
                        .as_deref()
                        .and_then(local_url)
                        .ok_or("Whisper requires a loopback HTTP URL with a port")?,
                );
            }
        }
        Ok(())
    }
}

fn apply_no_window(cmd: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    #[cfg(not(windows))]
    let _ = cmd;
}

pub fn detect_whisper_cli() -> Option<String> {
    static CLI: OnceLock<Option<String>> = OnceLock::new();
    CLI.get_or_init(|| {
        ["whisper-cli", "whisper"]
            .into_iter()
            .map(|name| format!("{name}{}", std::env::consts::EXE_SUFFIX))
            .find(|name| {
                let mut cmd = Command::new(name);
                apply_no_window(&mut cmd);
                let Ok(child) = cmd
                    .arg("--help")
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                else {
                    return false;
                };
                let started = Instant::now();
                wait_for_cli(child, || started.elapsed() >= Duration::from_secs(3)).is_ok()
            })
    })
    .clone()
}

pub fn rms_db(samples: &[f32]) -> f32 {
    flat_audio::rms_db(samples).max(-100.0)
}

fn mono(frame: &[f32]) -> f32 {
    frame
        .iter()
        .copied()
        .map(flat_audio::sanitize_sample)
        .sum::<f32>()
        / frame.len() as f32
}

pub fn encode_wav_pcm16_mono_16k(samples: &[f32], sample_rate: u32, channels: u16) -> Vec<u8> {
    let width = usize::from(channels.max(1));
    let frames = samples.len() / width;
    let rate = u64::from(sample_rate);
    let count = if rate == 0 || channels == 0 {
        0
    } else {
        (frames as u64 * 16_000 + rate / 2) / rate
    };
    let data_size = (count * 2) as u32;
    let mut wav = Vec::with_capacity(44 + data_size as usize);
    wav.extend(b"RIFF");
    wav.extend((36 + data_size).to_le_bytes());
    wav.extend(b"WAVEfmt ");
    wav.extend(16u32.to_le_bytes());
    wav.extend(1u16.to_le_bytes());
    wav.extend(1u16.to_le_bytes());
    wav.extend(16000u32.to_le_bytes());
    wav.extend(32000u32.to_le_bytes());
    wav.extend(2u16.to_le_bytes());
    wav.extend(16u16.to_le_bytes());
    wav.extend(b"data");
    wav.extend(data_size.to_le_bytes());
    let sample = |i: usize| mono(&samples[i * width..(i + 1) * width]);
    for i in 0..count {
        let position = i * rate;
        let index = (position / 16000) as usize;
        let fraction = (position % 16000) as f32 / 16000.0;
        let a = sample(index);
        let b = sample((index + 1).min(frames - 1));
        let value = (a + (b - a) * fraction).clamp(-1.0, 1.0);
        wav.extend(((value * 32768.0).round() as i16).to_le_bytes());
    }
    wav
}

pub fn clean_whisper_transcript(raw: &str) -> Option<String> {
    let mut text = String::new();
    for line in raw.lines().map(str::trim) {
        let line = line
            .strip_prefix('[')
            .and_then(|s| s.split_once(']'))
            .filter(|(prefix, _)| {
                prefix.contains("-->") && prefix.starts_with(|c: char| c.is_ascii_digit())
            })
            .map_or(line, |(_, rest)| rest.trim());
        if [
            "[BLANK_AUDIO]",
            "[Silence]",
            "(音楽)",
            "(拍手)",
            "[music]",
            "[applause]",
        ]
        .iter()
        .any(|marker| line.eq_ignore_ascii_case(marker))
        {
            continue;
        }
        for word in line.split_whitespace() {
            if !text.is_empty() {
                text.push(' ');
            }
            text.push_str(word);
        }
    }
    let text: String = text.chars().take(240).collect();
    (!text.is_empty()).then_some(text)
}

fn wait_for_cli(mut child: Child, cancelled: impl Fn() -> bool) -> StudioResult<()> {
    loop {
        let message = match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(status)) => return Err(format!("Whisper exited with {status}")),
            Ok(None) if !cancelled() => {
                thread::park_timeout(Duration::from_millis(25));
                continue;
            }
            Ok(None) => "Whisper stopped".into(),
            Err(error) => err(error),
        };
        let _ = child.kill();
        let _ = child.wait();
        return Err(message);
    }
}

fn cli(config: &WhisperConfig, wav: &[u8], stop: &AtomicBool) -> StudioResult<String> {
    let mut file = tempfile::Builder::new()
        .prefix("flat-whisper-")
        .suffix(".wav")
        .tempfile_in(std::env::temp_dir())
        .map_err(err)?;
    file.write_all(wav).map_err(err)?;
    let path = file.into_temp_path();
    // A file avoids a full stdout pipe blocking the child while polling for cancellation.
    let mut output = tempfile::tempfile().map_err(err)?;
    let mut cmd = Command::new(
        config
            .binary_path
            .as_deref()
            .ok_or("Missing Whisper executable")?,
    );
    apply_no_window(&mut cmd);
    let child = cmd
        .arg("-m")
        .arg(
            config
                .model_path
                .as_deref()
                .ok_or("Missing Whisper model")?,
        )
        .arg("-l")
        .arg(&config.language)
        .arg("-f")
        .arg(&path)
        .arg("-nt")
        .stdin(Stdio::null())
        .stdout(output.try_clone().map_err(err)?)
        .stderr(Stdio::null())
        .spawn()
        .map_err(err)?;
    wait_for_cli(child, || stop.load(Ordering::Acquire))?;
    output.rewind().map_err(err)?;
    let mut text = String::new();
    output
        .take(1024 * 1024)
        .read_to_string(&mut text)
        .map_err(err)?;
    Ok(text)
}

fn server(
    config: &WhisperConfig,
    wav: &[u8],
    send: impl FnOnce(ureq::Request, &[u8]) -> StudioResult<ureq::Response>,
) -> StudioResult<String> {
    let url = config
        .server_url
        .as_deref()
        .ok_or("Missing Whisper endpoint")?;
    let boundary = "----FlatStreamWhisperBoundary";
    let mut body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"response_format\"\r\n\r\njson\r\n\
         --{boundary}\r\nContent-Disposition: form-data; name=\"language\"\r\n\r\n{}\r\n\
         --{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"audio.wav\"\r\nContent-Type: audio/wav\r\n\r\n",config.language).into_bytes();
    body.extend_from_slice(wav);
    write!(body, "\r\n--{boundary}--\r\n").map_err(err)?;
    let agent = ureq::AgentBuilder::new()
        .redirects(0)
        .try_proxy_from_env(false)
        .timeout(Duration::from_secs(20))
        .build();
    let request = agent.post(url).set(
        "Content-Type",
        &format!("multipart/form-data; boundary={boundary}"),
    );
    let response = send(request, &body)?;
    if !(200..300).contains(&response.status()) {
        return Err(format!("Whisper HTTP {}", response.status()));
    }
    let mut raw = String::new();
    response
        .into_reader()
        .take(1024 * 1024)
        .read_to_string(&mut raw)
        .map_err(err)?;
    if raw.trim_start().starts_with('{') {
        #[derive(Deserialize)]
        struct Transcript {
            text: String,
        }
        serde_json::from_str::<Transcript>(&raw)
            .map(|t| t.text)
            .map_err(|_| "Invalid Whisper response".into())
    } else {
        Ok(raw)
    }
}

struct Segment {
    generation: u64,
    samples: Vec<f32>,
    rate: u32,
    end_ms: u64,
}

// Tap the mixer's existing reads so recording and transcription never compete
// for the same capture buffer. Keep at most one pending segment under load.
pub(crate) struct AudioTap {
    generation: u64,
    tx: SyncSender<Segment>,
    seconds: f32,
    samples: Vec<f32>,
}

impl AudioTap {
    pub(crate) fn reset(&mut self) {
        self.samples.clear();
        self.generation += 1;
    }

    pub(crate) fn feed(
        &mut self,
        audio: Option<&[f32]>,
        count: usize,
        rate: u32,
        channels: u16,
        now: u64,
    ) {
        let size = (rate as f32 * self.seconds).round() as usize;
        let width = usize::from(channels);
        let mut remaining = count / width;
        while remaining > 0 {
            let n = remaining.min(size - self.samples.len());
            if let Some(input) = audio {
                let start = count - remaining * width;
                self.samples.extend(
                    input[start..start + n * width]
                        .chunks_exact(width)
                        .map(mono),
                );
            } else {
                self.samples.resize(self.samples.len() + n, 0.0);
            }
            remaining -= n;
            if self.samples.len() == size {
                let _ = self.tx.try_send(Segment {
                    generation: self.generation,
                    samples: std::mem::take(&mut self.samples),
                    rate,
                    end_ms: now.saturating_sub(remaining as u64 * 1000 / u64::from(rate)),
                });
            }
        }
    }
}

#[derive(Default)]
pub(crate) struct WhisperManager {
    pub(crate) downloads: std::collections::HashMap<PathBuf, (u64, Option<u64>)>,
    active_model: Option<(PathBuf, Option<PathBuf>)>,
    status: Arc<Mutex<WhisperStatus>>,
    worker: Option<(Arc<AtomicBool>, JoinHandle<()>)>,
}

fn model_identity(path: &Path) -> (PathBuf, Option<PathBuf>) {
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_owned());
    (absolute, path.canonicalize().ok())
}

impl WhisperManager {
    pub(crate) fn using_model(&self, path: &Path) -> bool {
        self.active_model.as_ref().is_some_and(|(active, canonical)| {
            let (target, resolved) = model_identity(path);
            active == &target || (resolved.is_some() && resolved == *canonical)
        })
    }

    pub(crate) fn start(
        &mut self,
        config: WhisperConfig,
        scene: Arc<Mutex<StudioState>>,
    ) -> StudioResult<WhisperStatus> {
        self.start_with(config, scene, |req, bytes| {
            req.send_bytes(bytes).map_err(|e| match e {
                ureq::Error::Status(code, _) => format!("Whisper HTTP {code}"),
                ureq::Error::Transport(_) => "Whisper request failed".into(),
            })
        })
    }

    fn start_with(
        &mut self,
        mut config: WhisperConfig,
        scene: Arc<Mutex<StudioState>>,
        send: impl Fn(ureq::Request, &[u8]) -> StudioResult<ureq::Response> + Send + 'static,
    ) -> StudioResult<WhisperStatus> {
        self.stop();
        config.validate()?;
        let active_model = if config.mode == WhisperMode::Cli {
            let path = Path::new(config.model_path.as_deref().unwrap_or_default());
            let identity = model_identity(path);
            if self.downloads.keys().any(|p| model_identity(p).0 == identity.0) {
                return Err("Model download in progress".into());
            }
            Some(identity)
        } else {
            None
        };
        let detected = detect_whisper_cli();
        let cli_available = detected.is_some();
        if config.mode == WhisperMode::Cli && config.binary_path.is_none() {
            config.binary_path =
                Some(detected.ok_or("Cannot find whisper-cli or whisper on PATH")?);
        }
        let status = Arc::new(Mutex::new(WhisperStatus {
            running: true,
            mode: Some(config.mode),
            language: config.language.clone(),
            cli_available,
            translation_target_language: config
                .translation
                .as_ref()
                .filter(|c| c.provider != TranslationProvider::Off)
                .map(|c| c.target_language.clone()),
            ..Default::default()
        }));
        let stop = Arc::new(AtomicBool::new(false));
        let session = Session {
            scene,
            status: status.clone(),
            stop: stop.clone(),
        };
        let handle = thread::Builder::new()
            .name("studio-whisper".into())
            .spawn(move || {
                session.run(config, send);
                lock(&session.status).running = false;
            })
            .map_err(err)?;
        self.active_model = active_model;
        self.worker = Some((stop, handle));
        self.status = status;
        Ok(self.status())
    }

    pub(crate) fn status(&self) -> WhisperStatus {
        let mut status = lock(&self.status).clone();
        if status.mode.is_none() {
            status.cli_available = detect_whisper_cli().is_some();
        }
        status
    }

    pub(crate) fn stop(&mut self) -> WhisperStatus {
        if let Some((stop, handle)) = self.worker.take() {
            stop.store(true, Ordering::Release);
            handle.thread().unpark();
            if handle.join().is_err() {
                let mut status = lock(&self.status);
                status.running = false;
                status.last_error = Some("Whisper worker failed".into());
            }
        }
        self.active_model = None;
        lock(&self.status).clone()
    }
}

impl Drop for WhisperManager {
    fn drop(&mut self) {
        self.stop();
    }
}

struct Session {
    scene: Arc<Mutex<StudioState>>,
    status: Arc<Mutex<WhisperStatus>>,
    stop: Arc<AtomicBool>,
}

impl Session {
    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }

    fn run(
        &self,
        config: WhisperConfig,
        send: impl Fn(ureq::Request, &[u8]) -> StudioResult<ureq::Response> + Send,
    ) {
        let (tx, rx) = sync_channel(1);
        let seconds = config.segment_seconds;
        thread::scope(|scope| {
            let inference = scope.spawn(move || {
                for segment in rx {
                    if self.stopped() {
                        break;
                    }
                    self.process(&config, segment, &send);
                }
            });
            lock(&self.scene).whisper_tap = Some(AudioTap {
                generation: 0,
                tx,
                seconds,
                samples: Vec::new(),
            });
            while !self.stopped() && !inference.is_finished() {
                thread::park_timeout(Duration::from_millis(100));
                if self.stopped() {
                    break;
                }
                let result = lock(&self.scene).mix_for_whisper();
                if let Err(message) = result {
                    lock(&self.status).last_error = Some(message);
                }
            }
            // Closing the only sender also wakes an idle inference thread.
            lock(&self.scene).whisper_tap = None;
            inference.thread().unpark();
        });
    }

    fn process(
        &self,
        config: &WhisperConfig,
        segment: Segment,
        send: impl Fn(ureq::Request, &[u8]) -> StudioResult<ureq::Response>,
    ) {
        if rms_db(&segment.samples) < config.vad_threshold_db {
            return;
        }
        let wav = encode_wav_pcm16_mono_16k(&segment.samples, segment.rate, 1);
        let result = match config.mode {
            WhisperMode::Cli => cli(config, &wav, &self.stop),
            WhisperMode::Server => server(config, &wav, &send),
        };
        let raw = match result {
            Ok(raw) => raw,
            Err(message) => {
                if !self.stopped() {
                    lock(&self.status).last_error = Some(message);
                }
                return;
            }
        };
        let Some(text) = clean_whisper_transcript(&raw) else {
            return;
        };
        // Never hold the scene lock during HTTP requests.
        let (translation, translation_error) = match &config.translation {
            Some(cfg) if cfg.provider != TranslationProvider::Off => {
                if self.stopped()
                    || lock(&self.scene)
                        .whisper_tap
                        .as_ref()
                        .is_none_or(|tap| tap.generation != segment.generation)
                {
                    return;
                }
                match translate_text(cfg, &text, send) {
                    Ok(line) => (line, None),
                    Err(message) => (None, Some(message)),
                }
            }
            _ => (None, None),
        };
        let mut scene = lock(&self.scene);
        // Project replacement or format changes invalidate queued and in-flight audio.
        if self.stopped()
            || scene
                .whisper_tap
                .as_ref()
                .is_none_or(|tap| tap.generation != segment.generation)
        {
            return;
        }
        let end_ms = segment.end_ms;
        scene.push_whisper(
            SubtitleEntry {
                start_ms: end_ms.saturating_sub((config.segment_seconds * 1000.0).round() as u64),
                end_ms,
                text: text.clone(),
                translation: translation.clone(),
                language: Some(config.language.clone()),
                speaker: config.speaker.clone(),
                ..Default::default()
            },
            epoch_ms(),
        );
        let mut status = lock(&self.status);
        status.last_transcript = Some(text);
        status.last_translation = translation;
        status.translation_error = translation_error;
        status.segments_processed += 1;
        status.last_error = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::StudioEngine;
    use flat_core::{AudioSourceConfig, AudioSourceKind};
    use std::{
        io::{BufRead, BufReader, ErrorKind},
        net::TcpListener,
    };

    #[test]
    fn wav_header_and_resampling() {
        let wav = encode_wav_pcm16_mono_16k(&vec![0.5; 96000], 48000, 2);
        assert_eq!(wav.len(), 32044);
        assert_eq!(&wav[..4], b"RIFF");
        assert_eq!(&wav[4..8], &32036u32.to_le_bytes());
        assert_eq!(&wav[8..16], b"WAVEfmt ");
        assert_eq!(&wav[16..24], &[16, 0, 0, 0, 1, 0, 1, 0]);
        assert_eq!(&wav[24..28], &16000u32.to_le_bytes());
        assert_eq!(&wav[28..32], &32000u32.to_le_bytes());
        assert_eq!(&wav[32..36], &[2, 0, 16, 0]);
        assert_eq!(&wav[36..40], b"data");
        assert_eq!(&wav[40..44], &32000u32.to_le_bytes());
        assert_eq!(&wav[44..46], &16384i16.to_le_bytes());
        assert_eq!(encode_wav_pcm16_mono_16k(&[], 44100, 2).len(), 44);
        assert_eq!(encode_wav_pcm16_mono_16k(&[0.0], 0, 0).len(), 44);
    }

    #[test]
    fn interpolates_downmixes_and_sanitizes_pcm() {
        let pcm = |samples: &[f32], rate, channels| {
            encode_wav_pcm16_mono_16k(samples, rate, channels)[44..]
                .chunks_exact(2)
                .map(|s| i16::from_le_bytes([s[0], s[1]]))
                .collect::<Vec<_>>()
        };
        assert_eq!(pcm(&[1., -1., 1., 1.], 8000, 2), [0, 16384, 32767, 32767]);
        assert_eq!(
            pcm(&[-4., 4., f32::NAN, f32::INFINITY], 16000, 1),
            [-32768, 32767, 0, 0]
        );
        assert_eq!(pcm(&[1., 0., 0., 0.], 16000, 4), [8192]);
        assert_eq!(pcm(&vec![0.; 4410], 44100, 1).len(), 1600);
    }

    #[test]
    fn dbfs_silence_invalid_and_sine() {
        for input in [&[][..], &[0.; 10], &[f32::NAN, f32::NEG_INFINITY]] {
            assert_eq!(rms_db(input), -100.);
        }
        let sine: Vec<_> = (0..1000)
            .map(|n| (n as f32 * std::f32::consts::TAU / 100.).sin())
            .collect();
        assert!((rms_db(&sine) + 3.0103).abs() < 0.001);
    }

    #[test]
    fn cleans_lines_without_splitting_japanese() {
        for marker in ["", "[BLANK_AUDIO]", "(音楽)", "[Silence]", "(拍手)"] {
            assert_eq!(
                clean_whisper_transcript(&format!("[00:00:00.000 --> 00:00:03.000]  {marker}")),
                None
            );
        }
        assert_eq!(
            clean_whisper_transcript(
                "[00:00:00.000 --> 00:00:03.000]  今日は\t 晴れ\n[Silence]\n(音楽) です"
            )
            .as_deref(),
            Some("今日は 晴れ (音楽) です")
        );
        assert_eq!(
            clean_whisper_transcript(&"日".repeat(300)),
            Some("日".repeat(240))
        );
    }

    fn config() -> WhisperConfig {
        WhisperConfig {
            mode: WhisperMode::Server,
            server_url: Some("http://localhost:1/inference".into()),
            segment_seconds: 1.5,
            ..Default::default()
        }
    }

    #[test]
    fn validates_defaults_ranges_and_names() {
        let mut cfg: WhisperConfig = serde_json::from_str(
            r#"{"mode":"server","serverUrl":"http://localhost:8080/inference"}"#,
        )
        .expect("config");
        cfg.validate().expect("valid");
        assert_eq!(cfg.language, "ja");
        assert_eq!(cfg.speaker.as_deref(), Some("配信者"));
        assert_eq!(cfg.segment_seconds, 3.);
        assert_eq!(cfg.vad_threshold_db, -45.);
        assert_eq!(
            cfg.server_url.as_deref(),
            Some("http://127.0.0.1:8080/inference")
        );
        cfg.language = "auto".into();
        cfg.speaker = Some("  ".into());
        cfg.segment_seconds = 33.;
        cfg.vad_threshold_db = -130.;
        cfg.validate().expect("clamp");
        assert!(cfg.speaker.is_none());
        let js = serde_json::to_value(&cfg).expect("serialize");
        assert_eq!(js["mode"], "server");
        assert_eq!(js["segmentSeconds"], 15.);
        assert_eq!(js["vadThresholdDb"], -80.);
        for lang in ["", "j", "a123", "JA-JP", "日本語", "ja\r\n", "abcdefghi"] {
            cfg.language = lang.into();
            assert!(cfg.validate().is_err());
        }
    }

    #[test]
    fn rejects_untrusted_authorities_and_missing_models() {
        for url in [
            "https://localhost:80",
            "http://localhost",
            "http://localhost:0",
            "http://localhost:+1",
            "http://[::1]:65536",
            "http://localhost:80@remote:80/",
            "http://localhost.example:80",
            "http://127.1:80",
            "http://127.0.0.2:80",
            "http://0.0.0.0:80",
            "http://169.254.169.254:80",
            "http://[::ffff:127.0.0.1]:80",
            "http://localhost:80/\r\nHost:evil",
            "http://localhost:80/\\evil",
        ] {
            assert!(
                WhisperConfig {
                    server_url: Some(url.into()),
                    ..config()
                }
                .validate()
                .is_err(),
                "{url}"
            );
        }
        assert!(local_url("http://[::1]:9000/inference").is_some());
        assert!(local_url("http://127.0.0.1:9000").is_some());
        let mut cfg = WhisperConfig::default();
        assert!(cfg.validate().is_err());
        for path in ["", "  ", ".", "missing-model.bin", "bad\npath"] {
            cfg.model_path = Some(path.into());
            assert!(cfg.validate().is_err());
        }
        let model = tempfile::NamedTempFile::new().expect("model");
        cfg.model_path = Some(model.path().display().to_string());
        cfg.validate().expect("model exists");
    }

    fn studio(kind: AudioSourceKind) -> StudioEngine {
        let studio = StudioEngine::new();
        for source in studio.get_audio_state() {
            studio.remove_audio_source(&source.id).expect("remove");
        }
        studio
            .add_audio_source(AudioSourceConfig {
                id: "mock-tone".into(),
                kind,
                ..Default::default()
            })
            .expect("tone");
        studio
    }

    #[test]
    fn muted_first_mic_takes_precedence_over_stream() {
        let studio = studio(AudioSourceKind::Microphone);
        let mut mic = studio.get_audio_state().remove(0);
        mic.muted = true;
        studio.update_audio_source(mic).expect("mute");
        studio
            .add_audio_source(AudioSourceConfig {
                id: "mock-music".into(),
                ..Default::default()
            })
            .expect("music");
        let (tx, rx) = sync_channel(1);
        let mut scene = lock(&studio.scene);
        scene.whisper_tap = Some(AudioTap {
            generation: 0,
            tx,
            seconds: 1.5,
            samples: Vec::new(),
        });
        let buses = scene.mix(72000).expect("mix");
        assert!(rms_db(&buses.stream) > -45.);
        assert_eq!(rms_db(&rx.try_recv().expect("mic").samples), -100.);
        drop(scene);
        studio.remove_audio_source("mock-tone").expect("remove mic");
        lock(&studio.scene).mix(72000).expect("mix");
        assert!(rms_db(&rx.try_recv().expect("stream").samples) > -45.);
    }

    const JSON: &str = r#"{"text":"[00:00:00.000 --> 00:00:01.500]  こんにちは  世界"}"#;
    fn response(raw: &str) -> String {
        format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{raw}",
            raw.len()
        )
    }

    fn check_body(content_type: &str, body: &[u8]) {
        let boundary = content_type
            .strip_prefix("multipart/form-data; boundary=")
            .expect("boundary");
        assert!(body.starts_with(format!("--{boundary}\r\n").as_bytes()));
        assert!(body.ends_with(format!("\r\n--{boundary}--\r\n").as_bytes()));
        let text = String::from_utf8_lossy(body);
        assert!(text.contains("name=\"response_format\"\r\n\r\njson\r\n"));
        assert!(text.contains("name=\"language\"\r\n\r\nja\r\n"));
        assert!(text.contains(
            "name=\"file\"; filename=\"audio.wav\"\r\nContent-Type: audio/wav\r\n\r\nRIFF"
        ));
        let start = body.windows(4).position(|w| w == b"RIFF").expect("wav");
        assert_eq!(&body[start + 40..start + 44], &48000u32.to_le_bytes());
    }

    fn serve(listener: TcpListener) {
        listener.set_nonblocking(true).expect("nonblocking");
        let deadline = Instant::now() + Duration::from_secs(8);
        let mut stream = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(e) if e.kind() == ErrorKind::WouldBlock && Instant::now() < deadline => {
                    thread::sleep(Duration::from_millis(10))
                }
                Err(e) => panic!("accept: {e}"),
            }
        };
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .expect("timeout");
        let mut reader = BufReader::new(&stream);
        let mut headers = String::new();
        while !headers.ends_with("\r\n\r\n") {
            assert!(reader.read_line(&mut headers).expect("header") > 0);
        }
        assert!(headers.starts_with("POST /inference HTTP/1.1"));
        let header = |name: &str| {
            headers
                .lines()
                .filter_map(|s| s.split_once(':'))
                .find(|(k, _)| k.eq_ignore_ascii_case(name))
                .expect("header")
                .1
                .trim()
        };
        let mut body = vec![0; header("Content-Length").parse().expect("length")];
        reader.read_exact(&mut body).expect("body");
        check_body(header("Content-Type"), &body);
        stream
            .write_all(response(JSON).as_bytes())
            .expect("response");
    }

    #[test]
    fn multipart_worker_injects_subtitles_and_stops() {
        let studio = studio(AudioSourceKind::Microphone);
        let mut cfg = config();
        match TcpListener::bind("127.0.0.1:0") {
            Ok(listener) => {
                cfg.server_url = Some(format!(
                    "http://{}/inference",
                    listener.local_addr().expect("address")
                ));
                studio.start_whisper_subtitles(cfg).expect("start");
                serve(listener);
            }
            // Keep the real worker, request builder and response parser in restricted sandboxes.
            Err(e) if e.kind() == ErrorKind::PermissionDenied => {
                lock(&studio.whisper)
                    .start_with(cfg, studio.scene.clone(), |req, body| {
                        assert_eq!(req.method(), "POST");
                        assert_eq!(req.url(), "http://127.0.0.1:1/inference");
                        check_body(req.header("Content-Type").expect("type"), body);
                        response(JSON).parse().map_err(err)
                    })
                    .expect("start in memory");
            }
            Err(e) => panic!("bind: {e}"),
        }
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            let status = studio.get_whisper_status();
            assert!(
                status.running && status.last_error.is_none() && Instant::now() < deadline,
                "{status:?}"
            );
            if status.segments_processed == 1 {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        let status = studio.stop_whisper_subtitles();
        assert!(!status.running);
        assert_eq!(status.last_transcript.as_deref(), Some("こんにちは 世界"));
        let project = studio.get_project();
        let sub = project.subtitles.last().expect("subtitle");
        assert_eq!(sub.text, "こんにちは 世界");
        assert_eq!(sub.speaker.as_deref(), Some("配信者"));
        assert_eq!(sub.language.as_deref(), Some("ja"));
        assert!(sub.translation.is_none() && sub.end_ms > sub.start_ms);
        assert!(sub.id.starts_with("whisper-"));
        assert!(lock(&studio.scene).whisper_tap.is_none());
    }

    #[test]
    fn translation_validates_targets_endpoints_and_timeouts() {
        let mut cfg = TranslationConfig::default();
        assert_eq!(cfg.provider, TranslationProvider::Off);
        assert_eq!(cfg.timeout_ms, 5000);
        cfg.provider = TranslationProvider::OpenAiCompatible;
        for language in ["", "x", "12345678901", "日本語", "en_US", "ja\n"] {
            cfg.target_language = language.into();
            assert!(cfg.validate().is_err());
        }
        for language in ["en", "ja", "en-US", "zh-Hans"] {
            cfg.target_language = language.into();
            cfg.validate().unwrap();
        }
        for url in [
            "http://example.com:80",
            "http://localhost:80@evil.test",
            "https://bad host/",
            "https://example.com/#",
            "https://example.com/\\",
            "https://example.com/\r\n",
        ] {
            cfg.endpoint_url = Some(url.into());
            assert!(cfg.validate().is_err());
        }
        for (url, timeout, expected) in [
            ("https://example.com/v1", 0, 500),
            ("http://[::1]:1234", 20000, 15000),
        ] {
            cfg.endpoint_url = Some(url.into());
            cfg.timeout_ms = timeout;
            cfg.validate().unwrap();
            assert_eq!(cfg.timeout_ms, expected);
        }
        cfg.api_key = Some("bad\nkey".into());
        assert!(cfg.validate().is_err());
    }

    #[test]
    fn open_ai_translation_preserves_unicode_and_cleans_quotes() {
        let mut cfg = TranslationConfig {
            provider: TranslationProvider::OpenAiCompatible,
            ..Default::default()
        };
        cfg.validate().unwrap();
        let line = translate_text(&cfg, "こんにちは 🌏", |req, body| {
            assert_eq!(req.url(), "http://127.0.0.1:11434/v1/chat/completions");
            let payload: serde_json::Value = serde_json::from_slice(body).unwrap();
            assert_eq!(payload["model"], "llama3.2");
            assert_eq!(payload["messages"][1]["content"], "こんにちは 🌏");
            response(r#"{"choices":[{"message":{"content":"  \"Hello\n🌏\" "}}]}"#)
                .parse()
                .map_err(err)
        })
        .unwrap();
        assert_eq!(line.as_deref(), Some("Hello 🌏"));
        let empty = translate_text(&cfg, "hello", |_, _| {
            response(r#"{"choices":[{"message":{"content":"  "}}]}"#)
                .parse()
                .map_err(err)
        })
        .unwrap();
        assert_eq!(empty, None);
    }

    #[test]
    fn translation_strips_quotes_only_around_a_single_quoted_string() {
        let mut cfg = TranslationConfig {
            provider: TranslationProvider::OpenAiCompatible,
            ..Default::default()
        };
        cfg.validate().unwrap();
        for (raw, expected) in [
            (r#""Yes," he said. "Go.""#, r#""Yes," he said. "Go.""#),
            (r#""Hello world""#, "Hello world"),
            ("'Hello world'", "Hello world"),
            ("「こんにちは」", "こんにちは"),
            ("『こんにちは』", "こんにちは"),
            ("“Hello world”", "Hello world"),
            ("“Keep this “ quote”", "“Keep this “ quote”"),
            ("『Keep this 』 quote』", "『Keep this 』 quote』"),
        ] {
            let body = serde_json::json!({ "choices": [{ "message": { "content": raw } }] });
            let line = translate_text(&cfg, "test", |_, _| response(&body.to_string()).parse().map_err(err))
                .unwrap();
            assert_eq!(line.as_deref(), Some(expected));
        }
    }

    #[test]
    fn deepl_failure_keeps_original_and_recovers_without_exposing_key() {
        let studio = studio(AudioSourceKind::Virtual);
        let session = Session {
            scene: studio.scene.clone(),
            status: Arc::default(),
            stop: Arc::default(),
        };
        let (tx, _rx) = sync_channel(1);
        lock(&studio.scene).whisper_tap = Some(AudioTap {
            generation: 0,
            tx,
            seconds: 1.5,
            samples: Vec::new(),
        });
        let mut cfg = config();
        cfg.translation = Some(
            serde_json::from_str(
                r#"{"provider":"deep_l","apiKey":"private-token","targetLanguage":"ja"}"#,
            )
            .unwrap(),
        );
        cfg.validate().unwrap();
        assert!(!format!("{cfg:?}").contains("private-token"));
        assert!(!serde_json::to_string(&cfg)
            .unwrap()
            .contains("private-token"));
        for success in [false, true] {
            let segment = Segment {
                generation: 0,
                samples: vec![0.5; 24000],
                rate: 16000,
                end_ms: 2000,
            };
            session.process(&cfg, segment, |req, body| {
                if req.url().ends_with("/inference") {
                    assert!(req.header("Authorization").is_none());
                    return response("Hello").parse().map_err(err);
                }
                assert_eq!(req.url(), "https://api-free.deepl.com/v2/translate");
                assert_eq!(
                    req.header("Authorization"),
                    Some("DeepL-Auth-Key private-token")
                );
                assert_eq!(
                    serde_json::from_slice::<serde_json::Value>(body).unwrap(),
                    serde_json::json!({"text":["Hello"],"target_lang":"JA"})
                );
                if !success {
                    return Err("timeout private-token".into());
                }
                response(r#"{"translations":[{"text":"「こんにちは🌏」"}]}"#)
                    .parse()
                    .map_err(err)
            });
            let project = studio.get_project();
            let sub = project.subtitles.last().unwrap();
            assert_eq!(sub.text, "Hello");
            assert_eq!(
                sub.translation.as_deref(),
                success.then_some("こんにちは🌏")
            );
            let status = lock(&session.status).clone();
            assert_eq!(status.last_translation, sub.translation);
            assert_eq!(status.translation_error.is_some(), !success);
            assert!(!serde_json::to_string(&(status, project))
                .unwrap()
                .contains("private-token"));
            let cue = lock(&studio.scene).subtitle_history.back().unwrap().clone();
            let expected = if success {
                "Hello\nこんにちは🌏"
            } else {
                "Hello"
            };
            assert_eq!(cue.text, expected);
            assert!(flat_output::format_srt(&[cue]).ends_with(&format!("\n{expected}\n\n")));
        }
    }

    #[test]
    fn plain_text_errors_and_redirects() {
        let send = |_: ureq::Request, _: &[u8]| response("hello").parse().map_err(err);
        assert_eq!(server(&config(), &[], send).expect("plain"), "hello");
        for raw in [
            response(r#"{"error":"failed"}"#),
            "HTTP/1.1 302 Found\r\nLocation: http://remote/\r\n\r\n".into(),
        ] {
            assert!(server(&config(), &[], |_, _| raw.parse().map_err(err)).is_err());
        }
    }

    #[test]
    fn gates_silence_recovers_from_errors_and_discards_late_results() {
        let studio = studio(AudioSourceKind::Virtual);
        let session = Session {
            scene: studio.scene.clone(),
            status: Arc::default(),
            stop: Arc::default(),
        };
        let (tx, _rx) = sync_channel(1);
        lock(&studio.scene).whisper_tap = Some(AudioTap {
            generation: 0,
            tx,
            seconds: 1.5,
            samples: Vec::new(),
        });
        let segment = |amplitude| Segment {
            generation: 0,
            samples: vec![amplitude; 24000],
            rate: 16000,
            end_ms: 2000,
        };
        session.process(&config(), segment(0.0001), |_, _| {
            panic!("quiet audio sent")
        });
        session.process(&config(), segment(0.5), |_, _| Err("offline".into()));
        assert_eq!(lock(&session.status).last_error.as_deref(), Some("offline"));
        session.process(&config(), segment(0.5), |_, _| {
            response(JSON).parse().map_err(err)
        });
        assert!(lock(&session.status).last_error.is_none());
        session.process(&config(), segment(0.5), |_, _| {
            session.stop.store(true, Ordering::Release);
            response(JSON).parse().map_err(err)
        });
        assert_eq!(lock(&session.status).segments_processed, 1);
        assert_eq!(studio.get_project().subtitles.len(), 1);
    }

    #[test]
    fn restart_and_drop_join_workers() {
        let studio = studio(AudioSourceKind::Virtual);
        let scene = studio.scene.clone();
        for _ in 0..2 {
            assert!(
                studio
                    .start_whisper_subtitles(config())
                    .expect("restart")
                    .running
            );
        }
        drop(studio);
        assert!(lock(&scene).whisper_tap.is_none());
        assert_eq!(Arc::strong_count(&scene), 1);
    }

    #[cfg(unix)]
    #[test]
    fn cli_arguments_and_cleanup() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("dir");
        let script = dir.path().join("mock whisper");
        let model = dir.path().join("test model");
        std::fs::write(&model, "").expect("model");
        std::fs::write(
            &script,
            r#"#!/bin/sh
set -eu
test "$1" = -m
test -f "$2"
test "$3" = -l
test "$4" = ja
test "$5" = -f
test -s "$6"
test "$#" -eq 7
test "$7" = -nt
printf '%s' "$6" > "$2"
echo 'こんにちは'
"#,
        )
        .expect("script");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700))
            .expect("permissions");
        let cfg = WhisperConfig {
            binary_path: Some(script.display().to_string()),
            model_path: Some(model.display().to_string()),
            ..Default::default()
        };
        let raw = cli(&cfg, b"RIFF", &AtomicBool::new(false)).expect("cli");
        assert_eq!(raw.trim(), "こんにちは");
        let path = std::fs::read_to_string(model).expect("wav path");
        assert!(path.ends_with(".wav") && !Path::new(&path).exists());
    }
}
