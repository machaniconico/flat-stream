use super::{lock, missing, StudioEngine, StudioResult};
use flat_output::OutputStats;
use serde::Serialize;

// Only these fields cross the HTTP boundary. Never serialize a Project or OutputStatus here.
#[derive(Serialize)]
pub struct CompanionStudioState {
    slides: Slides,
    audio: Vec<Audio>,
    soundboard: Vec<Item>,
    output: Output,
    chat: Vec<Comment>,
    truncated: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Slides {
    active_id: Option<String>,
    items: Vec<Item>,
}
#[derive(Serialize)]
struct Item {
    id: String,
    name: String,
}
#[derive(Serialize)]
struct Audio {
    #[serde(flatten)]
    item: Item,
    muted: bool,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Comment {
    id: String,
    author: String,
    message: String,
    platform: String,
    timestamp_ms: u64,
    pinned: bool,
}
#[derive(Serialize)]
struct Output {
    recording: Recording,
    streaming: Streaming,
}
#[derive(Serialize)]
struct Recording {
    #[serde(flatten)]
    stats: Stats,
    paused: bool,
}
#[derive(Serialize)]
struct Streaming {
    #[serde(flatten)]
    stats: Stats,
    startable: bool,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Stats {
    live: bool,
    elapsed_ms: u64,
    dropped_frames: u64,
    drop_rate_percent: f64,
}

fn drop_rate(dropped: u64, frames: u64) -> f64 {
    let total = dropped as f64 + frames as f64;
    if total == 0.0 {
        0.0
    } else {
        dropped as f64 * 100.0 / total
    }
}
impl From<OutputStats> for Stats {
    fn from(s: OutputStats) -> Self {
        Self {
            live: s.live,
            elapsed_ms: s.elapsed_ms,
            dropped_frames: s.dropped_frames,
            drop_rate_percent: drop_rate(s.dropped_frames, s.video_frames),
        }
    }
}

fn item(id: &str, name: &str, truncated: &mut bool) -> Option<Item> {
    if id.len() > 256 {
        *truncated = true;
        return None;
    }
    Some(Item {
        id: id.into(),
        name: name.chars().take(128).collect(),
    })
}

pub(crate) fn stream_configured(url: Option<&str>) -> bool {
    url.is_some_and(|u| !u.trim().is_empty())
}

impl StudioEngine {
    pub fn companion_state(&self) -> CompanionStudioState {
        let scene = lock(&self.scene);
        let p = &scene.project;
        let mut truncated = p.slides.len() > 500 || p.audio_sources.len() > 500;
        let active = if scene.studio_mode {
            scene.program_slide.as_ref().map(|s| &s.id)
        } else {
            scene.selected.as_ref()
        };
        let slides = Slides {
            active_id: active.filter(|id| id.len() <= 256).cloned(),
            items: p
                .slides
                .iter()
                .take(500)
                .filter_map(|s| item(&s.id, &s.name, &mut truncated))
                .collect(),
        };
        let audio = p
            .audio_sources
            .iter()
            .take(500)
            .filter_map(|s| {
                Some(Audio {
                    item: item(&s.id, &s.name, &mut truncated)?,
                    muted: s.muted,
                })
            })
            .collect();
        let soundboard = p
            .soundboard
            .iter()
            .filter_map(|s| item(&s.id, &s.name, &mut truncated))
            .collect();
        let start = p.comments.len().saturating_sub(50);
        let chat = p
            .comments
            .iter()
            .enumerate()
            .filter(|(i, c)| *i >= start || c.pinned)
            .filter_map(|(_, c)| {
                if c.id.len() > 256 {
                    truncated = true;
                    return None;
                }
                Some(Comment {
                    id: c.id.clone(),
                    author: c.author.chars().take(64).collect(),
                    message: c.message.chars().take(500).collect(),
                    platform: c.platform.chars().take(32).collect(),
                    timestamp_ms: c.timestamp_ms,
                    pinned: c.pinned,
                })
            })
            .collect();
        let startable = stream_configured(p.output.rtmp_url.as_deref());
        drop(scene);
        let stats = self.get_output_stats();
        let output = Output {
            recording: Recording {
                stats: stats.recording.into(),
                paused: stats.recording_paused,
            },
            streaming: Streaming {
                stats: stats.streaming.into(),
                startable,
            },
        };
        CompanionStudioState {
            slides,
            audio,
            soundboard,
            output,
            chat,
            truncated,
        }
    }

    pub fn pin_comment_exclusive(&self, comment_id: &str, pinned: bool) -> StudioResult<()> {
        let mut scene = lock(&self.scene);
        let comments = &mut scene.project.comments;
        let index = comments
            .iter()
            .position(|c| c.id == comment_id)
            .ok_or_else(|| missing("comment", comment_id))?;
        if pinned {
            for c in comments.iter_mut() {
                c.pinned = false;
            }
        }
        comments[index].pinned = pinned;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn drop_rate_handles_zero_and_matches_status_bar() {
        assert_eq!(drop_rate(0, 0), 0.0);
        assert_eq!(drop_rate(5, 95), 5.0);
        assert_eq!(drop_rate(5, 0), 100.0);
    }
    #[test]
    fn pin_missing_comment_keeps_existing_pin() {
        let engine = StudioEngine::new();
        engine
            .add_comment(flat_core::CommentItem::new("a", "a", "hello"))
            .unwrap();
        engine.pin_comment_exclusive("a", true).unwrap();
        assert_eq!(
            engine.pin_comment_exclusive("absent", true),
            Err(missing("comment", "absent"))
        );
        assert!(engine
            .companion_state()
            .chat
            .iter()
            .any(|c| c.id == "a" && c.pinned));
    }
}
