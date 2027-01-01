use crate::{
    CropRect, Layer, LayerKind, Project, Slide, Transform, DEFAULT_CANVAS_HEIGHT,
    DEFAULT_CANVAS_WIDTH,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

const MAX_BYTES: usize = 10 * 1024 * 1024;

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
pub struct ObsImportReport {
    pub imported_slides: usize,
    pub imported_layers: usize,
    pub warnings: Vec<String>,
    pub unsupported_sources: Vec<String>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct ObsImportResult {
    pub project: Project,
    pub report: ObsImportReport,
}

fn string(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}

fn number(v: &Value, fallback: f32) -> f32 {
    v.as_f64().map_or(fallback, |x| x as f32)
}

fn kind(source: &Value) -> Option<LayerKind> {
    let s = &source["settings"];
    Some(match string(&source["id"]) {
        "monitor_capture"
        | "display_capture"
        | "xshm_input"
        | "pipewire-desktop-capture-source" => LayerKind::Screen {
            source_id: String::new(),
        },
        "window_capture"
        | "xcomposite_input"
        | "pipewire-window-capture-source"
        | "game_capture" => LayerKind::Window {
            source_id: String::new(),
            title: string(&s["window"]).into(),
        },
        "dshow_input" | "v4l2_input" | "av_capture_input" | "macos-avcapture" => {
            LayerKind::Camera {
                device_id: String::new(),
            }
        }
        "image_source" => LayerKind::Image {
            path: string(&s["file"]).into(),
        },
        "text_gdiplus" | "text_gdiplus_v2" | "text_gdiplus_v3" | "text_ft2_source"
        | "text_ft2_source_v2" => LayerKind::Text {
            text: string(&s["text"]).into(),
            font_family: None,
            font_size: 32.,
            color: "#f5f5f7".into(),
        },
        "ffmpeg_source" | "vlc_source" => LayerKind::Media {
            path: s["local_file"]
                .as_str()
                .filter(|p| !p.is_empty())
                .unwrap_or_else(|| string(&s["input"]))
                .into(),
            looping: s["looping"].as_bool().unwrap_or(true),
            playing: true,
            volume: 1.,
            muted: false,
        },
        "browser_source" => LayerKind::Browser {
            url: string(&s["url"]).into(),
            width: number(&s["width"], 1280.) as u32,
            height: number(&s["height"], 720.) as u32,
            css: String::new(),
            fps: 30,
            shutdown_when_hidden: false,
            refresh_on_activate: false,
            audio_routing: Default::default(),
            local_html: false,
        },
        _ => return None,
    })
}

fn transform(item: &Value, source: &Value, z: usize) -> Transform {
    // OBS stores crop in source pixels. Bounds, when present, already describe the output size.
    let axis = |key: &str, dimension: &str, fallback: u32| {
        let bounds = number(&item["bounds"][key], 0.);
        let native = number(&source["settings"][dimension], 0.);
        let base = if native > 0. {
            native
        } else if bounds > 0. {
            bounds
        } else {
            fallback as f32
        };
        let size = if bounds > 0. {
            bounds
        } else {
            base * number(&item["scale"][key], 1.).abs()
        };
        (base, size)
    };
    let (w, width) = axis("x", "width", DEFAULT_CANVAS_WIDTH);
    let (h, height) = axis("y", "height", DEFAULT_CANVAS_HEIGHT);
    Transform {
        x: number(&item["pos"]["x"], 0.),
        y: number(&item["pos"]["y"], 0.),
        width,
        height,
        rotation: number(&item["rot"], 0.),
        z_index: z as i32,
        visible: item["visible"].as_bool().unwrap_or(true),
        locked: item["locked"].as_bool().unwrap_or(false),
        crop: CropRect {
            left: number(&item["crop_left"], 0.) / w,
            right: number(&item["crop_right"], 0.) / w,
            top: number(&item["crop_top"], 0.) / h,
            bottom: number(&item["crop_bottom"], 0.) / h,
        },
        ..Transform::default()
    }
}

pub fn import_obs_scene_collection(json: &str) -> Result<ObsImportResult, String> {
    if json.len() > MAX_BYTES {
        return Err("OBS JSON は 10 MiB 以下にしてください。".into());
    }
    let root: Value =
        serde_json::from_str(json).map_err(|e| format!("OBS JSON が不正です。{e}"))?;
    let sources = root["sources"]
        .as_array()
        .ok_or("OBS JSON に sources 配列がありません。")?;
    let mut names = HashMap::new();
    let mut uuids = HashMap::new();
    for (i, source) in sources.iter().enumerate() {
        for (key, index) in [("name", &mut names), ("uuid", &mut uuids)] {
            if let Some(value) = source[key].as_str().filter(|v| !v.is_empty()) {
                index.insert(value, i);
            }
        }
    }
    let mut project = Project::new(string(&root["name"]));
    let mut report = ObsImportReport::default();
    let mut unsupported = HashSet::new();
    // Bound expansion when many small references point to a single large text source.
    let mut budget = MAX_BYTES * 4;
    for (i, scene) in sources
        .iter()
        .enumerate()
        .filter(|(_, s)| s["id"] == "scene")
    {
        let mut slide = Slide::new(format!("obs-scene-{i}"), string(&scene["name"]));
        let mut occurrences = HashMap::<usize, usize>::new();
        for (z, item) in scene["settings"]["items"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
        {
            budget = budget
                .checked_sub(512)
                .ok_or("OBS の展開後のデータが大きすぎます。")?;
            let name = string(&item["name"]);
            let uuid = string(&item["source_uuid"]);
            let Some(&index) = uuids.get(uuid).or_else(|| names.get(name)) else {
                let label = if name.is_empty() { uuid } else { name };
                report.warnings.push(format!(
                    "参照先が見つかりません。「{label}」をスキップしました。"
                ));
                continue;
            };
            let source = &sources[index];
            let label = string(&source["name"]);
            let settings = &source["settings"];
            let bytes = ["window", "file", "text", "local_file", "input", "url"]
                .iter()
                .map(|key| string(&settings[*key]).len())
                .sum::<usize>();
            budget = budget
                .checked_sub(label.len() + bytes)
                .ok_or("OBS の展開後のデータが大きすぎます。")?;
            let Some(kind) = kind(source) else {
                if unsupported.insert(index) {
                    let id = string(&source["id"]);
                    report.unsupported_sources.push(format!("{label} ({id})"));
                    report.warnings.push(format!(
                        "未対応のソース「{label}」({id}) をスキップしました。"
                    ));
                }
                continue;
            };
            let count = occurrences.entry(index).or_default();
            let id = format!("obs-layer-{index}-{count}");
            *count += 1;
            slide
                .layers
                .push(Layer::new(id, label, kind).with_transform(transform(item, source, z)));
            report.imported_layers += 1;
        }
        project.slides.push(slide);
    }
    report.imported_slides = project.slides.len();
    if project.slides.is_empty() {
        return Err("OBS JSON にシーンがありません。".into());
    }
    // Project selection is runtime state. All backends select the first slide on replacement.
    if let Some(current) = root["current_scene"].as_str() {
        if let Some(index) = project.slides.iter().position(|s| s.name == current) {
            project.slides[..=index].rotate_right(1);
        }
    }
    project.sanitize();
    Ok(ObsImportResult { project, report })
}

#[cfg(test)]
mod tests {
    use super::*;
    const SAMPLE: &str = include_str!("../../../src/test/fixtures/obs-collection.json");

    #[test]
    fn scenes_sources_and_magic_move() {
        let ObsImportResult { project, report } = import_obs_scene_collection(SAMPLE).unwrap();
        assert_eq!(project.name, "配信セット");
        assert_eq!((report.imported_slides, report.imported_layers), (2, 9));
        assert_eq!(report.unsupported_sources, ["音声 (wasapi_input_capture)"]);
        assert_eq!(report.warnings.len(), 2);
        assert!(report.warnings[0].contains("音声"));
        assert!(report.warnings[1].contains("削除済み"));
        assert_eq!(project.slides[0].name, "本番");
        let layers = &project.slides[0].layers;
        assert!(matches!(layers[0].kind, LayerKind::Screen { .. }));
        assert!(matches!(layers[1].kind, LayerKind::Window { .. }));
        assert!(matches!(layers[2].kind, LayerKind::Camera { .. }));
        assert!(matches!(&layers[3].kind,LayerKind::Image{path} if path=="bg.png"));
        assert!(matches!(&layers[4].kind,LayerKind::Text{text,..} if text=="こんにちは"));
        assert!(matches!(&layers[5].kind,LayerKind::Media{path,..} if path=="clip.mp4"));
        assert!(matches!(&layers[6].kind,LayerKind::Browser{url,..} if url=="https://example.org"));
        let other = &project.slides[1].layers;
        assert_eq!(layers[4].id, other[0].id);
        assert_ne!(other[0].id, other[1].id);
        assert_eq!(
            Project::from_json(&project.to_json().unwrap()).unwrap(),
            project
        );
    }

    #[test]
    fn transforms() {
        let project = import_obs_scene_collection(SAMPLE).unwrap().project;
        let layers = &project.slides[0].layers;
        let t = &layers[0].transform;
        assert_eq!(
            (t.x, t.y, t.width, t.height, t.rotation),
            (-10., 50., 960., 270., 15.)
        );
        assert!(!t.visible && t.locked);
        assert_eq!(
            t.crop,
            CropRect {
                left: 0.1,
                right: 0.2,
                top: 0.1,
                bottom: 0.2
            }
        );
        let bounds = &layers[1].transform;
        assert_eq!(
            (bounds.width, bounds.height, bounds.z_index),
            (800., 450., 1)
        );
    }

    #[test]
    fn invalid_and_size_boundary() {
        assert!(import_obs_scene_collection("{")
            .unwrap_err()
            .contains("不正"));
        for json in [
            r#"{"sources":[]}"#,
            r#"{"sources":[{"id":"image_source"}]}"#,
        ] {
            assert!(import_obs_scene_collection(json)
                .unwrap_err()
                .contains("シーン"));
        }
        let mut s = SAMPLE.to_owned();
        s.push_str(&" ".repeat(MAX_BYTES - s.len()));
        assert!(import_obs_scene_collection(&s).is_ok());
        s.push(' ');
        assert!(import_obs_scene_collection(&s)
            .unwrap_err()
            .contains("10 MiB"));
    }

    #[test]
    fn sanitizes_extremes_and_defaults_to_first() {
        let p = import_obs_scene_collection(r#"{"sources":[
            {"id":"scene","name":"先頭","settings":{"items":[{"name":"web","pos":{"x":1e30},"scale":{"x":1e20},"crop_left":999999,"crop_right":999999}]}},
            {"id":"scene","name":"次"},
            {"id":"browser_source","name":"web","settings":{"url":"javascript:bad","width":9999999}}
        ]}"#).unwrap().project;
        assert_eq!(p.slides[0].name, "先頭");
        let l = &p.slides[0].layers[0];
        assert_eq!(l.transform.x, crate::COORD_LIMIT);
        assert_eq!(l.transform.width, crate::COORD_LIMIT);
        assert!(l.transform.crop.left + l.transform.crop.right <= 1.);
        assert!(matches!(&l.kind, LayerKind::Browser{url,width:3840,..} if url.is_empty()));
    }
}
