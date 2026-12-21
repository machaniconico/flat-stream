use crate::AutoHighlightConfig;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HighlightTrigger {
    AudioPeak,
    ChatSurge,
    Combined,
}

#[derive(Debug, Default)]
pub struct HighlightDetector {
    last_trigger_ms: Option<u64>,
}

impl HighlightDetector {
    /// All timestamps use the same monotonic clock. Count chat in (now - 60s, now].
    pub fn evaluate(
        &mut self,
        now_ms: u64,
        peak_db: f32,
        recent_chat_timestamps_ms: &[u64],
        config: &AutoHighlightConfig,
    ) -> Option<HighlightTrigger> {
        self.evaluate_inner(now_ms, peak_db, recent_chat_timestamps_ms, config, None)
    }

    pub fn evaluate_composite(
        &mut self,
        now_ms: u64,
        peak_db: f32,
        recent_chat_timestamps_ms: &[u64],
        last_scene_switch_ms: Option<u64>,
        config: &AutoHighlightConfig,
    ) -> Option<HighlightTrigger> {
        let recent = last_scene_switch_ms.is_some_and(|at| at <= now_ms && now_ms - at <= 5_000);
        let bonus = if recent { 0.25 } else { 0.0 };
        self.evaluate_inner(
            now_ms,
            peak_db,
            recent_chat_timestamps_ms,
            config,
            Some(bonus),
        )
    }

    fn evaluate_inner(
        &mut self,
        now_ms: u64,
        peak_db: f32,
        recent_chat_timestamps_ms: &[u64],
        config: &AutoHighlightConfig,
        composite_bonus: Option<f32>,
    ) -> Option<HighlightTrigger> {
        let mut cfg = *config;
        cfg.sanitize();
        if !cfg.enabled
            || self.last_trigger_ms.is_some_and(|last| {
                now_ms.saturating_sub(last) < u64::from(cfg.cooldown_sec) * 1000
            })
        {
            return None;
        }
        let trigger = if peak_db.is_finite() && peak_db >= cfg.audio_peak_db {
            HighlightTrigger::AudioPeak
        } else {
            let threshold = cfg.chat_rate_per_min as usize;
            let count = recent_chat_timestamps_ms
                .iter()
                .filter(|&&time| time <= now_ms && now_ms - time < 60_000)
                .take(threshold)
                .count();
            if count == threshold {
                HighlightTrigger::ChatSurge
            } else {
                let bonus = composite_bonus?;
                let audio = if peak_db.is_finite() {
                    ((peak_db - (cfg.audio_peak_db - 6.0)) / 6.0).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let chat = count as f32 / threshold as f32;
                if audio * 0.55 + chat * 0.55 + bonus < 1.0 {
                    return None;
                }
                HighlightTrigger::Combined
            }
        };
        self.last_trigger_ms = Some(now_ms);
        Some(trigger)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AudioSourceConfig, Project};

    #[test]
    fn thresholds_and_shared_cooldown() {
        let mut detector = HighlightDetector::default();
        let mut cfg = AutoHighlightConfig::default();
        assert_eq!(detector.evaluate(0, 0.0, &[], &cfg), None);
        cfg.enabled = true;
        for db in [f32::NAN, f32::INFINITY, -6.01] {
            assert_eq!(detector.evaluate(0, db, &[0; 11], &cfg), None);
        }
        assert_eq!(
            detector.evaluate(0, -6.0, &[], &cfg),
            Some(HighlightTrigger::AudioPeak)
        );
        assert_eq!(detector.evaluate(29_999, 0.0, &[0; 12], &cfg), None);
        assert_eq!(
            detector.evaluate(30_000, -7.0, &[0; 12], &cfg),
            Some(HighlightTrigger::ChatSurge)
        );
        assert_eq!(detector.evaluate(60_000, -7.0, &[0; 12], &cfg), None);
        assert_eq!(detector.evaluate(60_000, -7.0, &[60_001; 12], &cfg), None);
    }

    #[test]
    fn composite_scores_and_shared_cooldown() {
        let cfg = AutoHighlightConfig {
            enabled: true,
            ..Default::default()
        };
        let mut detector = HighlightDetector::default();
        let now = 60_000;
        for at in [None, Some(now - 5001), Some(now + 1)] {
            assert_eq!(
                detector.evaluate_composite(now, -7.5, &[now; 8], at, &cfg),
                None
            );
        }
        for db in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -10.0] {
            assert_eq!(
                detector.evaluate_composite(now, db, &[now; 11], Some(now), &cfg),
                None
            );
        }
        assert_eq!(
            detector.evaluate_composite(now, -7.5, &[now; 8], Some(now - 5000), &cfg),
            Some(HighlightTrigger::Combined)
        );
        assert_eq!(detector.evaluate(now + 1, 0.0, &[], &cfg), None);
        assert_eq!(
            detector.evaluate(now + 30_000, 0.0, &[], &cfg),
            Some(HighlightTrigger::AudioPeak)
        );
        assert_eq!(
            detector.evaluate_composite(now + 30_001, -6.1, &[now; 11], None, &cfg),
            None
        );
        assert_eq!(
            detector.evaluate_composite(now + 60_000, -6.1, &[now; 11], None, &cfg),
            None
        );
        assert_eq!(
            detector.evaluate_composite(now + 60_000, -6.1, &[now + 1; 11], None, &cfg),
            Some(HighlightTrigger::Combined)
        );
    }

    #[test]
    fn project_defaults_limits_and_roundtrip() {
        let fixture: serde_json::Value =
            serde_json::from_str(include_str!("../../../src/test/fixtures/rust-core.json"))
                .unwrap();
        for preset in fixture["presets"].as_object().unwrap().values() {
            let project: Project = serde_json::from_value(preset.clone()).unwrap();
            assert_eq!(project.output.record_audio_tracks, 1);
            assert_eq!(project.audio_sources[0].record_tracks, 1);
            assert_eq!(serde_json::to_value(project).unwrap(), *preset);
        }
        let mut p = Project::default();
        p.audio_sources.push(AudioSourceConfig::new("a", "a"));
        p.audio_sources[0].record_tracks = 192;
        p.output.record_audio_tracks = 128;
        p.smart_zoom.scale = f32::NAN;
        p.smart_zoom.focus_x = f32::INFINITY;
        p.smart_zoom.focus_y = -1.0;
        p.smart_zoom.smoothing = 0.0;
        p.keystroke_overlay.position = "top".into();
        p.keystroke_overlay.font_size = 50;
        p.keystroke_overlay.fade_ms = 2;
        p.auto_highlight.audio_peak_db = f32::NEG_INFINITY;
        p.auto_highlight.chat_rate_per_min = 0;
        p.auto_highlight.cooldown_sec = 999;
        p.sanitize();
        assert_eq!(p.audio_sources[0].record_tracks, 0);
        assert_eq!(p.output.record_audio_tracks, 1);
        assert_eq!(
            [
                p.smart_zoom.scale,
                p.smart_zoom.focus_x,
                p.smart_zoom.focus_y,
                p.smart_zoom.smoothing
            ],
            [1.0, 0.5, 0.0, 0.05]
        );
        assert_eq!(p.keystroke_overlay.position, "bottom_center");
        assert_eq!(
            (p.keystroke_overlay.font_size, p.keystroke_overlay.fade_ms),
            (48, 500)
        );
        assert_eq!(
            (
                p.auto_highlight.audio_peak_db,
                p.auto_highlight.chat_rate_per_min,
                p.auto_highlight.cooldown_sec
            ),
            (-6.0, 1, 300)
        );
        p.output.record_audio_tracks = 255;
        p.sanitize();
        assert_eq!(p.output.record_audio_tracks, 63);
        assert_eq!(Project::from_json(&p.to_json().unwrap()).unwrap(), p);
    }
}
