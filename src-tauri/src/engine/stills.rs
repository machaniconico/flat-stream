// Decode local image layers off the render thread. Until a frame is available
// the renderer keeps its normal missing-image placeholder.
use flat_render::Frame;
use std::{collections::VecDeque, sync::mpsc, thread};

#[derive(Default)]
pub(super) struct ImageCache {
    frames: VecDeque<(String, Option<Frame>)>,
    pending: Option<mpsc::Receiver<(String, Option<Frame>)>>,
}

impl ImageCache {
    pub(super) fn frame(&mut self, path: &str) -> Option<Frame> {
        if path.is_empty() {
            return None;
        }
        if let Some(rx) = &self.pending {
            match rx.try_recv() {
                Ok(entry) => {
                    self.frames.push_back(entry);
                    while self.frames.len() > 64
                        || self
                            .frames
                            .iter()
                            .filter_map(|(_, f)| f.as_ref())
                            .map(|f| f.data.len())
                            .sum::<usize>()
                            > 128 * 1024 * 1024
                    {
                        self.frames.pop_front();
                    }
                    self.pending = None;
                }
                Err(mpsc::TryRecvError::Disconnected) => self.pending = None,
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        if let Some((_, frame)) = self.frames.iter().find(|(name, _)| name == path) {
            return frame.clone();
        }
        if self.pending.is_none() {
            let path = path.to_owned();
            let (tx, rx) = mpsc::channel();
            thread::Builder::new()
                .spawn(move || {
                    let frame = Frame::decode_still(&path);
                    let _ = tx.send((path, frame));
                })
                .ok()?;
            self.pending = Some(rx);
        }
        None
    }
}
