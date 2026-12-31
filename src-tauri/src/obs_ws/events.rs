//! Publication is synchronous up to the FIFO. Only the writer touches the socket.
use super::*;
use std::{collections::VecDeque, sync::Condvar};

#[derive(Default)]
pub(crate) struct Hub(Mutex<Vec<(Arc<Outbox>, u32)>>);

impl Hub {
    pub(super) fn subscribe(&self, client: &Arc<Outbox>, mask: u32) -> Wire<()> {
        let mut clients = lock(&self.0);
        client.control(1, br#"{"op":2,"d":{"negotiatedRpcVersion":1}}"#)?;
        if let Some(entry) = clients.iter_mut().find(|(c, _)| Arc::ptr_eq(c, client)) {
            entry.1 = mask;
        } else {
            clients.push((client.clone(), mask));
        }
        Ok(())
    }

    pub(super) fn remove(&self, client: &Arc<Outbox>) {
        lock(&self.0).retain(|(c, _)| !Arc::ptr_eq(c, client));
    }

    pub(crate) fn publish(
        &self,
        intent: u32,
        kind: &str,
        strings: &[&str],
        data: impl FnOnce() -> Value,
    ) {
        let clients = lock(&self.0);
        let mut matching = clients
            .iter()
            .filter(|(_, mask)| mask & intent != 0)
            .peekable();
        if matching.peek().is_none() {
            return;
        }
        let charge = strings
            .iter()
            .try_fold(512usize, |sum, s| sum.checked_add(s.len().checked_mul(6)?));
        let Some(charge) = charge.filter(|n| *n <= MAX_MESSAGE_BYTES) else {
            for (client, _) in matching {
                client.close(&1013u16.to_be_bytes());
            }
            return;
        };
        let event = Arc::new(
            json!({"op":5,"d":{"eventType":kind,"eventIntent":intent,"eventData":data()}}),
        );
        for (client, _) in matching {
            client.event(event.clone(), charge);
        }
    }
}

enum Frame {
    Event(Arc<Value>, usize),
    Control(u8, Vec<u8>),
    Response(Value),
}

#[derive(Default)]
struct Queue {
    frames: VecDeque<Frame>,
    events: usize,
    bytes: usize,
    controls: usize,
    responding: bool,
    close: Option<Vec<u8>>,
}

#[derive(Default)]
pub(super) struct Outbox {
    queue: Mutex<Queue>,
    changed: Condvar,
}

impl Outbox {
    fn event(&self, event: Arc<Value>, charge: usize) {
        let mut q = lock(&self.queue);
        if q.close.is_some() {
            return;
        }
        if q.events >= 64 || q.bytes + charge > 256 * 1024 {
            self.close_locked(&mut q, &1013u16.to_be_bytes());
            return;
        }
        q.events += 1;
        q.bytes += charge;
        q.frames.push_back(Frame::Event(event, charge));
        self.changed.notify_all();
    }

    pub(super) fn control(&self, op: u8, payload: &[u8]) -> Wire<()> {
        let mut q = lock(&self.queue);
        if q.close.is_some() || q.controls >= 16 {
            return Err(1013);
        }
        q.controls += 1;
        q.frames.push_back(Frame::Control(op, payload.to_vec()));
        self.changed.notify_all();
        Ok(())
    }

    pub(super) fn response(&self, value: Value) -> Wire<()> {
        let mut q = lock(&self.queue);
        if q.close.is_some() {
            return Err(1013);
        }
        q.responding = true;
        q.frames.push_back(Frame::Response(value));
        self.changed.notify_all();
        // Backpressure only this reader, never dispatch or publication.
        while q.responding && q.close.is_none() {
            q = self.changed.wait(q).unwrap_or_else(|e| e.into_inner());
        }
        if q.close.is_some() {
            Err(1013)
        } else {
            Ok(())
        }
    }

    fn close_locked(&self, q: &mut Queue, payload: &[u8]) {
        q.close.get_or_insert_with(|| payload.to_vec());
        q.frames.clear();
        self.changed.notify_all();
    }
    pub(super) fn close(&self, payload: &[u8]) {
        self.close_locked(&mut lock(&self.queue), payload);
    }
    pub(super) fn closed(&self) -> bool {
        lock(&self.queue).close.is_some()
    }

    fn next(&self, state: &Shared) -> Frame {
        let mut q = lock(&self.queue);
        loop {
            if state.stopping.load(Ordering::Acquire) {
                self.close_locked(&mut q, &1001u16.to_be_bytes());
            }
            if let Some(payload) = &q.close {
                return Frame::Control(8, payload.clone());
            }
            if let Some(frame) = q.frames.pop_front() {
                match &frame {
                    Frame::Event(_, charge) => {
                        q.events -= 1;
                        q.bytes -= charge;
                    }
                    Frame::Control(..) => q.controls -= 1,
                    Frame::Response(_) => {}
                }
                return frame;
            }
            q = self
                .changed
                .wait_timeout(q, POLL)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    pub(super) fn write_loop(&self, mut stream: TcpStream, state: &Shared) {
        loop {
            let frame = self.next(state);
            let response = matches!(frame, Frame::Response(_));
            let (op, payload) = match frame {
                Frame::Event(v, _) => (1, v.to_string().into_bytes()),
                Frame::Response(v) => (1, v.to_string().into_bytes()),
                Frame::Control(op, p) => (op, p),
            };
            if let Err(at_boundary) = write_frame(&mut stream, op, &payload) {
                if at_boundary && op != 8 {
                    let _ = write_frame(&mut stream, 8, &1013u16.to_be_bytes());
                }
                self.close(&1013u16.to_be_bytes());
                break;
            }
            if op == 8 {
                break;
            }
            if response {
                lock(&self.queue).responding = false;
                self.changed.notify_all();
            }
        }
        let _ = stream.shutdown(Shutdown::Write);
    }
}

// An error reports whether a Close can still be sent without corrupting framing.
fn write_frame(stream: &mut TcpStream, op: u8, payload: &[u8]) -> Result<(), bool> {
    let len = payload.len();
    let mut bytes = Vec::with_capacity(len + 10);
    bytes.push(0x80 | op);
    match len {
        0..=125 => bytes.push(len as u8),
        126..=65535 => {
            bytes.push(126);
            bytes.extend((len as u16).to_be_bytes());
        }
        _ => {
            bytes.push(127);
            bytes.extend((len as u64).to_be_bytes());
        }
    }
    bytes.extend_from_slice(payload);
    let end = Instant::now() + Duration::from_millis(250);
    let mut written = 0;
    while written < bytes.len() {
        let remaining = end.saturating_duration_since(Instant::now());
        if remaining.is_zero() || stream.set_write_timeout(Some(remaining)).is_err() {
            return Err(written == 0);
        }
        match stream.write(&bytes[written..]) {
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Ok(0) | Err(_) => return Err(written == 0),
            Ok(n) => written += n,
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use flat_core::{Layer, LayerKind, Slide};

    #[test]
    fn event_backlog_is_bounded_by_count_and_escaped_bytes() {
        for (name, limit) in [(String::new(), 64), ("x".repeat(10_837), 4)] {
            let hub = Hub::default();
            let client = Arc::new(Outbox::default());
            hub.subscribe(&client, 4).unwrap();
            let send = || {
                hub.publish(
                    4,
                    "CurrentProgramSceneChanged",
                    &[&name],
                    || json!({"sceneName":name,"sceneUuid":""}),
                )
            };
            for _ in 0..limit {
                send();
            }
            assert!(!client.closed());
            assert_eq!(lock(&client.queue).events, limit);
            send();
            let q = lock(&client.queue);
            assert!(q.frames.is_empty());
            assert_eq!(q.close.as_deref(), Some(1013u16.to_be_bytes().as_slice()));
        }
    }

    #[test]
    fn exhausted_item_ids_preserve_native_edits_and_existing_lookups() {
        let engine = StudioEngine::new();
        engine
            .replace_slides(vec![Slide::new("s", "Scene")], "s")
            .unwrap();
        let hub = {
            let mut scene = lock(&engine.scene);
            scene.obs.last_id = i32::MAX - 1;
            scene.obs.hub.clone()
        };
        let client = Arc::new(Outbox::default());
        hub.subscribe(&client, 128).unwrap();
        let add = |id: &str| {
            engine
                .add_layer(
                    "s",
                    Layer::new(
                        id,
                        id,
                        LayerKind::Screen {
                            source_id: String::new(),
                        },
                    ),
                )
                .unwrap()
        };
        let first = add("last");
        let list = || dispatch(&engine, "GetSceneItemList", &json!({"sceneUuid":"s"}));
        assert_eq!(list().unwrap()["sceneItems"][0]["sceneItemId"], i32::MAX);
        let mut extra = add("unassigned");
        assert_eq!(list().unwrap_err().0, 702);
        extra.transform.visible = !extra.transform.visible;
        let edited = engine.update_layer_and_get("s", extra.clone()).unwrap();
        assert_eq!(edited.transform.visible, extra.transform.visible);
        let get = dispatch(
            &engine,
            "GetSceneItemEnabled",
            &json!({"sceneUuid":"s","sceneItemId":i32::MAX}),
        )
        .unwrap();
        assert_eq!(get["sceneItemEnabled"], first.transform.visible);
        assert_eq!(lock(&client.queue).events, 0);
        let edit = json!({
            "sceneUuid":"s", "sceneItemId":i32::MAX,
            "sceneItemEnabled":!first.transform.visible
        });
        dispatch(&engine, "SetSceneItemEnabled", &edit).unwrap();
        assert_eq!(lock(&client.queue).events, 1);
    }
}
