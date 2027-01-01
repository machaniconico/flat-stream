pub mod browser_source;
mod highlight;
pub mod magic_move;
pub mod model;
pub mod obs_import;
mod platform;
pub use platform::*;
pub mod preset;
pub mod privacy;
pub mod audio_plugin_protocol;
pub mod game_capture;
pub use game_capture::{GameCaptureMode, GameCaptureState, GameCaptureReason, GameCaptureCapability, GameCaptureStatus, GameCaptureStartRequest};
pub mod probe;
pub mod snap;
mod whip;

pub use highlight::{HighlightDetector, HighlightTrigger};
pub use magic_move::{
    interpolate_at_elapsed, interpolate_slides, interpolate_transform,
    interpolate_with_transition,
};
pub use model::*;
pub use obs_import::{import_obs_scene_collection, ObsImportReport, ObsImportResult};
pub use preset::{preset_project, starter_project, PresetKind};
pub use privacy::{
    decode_percent, redact_user_profile_paths, redact_sensitive_text, redact_stream_secrets, should_mask_window_title,
    srt_credential_ranges, srt_url_end, trim_field_quote, whip_secrets,
};
pub use snap::{snap_rect, snap_rect_to_canvas, Rect, SnapGuides, SnapResult};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_stream_url_preserves_rtmp_key_and_drops_saved_srt_stream_id() {
        for url in ["rtmp://a.rtmp.youtube.com/live2/KEY", "srt://h:9000?streamid=abc"] {
            let input = serde_json::json!({"output": {"rtmp_url": url}});
            let project = Project::from_json(&input.to_string()).unwrap();
            assert_eq!(project.output.rtmp_url.as_deref(), Some(url));
            let saved: serde_json::Value =
                serde_json::from_str(&project.to_json().unwrap()).unwrap();
            assert_eq!(
                saved["output"]["rtmp_url"],
                if url.starts_with("srt:") {
                    "srt://h:9000"
                } else {
                    url
                }
            );
        }
    }

    #[test]
    fn legacy_audio_defaults_are_omitted_and_new_values_are_bounded() {
        let mut project = Project::from_json(r#"{"audio_sources":[{"id":"a","name":"A"}]}"#).unwrap();
        let source = &project.audio_sources[0];
        assert!(!source.ducking_enabled);
        assert_eq!(source.ducking_amount_db, -12.0);
        assert_eq!(source.ducking_threshold_db, -32.0);
        assert_eq!(project.output.loudness_target_lufs, None);
        let saved = project.to_json().unwrap();
        assert!(!saved.contains("ducking_"));
        assert!(!saved.contains("loudness_target_lufs"));
        project.audio_sources[0].ducking_amount_db = -50.0;
        project.audio_sources[0].ducking_threshold_db = 1.0;
        project.output.loudness_target_lufs = Some(-30.0);
        project.sanitize();
        assert_eq!(project.audio_sources[0].ducking_amount_db, -30.0);
        assert_eq!(project.audio_sources[0].ducking_threshold_db, -6.0);
        assert_eq!(project.output.loudness_target_lufs, Some(-24.0));
    }

    #[test]
    fn legacy_presets_reproduce_identical_json_bytes() {
        let fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../../../src/test/fixtures/rust-core.json"
        )).unwrap();
        for kind in PresetKind::all() {
            let old: Project = serde_json::from_value(fixture["presets"][kind.as_str()].clone()).unwrap();
            let json = Project::from_preset(kind).to_json().unwrap();
            assert_eq!(old.to_json().unwrap().as_bytes(), json.as_bytes());
        }
    }

    #[test]
    fn obs_filters_sanitize_and_round_trip() {
        use LayerFilterKind::*;
        let mut layer: Layer = serde_json::from_str(r#"{
            "id":"a","name":"A","kind":{"kind":"camera","device_id":"cam"},
            "filters":[
                {"id":"a","kind":{"type":"luma_key","luma_min":0.4,"luma_max":-1,"luma_min_smooth":2}},
                {"id":"b","kind":{"type":"color_key","key_color":[1,2,3],"similarity":-1,"smoothness":2}},
                {"id":"c","kind":{"type":"color_grade","preset":"cool","intensity":2}},
                {"id":"d","kind":{"type":"scroll","offset_x":-2,"offset_y":2}},
                {"id":"e","kind":{"type":"vignette","strength":-1,"softness":2}}
            ]
        }"#).unwrap();
        if let LumaKey { luma_max_smooth, .. } = &mut layer.filters[0].kind {
            *luma_max_smooth = f32::NAN;
        }
        layer.sanitize();
        assert_eq!(layer.filters[0].kind, LumaKey { luma_min: 0.4, luma_max: 0.4, luma_min_smooth: 1., luma_max_smooth: 0. });
        assert_eq!(layer.filters[1].kind, ColorKey { key_color: [1,2,3], similarity: 0., smoothness: 1. });
        assert_eq!(layer.filters[2].kind, ColorGrade { preset: ColorGradePreset::Cool, intensity: 1. });
        assert_eq!(layer.filters[3].kind, Scroll { offset_x: -1., offset_y: 1. });
        assert_eq!(layer.filters[4].kind, Vignette { strength: 0., softness: 1. });
        assert_eq!(serde_json::from_str::<Layer>(&serde_json::to_string(&layer).unwrap()).unwrap(), layer);
    }

    #[test]
    fn obs_audio_defaults_ranges_and_round_trip() {
        let mut source = AudioSourceConfig::new("a", "A");
        let legacy = serde_json::to_string(&source).unwrap();
        for field in ["pre_gain_db", "invert_polarity", "high_pass_hz", "low_pass_hz",
                      "expander_threshold_db", "expander_ratio", "noise_suppression"] {
            assert!(!legacy.contains(field));
        }
        assert_eq!(serde_json::from_str::<AudioSourceConfig>(&legacy).unwrap(), source);
        source.pre_gain_db = f32::NAN;
        source.high_pass_hz = f32::INFINITY;
        source.low_pass_hz = -1.;
        source.expander_threshold_db = f32::NAN;
        source.expander_ratio = f32::INFINITY;
        source.noise_suppression = -1.;
        source.sanitize();
        assert_eq!(serde_json::to_string(&source).unwrap(), legacy);
        source.pre_gain_db = 99.;
        source.invert_polarity = true;
        source.high_pass_hz = 1.;
        source.low_pass_hz = 24000.;
        source.expander_threshold_db = 10.;
        source.expander_ratio = 12.;
        source.noise_suppression = 2.;
        source.sanitize();
        assert_eq!([source.pre_gain_db, source.high_pass_hz, source.low_pass_hz], [30., 20., 20000.]);
        assert_eq!([source.expander_threshold_db, source.expander_ratio, source.noise_suppression], [0., 10., 1.]);
        assert_eq!(serde_json::from_str::<AudioSourceConfig>(&serde_json::to_string(&source).unwrap()).unwrap(), source);
    }

    #[test]
    fn frontend_fixture_matches_serialized_presets() {
        let fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../../../src/test/fixtures/rust-core.json"
        )).unwrap();
        for kind in PresetKind::all() {
            let project = Project::from_preset(kind);
            let actual: serde_json::Value = serde_json::from_str(&project.to_json().unwrap()).unwrap();
            assert_eq!(fixture["presets"][kind.as_str()], actual);
        }
    }

    #[test]
    fn soundboard_legacy_and_round_trip() {
        let mut project = Project::from_json("{}").unwrap();
        let empty = serde_json::to_value(&project).unwrap();
        assert!(empty.get("soundboard").is_none() && empty.get("macros").is_none());
        project.soundboard = vec![SoundPad {
            id: String::new(), name: " ".into(), kind: SoundPadKind::Chime,
            gain_db: 50.0, routing: BusRouting::all(),
        }; 33];
        project.soundboard[1].gain_db = -80.0;
        project.soundboard[2].gain_db = f32::NAN;
        project.macros = vec![StudioMacro {
            id: String::new(), name: String::new(), steps: vec![MacroStep::Delay { ms: 50000 }; 33],
        }; 33];
        project.sanitize();
        assert_eq!((project.soundboard.len(), project.macros.len()), (32, 32));
        assert!(project.soundboard.iter().all(|p| !p.id.is_empty() && !p.name.trim().is_empty()));
        assert_eq!(project.soundboard[0].gain_db, 12.0);
        assert_eq!(project.soundboard[1].gain_db, -60.0);
        assert_eq!(project.soundboard[2].gain_db, 0.0);
        assert_eq!(project.macros[0].steps, vec![MacroStep::Delay { ms: 10000 }; 32]);
        assert_eq!(Project::from_json(&project.to_json().unwrap()).unwrap(), project);
    }

    #[test]
    fn legacy_output_defaults_and_limits() {
        let mut output: OutputConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(output.record_format, RecordFormat::Mp4);
        assert_eq!(output.replay_buffer_seconds, 30);
        assert_eq!(output.keyframe_interval_secs, 2);
        output.encoder_preset = " ".into();
        output.keyframe_interval_secs = 0;
        output.replay_buffer_seconds = 500;
        output.sanitize();
        assert_eq!(output.encoder_preset, "veryfast");
        assert_eq!(output.keyframe_interval_secs, 1);
        assert_eq!(output.replay_buffer_seconds, 300);
    }

    #[test]
    fn extended_presets_and_4k60_survive_sanitize() {
        for preset in ENCODER_PRESETS {
            for (width, height) in [(3840, 2160), (2160, 3840)] {
                let mut output = OutputConfig {
                    width, height, fps: 60,
                    video_bitrate_kbps: 200_001,
                    encoder_preset: preset.to_uppercase(),
                    ..OutputConfig::default()
                };
                output.sanitize();
                assert_eq!(output.encoder_preset, preset);
                assert_eq!((output.width, output.height, output.fps), (width, height, 60));
                assert_eq!(output.video_bitrate_kbps, 200_000);
            }
        }
    }

    #[test]
    fn output_encoder_preset_is_normalized_or_defaulted() {
        for (preset, expected) in [
            ("p4", "veryfast"),
            ("bogus", "veryfast"),
            ("FaStEr", "faster"),
            ("VERYSLOW", "veryslow"),
        ] {
            let mut output = OutputConfig {
                encoder_preset: preset.into(),
                ..OutputConfig::default()
            };
            output.sanitize();
            assert_eq!(output.encoder_preset, expected, "preset {preset:?}");
        }
    }

    #[test]
    fn transform_sanitize_nan_and_negative_sizes() {
        let mut t = Transform {
            x: f32::NAN,
            y: f32::INFINITY,
            width: -320.0,
            height: f32::NAN,
            opacity: 2.5,
            corner_radius: -8.0,
            rotation: f32::NEG_INFINITY,
            z_index: 3,
            visible: true,
            locked: false,
            blur_radius: f32::NAN,
            crop: CropRect {
                left: f32::NAN,
                top: -1.0,
                right: 0.75,
                bottom: 0.75,
            },
        };
        t.sanitize();
        assert_eq!(t.x, 0.0);
        assert_eq!(t.y, 0.0);
        assert_eq!(t.width, 0.0);
        assert_eq!(t.height, 0.0);
        assert_eq!(t.opacity, 1.0);
        assert_eq!(t.corner_radius, 0.0);
        assert_eq!(t.rotation, 0.0);
        assert_eq!(t.blur_radius, 0.0);
        assert_eq!(t.crop.left, 0.0);
        assert_eq!(t.crop.top, 0.0);
        assert_eq!(t.crop.right, 0.75);
        assert_eq!(t.crop.bottom, 0.75);
        assert!(t.crop.left + t.crop.right <= 1.0);
        assert!(t.crop.top + t.crop.bottom <= 1.0);
    }

    #[test]
    fn transform_sanitize_clamps_extreme_coordinates() {
        let mut t = Transform {
            x: -1e30,
            y: 1e30,
            width: 1e20,
            height: f32::MAX,
            ..Transform::default()
        };
        t.sanitize();
        assert_eq!(t.x, -COORD_LIMIT);
        assert_eq!(t.y, COORD_LIMIT);
        assert_eq!(t.width, COORD_LIMIT);
        assert_eq!(t.height, COORD_LIMIT);
        let mut normal = Transform::new(-600.0, 900.0, 1000.0, 120.0);
        normal.sanitize();
        assert_eq!(normal, Transform::new(-600.0, 900.0, 1000.0, 120.0));
    }

    #[test]
    fn magic_move_zero_duration_snaps_to_target() {
        let mut from = Slide::new("a", "A");
        from.layers.push(
            Layer::new(
                "screen",
                "Screen",
                LayerKind::Screen {
                    source_id: "s".to_string(),
                },
            )
            .with_transform(Transform::new(0.0, 0.0, 100.0, 100.0)),
        );
        let mut to = Slide::new("b", "B");
        to.transition = MagicMoveTransition::new(0, Easing::Spring);
        to.layers.push(
            Layer::new(
                "screen",
                "Screen",
                LayerKind::Screen {
                    source_id: "s".to_string(),
                },
            )
            .with_transform(Transform::new(300.0, 200.0, 400.0, 300.0)),
        );

        let sampled = interpolate_at_elapsed(&from, &to, 0);
        assert_eq!(sampled.layers.len(), 1);
        let t = sampled.layers[0].transform;
        assert_eq!(t.x, 300.0);
        assert_eq!(t.y, 200.0);
        assert_eq!(t.width, 400.0);
        assert_eq!(to.transition.progress(0), 1.0);
    }

    #[test]
    fn magic_move_interpolates_common_layers_and_handles_missing() {
        let mut from = Slide::new("a", "A");
        from.layers = vec![
            Layer::new(
                "screen",
                "Screen",
                LayerKind::ColorCard {
                    color: "#ffffff".to_string(),
                },
            )
            .with_transform(Transform {
                x: 0.0,
                y: 0.0,
                width: 100.0,
                height: 100.0,
                opacity: 1.0,
                corner_radius: 0.0,
                ..Transform::default()
            }),
            Layer::new("only-a", "Only A", LayerKind::ColorCard { color: "#ff0000".to_string() }),
        ];
        let mut to = Slide::new("b", "B");
        to.transition = MagicMoveTransition::new(1000, Easing::Linear);
        to.layers = vec![
            Layer::new(
                "screen",
                "Screen",
                LayerKind::ColorCard {
                    color: "#000000".to_string(),
                },
            )
            .with_transform(Transform {
                x: 100.0,
                y: 100.0,
                width: 200.0,
                height: 200.0,
                opacity: 0.5,
                corner_radius: 20.0,
                ..Transform::default()
            }),
            Layer::new("only-b", "Only B", LayerKind::Text {
                text: "B".to_string(),
                font_family: None,
                font_size: 20.0,
                color: "#ffffff".to_string(),
            }),
        ];

        let mid = interpolate_slides(&from, &to, 0.5);
        let screen = mid.layers.iter().find(|l| l.id == "screen").unwrap();
        assert!((screen.transform.x - 50.0).abs() < 1e-4);
        assert!((screen.transform.width - 150.0).abs() < 1e-4);
        assert!((screen.transform.opacity - 0.75).abs() < 1e-4);
        assert!((screen.transform.corner_radius - 10.0).abs() < 1e-4);
        let only_a = mid.layers.iter().find(|l| l.id == "only-a").unwrap();
        assert!((only_a.transform.opacity - 0.5).abs() < 1e-4);
        let only_b = mid.layers.iter().find(|l| l.id == "only-b").unwrap();
        assert!((only_b.transform.opacity - 0.5).abs() < 1e-4);
    }

    #[test]
    fn privacy_mask_stays_on_top_when_fading_out_layer_shares_max_z() {
        let max_z = Transform {
            z_index: i32::MAX,
            ..Transform::default()
        };
        let content = Layer::new("secret", "Secret", LayerKind::ColorCard {
            color: "#ff0000".to_string(),
        })
        .with_transform(max_z);
        let mut mask = Layer::new("mask", "Mask", LayerKind::ColorCard {
            color: "#262d3a".to_string(),
        })
        .with_transform(max_z);
        mask.group_id = Some(PRIVACY_GROUP.to_string());
        let blur = Layer::new("blur", "Blur", LayerKind::ColorCard {
            color: "#000000".to_string(),
        })
        .with_transform(Transform {
            blur_radius: 12.0,
            ..max_z
        });

        let mut from = Slide::new("a", "A");
        from.layers = vec![content, mask.clone(), blur.clone()];
        let mut to = Slide::new("b", "B");
        to.transition = MagicMoveTransition::new(1000, Easing::Linear);
        to.layers = vec![mask, blur];

        for t in [0.1, 0.5, 0.9] {
            let mid = interpolate_slides(&from, &to, t);
            assert!(mid.layers.iter().all(|l| l.transform.z_index == i32::MAX));
            let mut order: Vec<&Layer> = mid.layers.iter().collect();
            sort_layers_for_draw(&mut order);
            let ids: Vec<&str> = order.iter().map(|l| l.id.as_str()).collect();
            // plain < blurred < dedicated privacy mask (privacy mask frontmost)
            assert_eq!(ids, ["secret", "blur", "mask"], "t={t}");
        }
    }

    #[test]
    fn privacy_mask_stays_on_top_of_blurred_secret_fading_out_at_max_z() {
        let max_z = Transform {
            z_index: i32::MAX,
            ..Transform::default()
        };
        // 秘密レイヤー自体が blur_radius=1 を持つ(通常グループ)
        let secret = Layer::new("secret", "Secret", LayerKind::ColorCard {
            color: "#ff0000".to_string(),
        })
        .with_transform(Transform {
            blur_radius: 1.0,
            ..max_z
        });
        let mut mask = Layer::new("mask", "Mask", LayerKind::ColorCard {
            color: "#262d3a".to_string(),
        })
        .with_transform(max_z);
        mask.group_id = Some(PRIVACY_GROUP.to_string());

        let mut from = Slide::new("a", "A");
        from.layers = vec![secret, mask.clone()];
        let mut to = Slide::new("b", "B");
        to.transition = MagicMoveTransition::new(1000, Easing::Linear);
        to.layers = vec![mask];

        let mid = interpolate_slides(&from, &to, 0.5);
        assert!(mid.layers.iter().all(|l| l.transform.z_index == i32::MAX));
        let mut order: Vec<&Layer> = mid.layers.iter().collect();
        sort_layers_for_draw(&mut order);
        let ids: Vec<&str> = order.iter().map(|l| l.id.as_str()).collect();
        assert_eq!(ids, ["secret", "mask"]);
        assert_eq!(order.last().unwrap().id, "mask");
    }

    #[test]
    fn privacy_priority_has_three_levels() {
        let plain = Layer::new("p", "P", LayerKind::ColorCard {
            color: "#000000".to_string(),
        });
        let mut blurred = plain.clone();
        blurred.transform.blur_radius = 3.0;
        let mut mask = plain.clone();
        mask.group_id = Some(PRIVACY_GROUP.to_string());
        let mut blurred_mask = blurred.clone();
        blurred_mask.group_id = Some(PRIVACY_GROUP.to_string());
        assert_eq!(plain.privacy_priority(), 0);
        assert_eq!(blurred.privacy_priority(), 1);
        assert_eq!(mask.privacy_priority(), 2);
        assert_eq!(blurred_mask.privacy_priority(), 2);
        assert!(!plain.is_privacy_mask());
        assert!(blurred.is_privacy_mask() && mask.is_privacy_mask());
    }

    #[test]
    fn empty_slides_are_safe_for_interpolation() {
        let from = Slide::new("a", "A");
        let to = Slide::new("b", "B");
        let result = interpolate_slides(&from, &to, 0.5);
        assert!(result.layers.is_empty());
        let at_zero = interpolate_at_elapsed(&from, &to, 0);
        assert!(at_zero.layers.is_empty());
        let mut project = Project::new("empty");
        project.slides.push(from);
        project.slides.push(to);
        project.sanitize();
        assert_eq!(project.slides.len(), 2);
    }

    #[test]
    fn easing_endpoints_and_nan_progress() {
        for easing in [Easing::Linear, Easing::EaseInOut, Easing::Spring] {
            assert_eq!(ease(easing, 0.0), 0.0);
            assert!((ease(easing, 1.0) - 1.0).abs() < 1e-6);
            assert_eq!(ease(easing, f32::NAN), 0.0);
        }
        let transition = MagicMoveTransition::new(400, Easing::EaseInOut);
        assert_eq!(transition.progress(0), 0.0);
        assert_eq!(transition.progress(400), 1.0);
        assert_eq!(transition.progress(99999), 1.0);
    }

    #[test]
    fn snap_rect_snaps_edges_and_center() {
        let guides = SnapGuides::for_canvas(1920.0, 1080.0);
        let rect = Rect::new(10.0, 8.0, 200.0, 100.0);
        let snapped = snap_rect(rect, &guides.clone(), 16.0);
        assert!(snapped.snapped_x);
        assert!(snapped.snapped_y);
        assert_eq!(snapped.x, 0.0);
        assert_eq!(snapped.y, 0.0);
        assert_eq!(snapped.guide_x, Some(0.0));
        assert_eq!(snapped.guide_y, Some(0.0));

        let center_rect = Rect::new(850.0, 500.0, 200.0, 100.0);
        let centered = snap_rect_to_canvas(center_rect, 1920.0, 1080.0, 12.0);
        assert!(centered.snapped_x);
        assert!(centered.snapped_y);
        assert!((centered.x - 860.0).abs() < 1e-4);
        assert!((centered.y - 490.0).abs() < 1e-4);
    }

    #[test]
    fn snap_rect_no_snap_outside_threshold_and_negative_size() {
        let guides = SnapGuides::new(vec![1000.0], vec![1000.0]);
        let snapped = snap_rect(Rect::new(10.0, 20.0, -50.0, -20.0), &guides, 5.0);
        assert!(!snapped.snapped_x);
        assert!(!snapped.snapped_y);
        assert_eq!(snapped.width, 0.0);
        assert_eq!(snapped.height, 0.0);
        let nan = snap_rect(Rect::new(f32::NAN, 0.0, 10.0, 10.0), &guides, f32::NAN);
        assert!(nan.x.is_finite());
    }

    #[test]
    fn presets_are_valid_and_serializable() {
        let kinds = PresetKind::all();
        assert_eq!(kinds.len(), 3);
        for kind in kinds {
            let project = Project::from_preset(kind);
            assert!(!project.slides.is_empty(), "{:?}", kind);
            assert!(!project.audio_sources.is_empty());
            let json = project.to_json().unwrap();
            let restored = Project::from_json(&json).unwrap();
            assert_eq!(project, restored);
        }
        let game = Project::from_preset(PresetKind::GameStream);
        assert_eq!(game.slides.len(), 2);
        assert!(game.slides[0].layers.iter().any(|l| l.id == "screen"));
        let project = Project::from_preset(PresetKind::TalkCamera);
        assert!(project
            .slides
            .iter()
            .flat_map(|s| &s.layers)
            .any(|l| matches!(l.kind, LayerKind::SubtitleOverlay { .. })));
        let tech = Project::from_preset(PresetKind::TechPresentation);
        assert!(tech.slides[0].layers.iter().any(|l| l.id == "heading"));
    }

    #[test]
    fn project_json_file_roundtrip_and_sanitize() {
        let mut project = Project::from_preset(PresetKind::TechPresentation);
        project.audio_sources[0].gain_db = f32::NAN;
        project.audio_sources[0].noise_gate_db = f32::INFINITY;
        project.sanitize();
        assert!(project.audio_sources[0].gain_db.is_finite());

        let dir = std::env::temp_dir().join(format!("flat-core-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("project.json");
        project.save_to_file(&path).unwrap();
        let loaded = Project::load_from_file(&path).unwrap();
        assert_eq!(loaded, project);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn deserialize_with_missing_fields_uses_defaults() {
        let json = r#"{"name":"Minimal","slides":[{"id":"s1","name":"S1","layers":[]}]}"#;
        let project = Project::from_json(json).unwrap();
        assert_eq!(project.canvas_width, 1920);
        assert_eq!(project.slides[0].transition.duration_ms, 450);
        assert_eq!(project.dual_canvas.portrait.width, 1080);
    }

    #[test]
    fn advanced_audio_defaults_are_omitted_and_non_defaults_round_trip() {
        let mut cfg = AudioSourceConfig::new("mic", "Mic");
        let json = serde_json::to_value(&cfg).unwrap();
        for key in ["balance", "mono_downmix", "sync_offset_ms", "eq_low_db", "eq_mid_db", "eq_high_db"] {
            assert!(json.get(key).is_none());
        }
        cfg.mono_downmix = true;
        let mut legacy = serde_json::to_value(&cfg).unwrap();
        legacy["sync_offset_ms"] = (-999).into();
        cfg = serde_json::from_value(legacy).unwrap();
        cfg.sanitize();
        assert_eq!(cfg.sync_offset_ms, 0);
        assert!(serde_json::to_value(&cfg).unwrap().get("sync_offset_ms").is_none());
        cfg.sync_offset_ms = 150;
        let saved = serde_json::to_value(&cfg).unwrap();
        assert_eq!(serde_json::from_value::<AudioSourceConfig>(saved).unwrap(), cfg);
    }

    #[test]
    fn audio_and_output_configs_sanitize() {
        let mut cfg = AudioSourceConfig::new("mic", "Mic");
        cfg.gain_db = f32::NAN;
        cfg.noise_gate_db = 20.0;
        cfg.sync_offset_ms = 3000;
        cfg.balance = -2.0;
        cfg.eq_low_db = f32::NAN;
        cfg.eq_mid_db = 13.0;
        cfg.eq_high_db = -13.0;
        cfg.sanitize();
        assert_eq!(cfg.gain_db, 0.0);
        assert_eq!(cfg.noise_gate_db, -1.0);
        assert_eq!(cfg.sync_offset_ms, 2000);
        assert_eq!(cfg.balance, -1.0);
        assert_eq!([cfg.eq_low_db, cfg.eq_mid_db, cfg.eq_high_db], [0.0, 12.0, -12.0]);
        let mut out = OutputConfig {
            fps: 0,
            audio_sample_rate: 0,
            ..OutputConfig::default()
        };
        out.sanitize();
        assert_eq!(out.fps, 1);
        assert!(out.audio_sample_rate >= 8000);
    }

    #[test]
    fn privacy_mask_appearing_or_leaving_mid_transition_keeps_target_opacity() {
        let card = |id: &str, opacity: f32, privacy: bool| {
            let mut layer = Layer::new(id, id, LayerKind::ColorCard {
                color: "#262d3a".to_string(),
            })
            .with_transform(Transform {
                opacity,
                ..Transform::default()
            });
            if privacy {
                layer.group_id = Some(PRIVACY_GROUP.to_string());
            }
            layer
        };
        let mut from = Slide::new("a", "A");
        from.layers = vec![
            card("old-secret", 1.0, false),
            card("old-mask", 0.9, true),
        ];
        let mut to = Slide::new("b", "B");
        to.transition = MagicMoveTransition::new(10_000, Easing::Linear);
        to.layers = vec![
            card("new-secret", 1.0, false),
            card("new-mask", 1.0, true),
            card("new-mask-dim", 0.8, true),
        ];

        // 10 秒の線形遷移の 5 秒時点
        let mid = interpolate_at_elapsed(&from, &to, 5_000);
        let get = |id: &str| mid.layers.iter().find(|l| l.id == id).unwrap().transform;
        // 新しく出現する目隠しはフェードせず、本来の opacity で表示される
        assert!(get("new-mask").visible);
        assert_eq!(get("new-mask").opacity, 1.0);
        assert!(get("new-mask-dim").visible);
        assert_eq!(get("new-mask-dim").opacity, 0.8);
        // 退場する目隠しは遷移の終わりまで残る(早く薄くなって秘密が透けない)
        assert!(get("old-mask").visible);
        assert_eq!(get("old-mask").opacity, 0.9);
        // 通常レイヤーは従来どおりフェードする
        assert!((get("new-secret").opacity - 0.5).abs() < 1e-6);
        assert!((get("old-secret").opacity - 0.5).abs() < 1e-6);

        // 開始直後(t > 0 のごく初期)でも目隠しは本来の opacity
        let early = interpolate_slides(&from, &to, 0.001);
        let mask = early.layers.iter().find(|l| l.id == "new-mask").unwrap();
        assert_eq!(mask.transform.opacity, 1.0);
        // 遷移完了後は退場した目隠しは消える
        let done = interpolate_at_elapsed(&from, &to, 10_000);
        assert!(done.layers.iter().all(|l| l.id != "old-mask"));
    }

    #[test]
    fn same_id_privacy_mask_fading_out_keeps_max_opacity_mid_transition() {
        // 同じ ID の目隠しが opacity 1 -> 0 へ遷移しても、途中で半透明にならない
        let mut from_mask = Layer::new("mask", "Mask", LayerKind::ColorCard {
            color: "#262d3a".to_string(),
        })
        .with_transform(Transform {
            opacity: 1.0,
            ..Transform::default()
        });
        from_mask.group_id = Some(PRIVACY_GROUP.to_string());
        let mut to_mask = from_mask.clone();
        to_mask.transform.opacity = 0.0;

        let mut from = Slide::new("a", "A");
        from.layers = vec![from_mask];
        let mut to = Slide::new("b", "B");
        to.transition = MagicMoveTransition::new(1000, Easing::Linear);
        to.layers = vec![to_mask];

        let opacity = |t: f32| {
            let slide = interpolate_slides(&from, &to, t);
            let mask = slide.layers.iter().find(|l| l.id == "mask").unwrap();
            mask.transform.opacity
        };
        for t in [0.001, 0.25, 0.5, 0.75, 0.999] {
            assert_eq!(opacity(t), 1.0, "t={t}");
        }
        // 両端は通常どおり
        assert_eq!(opacity(0.0), 1.0);
        assert_eq!(opacity(1.0), 0.0);

        // 通常レイヤー(privacy 以外)は従来どおり補間する
        let mut plain_from = from.clone();
        plain_from.layers[0].group_id = None;
        let mut plain_to = to.clone();
        plain_to.layers[0].group_id = None;
        let mid = interpolate_slides(&plain_from, &plain_to, 0.5);
        assert!((mid.layers[0].transform.opacity - 0.5).abs() < 1e-6);
    }

    fn privacy_test_mask(opacity: f32, group_id: Option<&str>) -> Layer {
        let mut mask = Layer::new("mask", "Mask", LayerKind::ColorCard {
            color: "#262d3a".to_string(),
        })
        .with_transform(Transform {
            opacity,
            ..Transform::default()
        });
        mask.group_id = group_id.map(str::to_string);
        mask
    }

    #[test]
    fn spring_at_100ms_matches_normalized_progress() {
        let layer = Layer::new(
            "card",
            "Card",
            LayerKind::ColorCard { color: "#ff0000".into() },
        );
        let from = Slide::new("a", "A").with_layers(vec![layer
            .clone()
            .with_transform(Transform::new(0.0, 0.0, 100.0, 100.0))]);
        let to = Slide::new("b", "B")
            .with_layers(vec![layer.with_transform(Transform::new(100.0, 0.0, 100.0, 100.0))])
            .with_transition(MagicMoveTransition::new(1000, Easing::Spring));

        let elapsed = interpolate_at_elapsed(&from, &to, 100);
        assert_eq!(elapsed, interpolate_slides(&from, &to, 0.1));
        assert_eq!(
            elapsed,
            interpolate_with_transition(&from, &to, 0.1, to.transition.clone())
        );
        let x = elapsed.layers[0].transform.x;
        assert!((x - 61.7639).abs() < 0.001, "x={x}");
    }

    #[test]
    fn spring_overshoot_at_250ms_keeps_same_id_privacy_mask_opaque() {
        // Spring は 0.25 で 1 - e^-1.5 cos(2) ≈ 1.093 にオーバーシュートし、ease は 1.0 にクランプされる。
        // ease 済みの値で遷移中かを判定すると 250ms 時点で to(opacity 0)がそのまま返って目隠しが外れる
        let raw_spring = 1.0 - (-6.0f32 * 0.25).exp() * (8.0f32 * 0.25).cos();
        assert!(raw_spring > 1.0, "raw_spring={raw_spring}");
        assert!(ease(Easing::Spring, 0.25) >= 1.0);

        let mut from = Slide::new("a", "A");
        from.layers = vec![privacy_test_mask(1.0, Some(PRIVACY_GROUP))];
        let mut to = Slide::new("b", "B");
        let transition = MagicMoveTransition::new(1000, Easing::Spring);
        to.transition = transition.clone();
        to.layers = vec![privacy_test_mask(0.0, Some(PRIVACY_GROUP))];

        let mask = |slide: Slide| slide.layers.into_iter().find(|l| l.id == "mask").unwrap();
        let at_elapsed = mask(interpolate_at_elapsed(&from, &to, 250));
        assert_eq!(at_elapsed.transform.opacity, 1.0);
        let with_transition = mask(interpolate_with_transition(&from, &to, 0.25, transition));
        assert_eq!(with_transition.transform.opacity, 1.0);
        // 遷移完了(1000ms)では to の opacity になる
        assert_eq!(mask(interpolate_at_elapsed(&from, &to, 1000)).transform.opacity, 0.0);
    }

    #[test]
    fn spring_early_saturation_keeps_same_id_privacy_mask_visible() {
        // Spring は 250ms(0.25)で ease が 1.0 に飽和し、補間が to をそのまま返すので
        // visible が to の false になって目隠しが途中で消える。遷移中は visible を両端の OR に保つ
        assert!(ease(Easing::Spring, 0.25) >= 1.0);
        let hidden_mask = {
            let mut mask = privacy_test_mask(1.0, Some(PRIVACY_GROUP));
            mask.transform.visible = false;
            mask
        };
        let mut from = Slide::new("a", "A");
        from.layers = vec![privacy_test_mask(1.0, Some(PRIVACY_GROUP))];
        let mut to = Slide::new("b", "B");
        to.transition = MagicMoveTransition::new(1000, Easing::Spring);
        to.layers = vec![hidden_mask];

        let mask = interpolate_at_elapsed(&from, &to, 250)
            .layers
            .into_iter()
            .find(|l| l.id == "mask")
            .unwrap();
        assert!(mask.transform.visible);
        assert_eq!(mask.transform.opacity, 1.0);
        // 遷移完了では to の visible になる
        let done = interpolate_at_elapsed(&from, &to, 1000);
        assert!(!done.layers.iter().find(|l| l.id == "mask").unwrap().transform.visible);
    }

    #[test]
    fn privacy_mask_z_index_stays_above_exiting_secret_mid_transition() {
        // z_index を補間すると目隠しが 11 -> 0 の途中(500ms で 6 前後)で、退場中の秘密レイヤー(z=10)の
        // 下に潜って秘密が見える。遷移中は両端の z_index の大きい方を保つ
        let mut mask_from = privacy_test_mask(1.0, Some(PRIVACY_GROUP));
        mask_from.transform.z_index = 11;
        let mut mask_to = mask_from.clone();
        mask_to.transform.z_index = 0;
        let mut secret = Layer::new("secret", "Secret", LayerKind::ColorCard {
            color: "#ff0000".to_string(),
        });
        secret.transform.z_index = 10;

        let mut from = Slide::new("a", "A");
        from.layers = vec![secret, mask_from];
        let mut to = Slide::new("b", "B");
        to.transition = MagicMoveTransition::new(1000, Easing::Linear);
        to.layers = vec![mask_to];

        let mid = interpolate_slides(&from, &to, 0.5);
        let z = |id: &str| mid.layers.iter().find(|l| l.id == id).unwrap().transform.z_index;
        assert_eq!(z("mask"), 11);
        assert!(z("mask") >= z("secret"));
        // 完了時は to の z_index
        let done = interpolate_slides(&from, &to, 1.0);
        assert_eq!(done.layers.iter().find(|l| l.id == "mask").unwrap().transform.z_index, 0);
    }

    #[test]
    fn privacy_to_other_group_same_id_keeps_mask_mid_transition() {
        let slides = |from_group: Option<&str>, to_group: Option<&str>| {
            let mut from = Slide::new("a", "A");
            from.layers = vec![privacy_test_mask(1.0, from_group)];
            let mut to = Slide::new("b", "B");
            to.transition = MagicMoveTransition::new(1000, Easing::Linear);
            to.layers = vec![privacy_test_mask(0.0, to_group)];
            (from, to)
        };
        // privacy -> other: 途中は opacity を保ち、group_id も privacy のまま(描画順の優先度も保つ)
        let (from, to) = slides(Some(PRIVACY_GROUP), Some("other"));
        let mid = interpolate_slides(&from, &to, 0.5);
        assert_eq!(mid.layers[0].transform.opacity, 1.0);
        assert_eq!(mid.layers[0].group_id.as_deref(), Some(PRIVACY_GROUP));
        assert_eq!(mid.layers[0].privacy_priority(), 2);
        // 完了時は to をそのまま返す
        let done = interpolate_slides(&from, &to, 1.0);
        assert_eq!(done.layers[0].transform.opacity, 0.0);
        assert_eq!(done.layers[0].group_id.as_deref(), Some("other"));

        // other -> privacy も同様
        let (from, to) = slides(Some("other"), Some(PRIVACY_GROUP));
        let mid = interpolate_slides(&from, &to, 0.5);
        assert_eq!(mid.layers[0].transform.opacity, 1.0);
        assert_eq!(mid.layers[0].group_id.as_deref(), Some(PRIVACY_GROUP));
    }

    #[test]
    fn canvas_limits_are_unified_and_orientation_independent() {
        assert_eq!((MAX_CANVAS_LONG_SIDE, MAX_CANVAS_SHORT_SIDE), (7680, 4320));
        for (w, h) in [(8192, 4320), (4320, 8192), (7681, 1), (1, 7681), (4321, 4321), (0, 1)] {
            assert!(!canvas_size_supported(w, h), "{w}x{h}");
        }
        for (w, h) in [(7680, 4320), (4320, 7680), (1, 1), (7680, 1), (4320, 4320)] {
            assert!(canvas_size_supported(w, h), "{w}x{h}");
        }

        // sanitize は必ずレンダラーが描ける大きさに丸める(録画/配信・デュアルキャンバス・プロジェクト)
        let cases = [
            ((8192, 4320), (7680, 4320)),
            ((4320, 8192), (4320, 7680)),
            ((7681, 1), (7680, 1)),
            ((16_384, 16_384), (7680, 4320)),
            ((4321, 4321), (4321, 4320)),
            ((7680, 4320), (7680, 4320)),
            ((4320, 7680), (4320, 7680)),
        ];
        for ((w, h), expected) in cases {
            assert_eq!(clamp_canvas_size(w, h), expected, "{w}x{h}");
            let mut output = OutputConfig {
                width: w,
                height: h,
                ..OutputConfig::default()
            };
            output.sanitize();
            assert_eq!((output.width, output.height), expected, "output {w}x{h}");
            let mut spec = CanvasSpec {
                width: w,
                height: h,
                ..CanvasSpec::default()
            };
            spec.sanitize();
            assert_eq!((spec.width, spec.height), expected, "canvas spec {w}x{h}");
            let mut project = Project::new("p");
            project.canvas_width = w;
            project.canvas_height = h;
            project.sanitize();
            assert_eq!((project.canvas_width, project.canvas_height), expected, "project {w}x{h}");
            assert!(canvas_size_supported(expected.0, expected.1));
        }
        // 0 は従来どおり既定値
        let mut project = Project::new("p");
        project.canvas_width = 0;
        project.canvas_height = 0;
        project.sanitize();
        assert_eq!((project.canvas_width, project.canvas_height), (1920, 1080));
    }

    #[test]
    fn privacy_group_draws_last_even_below_other_z_indices() {
        let card = |id: &str, z: i32, blur: f32, privacy: bool| {
            let mut layer = Layer::new(id, id, LayerKind::ColorCard {
                color: "#000000".to_string(),
            })
            .with_transform(Transform {
                z_index: z,
                blur_radius: blur,
                ..Transform::default()
            });
            if privacy {
                layer.group_id = Some(PRIVACY_GROUP.to_string());
            }
            layer
        };
        // 非 privacy z=11 / ぼかしのみ z=5 でも privacy z=2 の目隠しが最後(最前面)
        let layers = [
            card("mask", 2, 0.0, true),
            card("plain", 11, 0.0, false),
            card("blur", 5, 3.0, false),
            card("mask-low", -100, 0.0, true),
        ];
        let mut order: Vec<&Layer> = layers.iter().collect();
        sort_layers_for_draw(&mut order);
        let ids: Vec<&str> = order.iter().map(|l| l.id.as_str()).collect();
        assert_eq!(ids, ["blur", "plain", "mask-low", "mask"]);
        // 不変条件: privacy 層は全非 privacy 層より後ろに並ぶ
        let first_mask = order.iter().position(|l| l.is_privacy_group()).unwrap();
        assert!(order[first_mask..].iter().all(|l| l.is_privacy_group()));
        assert!(!card("blur", 0, 3.0, false).is_privacy_group());
    }

    #[test]
    fn privacy_mask_color_keeps_opaque_side_during_transition() {
        let mask = |color: &str| {
            let mut layer = Layer::new("mask", "Mask", LayerKind::ColorCard {
                color: color.to_string(),
            });
            layer.group_id = Some(PRIVACY_GROUP.to_string());
            layer
        };
        let color_at = |from_color: &str, to_color: &str, elapsed: u64| {
            let mut from = Slide::new("a", "A");
            from.layers = vec![mask(from_color)];
            let mut to = Slide::new("b", "B");
            to.transition = MagicMoveTransition::new(500, Easing::Linear);
            to.layers = vec![mask(to_color)];
            match interpolate_at_elapsed(&from, &to, elapsed).layers[0].kind.clone() {
                LayerKind::ColorCard { color } => color,
                other => panic!("unexpected kind {other:?}"),
            }
        };
        for elapsed in [1, 250, 400, 499] {
            assert_eq!(color_at("#000000", "#00000000", elapsed), "#000000", "{elapsed}ms");
            assert_eq!(color_at("#00000000", "#000000", elapsed), "#000000", "{elapsed}ms");
        }
        // 同じアルファなら from を保つ
        assert_eq!(color_at("#ff0000", "#00ff00", 400), "#ff0000");
        // 端点は従来どおり from / to そのもの
        assert_eq!(color_at("#000000", "#00000000", 0), "#000000");
        assert_eq!(color_at("#000000", "#00000000", 500), "#00000000");
        assert_eq!(color_at("#00000000", "#000000", 0), "#00000000");
        // 目隠し以外は従来どおり t >= 0.5 で to の色に切り替わる
        let mut plain_from = Slide::new("a", "A");
        plain_from.layers = vec![Layer::new("c", "C", LayerKind::ColorCard {
            color: "#000000".to_string(),
        })];
        let mut plain_to = Slide::new("b", "B");
        plain_to.transition = MagicMoveTransition::new(500, Easing::Linear);
        plain_to.layers = vec![Layer::new("c", "C", LayerKind::ColorCard {
            color: "#00000000".to_string(),
        })];
        let mid = interpolate_at_elapsed(&plain_from, &plain_to, 250);
        assert_eq!(
            mid.layers[0].kind,
            LayerKind::ColorCard { color: "#00000000".to_string() }
        );
    }

    #[test]
    fn privacy_mask_transparent_to_black_stays_opaque_during_transition() {
        // src/test/store.test.ts「同じ ID の目隠しが transparent -> black でも…」と同じ入力・期待値
        let mask = |color: &str| {
            let mut layer = Layer::new("mask", "Mask", LayerKind::ColorCard {
                color: color.to_string(),
            });
            layer.group_id = Some(PRIVACY_GROUP.to_string());
            layer
        };
        let color_at = |from_color: &str, to_color: &str, elapsed: u64| {
            let mut from = Slide::new("a", "A");
            from.layers = vec![mask(from_color)];
            let mut to = Slide::new("b", "B");
            to.transition = MagicMoveTransition::new(500, Easing::Linear);
            to.layers = vec![mask(to_color)];
            match interpolate_at_elapsed(&from, &to, elapsed).layers[0].kind.clone() {
                LayerKind::ColorCard { color } => color,
                other => panic!("unexpected kind {other:?}"),
            }
        };
        // transparent -> black(色名は color_alpha で 0)の 500ms 遷移: 途中フレームは透明にならない
        for elapsed in [1, 250, 499] {
            let mid = color_at("transparent", "black", elapsed);
            assert_eq!(mid, "#000000", "{elapsed}ms");
            assert_eq!(color_alpha(&mid), 255, "{elapsed}ms");
            assert_eq!(color_at("black", "transparent", elapsed), "#000000", "{elapsed}ms");
            // 両方 alpha 0(未知の文字列)でも不透明な #000000
            assert_eq!(color_at("transparent", "foo", elapsed), "#000000", "{elapsed}ms");
            assert_eq!(color_at("foo", "transparent", elapsed), "#000000", "{elapsed}ms");
            // 片側が不透明なら従来どおりアルファの高い方
            assert_eq!(color_at("transparent", "#ff0000", elapsed), "#ff0000", "{elapsed}ms");
        }
        // 端点は従来どおり from / to そのもの
        assert_eq!(color_at("transparent", "black", 0), "transparent");
        assert_eq!(color_at("transparent", "black", 500), "black");
        assert_eq!(color_at("transparent", "foo", 0), "transparent");
        assert_eq!(color_at("transparent", "foo", 500), "foo");
    }

    #[test]
    fn privacy_mask_moving_across_slides_covers_both_rects_with_zero_crop() {
        // src/test/store.test.ts「同じ ID の目隠しが x=0 -> x=800 に動く遷移の途中は…」と同じ入力・期待値
        let mask = |x: f32, crop: f32| {
            let mut layer = Layer::new("mask", "Mask", LayerKind::ColorCard {
                color: "#262d3a".to_string(),
            });
            layer.group_id = Some(PRIVACY_GROUP.to_string());
            layer.transform.x = x;
            layer.transform.y = 10.0;
            layer.transform.width = 200.0;
            layer.transform.height = 100.0;
            layer.transform.crop = CropRect { left: crop, top: crop, right: crop, bottom: crop };
            layer
        };
        let mut from = Slide::new("a", "A");
        from.layers = vec![mask(0.0, 0.1)];
        let mut to = Slide::new("b", "B");
        to.transition = MagicMoveTransition::new(1000, Easing::Linear);
        to.layers = vec![mask(800.0, 0.2)];
        let mid = interpolate_at_elapsed(&from, &to, 500).layers[0].transform;
        assert!(mid.x <= 0.0 && mid.x + mid.width >= 200.0, "{mid:?}");
        assert_eq!((mid.x, mid.width, mid.y, mid.height), (0.0, 1000.0, 10.0, 100.0));
        assert_eq!(mid.crop, CropRect { left: 0.0, top: 0.0, right: 0.0, bottom: 0.0 });
        // 端点は従来どおり
        assert_eq!(interpolate_at_elapsed(&from, &to, 1000).layers[0].transform.x, 800.0);
    }

    fn privacy_shape_mask(x: f32, width: f32, corner_radius: f32) -> Layer {
        let mut layer = Layer::new("mask", "Mask", LayerKind::ColorCard {
            color: "#262d3a".to_string(),
        });
        layer.group_id = Some(PRIVACY_GROUP.to_string());
        layer.transform.x = x;
        layer.transform.y = 0.0;
        layer.transform.width = width;
        layer.transform.height = 100.0;
        layer.transform.corner_radius = corner_radius;
        layer
    }

    fn privacy_shape_mid(from_mask: Layer, to_mask: Layer) -> Vec<Layer> {
        let mut from = Slide::new("a", "A");
        from.layers = vec![from_mask];
        let mut to = Slide::new("b", "B");
        to.transition = MagicMoveTransition::new(1000, Easing::Linear);
        to.layers = vec![to_mask];
        interpolate_slides(&from, &to, 0.5).layers
    }

    #[test]
    fn privacy_mask_corner_radius_change_keeps_source_corners_covered_mid_transition() {
        // src/test/scene.test.ts と同じ入力・期待値。角丸 0 -> 50 + 移動でも、元の (0,0)-(100,100) を
        // 角丸 0 のまま覆うレイヤーが遷移中に残る(補間した角丸で左上角が欠けない)
        let layers = privacy_shape_mid(privacy_shape_mask(0.0, 100.0, 0.0), privacy_shape_mask(200.0, 100.0, 50.0));
        assert_eq!(layers.len(), 3, "{layers:?}");
        let ids: Vec<&str> = layers.iter().map(|l| l.id.as_str()).collect();
        assert_eq!(ids, ["mask", "magic-from-mask", "magic-to-mask"]);
        assert!(layers.iter().all(|l| l.is_privacy_group() && l.transform.z_index == 0));
        let rect = |l: &Layer| {
            let t = l.transform;
            (t.x, t.y, t.width, t.height, t.corner_radius)
        };
        assert!(layers.iter().any(|l| rect(l) == (0.0, 0.0, 100.0, 100.0, 0.0)), "{layers:?}");
        assert!(layers.iter().any(|l| rect(l) == (200.0, 0.0, 100.0, 100.0, 50.0)), "{layers:?}");
        let from_side = layers.iter().find(|l| l.id == "magic-from-mask").unwrap();
        assert_eq!(rect(from_side), (0.0, 0.0, 100.0, 100.0, 0.0));
        assert_eq!(rect(layers.iter().find(|l| l.id == "magic-to-mask").unwrap()), (200.0, 0.0, 100.0, 100.0, 50.0));
        // 端点は従来どおり 1 枚
        assert_eq!(
            interpolate_slides(
                &Slide { layers: vec![privacy_shape_mask(0.0, 100.0, 0.0)], ..Slide::new("a", "A") },
                &Slide { layers: vec![privacy_shape_mask(200.0, 100.0, 50.0)], ..Slide::new("b", "B") },
                1.0,
            )
            .layers
            .len(),
            1
        );
    }

    #[test]
    fn privacy_mask_huge_to_small_keeps_both_rects_covered_mid_transition() {
        // src/test/scene.test.ts と同じ入力・期待値。x=-999900 / width=1000000 -> x=200 / width=100 でも、
        // 遷移元(可視域 0..100 を含む元の矩形)と遷移先 200..300 の両方がクランプされずに覆われる
        let layers = privacy_shape_mid(
            privacy_shape_mask(-999_900.0, 1_000_000.0, 0.0),
            privacy_shape_mask(200.0, 100.0, 0.0),
        );
        assert_eq!(layers.len(), 3, "{layers:?}");
        let ids: Vec<&str> = layers.iter().map(|l| l.id.as_str()).collect();
        assert_eq!(ids, ["mask", "magic-from-mask", "magic-to-mask"]);
        assert!(layers.iter().all(|l| l.is_privacy_group() && l.transform.z_index == 0));
        let covers = |left: f32, right: f32| {
            layers.iter().any(|l| {
                let t = l.transform;
                l.id != "mask"
                    && l.is_privacy_group()
                    && t.visible
                    && t.opacity == 1.0
                    && t.x <= left
                    && t.x + t.width >= right
            })
        };
        assert!(covers(0.0, 100.0), "{layers:?}");
        assert!(covers(200.0, 300.0), "{layers:?}");
        let from_side = layers.iter().find(|l| l.id == "magic-from-mask").unwrap().transform;
        assert_eq!((from_side.x, from_side.width), (-999_900.0, 1_000_000.0));
        let to_side = layers.iter().find(|l| l.id == "magic-to-mask").unwrap().transform;
        assert_eq!((to_side.x, to_side.width), (200.0, 100.0));
    }

    #[test]
    fn privacy_mask_huge_to_small_union_keeps_full_width_over_moving_secret() {
        // src/test/scene.test.ts と同じ入力・期待値。秘密と目隠しを共に x=-999900 / width=1000000 -> x=200 / width=100
        // で 50% 補間しても、union(元の ID)が幅 1000200 を保ち、秘密の右端 100..200 を覆う
        let secret = |x: f32, width: f32| {
            let mut layer = privacy_shape_mask(x, width, 0.0);
            layer.id = "secret".to_string();
            layer.group_id = None;
            layer.kind = LayerKind::ColorCard { color: "#ff0000".to_string() };
            layer
        };
        let mut from = Slide::new("a", "A");
        from.layers = vec![secret(-999_900.0, 1_000_000.0), privacy_shape_mask(-999_900.0, 1_000_000.0, 0.0)];
        let mut to = Slide::new("b", "B");
        to.transition = MagicMoveTransition::new(1000, Easing::Linear);
        to.layers = vec![secret(200.0, 100.0), privacy_shape_mask(200.0, 100.0, 0.0)];
        let layers = interpolate_slides(&from, &to, 0.5).layers;
        let s = layers.iter().find(|l| l.id == "secret").unwrap().transform;
        assert!(s.x + s.width >= 200.0, "{s:?}");
        let union = layers.iter().find(|l| l.id == "mask").unwrap();
        let u = union.transform;
        assert!(union.is_privacy_group() && u.visible && u.opacity == 1.0, "{union:?}");
        assert_eq!((u.x, u.width), (-999_900.0, 1_000_200.0));
        assert!(u.x <= 100.0 && u.x + u.width >= 200.0, "{u:?}");
        // 秘密の可視部分(x >= -COORD_LIMIT)の右端まで union 1 枚で覆う
        assert!(u.x <= s.x && u.x + u.width >= s.x + s.width, "{u:?} {s:?}");
        // 遷移中の x=100..200 はどの目隠しの組でも覆われる
        assert!(layers.iter().any(|l| l.is_privacy_group() && l.transform.x <= 100.0 && l.transform.x + l.transform.width >= 200.0));
    }

    #[test]
    fn privacy_mask_empty_text_to_color_card_keeps_destination_occluder() {
        // src/test/scene.test.ts と同じ入力・期待値。両側 privacy で from=空 Text、to=不透明 ColorCard のとき、
        // magic-to- は to の ColorCard(色も to のまま)、union も ColorCard を選ぶ(進捗 99% でも遷移先の遮蔽が残る)
        let mut from_mask = privacy_shape_mask(0.0, 100.0, 0.0);
        from_mask.kind = LayerKind::Text { text: String::new(), font_family: None, font_size: 32.0, color: "#ffffff".to_string() };
        let to_mask = privacy_shape_mask(200.0, 100.0, 0.0);
        let mut from = Slide::new("a", "A");
        from.layers = vec![from_mask.clone()];
        let mut to = Slide::new("b", "B");
        to.transition = MagicMoveTransition::new(1000, Easing::Linear);
        to.layers = vec![to_mask.clone()];
        let card = LayerKind::ColorCard { color: "#262d3a".to_string() };
        for t in [0.01, 0.5, 0.99] {
            let layers = interpolate_slides(&from, &to, t).layers;
            let ids: Vec<&str> = layers.iter().map(|l| l.id.as_str()).collect();
            assert_eq!(ids, ["mask", "magic-from-mask", "magic-to-mask"], "t={t}");
            let to_side = layers.iter().find(|l| l.id == "magic-to-mask").unwrap();
            assert_eq!(to_side.kind, card, "t={t}");
            assert_eq!((to_side.transform.x, to_side.transform.width), (200.0, 100.0));
            assert!(to_side.is_privacy_group() && to_side.transform.visible && to_side.transform.opacity == 1.0);
            assert_eq!(layers.iter().find(|l| l.id == "mask").unwrap().kind, card, "t={t}");
            assert_eq!(layers.iter().find(|l| l.id == "magic-from-mask").unwrap().kind, from_mask.kind, "t={t}");
        }
        // 同じ形(1 枚)でも union は ColorCard
        let mut same_to = to.clone();
        same_to.layers = vec![privacy_shape_mask(0.0, 100.0, 0.0)];
        let layers = interpolate_slides(&from, &same_to, 0.99).layers;
        assert_eq!(layers.len(), 1, "{layers:?}");
        assert_eq!(layers[0].kind, card);
        // 逆向き(ColorCard -> 空 Text)は従来どおり from の ColorCard を保つ
        let layers = interpolate_slides(&to, &from, 0.99).layers;
        assert_eq!(layers.iter().find(|l| l.id == "mask").unwrap().kind, card);
        assert_eq!(layers.iter().find(|l| l.id == "magic-from-mask").unwrap().kind, card);
    }

    #[test]
    fn privacy_mask_same_shape_stays_single_layer_mid_transition() {
        // 位置・サイズ・角丸・crop が同じなら opacity が変わっても 1 枚のまま(ID もそのまま)
        let mut to_mask = privacy_shape_mask(10.0, 100.0, 8.0);
        to_mask.transform.opacity = 0.0;
        to_mask.transform.z_index = 5;
        let layers = privacy_shape_mid(privacy_shape_mask(10.0, 100.0, 8.0), to_mask);
        assert_eq!(layers.len(), 1, "{layers:?}");
        let t = layers[0].transform;
        assert_eq!(layers[0].id, "mask");
        assert_eq!((t.x, t.width, t.corner_radius, t.opacity, t.z_index), (10.0, 100.0, 8.0, 1.0, 5));
    }

    #[test]
    fn privacy_mask_same_shape_keeps_minimum_blur_mid_transition() {
        let mut from = Slide::new("from", "From");
        from.layers.push(privacy_shape_mask(10.0, 100.0, 8.0));
        let mut to = from.clone();
        to.layers[0].transform.blur_radius = 80.0;
        for progress in [0.01, 0.5, 0.99] {
            let layers = interpolate_slides(&from, &to, progress).layers;
            assert_eq!(layers.len(), 1);
            assert_eq!(layers[0].transform.blur_radius, 0.0);
        }
        assert_eq!(interpolate_slides(&from, &to, 1.0).layers[0].transform.blur_radius, 80.0);
    }

    #[test]
    fn privacy_mask_subtitle_to_color_card_keeps_destination_occluder() {
        let mut subtitle = privacy_shape_mask(0.0, 100.0, 0.0);
        subtitle.kind = LayerKind::SubtitleOverlay {
            text: "Captions can be switched off".into(),
            language: Some("en".into()),
        };
        for x in [0.0, 200.0] {
            let target = privacy_shape_mask(x, 100.0, 0.0);
            let layers = privacy_shape_mid(subtitle.clone(), target.clone());
            assert_eq!(layers[0].kind, target.kind);
            if x > 0.0 {
                assert_eq!(layers[2].id, "magic-to-mask");
                assert_eq!(layers[2].kind, target.kind);
            }
        }
    }

    #[test]
    fn parse_color_alpha_cases_match_ts_color_alpha() {
        // src/test/store.test.ts「colorAlpha は flat-core の parse_color と同じ解釈」と同じ入力・期待値
        let cases: [(&str, u8); 13] = [
            ("#000", 255),
            ("#000000", 255),
            ("#00000000", 0),
            (" #12345678 ", 0x78),
            ("##123456aB", 0xab),
            ("#123456+f", 15),
            ("#123456zz", 0),
            ("#123456-f", 0),
            ("#日本ff", 255),
            ("\u{3000}#00000000\u{3000}", 0),
            ("\u{feff}#00000000", 255),
            ("transparent", 255),
            ("", 255),
        ];
        for (value, alpha) in cases {
            assert_eq!(parse_color(value)[3], alpha, "{value:?}");
        }
    }

    #[test]
    fn color_alpha_cases_match_ts_color_alpha() {
        // src/test/store.test.ts「colorAlpha は flat-core の color_alpha と同じ解釈」と同じ入力・期待値。
        // 解釈できない色は 0(透明扱い)にする安全側の判定
        let cases: [(&str, u8); 61] = [
            ("#000", 255),
            ("#000000", 255),
            ("#00000000", 0),
            (" #12345678 ", 0x78),
            ("##123456aB", 0xab),
            ("#123456+f", 0),
            ("#123456zz", 0),
            ("#123456-f", 0),
            ("#abc", 255),
            ("#0000", 0),
            ("#1234", 0x44),
            ("#abcD", 0xdd),
            ("#ABCF", 255),
            (" ##000f ", 255),
            ("#000z", 0),
            ("#+000", 0),
            ("#12345", 0),
            ("#日本ff", 0),
            ("\u{3000}#00000000\u{3000}", 0),
            ("\u{feff}#00000000", 0),
            ("transparent", 0),
            ("", 0),
            ("TRANSPARENT", 0),
            (" Transparent\t", 0),
            ("transparent!", 0),
            ("#", 0),
            ("000000", 0),
            ("#１２３", 0),
            ("rgb(0, 0, 0)", 255),
            ("RGB(0 0 0)", 255),
            ("rgba(0,0,0)", 255),
            ("rgba(0,0,0,0)", 0),
            ("rgba(0, 0, 0, 0.5)", 128),
            ("rgba(0,0,0,.5)", 128),
            ("rgba(0,0,0,1)", 255),
            ("rgba(0,0,0,2)", 255),
            ("rgba(0,0,0,-1)", 0),
            ("rgba(0,0,0,1e-1)", 26),
            ("rgb(0 0 0 / 0.25)", 64),
            ("rgb(0 0 0 / 50%)", 127),
            ("rgba(10%, 20%, 30%, 40%)", 102),
            ("rgb(0 0 0 / 150%)", 255),
            ("rgb(0 0 0 / -5%)", 0),
            (" rgba( 0 , 0 , 0 , 0 ) ", 0),
            ("rgb(0,0)", 0),
            ("rgb(0,0,0,0,0)", 0),
            ("rgb(0 0 0 0)", 0),
            ("rgba(0,0,0 / 0)", 0),
            ("rgb(a,b,c)", 0),
            ("rgb(0,0,0", 0),
            ("rgba(0,0,0,)", 0),
            ("rgb(0 0 0 / )", 0),
            ("rgba(0,0,0,0.5x)", 0),
            ("rgba(0,0,0,inf)", 0),
            ("rgba(0,0,0,NaN)", 0),
            ("rgba(0,0,0,0 %)", 0),
            ("rgb (0,0,0)", 0),
            ("red", 0),
            ("black", 0),
            ("hsl(0, 0%, 0%)", 0),
            ("\u{feff}transparent", 0),
        ];
        for (value, alpha) in cases {
            assert_eq!(color_alpha(value), alpha, "{value:?}");
        }
    }

    #[test]
    fn privacy_mask_transparent_keyword_keeps_opaque_side_during_transition() {
        // transparent / rgba(0,0,0,0) は 0 扱い。未知の文字列を 255 とすると透明側が残って秘密が見える
        let mask = |color: &str| {
            let mut layer = Layer::new("mask", "Mask", LayerKind::ColorCard {
                color: color.to_string(),
            });
            layer.group_id = Some(PRIVACY_GROUP.to_string());
            layer
        };
        let color_at = |from_color: &str, to_color: &str, elapsed: u64| {
            let mut from = Slide::new("a", "A");
            from.layers = vec![mask(from_color)];
            let mut to = Slide::new("b", "B");
            to.transition = MagicMoveTransition::new(500, Easing::Linear);
            to.layers = vec![mask(to_color)];
            match interpolate_at_elapsed(&from, &to, elapsed).layers[0].kind.clone() {
                LayerKind::ColorCard { color } => color,
                other => panic!("unexpected kind {other:?}"),
            }
        };
        for clear in ["transparent", "TRANSPARENT", "rgba(0,0,0,0)", "rgb(0 0 0 / 0%)"] {
            for elapsed in [1, 250, 499] {
                assert_eq!(color_at(clear, "#000", elapsed), "#000", "{clear} -> #000 {elapsed}ms");
                assert_eq!(color_at("#000", clear, elapsed), "#000", "#000 -> {clear} {elapsed}ms");
            }
        }
    }

    fn kind_test_slides(
        from_kind: LayerKind,
        from_group: Option<&str>,
        to_kind: LayerKind,
        to_group: Option<&str>,
    ) -> (Slide, Slide) {
        let mut from_layer = Layer::new("mask", "Mask", from_kind);
        from_layer.group_id = from_group.map(str::to_string);
        let mut to_layer = Layer::new("mask", "Mask", to_kind);
        to_layer.group_id = to_group.map(str::to_string);
        let mut from = Slide::new("a", "A");
        from.layers = vec![from_layer];
        let mut to = Slide::new("b", "B");
        to.transition = MagicMoveTransition::new(1000, Easing::Linear);
        to.layers = vec![to_layer];
        (from, to)
    }

    fn empty_text() -> LayerKind {
        LayerKind::Text {
            text: String::new(),
            font_family: None,
            font_size: 32.0,
            color: "#ffffff".to_string(),
        }
    }

    fn card(color: &str) -> LayerKind {
        LayerKind::ColorCard { color: color.to_string() }
    }

    #[test]
    fn privacy_kind_is_kept_when_kind_differs_mid_transition() {
        // from が privacy: ColorCard の目隠し -> 空 Text でも遷移中(0 < raw < 1)は ColorCard を保つ
        let (from, to) = kind_test_slides(card("#262d3a"), Some(PRIVACY_GROUP), empty_text(), None);
        for t in [0.1, 0.5, 0.6, 0.99] {
            let mid = interpolate_slides(&from, &to, t);
            assert_eq!(mid.layers[0].kind, card("#262d3a"), "t={t}");
            assert_eq!(mid.layers[0].group_id.as_deref(), Some(PRIVACY_GROUP), "t={t}");
        }
        // 端点は従来どおり
        assert_eq!(interpolate_slides(&from, &to, 0.0).layers[0].kind, card("#262d3a"));
        assert_eq!(interpolate_slides(&from, &to, 1.0).layers[0].kind, empty_text());

        // to が privacy: 空 Text -> ColorCard の目隠しは遷移中ずっと to 側の ColorCard
        let (from, to) = kind_test_slides(empty_text(), None, card("#262d3a"), Some(PRIVACY_GROUP));
        for t in [0.1, 0.4, 0.6, 0.99] {
            let mid = interpolate_slides(&from, &to, t);
            assert_eq!(mid.layers[0].kind, card("#262d3a"), "t={t}");
        }
        assert_eq!(interpolate_slides(&from, &to, 0.0).layers[0].kind, empty_text());
        assert_eq!(interpolate_slides(&from, &to, 1.0).layers[0].kind, card("#262d3a"));

        // 両方 privacy なら遮蔽力の強い側(同等なら from 側)。src/test/store.test.ts と同じ
        let (from, to) = kind_test_slides(
            card("#262d3a"),
            Some(PRIVACY_GROUP),
            empty_text(),
            Some(PRIVACY_GROUP),
        );
        assert_eq!(interpolate_slides(&from, &to, 0.6).layers[0].kind, card("#262d3a"));
        // 空 Text -> ColorCard(両方 privacy)は to の ColorCard
        let (from, to) = kind_test_slides(
            empty_text(),
            Some(PRIVACY_GROUP),
            card("#262d3a"),
            Some(PRIVACY_GROUP),
        );
        for t in [0.1, 0.6, 0.99] {
            assert_eq!(interpolate_slides(&from, &to, t).layers[0].kind, card("#262d3a"), "t={t}");
        }

        // Spring で eased が先に飽和しても、経過時間ベースの遷移中は保つ
        let (from, mut to) = kind_test_slides(card("#262d3a"), Some(PRIVACY_GROUP), empty_text(), None);
        to.transition = MagicMoveTransition::new(1000, Easing::Spring);
        assert_eq!(interpolate_at_elapsed(&from, &to, 250).layers[0].kind, card("#262d3a"));

        // 目隠し以外は従来どおり t >= 0.5 で to の kind に切り替わる
        let (from, to) = kind_test_slides(card("#262d3a"), None, empty_text(), None);
        assert_eq!(interpolate_slides(&from, &to, 0.6).layers[0].kind, empty_text());
    }

    #[test]
    fn privacy_mask_rgba_short_hex_transition_keeps_opaque_color() {
        // #0000(alpha 0)-> #000000(alpha 255)でも、遷移中は不透明な #000000 を保つ
        let color_at = |from_color: &str, to_color: &str, t: f32| {
            let (from, to) = kind_test_slides(
                card(from_color),
                Some(PRIVACY_GROUP),
                card(to_color),
                Some(PRIVACY_GROUP),
            );
            match interpolate_slides(&from, &to, t).layers[0].kind.clone() {
                LayerKind::ColorCard { color } => color,
                other => panic!("unexpected kind {other:?}"),
            }
        };
        for t in [0.1, 0.5, 0.9] {
            assert_eq!(color_at("#0000", "#000000", t), "#000000", "t={t}");
            assert_eq!(color_at("#000000", "#0000", t), "#000000", "t={t}");
        }
        assert_eq!(color_at("#0000", "#000000", 0.0), "#0000");
        assert_eq!(color_at("#0000", "#000000", 1.0), "#000000");
    }

    #[test]
    fn parse_color_short_hex_cases() {
        assert_eq!(parse_color("#fff"), [255, 255, 255, 255]);
        assert_eq!(parse_color("#1a2"), [0x11, 0xaa, 0x22, 255]);
        assert_eq!(parse_color("#0000"), [0, 0, 0, 0]);
        assert_eq!(parse_color("#1234"), [0x11, 0x22, 0x33, 0x44]);
        assert_eq!(parse_color("#ABCD"), [0xaa, 0xbb, 0xcc, 0xdd]);
        assert_eq!(parse_color("#000000"), [0, 0, 0, 255]);
        assert_eq!(parse_color("#00000080"), [0, 0, 0, 0x80]);
        // 不正値は既存のフォールバック
        assert_eq!(parse_color("#123"), [0x11, 0x22, 0x33, 255]);
        assert_eq!(parse_color("#12345"), [0, 0, 0, 255]);
        assert_eq!(parse_color("#zzzz"), [0, 0, 0, 0]);
        assert_eq!(parse_color("#日本"), [0, 0, 0, 255]);
    }
}

#[cfg(test)]
mod filter_tests {
    use super::*;

    #[test]
    fn project_json_rejects_duplicate_filter_ids_in_one_layer() {
        let json = r#"{
            "slides": [{
                "id": "slide", "name": "Slide",
                "layers": [{
                    "id": "layer", "name": "Layer", "kind": {"kind": "color_card"},
                    "filters": [
                        {"id": "k", "kind": {"type": "sharpen"}},
                        {"id": "k", "kind": {"type": "flip"}}
                    ]
                }]
            }]
        }"#;
        let result = Project::from_json(json);
        assert!(matches!(
            result,
            Err(CoreError::Invalid(message)) if message == "Duplicate filter id 'k' in layer 'layer'"
        ));
    }

    #[test]
    fn project_json_allows_one_empty_filter_id_per_layer() {
        let json = r#"{
            "slides": [{
                "id": "slide", "name": "Slide",
                "layers": [
                    {"id": "a", "name": "A", "kind": {"kind": "color_card"},
                     "filters": [{"id": "", "kind": {"type": "sharpen"}}]},
                    {"id": "b", "name": "B", "kind": {"kind": "color_card"},
                     "filters": [{"id": "", "kind": {"type": "flip"}}]}
                ]
            }]
        }"#;
        let project = Project::from_json(json).unwrap();
        for layer in &project.slides[0].layers {
            assert_eq!(layer.filters[0].id, "");
        }
    }

    #[test]
    fn filter_defaults_ranges_round_trip_and_magic_move() {
        let mut layer: Layer = serde_json::from_str(r#"{
            "id":"a","name":"A","kind":{"kind":"camera","device_id":"cam"},
            "filters":[
                {"id":"key","kind":{"type":"chroma_key","key_color":"bad","spill":2}},
                {"id":"cc","kind":{"type":"color_correction","gamma":0,"brightness":-2}},
                {"id":"sharp","kind":{"type":"sharpen"}},
                {"id":"flip","enabled":false,"kind":{"type":"flip"}}
            ]
        }"#).unwrap();
        if let LayerFilterKind::ChromaKey { similarity, .. } = &mut layer.filters[0].kind {
            *similarity = f32::NAN;
        }
        layer.sanitize();
        let value = serde_json::to_value(&layer).unwrap();
        assert_eq!(value["filters"][0]["enabled"], true);
        assert_eq!(value["filters"][0]["kind"]["key_color"], "#00b140");
        assert_eq!(value["filters"][0]["kind"]["similarity"], 0.35_f32);
        assert_eq!(value["filters"][0]["kind"]["spill"], 1.0);
        assert_eq!(value["filters"][1]["kind"]["brightness"], -1.0);
        assert_eq!(value["filters"][1]["kind"]["gamma"], 0.1_f32);
        assert_eq!(value["filters"][2]["kind"]["amount"], 0.5);
        assert_eq!(value["filters"][3]["kind"]["vertical"], false);
        assert_eq!(serde_json::from_value::<Layer>(value).unwrap(), layer);
        let from = Slide::new("from", "From").with_layers(vec![layer]);
        let mut to = from.clone();
        to.layers[0].filters.clear();
        assert!(serde_json::to_value(&to.layers[0]).unwrap().get("filters").is_none());
        assert_eq!(interpolate_slides(&from, &to, 0.4).layers[0].filters, from.layers[0].filters);
        assert!(interpolate_slides(&from, &to, 0.5).layers[0].filters.is_empty());
    }
}

#[test]
fn text_font_json_and_scalar_limits() {
    use serde_json::json;
    let normalize = |value| {
        let kind = serde_json::from_value(json!({"kind":"text", "font_family":value})).unwrap();
        let mut layer = Layer::new("a", "A", kind);
        layer.sanitize();
        serde_json::to_value(layer.kind).unwrap()
    };
    for value in [json!(null), json!(" \u{85}\n　")] {
        assert!(normalize(value).get("font_family").is_none());
    }
    let name = format!("　A\u{7f}{} Z", "𠮷".repeat(126));
    let saved = normalize(json!(name));
    assert_eq!(saved["font_family"], format!("A{}", "𠮷".repeat(126)));
    assert_eq!(normalize(saved["font_family"].clone()), saved);
    assert_eq!(normalize(json!("𠮷".repeat(129)))["font_family"], "𠮷".repeat(128));
    assert!(serde_json::from_value::<LayerKind>(json!({"kind":"text","font_family":1})).is_err());
}
