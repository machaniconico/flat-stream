use super::{err, lock, missing, Project, StudioEngine, StudioResult};
use flat_audio::SoundboardPlayer;
use flat_core::{MacroStep, SoundPad, StudioMacro};
use std::time::Duration;

fn upsert<T>(items: &mut Vec<T>, item: T, id: fn(&T) -> &str) -> StudioResult<()> {
    if let Some(old) = items.iter_mut().find(|x| id(x) == id(&item)) {
        *old = item;
    } else if items.len() < 32 {
        items.push(item);
    } else {
        return Err("Maximum 32 entries".into());
    }
    Ok(())
}

impl StudioEngine {
    fn edit_soundboard(
        &self,
        edit: impl FnOnce(&mut Project) -> StudioResult<()>,
    ) -> StudioResult<Project> {
        let mut scene = lock(&self.scene);
        edit(&mut scene.project)?;
        scene.project.sanitize_soundboard();
        Ok(scene.project.clone())
    }

    pub fn upsert_sound_pad(&self, pad: SoundPad) -> StudioResult<Project> {
        self.edit_soundboard(|p| upsert(&mut p.soundboard, pad, |x| &x.id))
    }
    pub fn upsert_studio_macro(&self, studio_macro: StudioMacro) -> StudioResult<Project> {
        self.edit_soundboard(|p| upsert(&mut p.macros, studio_macro, |x| &x.id))
    }
    pub fn remove_sound_pad(&self, pad_id: String) -> StudioResult<Project> {
        self.edit_soundboard(|p| {
            let index = p
                .soundboard
                .iter()
                .position(|x| x.id == pad_id)
                .ok_or_else(|| missing("sound pad", &pad_id))?;
            p.soundboard.remove(index);
            Ok(())
        })
    }
    pub fn remove_studio_macro(&self, macro_id: String) -> StudioResult<Project> {
        self.edit_soundboard(|p| {
            let index = p
                .macros
                .iter()
                .position(|x| x.id == macro_id)
                .ok_or_else(|| missing("macro", &macro_id))?;
            p.macros.remove(index);
            Ok(())
        })
    }

    pub fn play_sound_pad(&self, pad_id: String) -> StudioResult<()> {
        let (pad, rate, channels, epoch) = {
            let scene = lock(&self.scene);
            let pad = scene
                .project
                .soundboard
                .iter()
                .find(|x| x.id == pad_id)
                .cloned()
                .ok_or_else(|| missing("sound pad", &pad_id))?;
            (
                pad,
                scene.mixer.sample_rate(),
                scene.mixer.channels(),
                scene.project_epoch,
            )
        };
        // Decode files and synthesize without holding up the output worker.
        let voice = SoundboardPlayer::prepare(&pad, rate, channels).map_err(err)?;
        let mut scene = lock(&self.scene);
        if scene.project_epoch != epoch
            || scene.mixer.sample_rate() != rate
            || scene.mixer.channels() != channels
        {
            return Err("Project or audio format changed".into());
        }
        scene.soundboard.enqueue(voice);
        Ok(())
    }

    pub fn run_studio_macro(&self, macro_id: String) -> StudioResult<usize> {
        let (steps, epoch) = {
            let scene = lock(&self.scene);
            let item = scene
                .project
                .macros
                .iter()
                .find(|x| x.id == macro_id)
                .ok_or_else(|| missing("macro", &macro_id))?;
            (item.steps.clone(), scene.project_epoch)
        };
        let count = steps.len();
        for step in steps {
            if lock(&self.scene).project_epoch != epoch {
                return Err("Project changed".into());
            }
            match step {
                MacroStep::SwitchSlide { slide_id } => {
                    self.select_slide(&slide_id)?;
                }
                MacroStep::SetLayerVisible { layer_id, visible } => {
                    let mut scene = lock(&self.scene);
                    let id = scene.selected.clone().ok_or("No slide selected")?;
                    scene.set_visibility(&id, &layer_id, visible)?;
                }
                MacroStep::SetAudioMute { channel_id, muted } => {
                    self.set_audio_source_muted(&channel_id, Some(muted))?;
                }
                MacroStep::PlaySound { pad_id } => self.play_sound_pad(pad_id)?,
                MacroStep::Delay { ms } => {
                    std::thread::sleep(Duration::from_millis(ms.min(10000).into()))
                }
            }
        }
        Ok(count)
    }
}

pub(super) fn prepare_cue(
    path: &str,
    gain: f32,
    rate: u32,
    channels: u16,
) -> Option<flat_audio::soundboard::Voice> {
    let pad = SoundPad {
        id: String::new(),
        name: String::new(),
        kind: flat_core::SoundPadKind::File { path: path.into() },
        gain_db: 20.0 * gain.log10(),
        routing: flat_core::BusRouting::all(),
    };
    let mut voice = SoundboardPlayer::prepare(&pad, rate, channels).ok()?;
    voice.set_linear_gain(gain);
    Some(voice)
}

#[cfg(test)]
mod tests {
    use super::*;
    use flat_core::{BusRouting, Slide, SoundPadKind};
    #[test]
    fn play_sound_pad() {
        let engine = StudioEngine::new();
        engine.import_project_json("{}").unwrap();
        assert!(engine.play_sound_pad("p".into()).is_err());
        let pad = SoundPad {
            id: "p".into(),
            name: "Sound".into(),
            kind: SoundPadKind::Chime,
            gain_db: 0.,
            routing: BusRouting::all(),
        };
        engine.upsert_sound_pad(pad.clone()).unwrap();
        assert_eq!(engine.upsert_sound_pad(pad).unwrap().soundboard.len(), 1);
        engine.play_sound_pad("p".into()).unwrap();
        let audio = lock(&engine.scene).mix(480).unwrap();
        assert!(audio.stream.iter().any(|x| x.abs() > 0.1));
        assert_eq!(audio.stream, audio.record);
        assert_eq!(audio.monitor, audio.record);
        assert!(engine
            .remove_sound_pad("p".into())
            .unwrap()
            .soundboard
            .is_empty());
    }
    #[test]
    fn file_pad_reads_pcm_and_rejects_large_files() {
        use std::io::Write;
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(b"RIFF\x26\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x40\x1f\0\0\x80\x3e\0\0\x02\0\x10\0data\x02\0\0\0\0\x40").unwrap();
        let engine = StudioEngine::new();
        engine.import_project_json("{}").unwrap();
        engine
            .upsert_sound_pad(SoundPad {
                id: "wav".into(),
                name: "wav".into(),
                kind: SoundPadKind::File {
                    path: file.path().to_string_lossy().into_owned(),
                },
                gain_db: 0.,
                routing: BusRouting::all(),
            })
            .unwrap();
        engine.play_sound_pad("wav".into()).unwrap();
        let output = lock(&engine.scene).mix(16).unwrap();
        assert_eq!(&output.stream[..2], &[0.5, 0.5]);
        file.as_file().set_len(10 * 1024 * 1024 + 1).unwrap();
        assert!(engine
            .play_sound_pad("wav".into())
            .unwrap_err()
            .contains("10 MiB"));
    }

    #[test]
    fn run_studio_macro() {
        let engine = StudioEngine::new();
        let project = engine.apply_preset(flat_core::PresetKind::GameStream).unwrap();
        let mut slide = Slide::new("target", "Target");
        let mut layer = project.slides[0].layers[0].clone();
        layer.transform.visible = true;
        let layer_id = layer.id.clone();
        slide.layers.push(layer);
        engine.add_slide(slide).unwrap();
        engine.select_slide(&project.slides[0].id).unwrap();
        engine
            .upsert_sound_pad(SoundPad {
                id: "p".into(),
                name: "Sound".into(),
                kind: SoundPadKind::Alert,
                gain_db: 0.,
                routing: BusRouting::all(),
            })
            .unwrap();
        engine
            .upsert_studio_macro(StudioMacro {
                id: "m".into(),
                name: "test".into(),
                steps: vec![
                    MacroStep::SwitchSlide {
                        slide_id: "target".into(),
                    },
                    MacroStep::Delay { ms: 1 },
                    MacroStep::SetLayerVisible {
                        layer_id,
                        visible: false,
                    },
                    MacroStep::SetAudioMute {
                        channel_id: project.audio_sources[0].id.clone(),
                        muted: true,
                    },
                    MacroStep::PlaySound { pad_id: "p".into() },
                ],
            })
            .unwrap();
        assert_eq!(engine.run_studio_macro("m".into()).unwrap(), 5);
        assert_eq!(engine.selected_slide_id().as_deref(), Some("target"));
        let p = engine.get_project();
        assert!(!p.slide("target").unwrap().layers[0].transform.visible);
        assert!(p.audio_sources[0].muted);
        engine.remove_studio_macro("m".into()).unwrap();
        assert!(engine.run_studio_macro("m".into()).is_err());
    }
}
