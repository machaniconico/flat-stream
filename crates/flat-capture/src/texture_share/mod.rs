use crate::{NativeCaptureBackend, RawFrameView, VideoCaptureTarget, VideoTargetKind};
use flat_core::canvas_size_supported;
use serde::{Deserialize, Serialize};
use std::{sync::Arc, time::Duration};
pub(crate) mod game_capture;
mod game_helper;
pub use game_capture::{
    game_capture_helper_command, run_game_capture_helper, GameCaptureReceiver, GameCaptureSessionDir,
};
pub use game_helper::GameCaptureHelper;
mod memory;
mod receiver;
pub use memory::MemoryTextureHub;
pub use receiver::TextureShareNativeBackend;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TextureShareKind {
    Spout,
    Syphon,
}
impl TextureShareKind {
    pub(crate) fn native(self) -> NativeCaptureBackend {
        match self {
            Self::Spout => NativeCaptureBackend::Spout,
            Self::Syphon => NativeCaptureBackend::Syphon,
        }
    }
}
#[derive(Debug, Clone, thiserror::Error)]
pub enum TextureShareError {
    #[error("Texture sharing unavailable: {0}")]
    Unsupported(String),
    #[error("Invalid texture sender name: {0}")]
    InvalidName(String),
    #[error("Sender not found: {0}")]
    NotFound(String),
    #[error("Sender name in use: {0}")]
    NameInUse(String),
    #[error("Invalid texture frame: {0}")]
    InvalidFrame(String),
    #[error("Texture backend failed: {0}")]
    Backend(String),
}
use TextureShareError as Error;
#[derive(Debug, Clone)]
pub struct TextureSenderInfo {
    pub name: String,
    pub width: u32,
    pub height: u32,
}
#[derive(Debug, Clone)]
pub struct TextureShareProbe {
    pub input: bool,
    pub output: bool,
    pub reason: Option<String>,
}
pub trait TextureShareBackend: Send + Sync + 'static {
    fn kind(&self) -> TextureShareKind;
    fn probe(&self) -> TextureShareProbe;
    fn senders(&self) -> Result<Vec<TextureSenderInfo>, TextureShareError>;
    fn open_receiver(&self, sender: &str) -> Result<Box<dyn TextureReceiver>, TextureShareError>;
    fn open_publisher(
        &self,
        name: &str,
        width: u32,
        height: u32,
    ) -> Result<Box<dyn TexturePublisher>, TextureShareError>;
}
pub trait TextureReceiver: Send {
    /// 新フレームがあれば f に貸与して Ok(true)。無ければ timeout 以内に Ok(false)
    fn receive(
        &mut self,
        timeout: Duration,
        f: &mut dyn FnMut(&RawFrameView<'_>),
    ) -> Result<bool, TextureShareError>;
}
pub trait TexturePublisher: Send {
    // Drop で送信者登録を解除
    fn publish(&mut self, rgba: &[u8], width: u32, height: u32) -> Result<(), TextureShareError>;
}

pub const DEFAULT_NAME: &str = "Flat Stream";
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TextureShareCapability {
    pub backend: Option<TextureShareKind>,
    pub input_available: bool,
    pub output_available: bool,
    pub default_name: String,
    pub setup_hint: Option<String>,
}
pub fn texture_share_capability_with(
    b: Option<&dyn TextureShareBackend>,
) -> TextureShareCapability {
    let probe = b.map(|v| v.probe()).unwrap_or_else(|| TextureShareProbe {
        input: false,
        output: false,
        reason: Some("Texture sharing is disabled or unsupported on this OS".into()),
    });
    TextureShareCapability {
        backend: b.map(|v| v.kind()),
        input_available: probe.input,
        output_available: probe.output,
        default_name: DEFAULT_NAME.into(),
        setup_hint: probe.reason,
    }
}
pub fn validate_texture_sender_name(name: &str) -> Result<(), Error> {
    let forbidden = |c: char| {
        c.is_control()
            || c == '\\'
            || matches!(c as u32,
            0xad | 0x200b..=0x200f | 0x2028..=0x202e | 0x2060..=0x206f |
            0xfeff | 0xfff9..=0xfffb | 0xe0000..=0xe007f)
    };
    if name.is_empty()
        || name.len() > 255
        || name.trim() != name
        || name.chars().count() > 128
        || name.chars().any(forbidden)
    {
        return Err(Error::InvalidName("invalid characters or length".into()));
    }
    Ok(())
}
pub fn validate_texture_output_name(device: &str) -> Result<(), Error> {
    if device.len() <= 64
        && device.trim() == device
        && device.bytes().any(|c| c.is_ascii_alphanumeric())
        && device
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b' ' | b'-' | b'_'))
    {
        Ok(())
    } else {
        Err(Error::InvalidName(
            "expected up to 64 ASCII letters, digits, spaces, hyphens or underscores".into(),
        ))
    }
}
fn dimensions(w: u32, h: u32) -> Result<(), Error> {
    if canvas_size_supported(w, h) {
        Ok(())
    } else {
        Err(Error::InvalidFrame(format!("{w}x{h}")))
    }
}
pub fn texture_share_targets(
    b: &dyn TextureShareBackend,
    exclude: Option<&str>,
) -> Vec<VideoCaptureTarget> {
    if !b.probe().input {
        return vec![];
    }
    let mut list = b.senders().unwrap_or_default();
    let excluded = |sender: &str| {
        exclude.is_some_and(|name| {
            sender == name
                || (b.kind() == TextureShareKind::Syphon
                    && sender.rsplit_once(": ").is_some_and(|(_, s)| s == name))
        })
    };
    list.sort_by(|a, b| a.name.cmp(&b.name));
    list.dedup_by(|a, b| a.name == b.name);
    let kind = b.kind();
    list.into_iter()
        .filter(|s| !excluded(&s.name) && validate_texture_sender_name(&s.name).is_ok())
        .take(64)
        .map(|s| {
            let id = format!("{}:{}", kind.native().as_str(), s.name);
            let valid = canvas_size_supported(s.width, s.height);
            VideoCaptureTarget {
                ambiguous: false,
                alternative_name: None,
                id: id.clone(),
                source_spec: id,
                name: format!("{kind:?}: {}", s.name),
                kind: VideoTargetKind::Screen,
                width: valid.then_some(s.width),
                height: valid.then_some(s.height),
            }
        })
        .collect()
}
pub(crate) fn discover(
    b: Arc<dyn TextureShareBackend>,
    exclude: Option<String>,
) -> Vec<VideoCaptureTarget> {
    let (tx, rx) = std::sync::mpsc::channel();
    let _ = std::thread::Builder::new().spawn(move || {
        let _ = tx.send(texture_share_targets(&*b, exclude.as_deref()));
    });
    rx.recv_timeout(Duration::from_millis(1900))
        .unwrap_or_default()
}
#[cfg(target_os = "windows")]
#[path = "sys/windows.rs"]
mod sys;
#[cfg(target_os = "macos")]
#[path = "sys/macos.rs"]
mod sys;
pub fn platform_texture_share_backend() -> Option<Arc<dyn TextureShareBackend>> {
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    if std::env::var("FLAT_STREAM_TEXTURE_SHARE").is_ok_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "on" | "1" | "true" | "auto"
        )
    }) {
        return Some(Arc::new(sys::Backend));
    }
    None
}
pub mod spout {
    use super::*;
    pub struct SpoutTextureInfo {
        pub handle: u32,
        pub width: u32,
        pub height: u32,
        pub format: u32,
    }
    pub fn parse_sender_names(data: &[u8]) -> Vec<String> {
        data.chunks_exact(256)
            .take(64)
            .filter_map(|slot| {
                let end = slot.iter().position(|&b| b == 0)?;
                let s = std::str::from_utf8(&slot[..end]).ok()?;
                validate_texture_sender_name(s).ok()?;
                Some(s.to_owned())
            })
            .collect()
    }
    // SpoutSenderNames.h SharedTextureInfo uses 32-bit fields on both ABIs.
    pub fn parse_texture_info(data: &[u8]) -> Result<SpoutTextureInfo, Error> {
        let invalid = || Error::InvalidFrame("invalid SharedTextureInfo".into());
        let bytes = data.get(..280).ok_or_else(invalid)?;
        let field = |i| {
            bytes
                .get(i..i + 4)
                .and_then(|v| v.try_into().ok())
                .map(u32::from_le_bytes)
                .ok_or_else(invalid)
        };
        let info = SpoutTextureInfo {
            handle: field(0)?,
            width: field(4)?,
            height: field(8)?,
            format: field(12)?,
        };
        dimensions(info.width, info.height)?;
        if info.handle == 0 || !matches!(info.format, 0 | 21 | 22 | 28 | 87 | 88) {
            return Err(invalid());
        }
        Ok(info)
    }
}
pub mod syphon {
    pub fn server_label(app: &str, name: &str) -> Option<String> {
        let label = match (app, name) {
            ("", s) | (s, "") => s.to_owned(),
            _ => format!("{app}: {name}"),
        };
        super::validate_texture_sender_name(&label).ok()?;
        Some(label)
    }
}
