use crate::OutputError;
use flat_capture::texture_share::*;
use flat_render::Frame;
use std::sync::Arc;
pub struct TextureShareConfig {
    pub name: String,
    pub width: u32,
    pub height: u32,
}
pub struct TextureShareOutput {
    backend: Arc<dyn TextureShareBackend>,
    publisher: Option<Box<dyn TexturePublisher>>,
    config: TextureShareConfig,
    frames: u64,
    opaque: Vec<u8>,
}
fn invalid(e: TextureShareError) -> OutputError {
    OutputError::InvalidConfig(e.to_string())
}
impl TextureShareConfig {
    fn validate(&self) -> Result<(), OutputError> {
        validate_texture_output_name(&self.name).map_err(invalid)?;
        if !flat_core::canvas_size_supported(self.width, self.height) {
            return Err(OutputError::InvalidConfig(
                "invalid texture dimensions".into(),
            ));
        }
        Ok(())
    }
}
impl TextureShareOutput {
    pub fn start(config: TextureShareConfig) -> Result<Self, OutputError> {
        config.validate()?;
        Self::start_with(
            platform_texture_share_backend()
                .ok_or_else(|| OutputError::InvalidConfig("Texture sharing unavailable".into()))?,
            config,
        )
    }
    pub fn start_with(
        backend: Arc<dyn TextureShareBackend>,
        config: TextureShareConfig,
    ) -> Result<Self, OutputError> {
        config.validate()?;
        let probe = backend.probe();
        if !probe.output {
            return Err(OutputError::InvalidConfig(
                probe
                    .reason
                    .unwrap_or_else(|| "Texture sharing unavailable".into()),
            ));
        }
        let publisher = Some(
            backend
                .open_publisher(&config.name, config.width, config.height)
                .map_err(invalid)?,
        );
        Ok(Self {
            config,
            backend,
            publisher,
            frames: 0,
            opaque: Vec::new(),
        })
    }
    pub fn write_frame(&mut self, frame: &Frame) -> Result<(), OutputError> {
        let (w, h) = (frame.width, frame.height);
        if !flat_core::canvas_size_supported(w, h) || !frame.is_valid() {
            return Err(OutputError::InvalidConfig("invalid texture frame".into()));
        }
        if self.publisher.is_none() {
            return Err(OutputError::AlreadyFinished);
        }
        if self.size() != (w, h) {
            self.publisher = None;
            self.publisher = Some(
                self.backend
                    .open_publisher(self.name(), w, h)
                    .map_err(invalid)?,
            );
            self.config.width = w;
            self.config.height = h;
        }
        self.opaque.clone_from(&frame.data);
        for p in self.opaque.chunks_exact_mut(4) {
            p[3] = 255
        }
        self.publisher
            .as_mut()
            .ok_or(OutputError::AlreadyFinished)?
            .publish(&self.opaque, w, h)
            .map_err(invalid)?;
        self.frames += 1;
        Ok(())
    }
    pub fn name(&self) -> &str {
        &self.config.name
    }
    pub fn size(&self) -> (u32, u32) {
        (self.config.width, self.config.height)
    }
    pub fn frames_published(&self) -> u64 {
        self.frames
    }
    pub fn stop(self) {}
}
