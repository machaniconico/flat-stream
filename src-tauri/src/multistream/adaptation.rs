use super::*;

pub(super) const LATCHED: &str =
    "動的ビットレートの調整に連続して失敗したため、この配信では調整を停止しました。";

pub(super) struct Adaptation {
    pub adapter: BitrateAdapter,
    pub initial: FfmpegConfig,
    pub failures: u8,
    pub job: Option<Job>,
}
impl Adaptation {
    pub fn latched(&self) -> bool {
        self.failures >= 2
    }
    fn failure(&mut self) -> String {
        self.failures += 1;
        if self.latched() {
            LATCHED
        } else {
            "動的ビットレートを調整できませんでした。直前の設定を使用します。"
        }
        .into()
    }
    fn candidate(&self, rate: u32) -> FfmpegConfig {
        let mut config = self.initial.clone();
        let scale = |value: u32| {
            (u64::from(value) * u64::from(rate))
                .div_ceil(u64::from(self.initial.video_bitrate_kbps)) as u32
        };
        config.video_bitrate_kbps = rate;
        config.max_bitrate_kbps = config.max_bitrate_kbps.map(|peak| {
            if config.rate_control == flat_core::RateControlMode::Cbr {
                rate
            } else {
                scale(peak).clamp(rate + 1, 200000)
            }
        });
        config.bufsize_kbps = config.bufsize_kbps.map(|buf| scale(buf).clamp(100, 400000));
        config
    }
}

type Encoder = Box<dyn StreamEncoder>;
struct Replacement {
    final_stats: Option<OutputStats>,
    encoder: Option<Encoder>,
    committed: Option<FfmpegConfig>,
}

pub(super) struct Job {
    first_missed: Instant,
    cancel: Arc<AtomicBool>,
    handle: JoinHandle<Option<Replacement>>,
}

impl Job {
    // Start the worker before transferring ownership so thread allocation failure
    // cannot drop a live encoder on the output thread.
    fn launch(
        retry: &Retry,
        candidate: FfmpegConfig,
        sink: &mut StreamSink,
    ) -> std::io::Result<Self> {
        let (tx, rx) = mpsc::channel::<Encoder>();
        let cancel = Arc::new(AtomicBool::new(false));
        let canceled = cancel.clone();
        let spawn = retry.spawn.clone();
        let url = retry.url.clone();
        let fallback = retry.config.clone();
        let handle = thread::Builder::new()
            .name("flat-stream-adjust".into())
            .spawn(move || {
                let final_stats = reap(rx.recv().ok()?)?.ok();
                let start = |config: &FfmpegConfig| {
                    if canceled.load(Ordering::Acquire) {
                        None
                    } else {
                        respawn(&*spawn, config, &url).ok()
                    }
                };
                let encoder = start(&candidate);
                let committed = encoder.as_ref().map(|_| candidate);
                let encoder = encoder.or_else(|| start(&fallback));
                Some(Replacement {
                    final_stats,
                    encoder,
                    committed,
                })
            })?;
        sink.freeze();
        let old = sink.encoder.take().expect("live encoder");
        if let Err(e) = tx.send(old) {
            sink.encoder = Some(e.0);
            sink.started = Some(Instant::now());
            sink.stats.live = true;
            sink.dropped = 0;
            return Err(std::io::Error::other("adjustment worker stopped"));
        }
        Ok(Self {
            cancel,
            handle,
            first_missed: Instant::now()
                + std::time::Duration::from_secs_f64(1.0 / f64::from(retry.config.fps)),
        })
    }
    pub fn missed_frame(&self) -> bool {
        Instant::now() >= self.first_missed
    }
    // The flag is false when the old encoder or a late orphan may still be running.
    pub fn reap(self) -> (Option<OutputStats>, bool) {
        let Some(replacement) = self.handle.join().ok().flatten() else {
            return (None, false);
        };
        let reaped = replacement
            .encoder
            .is_none_or(|orphan| reap(orphan).is_some());
        (replacement.final_stats, reaped)
    }
}

impl Target {
    pub fn effective_rate(&self) -> Option<u32> {
        self.adaptation.as_ref()?;
        self.retry
            .as_ref()
            .filter(|_| self.active())
            .map(|r| r.config.video_bitrate_kbps)
    }
    pub fn adjusting(&self) -> bool {
        self.adaptation.as_ref().is_some_and(|a| a.job.is_some())
    }
    pub fn missed(&mut self, count: u64) {
        if self.sink.live() {
            self.sink.dropped = self.sink.dropped.saturating_add(count)
        } else if self.adjusting() {
            self.sink.stats.dropped_frames = self.sink.stats.dropped_frames.saturating_add(count);
            self.sink.stats.render_dropped_frames = self
                .sink
                .stats
                .render_dropped_frames
                .map(|n| n.saturating_add(count))
        }
    }
    pub fn cancel(&self) {
        if let Some(job) = self.adaptation.as_ref().and_then(|a| a.job.as_ref()) {
            job.cancel.store(true, Ordering::Release)
        }
    }
    pub(super) fn take_job(&mut self) -> Option<Job> {
        self.cancel();
        self.adaptation.as_mut()?.job.take()
    }
    pub(super) fn rebase(&mut self) {
        if let (Some(a), Some(retry)) = (&mut self.adaptation, &self.retry) {
            if a.latched() {
                return;
            }
            let s = self.sink.snapshot();
            a.adapter.rebase(
                retry.resilience.clock.now_ms(),
                s.video_frames,
                s.dropped_frames,
                retry.config.video_bitrate_kbps,
            );
        }
    }
    pub(super) fn observe(&mut self) {
        let (Some(a), Some(retry)) = (&mut self.adaptation, &self.retry) else {
            return;
        };
        if a.latched() {
            return;
        }
        let s = self.sink.snapshot();
        let BitrateAction::Adjust {
            new_bitrate_kbps, ..
        } = a.adapter.observe(
            retry.resilience.clock.now_ms(),
            s.video_frames,
            s.dropped_frames,
        )
        else {
            return;
        };
        let candidate = a.candidate(new_bitrate_kbps);
        if candidate
            .validate()
            .and_then(|_| candidate.validate_stream(&retry.url))
            .is_ok()
        {
            if let Ok(job) = Job::launch(retry, candidate, &mut self.sink) {
                a.job = Some(job);
                return;
            }
        }
        self.sink.error = Some(a.failure());
        self.rebase();
    }
    pub(super) fn poll_adjustment(&mut self) {
        let a = self.adaptation.as_mut().unwrap();
        if !a.job.as_ref().unwrap().handle.is_finished() {
            return;
        }
        let Some(result) = a.job.take().unwrap().handle.join().ok().flatten() else {
            self.sink.unconfirmed = true;
            self.terminal(STOP_FAILED.into(), Code::StopUnconfirmed);
            return;
        };
        if let Some(stats) = result.final_stats {
            self.sink.merge_final(stats);
        }
        let a = self.adaptation.as_mut().unwrap();
        let retry = self.retry.as_mut().unwrap();
        let warning = if let Some(config) = result.committed {
            retry.config = config;
            a.failures = 0;
            None
        } else {
            Some(a.failure())
        };
        if let Some(encoder) = result.encoder {
            Self::accumulate(&mut self.previous, &self.sink.stats);
            self.sink.install(encoder);
            self.sink.error = warning;
            self.rebase();
        } else {
            self.sink
                .fail("動的ビットレートの調整と直前の設定での再接続に失敗しました。".into());
            retry.schedule(&mut self.info.reconnect_attempts, None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestEncoder {
        stats: OutputStats,
        finish_error: Option<fn() -> OutputError>,
    }

    impl StreamEncoder for TestEncoder {
        fn write(&mut self, _: &Frame, _: &[&[f32]]) -> Result<(), OutputError> {
            Ok(())
        }
        fn stats(&self) -> OutputStats {
            self.stats.clone()
        }
        fn finish(self: Box<Self>) -> Result<OutputStats, OutputError> {
            match self.finish_error {
                Some(error) => Err(error()),
                None => Ok(self.stats),
            }
        }
    }

    fn handover(error: fn() -> OutputError, reject_candidate: bool) -> (Target, Vec<u32>) {
        let settings = OutputConfig {
            dynamic_bitrate: true,
            ..Default::default()
        };
        let config = FfmpegConfig {
            video_bitrate_kbps: 4000,
            ..Default::default()
        };
        let resolved = Resolved::single(
            &settings,
            config,
            StreamUrl::parse("rtmp://example.com/live/key").unwrap(),
        )
        .unwrap();
        let (tx, rx) = mpsc::channel();
        let spawn: Arc<StreamSpawner> = Arc::new(move |config, _| {
            tx.send(config.video_bitrate_kbps).unwrap();
            if reject_candidate && config.video_bitrate_kbps == 3000 {
                return Err(OutputError::TimedOut);
            }
            Ok(Box::new(TestEncoder {
                stats: OutputStats::default(),
                finish_error: None,
            }))
        });
        let mut target = Target::start(
            resolved,
            &move |_, _| {
                Ok(Box::new(TestEncoder {
                    stats: OutputStats {
                        video_frames: 100,
                        dropped_frames: 7,
                        bytes_written: 1234,
                        ..Default::default()
                    },
                    finish_error: Some(error),
                }))
            },
            Some((spawn, StreamResilience::default())),
        );
        let a = target.adaptation.as_mut().unwrap();
        a.job = Some(
            Job::launch(
                target.retry.as_ref().unwrap(),
                a.candidate(3000),
                &mut target.sink,
            )
            .unwrap(),
        );
        target.missed(2);
        let deadline = Instant::now() + std::time::Duration::from_secs(5);
        while target.adjusting() {
            assert!(Instant::now() < deadline);
            target.poll_adjustment();
            thread::yield_now();
        }
        (target, rx.try_iter().collect())
    }

    #[test]
    fn reaped_finish_error_installs_candidate_with_frozen_stats() {
        let (mut target, rates) = handover(
            || OutputError::FfmpegFailed {
                status: "exit status: 1".into(),
                stderr: "private".into(),
            },
            false,
        );
        assert_eq!(rates, [3000]);
        let status = target.status();
        assert!(status.live);
        assert_eq!(status.effective_video_bitrate_kbps, Some(3000));
        assert_eq!(status.last_error, None);
        assert_eq!(status.frames_written, 100);
        assert_eq!(status.dropped_frames, 9);
        assert_eq!(target.snapshot().bytes_written, 1234);
        target.finish();
    }

    #[test]
    fn reaped_timeout_allows_rollback() {
        let (mut target, rates) = handover(|| OutputError::TimedOut, true);
        assert_eq!(rates, [3000, 4000]);
        assert!(target.status().live);
        assert_eq!(target.effective_rate(), Some(4000));
        assert_eq!(target.snapshot().video_frames, 100);
        target.finish();
    }

    #[test]
    fn uncertain_reap_or_panic_stops_without_spawning() {
        for error in [(|| OutputError::ReapFailed) as fn() -> OutputError, || {
            panic!("private")
        }] {
            let (mut target, rates) = handover(error, false);
            assert!(rates.is_empty());
            let status = target.status();
            assert!(!status.live && !status.reconnecting);
            assert_eq!(
                status.last_error.as_deref(),
                Some("配信エンコーダーを停止できませんでした。")
            );
            // Polling consumed the job, but a later start must still see the failure.
            assert!(target.draining());
            assert!(!target.finish());
        }
    }
}
