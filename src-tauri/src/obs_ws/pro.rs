use super::*;
use crate::engine::{obs::volume, StudioState};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use flat_core::{AudioSourceConfig, AudioSourceKind, LayerKind, Project};
use std::collections::HashSet;

type Reply = Result<Value, Failure>;

fn optional_object(data: &Value) -> Result<(), Failure> {
    if !data.is_null() && !data.is_object() {
        return Err(301u16.into());
    }
    Ok(())
}

pub(super) fn scenes(engine: &StudioEngine, kind: &str, data: &Value) -> Reply {
    let mut scene = lock(&engine.scene);
    if !scene.studio_mode
        && matches!(
            kind,
            "GetCurrentPreviewScene" | "SetCurrentPreviewScene" | "TriggerStudioModeTransition"
        )
    {
        return Err(506u16.into());
    }
    match kind {
        "GetSceneList" => {
            scene.finish_due_swap();
            let program = scene.program();
            let preview = scene.selected_slide().filter(|_| scene.studio_mode);
            let scenes: Vec<_> = scene
                .project
                .slides
                .iter()
                .rev()
                .enumerate()
                .map(|(index, s)| {
                    json!({
                        "sceneIndex":index,"sceneName":s.name,"sceneUuid":s.id
                    })
                })
                .collect();
            Ok(
                json!({"scenes":scenes,"currentProgramSceneName":program.map(|s|&s.name),"currentProgramSceneUuid":program.map(|s|&s.id),
                "currentPreviewSceneName":preview.map(|s|&s.name),"currentPreviewSceneUuid":preview.map(|s|&s.id)}),
            )
        }
        "GetCurrentPreviewScene" => {
            optional_object(data)?;
            scene.finish_due_swap();
            let s = scene.selected_slide().ok_or(600u16)?;
            Ok(
                json!({"sceneName":s.name,"sceneUuid":s.id,"currentPreviewSceneName":s.name,"currentPreviewSceneUuid":s.id}),
            )
        }
        "TriggerStudioModeTransition" => {
            scene.finish_due_swap();
            scene.take_program(None, None, None, false);
            Ok(Value::Null)
        }
        _ => {
            let matches = target(data, "sceneUuid", "sceneName")?;
            let id = scene
                .project
                .slides
                .iter()
                .find(|s| matches(&s.id, &s.name))
                .ok_or(600u16)?
                .id
                .clone();
            scene.select(&id)?;
            if kind == "SetCurrentProgramScene" && scene.studio_mode {
                scene.take_program(None, None, None, false);
            } else {
                scene.publish_selection();
            }
            Ok(Value::Null)
        }
    }
}

struct Aliases<'a>(HashSet<&'a str>);
impl<'a> Aliases<'a> {
    fn new(sources: &'a [AudioSourceConfig]) -> Self {
        Self(sources.iter().map(|s| s.id.as_str()).collect())
    }

    fn layer(&self, slide: &str, layer: &str) -> String {
        let base = format!(
            "flat-stream:layer:{}:{}",
            URL_SAFE_NO_PAD.encode(slide),
            URL_SAFE_NO_PAD.encode(layer)
        );
        if !self.0.contains(base.as_str()) {
            return base;
        }
        for i in 1..=self.0.len() {
            let candidate = format!("{base}~{i}");
            if !self.0.contains(candidate.as_str()) {
                return candidate;
            }
        }
        unreachable!("more candidates than audio IDs")
    }
}

const TEXT: &str = "text_gdiplus";

fn list(project: &Project, data: &Value) -> Reply {
    optional_object(data)?;
    let filter = data
        .get("inputKind")
        .filter(|v| !v.is_null())
        .map(|v| v.as_str().ok_or(401u16))
        .transpose()?;
    let mut inputs = Vec::new();
    let mut add = |id: &str, name: &str, kind: &str| {
        if filter.is_none_or(|f| f == kind) {
            inputs.push(json!({"inputUuid":id,"inputName":name,"inputKind":kind,"unversionedInputKind":kind}));
        }
    };
    for s in &project.audio_sources {
        let kind = match s.kind {
            AudioSourceKind::Microphone => "flat_stream_microphone",
            AudioSourceKind::SystemAudio => "flat_stream_system_audio",
            AudioSourceKind::Application => "flat_stream_application",
            AudioSourceKind::Virtual => "flat_stream_virtual",
        };
        add(&s.id, &s.name, kind);
    }
    let aliases = Aliases::new(&project.audio_sources);
    for s in &project.slides {
        for l in &s.layers {
            if matches!(l.kind, LayerKind::Text { .. }) {
                add(&aliases.layer(&s.id, &l.id), &l.name, TEXT);
            }
        }
    }
    Ok(json!({"inputs":inputs}))
}

fn settings(
    scene: &mut StudioState,
    data: &Value,
    set: bool,
    matches: impl Fn(&str, &str) -> bool,
) -> Reply {
    let replacement = if set {
        let settings = required(data, "inputSettings")?;
        if !settings.is_object() {
            return Err(401u16.into());
        }
        let text = required(settings, "text")?.as_str().ok_or(401u16)?;
        if data.get("overlay").is_some_and(|v| !v.is_boolean()) {
            return Err(401u16.into());
        }
        Some(text)
    } else {
        None
    };
    let mut known = scene
        .project
        .audio_sources
        .iter()
        .any(|s| matches(&s.id, &s.name));
    let aliases = Aliases::new(&scene.project.audio_sources);
    for slide in &mut scene.project.slides {
        for l in &mut slide.layers {
            if !matches(&aliases.layer(&slide.id, &l.id), &l.name) {
                continue;
            }
            known = true;
            if let LayerKind::Text { text, .. } = &mut l.kind {
                if let Some(new) = replacement {
                    new.clone_into(text);
                    return Ok(Value::Null);
                }
                return Ok(json!({"inputKind":TEXT,"inputSettings":{"text":text}}));
            }
        }
    }
    Err(if known { 602u16 } else { 600u16 }.into())
}

fn gain(data: &Value) -> Result<f32, Failure> {
    let db = match (data.get("inputVolumeMul"), data.get("inputVolumeDb")) {
        (None, None) => return Err(300u16.into()),
        (Some(v), None) => {
            let mul = v
                .as_f64()
                .filter(|n| (0.0..=2.0).contains(n))
                .ok_or(400u16)?;
            if mul == 0.0 {
                -96.0
            } else {
                20.0 * mul.log10()
            }
        }
        (None, Some(v)) => v
            .as_f64()
            .filter(|n| (-100.0..=6.0).contains(n))
            .ok_or(400u16)?,
        _ => return Err(400u16.into()),
    };
    Ok(db.clamp(-96., 24.) as f32)
}

pub(super) fn inputs(engine: &StudioEngine, kind: &str, data: &Value) -> Reply {
    let mut scene = lock(&engine.scene);
    if kind == "GetInputList" {
        return list(&scene.project, data);
    }
    let matches = target(data, "inputUuid", "inputName")?;
    if matches!(kind, "GetInputSettings" | "SetInputSettings") {
        return settings(&mut scene, data, kind == "SetInputSettings", matches);
    }
    let db = if kind == "SetInputVolume" {
        Some(gain(data)?)
    } else {
        None
    };
    let (index, s) = scene
        .project
        .audio_sources
        .iter()
        .enumerate()
        .find(|(_, s)| matches(&s.id, &s.name))
        .ok_or(600u16)?;
    if let Some(db) = db {
        scene.set_gain(index, db)?;
        return Ok(Value::Null);
    }
    match kind {
        "GetInputVolume" => Ok(volume(s.gain_db)),
        "GetInputMute" => Ok(json!({"inputMuted":s.muted})),
        _ => {
            let id = s.id.clone();
            let value = if kind == "SetInputMute" {
                Some(boolean(data, "inputMuted")?)
            } else {
                None
            };
            let muted = scene.set_mute(&id, value)?;
            if value.is_some() {
                Ok(Value::Null)
            } else {
                Ok(json!({"inputMuted":muted}))
            }
        }
    }
}

pub(super) fn items(engine: &StudioEngine, kind: &str, data: &Value) -> Reply {
    let matches = target(data, "sceneUuid", "sceneName")?;
    let id = if kind == "GetSceneItemList" {
        None
    } else {
        Some(
            required(data, "sceneItemId")?
                .as_u64()
                .and_then(|v| i32::try_from(v).ok())
                .ok_or(400u16)?,
        )
    };
    let enabled = if kind == "SetSceneItemEnabled" {
        Some(boolean(data, "sceneItemEnabled")?)
    } else {
        None
    };
    let mut scene = lock(&engine.scene);
    let s = scene
        .project
        .slides
        .iter()
        .find(|s| matches(&s.id, &s.name))
        .ok_or(600u16)?;
    if let Some(id) = id {
        let l = s
            .layers
            .iter()
            .find(|l| scene.obs.item_id(&s.id, &l.id) == Some(id))
            .ok_or(600u16)?;
        if let Some(visible) = enabled {
            let (slide, layer) = (s.id.clone(), l.id.clone());
            scene.set_visibility(&slide, &layer, visible)?;
            return Ok(Value::Null);
        }
        return Ok(json!({"sceneItemEnabled":l.transform.visible}));
    }
    let aliases = Aliases::new(&scene.project.audio_sources);
    let mut layers: Vec<_> = s.layers.iter().collect();
    layers.sort_by_key(|l| l.transform.z_index);
    let mut items = Vec::with_capacity(layers.len());
    for (index, l) in layers.into_iter().enumerate() {
        let id = scene.obs.item_id(&s.id, &l.id).ok_or(702u16)?;
        items.push(json!({"sceneItemId":id,"sourceName":l.name,"sourceUuid":aliases.layer(&s.id,&l.id),"sceneItemEnabled":l.transform.visible,"sceneItemIndex":index}));
    }
    Ok(json!({"sceneItems":items}))
}
