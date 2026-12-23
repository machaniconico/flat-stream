use super::*;
use crate::{native::lock, validate_raw_layout, NativePixelFormat};
use std::{
    collections::HashMap,
    sync::{Condvar, Mutex},
};

struct Packet {
    width: u32,
    height: u32,
    format: NativePixelFormat,
    stride: usize,
    data: Vec<u8>,
}
struct Sender {
    info: TextureSenderInfo,
    publisher: bool,
    last: Option<Arc<Packet>>,
}
#[derive(Default)]
struct State {
    senders: HashMap<String, Sender>,
    disabled: bool,
    next: Option<Error>,
}
impl State {
    fn ready(&self) -> Result<(), Error> {
        if self.disabled {
            Err(Error::Unsupported("offline".into()))
        } else {
            Ok(())
        }
    }
    fn open(&mut self) -> Result<(), Error> {
        self.ready()?;
        self.next.take().map_or(Ok(()), Err)
    }
}
#[derive(Clone, Default)]
pub struct MemoryTextureHub {
    state: Arc<Mutex<State>>,
    changed: Arc<Condvar>,
}
impl MemoryTextureHub {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn set_available(&self, value: bool) {
        lock(&self.state).disabled = !value;
        self.changed.notify_all()
    }
    pub fn fail_next_open(&self, error: Error) {
        lock(&self.state).next = Some(error)
    }
    pub fn publisher_count(&self) -> usize {
        lock(&self.state)
            .senders
            .values()
            .filter(|s| s.publisher)
            .count()
    }
    pub fn add_sender(&self, name: &str, width: u32, height: u32) {
        lock(&self.state)
            .senders
            .entry(name.into())
            .or_insert(Sender {
                info: TextureSenderInfo {
                    name: name.into(),
                    width,
                    height,
                },
                publisher: false,
                last: None,
            });
    }
    pub fn remove_sender(&self, name: &str) {
        lock(&self.state)
            .senders
            .retain(|n, s| n != name || s.publisher);
        self.changed.notify_all()
    }
    pub fn push_frame(&self, name: &str, view: &RawFrameView<'_>) {
        let RawFrameView {
            format,
            width,
            height,
            stride,
            data,
        } = *view;
        let data = validate_raw_layout(width, height, stride, data.len())
            .ok()
            .and_then(|n| data.get(..n))
            .unwrap_or_default()
            .to_vec();
        let packet = Arc::new(Packet {
            format,
            width,
            height,
            stride,
            data,
        });
        if let Some(s) = lock(&self.state).senders.get_mut(name) {
            s.info.width = width;
            s.info.height = height;
            s.last = Some(packet);
        }
        self.changed.notify_all();
    }
}
impl TextureShareBackend for MemoryTextureHub {
    fn kind(&self) -> TextureShareKind {
        TextureShareKind::Spout
    }
    fn probe(&self) -> TextureShareProbe {
        let up = !lock(&self.state).disabled;
        TextureShareProbe {
            input: up,
            output: up,
            reason: (!up).then(|| "offline".into()),
        }
    }
    fn senders(&self) -> Result<Vec<TextureSenderInfo>, Error> {
        let s = lock(&self.state);
        s.ready()?;
        Ok(s.senders.values().map(|v| v.info.clone()).collect())
    }
    fn open_receiver(&self, name: &str) -> Result<Box<dyn TextureReceiver>, Error> {
        validate_texture_sender_name(name)?;
        let mut s = lock(&self.state);
        s.open()?;
        if !s.senders.contains_key(name) {
            return Err(Error::NotFound(name.into()));
        }
        Ok(Box::new(Reader {
            hub: self.clone(),
            name: name.into(),
            last: None,
        }))
    }
    fn open_publisher(
        &self,
        name: &str,
        width: u32,
        height: u32,
    ) -> Result<Box<dyn TexturePublisher>, Error> {
        validate_texture_output_name(name)?;
        dimensions(width, height)?;
        let mut s = lock(&self.state);
        s.open()?;
        if s.senders.contains_key(name) {
            return Err(Error::NameInUse(name.into()));
        }
        s.senders.insert(
            name.into(),
            Sender {
                info: TextureSenderInfo {
                    name: name.into(),
                    width,
                    height,
                },
                publisher: true,
                last: None,
            },
        );
        Ok(Box::new(Writer(self.clone(), name.into())))
    }
}
struct Writer(MemoryTextureHub, String);
impl Drop for Writer {
    fn drop(&mut self) {
        lock(&self.0.state).senders.remove(&self.1);
        self.0.changed.notify_all()
    }
}
impl TexturePublisher for Writer {
    fn publish(&mut self, data: &[u8], width: u32, height: u32) -> Result<(), Error> {
        dimensions(width, height)?;
        if data.len() != (width * height * 4) as usize {
            return Err(Error::InvalidFrame("length".into()));
        }
        lock(&self.0.state).ready()?;
        self.0.push_frame(
            &self.1,
            &RawFrameView {
                format: NativePixelFormat::Rgba8,
                width,
                height,
                stride: width as usize * 4,
                data,
            },
        );
        Ok(())
    }
}
struct Reader {
    hub: MemoryTextureHub,
    name: String,
    last: Option<Arc<Packet>>,
}
impl TextureReceiver for Reader {
    fn receive(
        &mut self,
        timeout: Duration,
        f: &mut dyn FnMut(&RawFrameView<'_>),
    ) -> Result<bool, Error> {
        let fresh = |s: &Sender| {
            s.last
                .as_ref()
                .filter(|p| !self.last.as_ref().is_some_and(|prev| Arc::ptr_eq(p, prev)))
                .cloned()
        };
        let (state, _) = self
            .hub
            .changed
            .wait_timeout_while(lock(&self.hub.state), timeout, |s| {
                !s.disabled
                    && s.senders
                        .get(&self.name)
                        .is_some_and(|v| fresh(v).is_none())
            })
            .unwrap_or_else(|e| e.into_inner());
        state.ready()?;
        let sender = state
            .senders
            .get(&self.name)
            .ok_or_else(|| Error::NotFound(self.name.clone()))?;
        let Some(p) = fresh(sender) else {
            return Ok(false);
        };
        drop(state);
        f(&RawFrameView {
            width: p.width,
            height: p.height,
            stride: p.stride,
            format: p.format,
            data: &p.data,
        });
        self.last = Some(p);
        Ok(true)
    }
}
