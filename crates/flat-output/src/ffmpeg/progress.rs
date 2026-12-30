use std::{
    io::Read,
    sync::{Arc, Mutex},
    thread,
    time::Instant,
};

#[derive(Default)]
struct Report {
    frame: Option<Option<u64>>,
    size: Option<Option<u64>>,
    bytes: usize,
}

/// One accumulator per publisher. Only a complete terminator advances the clock.
#[derive(Default)]
pub struct FfmpegProgress {
    line: Vec<u8>,
    report: Report,
    previous: Option<(u64, Report)>,
    rates: (Option<f64>, Option<f64>),
}
impl FfmpegProgress {
    pub fn ingest(&mut self, bytes: &[u8], received_at_us: u64) {
        for &b in bytes {
            if b != b'\n' {
                if self.line.len() < 1025 {
                    self.line.push(b)
                } else {
                    self.report.bytes = 8193
                }
                continue;
            }
            let line = self.line.strip_suffix(b"\r").unwrap_or(&self.line);
            let r = &mut self.report;
            r.bytes = r.bytes.saturating_add(line.len());
            if line.len() > 1024 {
                r.bytes = 8193;
            }
            if matches!(line, b"progress=continue" | b"progress=end") {
                let mut current = std::mem::take(r);
                if current.bytes > 8192 {
                    current = Report::default()
                }
                self.rates = (None, None);
                if let Some((at, prev)) = &self.previous {
                    let ms = received_at_us.saturating_sub(*at) / 1000;
                    if (1..2000).contains(&ms) {
                        let rate = |a: Option<Option<u64>>, b: Option<Option<u64>>, scale: f64| {
                            let delta = b.flatten()?.checked_sub(a.flatten()?)?;
                            let n = scale * delta as f64 / ms as f64;
                            n.is_finite().then_some(n)
                        };
                        self.rates = (
                            rate(prev.frame, current.frame, 1000.),
                            rate(prev.size, current.size, 8.),
                        );
                    }
                }
                self.previous = Some((received_at_us, current));
            } else if let Some(pos) = line.iter().position(|b| *b == b'=') {
                let field = match &line[..pos] {
                    b"frame" => Some(&mut r.frame),
                    b"total_size" => Some(&mut r.size),
                    _ => None,
                };
                if let Some(slot) = field {
                    let value = std::str::from_utf8(&line[pos + 1..])
                        .unwrap_or("")
                        .trim_matches([' ', '\t']);
                    *slot = Some(
                        if slot.is_none() && value.bytes().all(|b| b.is_ascii_digit()) {
                            value.parse().ok()
                        } else {
                            None
                        },
                    );
                }
            }
            self.line.clear();
        }
    }
    pub fn rates(&self, now_us: u64) -> (Option<f64>, Option<f64>) {
        if self
            .previous
            .as_ref()
            .is_some_and(|(at, _)| now_us.checked_sub(*at).is_some_and(|age| age < 2_000_000))
        {
            self.rates
        } else {
            (None, None)
        }
    }
}

pub(super) struct Reader {
    start: Instant,
    data: Arc<Mutex<FfmpegProgress>>,
    worker: Option<thread::JoinHandle<()>>,
}
impl Reader {
    pub fn start(mut pipe: std::process::ChildStdout) -> Self {
        let start = Instant::now();
        let data = Arc::new(Mutex::new(FfmpegProgress::default()));
        let shared = data.clone();
        let worker = thread::Builder::new()
            .name("ffmpeg-progress".into())
            .spawn(move || {
                let mut buf = [0; 4096];
                while let Ok(n @ 1..) = pipe.read(&mut buf) {
                    let at = start.elapsed().as_micros() as u64;
                    shared.lock().unwrap().ingest(&buf[..n], at);
                }
            })
            .ok();
        Self {
            start,
            data,
            worker,
        }
    }
    pub fn rates(&self) -> (Option<f64>, Option<f64>) {
        self.data
            .lock()
            .unwrap()
            .rates(self.start.elapsed().as_micros() as u64)
    }
}
impl Drop for Reader {
    fn drop(&mut self) {
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
