#![cfg(target_os = "linux")]
//! PipeWire 0.3. The thread loop owns all callbacks. Application capture
//! explicitly links ports so a vanished target cannot select a default source.
use crate::{
    AudioSink, NativeAudioBackend, NativeAudioBackendImpl, NativeAudioConfig,
    NativeAudioError as Error, NativeAudioProbe, NativeAudioSession, NativeAudioTarget as Target,
    NativeSampleFormat, RawAudioView,
};
use std::{
    collections::{HashMap, HashSet},
    ffi::{c_char, c_void, CStr, CString},
    panic::{catch_unwind, AssertUnwindSafe},
    ptr::null_mut,
    sync::{mpsc, Once, OnceLock},
    time::Duration,
};
type Ptr = *mut c_void;
type Str = *const c_char;
type Result<T> = std::result::Result<T, Error>;

#[link(name = "dl")]
extern "C" {
    fn dlopen(name: Str, flags: i32) -> Ptr;
    fn dlsym(handle: Ptr, name: Str) -> Ptr;
}
// Keep the library resident. PipeWire
// may be in use by another stream when this one shuts down.
macro_rules! library {
        ($api:ident, $soname:literal, { $($symbol:ident: fn($($arg:ty),*) $(-> $ret:ty)?;)* }) => {
            struct $api {
                $($symbol: unsafe extern "C" fn($($arg),*) $(-> $ret)?,)*
            }
            impl $api {
                fn load() -> Result<&'static Self> {
                    static API: OnceLock<Result<$api>> = OnceLock::new();
                    API.get_or_init(|| {
                        // SAFETY: literal names are terminated. Signatures follow the
                        // public C ABI. No pointer outlives its resident library.
                        unsafe {
                            let handle = dlopen($soname.as_ptr(), 2);
                            if handle.is_null() {
                                return Err(Error::Unsupported($soname.to_string_lossy().into_owned()));
                            }
                            Ok(Self {
                                $($symbol: {
                                    let name = concat!(stringify!($symbol), "\0");
                                    let addr = dlsym(handle, name.as_ptr().cast());
                                    if addr.is_null() {
                                        return Err(Error::Unsupported(stringify!($symbol).into()));
                                    }
                                    std::mem::transmute::<Ptr, unsafe extern "C" fn($($arg),*) $(-> $ret)?>(addr)
                                },)*
                            })
                        }
                    }).as_ref().map_err(Clone::clone)
                }
            }
        }
    }
library!(Pw, c"libpipewire-0.3.so.0", {
       pw_init: fn(Ptr, Ptr);
       pw_thread_loop_new: fn(Str, Ptr) -> Ptr;
       pw_thread_loop_get_loop: fn(Ptr) -> Ptr;
       pw_thread_loop_start: fn(Ptr) -> i32;
       pw_thread_loop_stop: fn(Ptr);
       pw_thread_loop_destroy: fn(Ptr);
       pw_context_new: fn(Ptr, Ptr, usize) -> Ptr;
       pw_context_connect: fn(Ptr, Ptr, usize) -> Ptr;
pw_thread_loop_lock: fn(Ptr);
pw_thread_loop_unlock: fn(Ptr);
pw_properties_new_string: fn(Str) -> Ptr;
pw_proxy_add_object_listener: fn(Ptr,Ptr,Ptr,Ptr);
pw_proxy_destroy: fn(Ptr);
pw_stream_get_node_id: fn(Ptr)->u32;
       pw_context_destroy: fn(Ptr);
       pw_core_disconnect: fn(Ptr) -> i32;
       pw_stream_new: fn(Ptr, Str, Ptr) -> Ptr;
       pw_stream_add_listener: fn(Ptr, Ptr, *const StreamEvents, Ptr);
       pw_stream_connect: fn(Ptr, i32, u32, u32, *const *const u32, u32) -> i32;
       pw_stream_dequeue_buffer: fn(Ptr) -> *mut Buffer;
       pw_stream_queue_buffer: fn(Ptr, *mut Buffer) -> i32;
       pw_stream_destroy: fn(Ptr);
   });
// pipewire/stream.h v2 and spa/buffer/buffer.h. Only the first
// member of pw_buffer and the first plane of spa_buffer are used.
#[repr(C)]
struct StreamEvents {
    version: u32,
    destroy: usize,
    state: extern "C" fn(Ptr, i32, i32, Str),
    control: usize,
    io: usize,
    param: usize,
    add: usize,
    remove: usize,
    process: extern "C" fn(Ptr),
    drained: usize,
    command: usize,
    trigger: usize,
}
#[repr(C)]
struct Buffer {
    buffer: *const SpaBuffer,
}
#[repr(C)]
struct SpaBuffer {
    metas: u32,
    count: u32,
    metadata: Ptr,
    planes: *const Plane,
}
#[repr(C)]
struct Plane {
    kind: u32,
    flags: u32,
    fd: i64,
    map_offset: u32,
    max: u32,
    data: *const u8,
    chunk: *const Chunk,
}
#[repr(C)]
struct Chunk {
    offset: u32,
    size: u32,
    stride: i32,
    flags: i32,
}
fn err(s: &str) -> Error {
    Error::Backend(format!("PipeWire {s}"))
}

// spa_interface contains an inline spa_callbacks. Core methods are inline
// dispatch macros in core.h, not exported symbols.
#[repr(C)]
struct Interface<M> {
    kind: Str,
    version: u32,
    methods: *const M,
    object: Ptr,
}
#[repr(C)]
struct CoreMethods {
    version: u32,
    add: usize,
    hello: usize,
    sync: unsafe extern "C" fn(Ptr, u32, i32) -> i32,
    pong: usize,
    error: usize,
    registry: unsafe extern "C" fn(Ptr, u32, usize) -> Ptr,
    create: unsafe extern "C" fn(Ptr, Str, Str, u32, *const Dict, usize) -> Ptr,
}
#[repr(C)]
struct RegistryMethods {
    version: u32,
    add: usize,
    bind: unsafe extern "C" fn(Ptr, u32, Str, u32, usize) -> Ptr,
}
// Prefix through props in pw_node_info. The registry's global dictionary
// can omit application.process.binary even when it is set on the node.
#[repr(C)]
struct NodeInfo {
    id: u32,
    max_inputs: u32,
    max_outputs: u32,
    changed: u64,
    inputs: u32,
    outputs: u32,
    state: i32,
    error: Str,
    props: *const Dict,
}
#[repr(C)]
struct NodeEvents {
    version: u32,
    info: extern "C" fn(Ptr, *const NodeInfo),
    param: usize,
}
static NODE: NodeEvents = NodeEvents {
    version: 0,
    info: node_info,
    param: 0,
};

extern "C" fn node_info(user: Ptr, info: *const NodeInfo) {
    callback(user, |l| {
        let Target::PipeWireApp { name } = &l.target else {
            return None;
        };
        // SAFETY: node info and its dictionary are borrowed for this event.
        let info = unsafe { info.as_ref() }?;
        let props = unsafe { info.props.as_ref() }?;
        let found = props
            .get("application.name")
            .or_else(|| props.get("application.process.binary"));
        Some(Event::Match(info.id, found == Some(name.as_str())))
    })
}
#[repr(C)]
struct Item {
    key: Str,
    value: Str,
}
#[repr(C)]
struct Dict {
    flags: u32,
    count: u32,
    items: *const Item,
}
impl Dict {
    fn get(&self, key: &str) -> Option<&str> {
        // SAFETY: the registry owns all strings and items during the callback.
        unsafe {
            if self.items.is_null() {
                return None;
            }
            for item in std::slice::from_raw_parts(self.items, self.count as usize) {
                if !item.key.is_null()
                    && !item.value.is_null()
                    && CStr::from_ptr(item.key).to_bytes() == key.as_bytes()
                {
                    return CStr::from_ptr(item.value).to_str().ok();
                }
            }
            None
        }
    }
}
#[repr(C)]
struct RegistryEvents {
    version: u32,
    global: extern "C" fn(Ptr, u32, u32, Str, u32, *const Dict),
    remove: extern "C" fn(Ptr, u32),
}
#[repr(C)]
struct CoreEvents {
    version: u32,
    info: usize,
    done: extern "C" fn(Ptr, u32, i32),
    ping: usize,
    error: extern "C" fn(Ptr, u32, i32, i32, Str),
    rest: [usize; 5],
}
static CORE: CoreEvents = CoreEvents {
    version: 0,
    info: 0,
    done,
    ping: 0,
    error: core_error,
    rest: [0; 5],
};
static REGISTRY: RegistryEvents = RegistryEvents {
    version: 0,
    global,
    remove,
};
static EVENTS: StreamEvents = StreamEvents {
    version: 2,
    destroy: 0,
    state,
    control: 0,
    io: 0,
    param: 0,
    add: 0,
    remove: 0,
    process,
    drained: 0,
    command: 0,
    trigger: 0,
};

struct Port {
    node: u32,
    input: bool,
    channel: String,
}
enum Event {
    Done(i32),
    Failed(Error),
    Match(u32, bool),
    Inspect(u32),
    Port(u32, Port),
    Remove(u32),
    Ready(u32),
}
struct Listener {
    pw: &'static Pw,
    stream: Ptr,
    target: Target,
    sink: Option<AudioSink>,
    tx: mpsc::Sender<Event>,
}
fn callback(user: Ptr, f: impl FnOnce(&Listener) -> Option<Event>) {
    // SAFETY: the listener lives until the loop joins. No RT_PROCESS flag.
    let l = unsafe { &*user.cast::<Listener>() };
    if let Some(e) = catch_unwind(AssertUnwindSafe(|| f(l)))
        .unwrap_or_else(|_| Some(Event::Failed(err("callback panic"))))
    {
        let _ = l.tx.send(e);
    }
}
extern "C" fn done(user: Ptr, id: u32, seq: i32) {
    callback(user, |_| (id == 0).then_some(Event::Done(seq)))
}
extern "C" fn core_error(user: Ptr, id: u32, _: i32, _: i32, _: Str) {
    callback(user, |_| {
        (id == 0).then(|| Event::Failed(err("core disconnected")))
    })
}
extern "C" fn remove(user: Ptr, id: u32) {
    callback(user, |_| Some(Event::Remove(id)))
}
extern "C" fn global(user: Ptr, id: u32, _: u32, kind: Str, _: u32, props: *const Dict) {
    callback(user, |l| {
        // SAFETY: the callback receives a type string and optional dictionary.
        let props = unsafe { props.as_ref() }?;
        match unsafe { CStr::from_ptr(kind) }.to_bytes() {
            b"PipeWire:Interface:Node" => {
                let matches = match &l.target {
                    Target::PipeWireNode { id: want } => *want == id,
                    Target::PipeWireApp { name } => {
                        if props.get("media.class") != Some("Stream/Output/Audio") {
                            return None;
                        }
                        match props
                            .get("application.name")
                            .or_else(|| props.get("application.process.binary"))
                        {
                            Some(app) => app == name,
                            None => return Some(Event::Inspect(id)),
                        }
                    }
                    _ => false,
                };
                matches.then_some(Event::Match(id, true))
            }
            b"PipeWire:Interface:Port" => Some(Event::Port(
                id,
                Port {
                    node: props.get("node.id")?.parse().ok()?,
                    input: props.get("port.direction")? == "in",
                    channel: props.get("audio.channel").unwrap_or("").into(),
                },
            )),
            _ => None,
        }
    })
}
extern "C" fn state(user: Ptr, _: i32, new: i32, _: Str) {
    callback(user, |l| match new {
        -1 | 0 => Some(Event::Failed(err("stream disconnected"))),
        2 | 3 => Some(Event::Ready(unsafe {
            (l.pw.pw_stream_get_node_id)(l.stream)
        })),
        _ => None,
    })
}
extern "C" fn process(user: Ptr) {
    callback(user, |l| {
        let sink = l.sink.as_ref()?;
        // SAFETY: dequeue grants access to the mapped plane until requeue.
        unsafe {
            let buf = (l.pw.pw_stream_dequeue_buffer)(l.stream);
            if buf.is_null() {
                return None;
            }
            let result = read_buffer((*buf).buffer, sink);
            if (l.pw.pw_stream_queue_buffer)(l.stream, buf) < 0 {
                return Some(Event::Failed(err("requeue")));
            }
            result.err().map(Event::Failed)
        }
    })
}
unsafe fn read_buffer(buf: *const SpaBuffer, sink: &AudioSink) -> Result<()> {
    let b = buf
        .as_ref()
        .filter(|b| b.count > 0)
        .ok_or_else(|| err("empty buffer"))?;
    let plane = b.planes.as_ref().ok_or_else(|| err("no plane"))?;
    let chunk = plane.chunk.as_ref().ok_or_else(|| err("no chunk"))?;
    if chunk.size == 0 || chunk.flags & 3 != 0 {
        return Ok(());
    }
    if !matches!(plane.kind, 1 | 2)
        || plane.data.is_null()
        || plane.max as usize > isize::MAX as usize
        || plane.max == 0
    {
        return Err(err("unmapped plane"));
    }
    let start = (chunk.offset % plane.max) as usize;
    let bytes = chunk.size as usize;
    if bytes > plane.max as usize - start {
        return Err(err("invalid buffer range"));
    }
    let (sample_rate, channels) = sink.output_format();
    let data = std::slice::from_raw_parts(plane.data.add(start), bytes);
    let _ = sink.submit(&RawAudioView {
        format: NativeSampleFormat::F32,
        sample_rate,
        channels,
        data,
    });
    Ok(())
}

// SPA_PARAM_EnumFormat, audio/raw, F32_LE, rate and channel count.
#[repr(C, align(8))]
struct Format([u32; 34]);
fn format(rate: u32, ch: u16) -> Format {
    #[rustfmt::skip]
    let words = [
        128, 15, 0x40003, 3,
        1, 0, 4, 3, 1, 0,
        2, 0, 4, 3, 1, 0,
        0x10001, 0, 4, 3, 0x11b, 0,
        0x10003, 0, 4, 4, rate, 0,
        0x10004, 0, 4, 4, ch as u32, 0
    ];
    Format(words)
}
struct Pipeline {
    pw: &'static Pw,
    event_loop: Ptr,
    context: Ptr,
    core: Ptr,
    registry: Ptr,
    stream: Ptr,
    running: bool,
    links: HashMap<(u32, u32), Ptr>,
    watchers: HashMap<u32, (Ptr, Box<[usize; 16]>)>,
}
impl Drop for Pipeline {
    fn drop(&mut self) {
        // SAFETY: stop joins the loop before releasing any callback storage.
        unsafe {
            let p = self.pw;
            if self.running {
                (p.pw_thread_loop_stop)(self.event_loop)
            }
            for link in self.links.values() {
                (p.pw_proxy_destroy)(*link)
            }
            for (proxy, _) in self.watchers.values() {
                (p.pw_proxy_destroy)(*proxy)
            }
            if !self.registry.is_null() {
                (p.pw_proxy_destroy)(self.registry)
            }
            if !self.stream.is_null() {
                (p.pw_stream_destroy)(self.stream)
            }
            if !self.core.is_null() {
                (p.pw_core_disconnect)(self.core);
            }
            if !self.context.is_null() {
                (p.pw_context_destroy)(self.context)
            }
            (p.pw_thread_loop_destroy)(self.event_loop)
        }
    }
}
impl Pipeline {
    unsafe fn connect(pw: &'static Pw) -> Result<Self> {
        static INIT: Once = Once::new();
        INIT.call_once(|| (pw.pw_init)(null_mut(), null_mut()));
        let event_loop = (pw.pw_thread_loop_new)(c"flat-audio".as_ptr(), null_mut());
        if event_loop.is_null() {
            return Err(err("thread loop"));
        }
        let mut p = Self {
            pw,
            event_loop,
            context: null_mut(),
            core: null_mut(),
            registry: null_mut(),
            stream: null_mut(),
            running: false,
            links: HashMap::new(),
            watchers: HashMap::new(),
        };
        p.context = (pw.pw_context_new)((pw.pw_thread_loop_get_loop)(event_loop), null_mut(), 0);
        if p.context.is_null() {
            return Err(err("context"));
        }
        p.core = (pw.pw_context_connect)(p.context, null_mut(), 0);
        if p.core.is_null() {
            return Err(err("core connection refused"));
        }
        Ok(p)
    }
    // Called with the loop locked. Each listener hook stays at a stable
    // address until its proxy is destroyed.
    unsafe fn inspect(&mut self, id: u32, user: Ptr) {
        if self.watchers.contains_key(&id) {
            return;
        }
        let registry = &*self.registry.cast::<Interface<RegistryMethods>>();
        let proxy = ((*registry.methods).bind)(
            registry.object,
            id,
            c"PipeWire:Interface:Node".as_ptr(),
            3,
            0,
        );
        if !proxy.is_null() {
            let mut hook = Box::new([0usize; 16]);
            (self.pw.pw_proxy_add_object_listener)(
                proxy,
                hook.as_mut_ptr().cast(),
                std::ptr::addr_of!(NODE).cast_mut().cast(),
                user,
            );
            self.watchers.insert(id, (proxy, hook));
        }
    }
    unsafe fn link(&mut self, output: u32, input: u32) -> Result<()> {
        let out = CString::new(output.to_string()).unwrap();
        let dest = CString::new(input.to_string()).unwrap();
        let items = [
            Item {
                key: c"link.output.port".as_ptr(),
                value: out.as_ptr(),
            },
            Item {
                key: c"link.input.port".as_ptr(),
                value: dest.as_ptr(),
            },
        ];
        let dict = Dict {
            flags: 0,
            count: 2,
            items: items.as_ptr(),
        };
        let core = &*self.core.cast::<Interface<CoreMethods>>();
        let link = ((*core.methods).create)(
            core.object,
            c"link-factory".as_ptr(),
            c"PipeWire:Interface:Link".as_ptr(),
            3,
            &dict,
            0,
        );
        if link.is_null() {
            return Err(err("port link"));
        }
        self.links.insert((output, input), link);
        Ok(())
    }
}
#[derive(Default)]
struct Graph {
    nodes: HashSet<u32>,
    ports: HashMap<u32, Port>,
    own: Option<u32>,
}
impl Graph {
    fn desired_links(&self) -> HashSet<(u32, u32)> {
        let Some(own) = self.own else {
            return HashSet::new();
        };
        let mut wanted = HashSet::new();
        for (&src, a) in &self.ports {
            if a.input || !self.nodes.contains(&a.node) || a.node == own {
                continue;
            }
            for (&dst, b) in &self.ports {
                if b.input
                    && b.node == own
                    && (a.channel == b.channel || a.channel == "MONO" || b.channel == "MONO")
                {
                    wanted.insert((src, dst));
                }
            }
        }
        wanted
    }
    unsafe fn update(&self, p: &mut Pipeline) -> Result<()> {
        let mut wanted = self.desired_links();
        p.links.retain(|key, link| {
            if wanted.remove(key) {
                true
            } else {
                (p.pw.pw_proxy_destroy)(*link);
                false
            }
        });
        for (out, input) in wanted {
            p.link(out, input)?
        }
        Ok(())
    }
}

fn run(
    pw: &'static Pw,
    target: Target,
    capture: Option<(&AudioSink, &mpsc::Sender<Result<()>>)>,
) -> Result<()> {
    let (tx, rx) = mpsc::channel();
    let explicit = target.is_per_app();
    let mut listener = Listener {
        pw,
        target,
        stream: null_mut(),
        sink: capture.map(|(s, _)| s.clone()),
        tx,
    };
    let mut hooks = [[0usize; 16]; 3];
    // SAFETY: listener, hooks and static event tables outlive Pipeline. All
    // setup precedes loop start. Later proxy operations hold the loop lock.
    unsafe {
        let mut p = Pipeline::connect(pw)?;
        let user = std::ptr::addr_of_mut!(listener).cast();
        let core = &*p.core.cast::<Interface<CoreMethods>>();
        (pw.pw_proxy_add_object_listener)(
            p.core,
            hooks[0].as_mut_ptr().cast(),
            std::ptr::addr_of!(CORE).cast_mut().cast(),
            user,
        );
        if let Some((sink, _)) = capture {
            if explicit {
                p.registry = ((*core.methods).registry)(core.object, 3, 0);
                if p.registry.is_null() {
                    return Err(err("registry"));
                }
                (pw.pw_proxy_add_object_listener)(
                    p.registry,
                    hooks[1].as_mut_ptr().cast(),
                    std::ptr::addr_of!(REGISTRY).cast_mut().cast(),
                    user,
                );
            }
            let props = if explicit {
                c"node.autoconnect=false node.dont-reconnect=true media.type=Audio media.category=Capture"
            } else {
                c"stream.capture.sink=true media.type=Audio media.category=Capture"
            };
            let props = (pw.pw_properties_new_string)(props.as_ptr());
            if props.is_null() {
                return Err(err("properties"));
            }
            p.stream = (pw.pw_stream_new)(p.core, c"flat-audio".as_ptr(), props);
            if p.stream.is_null() {
                return Err(err("stream"));
            }
            (*user.cast::<Listener>()).stream = p.stream;
            (pw.pw_stream_add_listener)(p.stream, hooks[2].as_mut_ptr().cast(), &EVENTS, user);
            let (rate, ch) = sink.output_format();
            let offer = format(rate, ch);
            let flags = if explicit { 4 | 128 } else { 4 | 1 }; // MAP_BUFFERS, DONT_RECONNECT or AUTOCONNECT
            if (pw.pw_stream_connect)(p.stream, 0, u32::MAX, flags, &offer.0.as_ptr(), 1) < 0 {
                return Err(err("connect stream"));
            }
        }
        let seq = ((*core.methods).sync)(core.object, 0, 0);
        if seq < 0 || (pw.pw_thread_loop_start)(p.event_loop) < 0 {
            return Err(err("start"));
        }
        p.running = true;
        let mut graph = Graph::default();
        let mut synced = false;
        let mut started = false;
        let begin = std::time::Instant::now();
        loop {
            if capture.is_some_and(|(s, _)| s.is_stopped()) {
                return Ok(());
            }
            if capture.is_none() && begin.elapsed() > Duration::from_millis(1600) {
                return Err(err("core timeout"));
            }
            match rx.recv_timeout(Duration::from_millis(25)) {
                Ok(Event::Failed(e)) => return Err(e),
                Ok(Event::Done(s)) => synced |= s == seq,
                Ok(Event::Ready(id)) => graph.own = Some(id),
                Ok(Event::Inspect(id)) => {
                    (pw.pw_thread_loop_lock)(p.event_loop);
                    p.inspect(id, user);
                    (pw.pw_thread_loop_unlock)(p.event_loop);
                }
                Ok(Event::Match(id, matched)) => {
                    if matched {
                        graph.nodes.insert(id);
                    } else {
                        graph.nodes.remove(&id);
                    }
                }
                Ok(Event::Port(id, port)) => {
                    graph.ports.insert(id, port);
                }
                Ok(Event::Remove(id)) => {
                    graph.nodes.remove(&id);
                    graph.ports.remove(&id);
                    if let Some((proxy, _hook)) = p.watchers.remove(&id) {
                        (pw.pw_thread_loop_lock)(p.event_loop);
                        (pw.pw_proxy_destroy)(proxy);
                        (pw.pw_thread_loop_unlock)(p.event_loop);
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(_) => return Err(err("event loop")),
            }
            if !synced {
                continue;
            }
            let Some((_, ready)) = capture else {
                return Ok(());
            };
            if graph.own.is_none() {
                continue;
            }
            if explicit {
                (pw.pw_thread_loop_lock)(p.event_loop);
                let result = graph.update(&mut p);
                (pw.pw_thread_loop_unlock)(p.event_loop);
                result?;
            }
            if !started {
                ready.send(Ok(())).map_err(|_| Error::Stopped)?;
                started = true
            }
        }
    }
}
pub(crate) struct Backend;
impl NativeAudioBackendImpl for Backend {
    fn start(
        &mut self,
        c: &NativeAudioConfig,
        sink: AudioSink,
    ) -> Result<Box<dyn NativeAudioSession>> {
        if c.target.backend() != NativeAudioBackend::PipeWire {
            return Err(Error::Unsupported(c.target.to_spec()));
        }
        let pw = Pw::load()?;
        let target = c.target.clone();
        crate::native::capture_thread(sink, move |s, ready| run(pw, target, Some((s, ready))))
    }
}
pub(crate) fn probe() -> NativeAudioProbe {
    let mut p = NativeAudioProbe {
        backend: Some(NativeAudioBackend::PipeWire),
        ..Default::default()
    };
    let result = Pw::load().and_then(|pw| {
        p.api_present = true;
        run(pw, Target::PipeWireDefault, None)
    });
    p.service_present = result.is_ok();
    p.system = p.service_present;
    p.per_app = p.service_present;
    p.detail = result.err().map(|e| e.to_string());
    p
}

#[test]
fn graph_mixes_matching_nodes_and_relinks_after_removal() {
    let mut graph = Graph {
        own: Some(7),
        ..Default::default()
    };
    for (id, node, channel) in [
        (1, 7, "FL"),
        (2, 7, "FR"),
        (3, 8, "FL"),
        (4, 8, "FR"),
        (5, 9, "MONO"),
        (6, 10, "FR"),
    ] {
        graph.ports.insert(
            id,
            Port {
                node,
                input: node == 7,
                channel: channel.into(),
            },
        );
    }
    graph.nodes.extend([8, 9]);
    assert_eq!(
        graph.desired_links(),
        HashSet::from([(3, 1), (4, 2), (5, 1), (5, 2)])
    );
    graph.nodes.clear();
    assert!(graph.desired_links().is_empty());
    graph.nodes.insert(10);
    assert_eq!(graph.desired_links(), HashSet::from([(6, 2)]));
}
