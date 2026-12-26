use crate::model::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PresetKind {
    GameStream,
    TalkCamera,
    TechPresentation,
}

impl PresetKind {
    pub fn all() -> [PresetKind; 3] {
        [
            PresetKind::GameStream,
            PresetKind::TalkCamera,
            PresetKind::TechPresentation,
        ]
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            PresetKind::GameStream => "game_stream",
            PresetKind::TalkCamera => "talk_camera",
            PresetKind::TechPresentation => "tech_presentation",
        }
    }
}

pub fn preset_project(kind: PresetKind) -> Project {
    match kind {
        PresetKind::GameStream => game_stream_preset(),
        PresetKind::TalkCamera => talk_camera_preset(),
        PresetKind::TechPresentation => tech_presentation_preset(),
    }
}

pub fn starter_project() -> Project {
    let mut project = Project::new("Flat Stream");
    project.slides = [
        ("scene-main", "メイン"),
        ("scene-standby", "待機中"),
        ("scene-ending", "エンディング"),
    ]
    .into_iter()
    .map(|(id, name)| Slide {
        background: "#0b0d12".to_string(),
        ..Slide::new(id, name)
    })
    .collect();
    project.audio_sources = vec![
        AudioSourceConfig {
            id: "mic".to_string(),
            name: "Microphone".to_string(),
            kind: AudioSourceKind::Microphone,
            dsp_preset: DspPreset::Talk,
            noise_gate_db: -45.0,
            ..AudioSourceConfig::default()
        },
        AudioSourceConfig {
            id: "desktop-audio".to_string(),
            name: "Desktop Audio".to_string(),
            kind: AudioSourceKind::SystemAudio,
            dsp_preset: DspPreset::Game,
            noise_gate_db: -55.0,
            ..AudioSourceConfig::default()
        },
    ];
    project
}

impl Project {
    pub fn starter() -> Self {
        starter_project()
    }

    pub fn from_preset(kind: PresetKind) -> Self {
        preset_project(kind)
    }
}

fn screen_layer(width: f32, height: f32) -> Layer {
    Layer::new(
        "screen",
        "Game Screen",
        LayerKind::Screen {
            source_id: "screen-0".to_string(),
        },
    )
    .with_transform(Transform::full_canvas(width, height))
}

fn camera_layer(x: f32, y: f32, width: f32, height: f32) -> Layer {
    Layer::new(
        "camera",
        "Camera",
        LayerKind::Camera {
            device_id: "camera-0".to_string(),
        },
    )
    .with_transform(Transform {
        x,
        y,
        width,
        height,
        corner_radius: 24.0,
        z_index: 10,
        ..Transform::default()
    })
}

fn game_stream_preset() -> Project {
    let mut game = Slide::new("game-main", "Gameplay");
    game.background = "#0b0d12".to_string();
    game.layers = vec![
        screen_layer(1920.0, 1080.0),
        camera_layer(1440.0, 720.0, 420.0, 280.0),
        Layer::new(
            "comment-pin",
            "Pinned Comment",
            LayerKind::CommentPin {
                comment_id: "comment-1".to_string(),
                author: "Viewer".to_string(),
                message: "Nice play!".to_string(),
            },
        )
        .with_transform(Transform {
            x: 48.0,
            y: 48.0,
            width: 420.0,
            height: 120.0,
            corner_radius: 16.0,
            z_index: 20,
            ..Transform::default()
        }),
        Layer::new(
            "topic-bar",
            "Topic",
            LayerKind::Text {
                text: "LIVE NOW".to_string(),
                font_family: None,
                font_size: 40.0,
                color: "#ffffff".to_string(),
            },
        )
        .with_transform(Transform {
            x: 48.0,
            y: 960.0,
            width: 500.0,
            height: 72.0,
            z_index: 30,
            ..Transform::default()
        }),
    ];

    let mut focus = Slide::new("game-focus", "Focus");
    focus.background = "#0b0d12".to_string();
    focus.transition = MagicMoveTransition::new(500, Easing::Spring);
    focus.layers = vec![
        screen_layer(1920.0, 1080.0),
        camera_layer(640.0, 560.0, 640.0, 420.0),
        Layer::new(
            "comment-pin",
            "Pinned Comment",
            LayerKind::CommentPin {
                comment_id: "comment-1".to_string(),
                author: "Viewer".to_string(),
                message: "Nice play!".to_string(),
            },
        )
        .with_transform(Transform {
            x: 48.0,
            y: 48.0,
            width: 420.0,
            height: 120.0,
            corner_radius: 16.0,
            z_index: 20,
            ..Transform::default()
        }),
    ];

    let mut project = Project::new("Game Stream");
    project.slides = vec![game, focus];
    project.audio_sources = vec![
        AudioSourceConfig {
            id: "mic".to_string(),
            name: "Microphone".to_string(),
            kind: AudioSourceKind::Microphone,
            dsp_preset: DspPreset::Talk,
            buses: BusRouting::all(),
            noise_gate_db: -45.0,
            limiter_enabled: true,
            ..AudioSourceConfig::default()
        },
        AudioSourceConfig {
            id: "game-audio".to_string(),
            name: "Game Audio".to_string(),
            app_name: Some("game".to_string()),
            kind: AudioSourceKind::Application,
            dsp_preset: DspPreset::Game,
            buses: BusRouting {
                monitor: true,
                stream: true,
                record: true,
            },
            noise_gate_db: -55.0,
            limiter_enabled: true,
            ..AudioSourceConfig::default()
        },
    ];
    project.comments = vec![CommentItem {
        id: "comment-1".to_string(),
        author: "Viewer".to_string(),
        message: "Nice play!".to_string(),
        platform: "youtube".to_string(),
        timestamp_ms: 12_000,
        pinned: true,
    }];
    project.sanitize();
    project
}

fn talk_camera_preset() -> Project {
    let mut main = Slide::new("talk-main", "Talk");
    main.background = "#14110f".to_string();
    main.layers = vec![
        Layer::new(
            "backdrop",
            "Backdrop",
            LayerKind::ColorCard {
                color: "#1d1a2b".to_string(),
            },
        )
        .with_transform(Transform::full_canvas(1920.0, 1080.0)),
        camera_layer(420.0, 140.0, 1080.0, 720.0),
        Layer::new(
            "title",
            "Title",
            LayerKind::Text {
                text: "TALK".to_string(),
                font_family: None,
                font_size: 56.0,
                color: "#f6efe6".to_string(),
            },
        )
        .with_transform(Transform {
            x: 80.0,
            y: 80.0,
            width: 300.0,
            height: 80.0,
            z_index: 30,
            ..Transform::default()
        }),
        Layer::new(
            "subtitle",
            "Subtitle",
            LayerKind::SubtitleOverlay {
                text: "Welcome to the stream".to_string(),
                language: Some("ja".to_string()),
            },
        )
        .with_transform(Transform {
            x: 260.0,
            y: 900.0,
            width: 1400.0,
            height: 110.0,
            z_index: 40,
            ..Transform::default()
        }),
    ];

    let mut wide = Slide::new("talk-wide", "Wide");
    wide.background = "#14110f".to_string();
    wide.transition = MagicMoveTransition::new(420, Easing::EaseInOut);
    wide.layers = vec![
        Layer::new(
            "backdrop",
            "Backdrop",
            LayerKind::ColorCard {
                color: "#1d1a2b".to_string(),
            },
        )
        .with_transform(Transform::full_canvas(1920.0, 1080.0)),
        camera_layer(160.0, 180.0, 760.0, 520.0),
        Layer::new(
            "comment-pin",
            "Comment",
            LayerKind::CommentPin {
                comment_id: "talk-1".to_string(),
                author: "Chat".to_string(),
                message: "Hello!".to_string(),
            },
        )
        .with_transform(Transform {
            x: 1060.0,
            y: 240.0,
            width: 620.0,
            height: 180.0,
            corner_radius: 20.0,
            z_index: 25,
            ..Transform::default()
        }),
    ];

    let mut project = Project::new("Talk Camera");
    project.slides = vec![main, wide];
    project.audio_sources = vec![AudioSourceConfig {
        id: "mic".to_string(),
        name: "Microphone".to_string(),
        kind: AudioSourceKind::Microphone,
        dsp_preset: DspPreset::Talk,
        buses: BusRouting::all(),
        noise_gate_db: -42.0,
        limiter_enabled: true,
        ..AudioSourceConfig::default()
    }];
    project.sanitize();
    project
}

fn tech_presentation_preset() -> Project {
    let mut intro = Slide::new("tech-intro", "Intro");
    intro.background = "#f4f2ee".to_string();
    intro.layers = vec![
        Layer::new(
            "screen",
            "Demo Screen",
            LayerKind::Screen {
                source_id: "screen-0".to_string(),
            },
        )
        .with_transform(Transform {
            x: 120.0,
            y: 120.0,
            width: 1680.0,
            height: 840.0,
            corner_radius: 18.0,
            ..Transform::default()
        }),
        Layer::new(
            "heading",
            "Heading",
            LayerKind::Text {
                text: "ARCHITECTURE".to_string(),
                font_family: None,
                font_size: 48.0,
                color: "#111111".to_string(),
            },
        )
        .with_transform(Transform {
            x: 120.0,
            y: 980.0,
            width: 700.0,
            height: 72.0,
            z_index: 20,
            ..Transform::default()
        }),
        Layer::new(
            "subtitle",
            "Subtitle",
            LayerKind::SubtitleOverlay {
                text: "Flat scene graph explained".to_string(),
                language: Some("en".to_string()),
            },
        )
        .with_transform(Transform {
            x: 320.0,
            y: 900.0,
            width: 1280.0,
            height: 100.0,
            z_index: 30,
            ..Transform::default()
        }),
    ];

    let mut detail = Slide::new("tech-detail", "Detail");
    detail.background = "#f4f2ee".to_string();
    detail.transition = MagicMoveTransition::new(400, Easing::Linear);
    detail.layers = vec![
        Layer::new(
            "screen",
            "Demo Screen",
            LayerKind::Screen {
                source_id: "screen-0".to_string(),
            },
        )
        .with_transform(Transform {
            x: 120.0,
            y: 120.0,
            width: 1680.0,
            height: 840.0,
            corner_radius: 18.0,
            ..Transform::default()
        }),
        Layer::new(
            "heading",
            "Heading",
            LayerKind::Text {
                text: "MAGIC MOVE".to_string(),
                font_family: None,
                font_size: 48.0,
                color: "#111111".to_string(),
            },
        )
        .with_transform(Transform {
            x: 120.0,
            y: 980.0,
            width: 700.0,
            height: 72.0,
            z_index: 20,
            ..Transform::default()
        }),
    ];

    let mut project = Project::new("Tech Presentation");
    project.slides = vec![intro, detail];
    project.audio_sources = vec![AudioSourceConfig {
        id: "mic".to_string(),
        name: "Microphone".to_string(),
        kind: AudioSourceKind::Microphone,
        dsp_preset: DspPreset::Talk,
        buses: BusRouting::all(),
        noise_gate_db: -48.0,
        limiter_enabled: true,
        ..AudioSourceConfig::default()
    }];
    project.topics = vec![TopicItem {
        id: "topic-1".to_string(),
        title: "Flat Scene Graph".to_string(),
        description: "No nested scene hierarchy".to_string(),
        color: "#2f6fed".to_string(),
    }];
    project.sanitize();
    project
}
