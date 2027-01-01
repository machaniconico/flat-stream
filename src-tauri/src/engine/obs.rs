//! Engine-lifetime OBS identities and committed values. All changes run under scene.
use super::*;
use crate::obs_ws::Hub;
use serde_json::{json, Value};

#[derive(Default)]
pub(crate) struct ObsState {
    pub hub: Arc<Hub>,
    studio: bool,
    program: Option<String>,
    preview: Option<String>,
    items: HashMap<String, HashMap<String, (i32, bool)>>,
    pub last_id: i32,
}

fn canonical(db: f32) -> f32 {
    if db.is_finite() && db != 0.0 {
        db
    } else {
        0.0
    }
}

pub(crate) fn volume(db: f32) -> Value {
    let db = canonical(db);
    json!({"inputVolumeDb":db,"inputVolumeMul":10f64.powf(f64::from(db)/20.)})
}

impl ObsState {
    pub fn item_id(&self, slide: &str, layer: &str) -> Option<i32> {
        Some(self.items.get(slide)?.get(layer)?.0)
    }

    fn destination(hub: &Hub, previous: &mut Option<String>, slide: Option<&Slide>, kind: &str) {
        if previous.as_ref() == slide.map(|s| &s.id) {
            return;
        }
        *previous = slide.map(|s| s.id.clone());
        if let Some(s) = slide {
            hub.publish(
                4,
                kind,
                &[&s.name, &s.id],
                || json!({"sceneName":s.name,"sceneUuid":s.id}),
            );
        }
    }

    pub(super) fn audio_change(&self, s: &AudioSourceConfig, muted: bool, gain: f32) {
        let db = canonical(s.gain_db);
        if muted != s.muted {
            self.hub.publish(
                8,
                "InputMuteStateChanged",
                &[&s.name, &s.id],
                || json!({"inputName":s.name,"inputUuid":s.id,"inputMuted":s.muted}),
            );
        }
        if canonical(gain) != db {
            self.hub
                .publish(8, "InputVolumeChanged", &[&s.name, &s.id], || {
                    let mut data = volume(db);
                    data["inputName"] = json!(s.name);
                    data["inputUuid"] = json!(s.id);
                    data
                });
        }
    }

    fn visibility(hub: &Hub, slide: &Slide, id: i32, visible: bool) {
        hub.publish(
            128,
            "SceneItemEnableStateChanged",
            &[&slide.name, &slide.id],
            || {
                json!({
                    "sceneName":slide.name, "sceneUuid":slide.id,
                    "sceneItemId":id, "sceneItemEnabled":visible
                })
            },
        );
    }

    fn items(&mut self, slides: &[Slide]) {
        let old = std::mem::take(&mut self.items);
        for s in slides {
            let mut items = HashMap::new();
            for l in &s.layers {
                let visible = l.transform.visible;
                let id = if let Some(&(id, was)) = old.get(&s.id).and_then(|m| m.get(&l.id)) {
                    if visible != was {
                        Self::visibility(&self.hub, s, id, visible);
                    }
                    id
                } else {
                    let Some(next) = self.last_id.checked_add(1) else {
                        continue;
                    };
                    self.last_id = next;
                    next
                };
                items.insert(l.id.clone(), (id, visible));
            }
            self.items.insert(s.id.clone(), items);
        }
    }
}

impl StudioState {
    pub(crate) fn publish_selection(&mut self) {
        self.sync_browser();
        let selected = self
            .selected
            .as_deref()
            .and_then(|id| self.project.slide(id));
        let obs = &mut self.obs;
        if obs.studio != self.studio_mode {
            obs.studio = self.studio_mode;
            obs.hub.publish(
                1024,
                "StudioModeStateChanged",
                &[],
                || json!({"studioModeEnabled":obs.studio}),
            );
        }
        ObsState::destination(
            &obs.hub,
            &mut obs.program,
            if obs.studio {
                self.program_slide.as_ref()
            } else {
                selected
            },
            "CurrentProgramSceneChanged",
        );
        ObsState::destination(
            &obs.hub,
            &mut obs.preview,
            selected.filter(|_| obs.studio),
            "CurrentPreviewSceneChanged",
        );
    }
    pub(super) fn publish_items(&mut self) {
        self.sync_browser();
        self.obs.items(&self.project.slides)
    }

    pub(super) fn publish_visibility(&mut self, slide: &str, layer: &str, visible: bool) {
        self.sync_browser();
        let Some((id, previous)) = self.obs.items.get_mut(slide).and_then(|m| m.get_mut(layer))
        else {
            // An exhausted allocator leaves this layer editable but unaddressable.
            return;
        };
        if *previous != visible {
            *previous = visible;
            if let Some(s) = self.project.slide(slide) {
                ObsState::visibility(&self.obs.hub, s, *id, visible);
            }
        }
    }

    pub(crate) fn set_visibility(
        &mut self,
        slide: &str,
        layer: &str,
        visible: bool,
    ) -> StudioResult<()> {
        let target = self
            .slide_mut(slide)?
            .layers
            .iter_mut()
            .find(|l| l.id == layer)
            .ok_or_else(|| missing("layer", layer))?;
        target.transform.visible = visible;
        self.prune_media();
        self.publish_visibility(slide, layer, visible);
        Ok(())
    }

    pub(crate) fn set_gain(&mut self, index: usize, db: f32) -> StudioResult<()> {
        let source = &mut self.project.audio_sources[index];
        let channel = self
            .mixer
            .source_mut(&source.id)
            .ok_or_else(|| missing("audio source", &source.id))?;
        let previous = source.gain_db;
        source.gain_db = canonical(db);
        channel.config.gain_db = source.gain_db;
        self.obs.audio_change(source, source.muted, previous);
        Ok(())
    }
}
