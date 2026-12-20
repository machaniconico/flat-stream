use crate::{NativeCaptureError as Error, NativePixelFormat as Pixel, RawFrameView};
// spa/param/video/raw.h enum spa_video_format (UNKNOWN = 0):
// I420 = 2, RGBx = 7, BGRx, xRGB, xBGR, RGBA, BGRA.
pub const SPA_VIDEO_FORMAT_I420: u32 = 2;
pub const SPA_VIDEO_FORMAT_RGBX: u32 = 7;
pub const SPA_VIDEO_FORMAT_BGRX: u32 = 8;
pub const SPA_VIDEO_FORMAT_XRGB: u32 = 9;
pub const SPA_VIDEO_FORMAT_RGBA: u32 = 11;
pub const SPA_VIDEO_FORMAT_BGRA: u32 = 12;
pub const SPA_SUPPORTED_VIDEO_FORMATS: [u32; 5] = // 優先順
    [
        SPA_VIDEO_FORMAT_BGRX,
        SPA_VIDEO_FORMAT_BGRA,
        SPA_VIDEO_FORMAT_RGBX,
        SPA_VIDEO_FORMAT_RGBA,
        SPA_VIDEO_FORMAT_XRGB,
    ];

use crate::PortalSources;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PortalStream {
    pub node_id: u32,
    pub source_type: Option<u32>,
    pub size: Option<(i32, i32)>,
}

pub fn spa_video_format(code: u32) -> Option<Pixel> {
    Some(match code {
        SPA_VIDEO_FORMAT_BGRX => Pixel::Bgrx8,
        SPA_VIDEO_FORMAT_BGRA => Pixel::Bgra8,
        SPA_VIDEO_FORMAT_RGBX => Pixel::Rgbx8,
        SPA_VIDEO_FORMAT_RGBA => Pixel::Rgba8,
        SPA_VIDEO_FORMAT_XRGB => Pixel::Xrgb8,
        _ => return None,
    })
}
pub fn portal_response_result(code: u32) -> Result<(), Error> {
    match code {
        0 => Ok(()),
        1 => Err(Error::PermissionDenied("portal request cancelled".into())),
        _ => Err(Error::Backend(format!("portal response {code}"))),
    }
}
pub fn portal_source_types(s: PortalSources) -> u32 {
    match s {
        PortalSources::Screen => 1,
        PortalSources::Window => 2,
        PortalSources::Any => 3,
    }
}
pub fn portal_cursor_mode(cursor: bool, modes: u32) -> u32 {
    if cursor && modes & 2 != 0 {
        2
    } else {
        1
    }
}
fn portal_path(kind: &str, name: &str, token: &str) -> Option<String> {
    let sender = name.strip_prefix(':')?.replace('.', "_");
    let valid =
        |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    (valid(&sender) && valid(token) && token.len() <= 64)
        .then(|| format!("/org/freedesktop/portal/desktop/{kind}/{sender}/{token}"))
}
pub fn portal_request_path(name: &str, token: &str) -> Option<String> {
    portal_path("request", name, token)
}
pub fn portal_session_path(name: &str, token: &str) -> Option<String> {
    portal_path("session", name, token)
}
pub fn select_portal_stream(
    streams: &[PortalStream],
    sources: PortalSources,
) -> Result<PortalStream, Error> {
    streams
        .iter()
        .copied()
        .find(|s| {
            s.node_id != u32::MAX
                && s.source_type
                    .is_none_or(|ty| matches!(ty, 1 | 2) && ty & portal_source_types(sources) != 0)
        })
        .ok_or_else(|| Error::Backend("no matching portal stream".into()))
}
pub fn pipewire_frame_view(
    format: Pixel,
    width: u32,
    height: u32,
    offset: u32,
    size: u32,
    stride: i32,
    mapped: &[u8],
) -> Result<RawFrameView<'_>, Error> {
    let invalid = || Error::Backend("invalid PipeWire chunk".into());
    let start = usize::try_from(offset).map_err(|_| invalid())?;
    let end = offset
        .checked_add(size)
        .and_then(|n| usize::try_from(n).ok())
        .ok_or_else(invalid)?;
    crate::native::checked_view(
        format,
        width,
        height,
        usize::try_from(stride).map_err(|_| invalid())?,
        mapped.get(start..end).ok_or_else(invalid)?,
    )
}

#[cfg(target_os = "linux")]
pub(crate) mod sys {
    use super::*;
    use crate::{
        FrameSink, NativeBackend, NativeCaptureBackend, NativeCaptureConfig,
        NativeCapturePermission, NativeCaptureTarget, NativeProbe, NativeSession,
    };
    use std::{
        ffi::{c_char, c_void, CStr, CString},
        os::fd::{FromRawFd, IntoRawFd, OwnedFd},
        panic::{catch_unwind, AssertUnwindSafe},
        ptr::{null, null_mut},
        sync::{Once, OnceLock},
        thread,
        time::Duration,
    };
    type Ptr = *mut c_void;
    type Str = *const c_char;
    type Result<T> = std::result::Result<T, Error>;
    type Signal = extern "C" fn(Ptr, Str, Str, Str, Str, Ptr, Ptr);
    #[link(name = "dl")]
    extern "C" {
        fn dlopen(name: Str, flags: i32) -> Ptr;
        fn dlsym(handle: Ptr, name: Str) -> Ptr;
    }
    // Keep libraries resident. GLib registers process-wide types and PipeWire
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
    // dlsym on GIO's handle also resolves its GLib and GObject dependencies.
    library!(Gio, c"libgio-2.0.so.0", {
        g_dbus_connection_new_for_address_sync: fn(Str, u32, Ptr, Ptr, Ptr) -> Ptr;
        g_dbus_connection_set_exit_on_close: fn(Ptr, i32);
        g_dbus_connection_get_unique_name: fn(Ptr) -> Str;
        g_dbus_connection_is_closed: fn(Ptr) -> i32;
        g_dbus_connection_close: fn(Ptr, Ptr, Ptr, Ptr);
        g_dbus_connection_call_with_unix_fd_list_sync: fn(Ptr, Str, Str, Str, Str, Ptr, Str, u32, i32, Ptr, *mut Ptr, Ptr, Ptr) -> Ptr;
        g_dbus_connection_signal_subscribe: fn(Ptr, Str, Str, Str, Str, Str, u32, Signal, Ptr, extern "C" fn(Ptr)) -> u32;
        g_dbus_connection_signal_unsubscribe: fn(Ptr, u32);
        g_unix_fd_list_get: fn(Ptr, i32, Ptr) -> i32;
        g_object_unref: fn(Ptr);
        g_main_context_new: fn() -> Ptr;
        g_main_context_push_thread_default: fn(Ptr);
        g_main_context_pop_thread_default: fn(Ptr);
        g_main_context_iteration: fn(Ptr, i32) -> i32;
        g_main_context_unref: fn(Ptr);
        g_variant_parse: fn(Str, Str, Str, Ptr, Ptr) -> Ptr;
        g_variant_get_child_value: fn(Ptr, usize) -> Ptr;
        g_variant_n_children: fn(Ptr) -> usize;
        g_variant_lookup_value: fn(Ptr, Str, Str) -> Ptr;
        g_variant_get_uint32: fn(Ptr) -> u32;
        g_variant_get_handle: fn(Ptr) -> i32;
        g_variant_get_string: fn(Ptr, Ptr) -> Str;
        g_variant_ref: fn(Ptr) -> Ptr;
        g_variant_unref: fn(Ptr);
        g_variant_is_of_type: fn(Ptr, Str) -> i32;
        g_cancellable_new: fn() -> Ptr;
        g_cancellable_cancel: fn(Ptr);
    });
    const NAME: &CStr = c"org.freedesktop.portal.Desktop";
    const PATH: &CStr = c"/org/freedesktop/portal/desktop";
    const CAST: &CStr = c"org.freedesktop.portal.ScreenCast";
    const SESSION: &CStr = c"org.freedesktop.portal.Session";
    const REQUEST: &CStr = c"org.freedesktop.portal.Request";
    fn err(s: &str) -> Error {
        Error::Backend(s.into())
    }
    fn string(s: &str) -> Result<CString> {
        CString::new(s).map_err(|_| err("invalid string"))
    }
    fn address() -> Result<CString> {
        if let Ok(a) = std::env::var("DBUS_SESSION_BUS_ADDRESS") {
            if !a.is_empty()
                && a.split(';')
                    .all(|s| s.starts_with("unix:") || s.starts_with("tcp:"))
            {
                return string(&a);
            }
        }
        if let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR") {
            let path = std::path::Path::new(&dir).join("bus");
            if path.is_absolute() && path.exists() {
                return string(&format!("unix:path={}", path.display()));
            }
        }
        Err(Error::Unsupported("no session bus".into()))
    }
    struct Object(&'static Gio, Ptr);
    impl Drop for Object {
        fn drop(&mut self) {
            if !self.1.is_null() {
                // SAFETY: owns one reference from a constructor or out parameter.
                unsafe { (self.0.g_object_unref)(self.1) }
            }
        }
    }
    struct Variant(&'static Gio, Ptr);
    impl Drop for Variant {
        fn drop(&mut self) {
            // SAFETY: each Variant owns one non-floating reference.
            unsafe { (self.0.g_variant_unref)(self.1) }
        }
    }
    impl Variant {
        fn child(&self, i: usize) -> Result<Self> {
            // SAFETY: all callers use tuples or arrays of checked type.
            unsafe {
                if i >= (self.0.g_variant_n_children)(self.1) {
                    return Err(err("missing variant child"));
                }
                Ok(Self(self.0, (self.0.g_variant_get_child_value)(self.1, i)))
            }
        }
        fn lookup(&self, key: &CStr, ty: &CStr) -> Option<Self> {
            // SAFETY: lookup is only used on a{sv}; the type is checked by GLib.
            let p = unsafe { (self.0.g_variant_lookup_value)(self.1, key.as_ptr(), ty.as_ptr()) };
            (!p.is_null()).then_some(p).map(|p| Self(self.0, p))
        }
        fn uint(&self) -> u32 {
            // SAFETY: used for u fields in typed replies.
            unsafe { (self.0.g_variant_get_uint32)(self.1) }
        }
        fn text(&self) -> &CStr {
            // SAFETY: string or object path belongs to self.
            unsafe { CStr::from_ptr((self.0.g_variant_get_string)(self.1, null_mut())) }
        }
    }
    struct Events {
        g: &'static Gio,
        sink: FrameSink,
        response: std::cell::RefCell<Option<Variant>>,
    }
    extern "C" fn signal(_: Ptr, _: Str, _: Str, _: Str, name: Str, args: Ptr, user: Ptr) {
        // SAFETY: the subscription holds an Rc on the worker's private context.
        let events = unsafe { &*user.cast::<Events>() };
        if catch_unwind(AssertUnwindSafe(|| {
            // SAFETY: GDBus supplies a valid signal name and borrowed parameters.
            unsafe {
                if CStr::from_ptr(name) == c"Closed" {
                    events
                        .sink
                        .fail(Error::TargetClosed("portal session".into()))
                } else if (events.g.g_variant_is_of_type)(args, c"(ua{sv})".as_ptr()) != 0 {
                    *events.response.borrow_mut() =
                        Some(Variant(events.g, (events.g.g_variant_ref)(args)));
                }
            }
        }))
        .is_err()
        {
            events.sink.fail(err("panic in callback"))
        }
    }
    extern "C" fn release(user: Ptr) {
        // SAFETY: balances the registration's Rc::into_raw on this context.
        let _ = catch_unwind(AssertUnwindSafe(|| unsafe {
            drop(std::rc::Rc::from_raw(user.cast::<Events>()))
        }));
    }
    struct Bus {
        g: &'static Gio,
        context: Ptr,
        conn: Ptr,
        session: Option<CString>,
        subscriptions: Vec<u32>,
        events: Option<std::rc::Rc<Events>>,
    }
    impl Drop for Bus {
        fn drop(&mut self) {
            if let Some(path) = self.session.take() {
                let _ = self.call(&path, SESSION, c"Close", "()", c"()", None);
            }
            // SAFETY: the worker owns the context and all subscriptions. The
            // destroy notify retains event data until pending dispatches finish.
            unsafe {
                for id in self.subscriptions.drain(..) {
                    (self.g.g_dbus_connection_signal_unsubscribe)(self.conn, id)
                }
                if !self.conn.is_null() {
                    (self.g.g_dbus_connection_close)(self.conn, null_mut(), null_mut(), null_mut());
                    (self.g.g_object_unref)(self.conn);
                }
                (self.g.g_main_context_iteration)(self.context, 0);
                (self.g.g_main_context_pop_thread_default)(self.context);
                (self.g.g_main_context_unref)(self.context);
            }
        }
    }
    impl Bus {
        fn open(address: &CStr, sink: Option<FrameSink>) -> Result<Self> {
            let g = Gio::load()?;
            // SAFETY: push/pop stay on this thread. The cancellation guard lives
            // through the synchronous call and is joined before unref.
            unsafe {
                let context = (g.g_main_context_new)();
                (g.g_main_context_push_thread_default)(context);
                let mut bus = Self {
                    g,
                    context,
                    conn: null_mut(),
                    session: None,
                    subscriptions: vec![],
                    events: sink.map(|sink| {
                        std::rc::Rc::new(Events {
                            g,
                            sink,
                            response: Default::default(),
                        })
                    }),
                };
                // AUTHENTICATION_CLIENT | MESSAGE_BUS_CONNECTION
                bus.conn = bus.cancellable(800, |cancel| {
                    (g.g_dbus_connection_new_for_address_sync)(
                        address.as_ptr(),
                        9,
                        null_mut(),
                        cancel,
                        null_mut(),
                    )
                })?;
                if bus.conn.is_null() {
                    return Err(err("session bus unavailable"));
                }
                (g.g_dbus_connection_set_exit_on_close)(bus.conn, 0);
                Ok(bus)
            }
        }
        fn cancellable(&self, timeout_ms: u32, call: impl FnOnce(Ptr) -> Ptr) -> Result<Ptr> {
            let g = self.g;
            let sink = self.events.as_ref().map(|events| &events.sink);
            // SAFETY: the scoped watchdog joins before the cancellable is released.
            let cancel = Object(g, unsafe { (g.g_cancellable_new)() });
            let token = cancel.1 as usize;
            thread::scope(|scope| {
                let (done, rx) = std::sync::mpsc::channel::<()>();
                thread::Builder::new()
                    .spawn_scoped(scope, move || {
                        for _ in 0..timeout_ms.div_ceil(20) {
                            if !matches!(
                                rx.recv_timeout(Duration::from_millis(20)),
                                Err(std::sync::mpsc::RecvTimeoutError::Timeout)
                            ) {
                                return;
                            }
                            if sink.is_some_and(FrameSink::is_stopped) {
                                break;
                            }
                        }
                        // SAFETY: GCancellable supports cancellation from another thread.
                        unsafe { (g.g_cancellable_cancel)(token as Ptr) };
                    })
                    .map_err(|_| err("bus watchdog failed"))?;
                let result = call(cancel.1);
                drop(done);
                Ok(result)
            })
        }
        fn call(
            &self,
            path: &CStr,
            interface: &CStr,
            method: &CStr,
            args: &str,
            ty: &CStr,
            fds: Option<&mut Ptr>,
        ) -> Result<Variant> {
            let args = string(args)?;
            // SAFETY: parameters are parsed from locally constructed tuples and
            // owned by this call. GIO checks the expected return type.
            unsafe {
                let params =
                    (self.g.g_variant_parse)(null(), args.as_ptr(), null(), null_mut(), null_mut());
                if params.is_null() {
                    return Err(err("invalid portal parameters"));
                }
                // g_variant_parse returns a full, non-floating reference.
                let params = Variant(self.g, params);
                let invoke = |timeout, cancel| {
                    (self.g.g_dbus_connection_call_with_unix_fd_list_sync)(
                        self.conn,
                        NAME.as_ptr(),
                        path.as_ptr(),
                        interface.as_ptr(),
                        method.as_ptr(),
                        params.1,
                        ty.as_ptr(),
                        u32::from(self.events.is_none()),
                        timeout,
                        null_mut(),
                        fds.map_or(null_mut(), |p| p),
                        cancel,
                        null_mut(),
                    )
                };
                let reply = if self.events.is_none() {
                    invoke(850, null_mut())
                } else if interface == SESSION {
                    // Best-effort Close must still run after the sink stops.
                    invoke(95, null_mut())
                } else {
                    const START_CALL_MS: u32 = 5_000;
                    self.cancellable(START_CALL_MS, |cancel| invoke(START_CALL_MS as i32, cancel))?
                };
                if reply.is_null() {
                    return Err(err(&format!("portal {} failed", method.to_string_lossy())));
                }
                Ok(Variant(self.g, reply))
            }
        }
        fn properties(&self) -> Result<Variant> {
            self.call(
                PATH,
                c"org.freedesktop.DBus.Properties",
                c"GetAll",
                "('org.freedesktop.portal.ScreenCast',)",
                c"(a{sv})",
                None,
            )?
            .child(0)
        }
        fn subscribe(&mut self, path: &CStr, interface: &CStr, member: &CStr) -> Result<()> {
            let events = self.events.as_ref().ok_or_else(|| err("missing sink"))?;
            // SAFETY: the private worker context serializes signal and release.
            let id = unsafe {
                (self.g.g_dbus_connection_signal_subscribe)(
                    self.conn,
                    NAME.as_ptr(),
                    interface.as_ptr(),
                    member.as_ptr(),
                    path.as_ptr(),
                    null(),
                    0,
                    signal,
                    std::rc::Rc::into_raw(events.clone()).cast_mut().cast(),
                    release,
                )
            };
            self.subscriptions.push(id);
            Ok(())
        }
        fn poll(&self) -> Result<()> {
            // SAFETY: nonblocking iteration on the owning thread.
            unsafe {
                (self.g.g_main_context_iteration)(self.context, 0);
                if (self.g.g_dbus_connection_is_closed)(self.conn) != 0 {
                    return Err(Error::TargetClosed("bus disconnected".into()));
                }
            }
            if self.events.as_ref().is_some_and(|e| e.sink.is_stopped()) {
                return Err(Error::TargetClosed("stopped".into()));
            }
            thread::sleep(Duration::from_millis(8));
            Ok(())
        }
        fn request(
            &mut self,
            sender: &str,
            token: &str,
            method: &CStr,
            args: String,
        ) -> Result<Variant> {
            let path = string(
                &portal_request_path(sender, token).ok_or_else(|| err("invalid request path"))?,
            )?;
            self.subscribe(&path, REQUEST, c"Response")?;
            if self.events.as_ref().is_some_and(|e| e.sink.is_stopped()) {
                return Err(Error::TargetClosed("stopped".into()));
            }
            let reply = self.call(PATH, CAST, method, &args, c"(o)", None)?;
            if reply.child(0)?.text() != path.as_c_str() {
                return Err(err("unexpected portal request path"));
            }
            let events = self.events.as_ref().ok_or_else(|| err("missing sink"))?;
            loop {
                self.poll()?;
                if let Some(response) = events.response.take() {
                    portal_response_result(response.child(0)?.uint())?;
                    return response.child(1);
                }
            }
        }
        fn remote(&mut self, sources: PortalSources, cursor: bool) -> Result<(OwnedFd, u32)> {
            // SAFETY: unique name belongs to the dedicated message bus connection.
            let name = unsafe { (self.g.g_dbus_connection_get_unique_name)(self.conn) };
            if name.is_null() {
                return Err(err("missing bus name"));
            }
            // SAFETY: name is non-null and the connection remains alive.
            let sender = unsafe { CStr::from_ptr(name) }
                .to_string_lossy()
                .into_owned();
            let path = portal_session_path(&sender, "flat")
                .ok_or_else(|| err("invalid portal session path"))?;
            let session = string(&path)?;
            let modes = self
                .properties()?
                .lookup(c"AvailableCursorModes", c"u")
                .map_or(1, |v| v.uint());
            self.subscribe(&session, SESSION, c"Closed")?;
            let created = self.request(
                &sender,
                "create",
                c"CreateSession",
                "({'handle_token': <'create'>, 'session_handle_token': <'flat'>},)".into(),
            )?;
            if created
                .lookup(c"session_handle", c"s")
                .is_none_or(|v| v.text() != session.as_c_str())
            {
                return Err(err("unexpected session path"));
            }
            self.session = Some(session);
            let types = portal_source_types(sources);
            let mode = portal_cursor_mode(cursor, modes);
            let options = format!("{{'handle_token': <'select'>, 'types': <uint32 {types}>, 'cursor_mode': <uint32 {mode}>}}");
            self.request(
                &sender,
                "select",
                c"SelectSources",
                format!("(objectpath '{path}', {options})"),
            )?;
            let start = self.request(
                &sender,
                "start",
                c"Start",
                format!("(objectpath '{path}', '', {{'handle_token': <'start'>}})"),
            )?;
            let streams = start
                .lookup(c"streams", c"a(ua{sv})")
                .ok_or_else(|| err("no streams"))?;
            // SAFETY: typed array from the portal.
            let n = unsafe { (self.g.g_variant_n_children)(streams.1) };
            let mut selected = None;
            for i in 0..n {
                let pair = streams.child(i)?;
                let stream = PortalStream {
                    node_id: pair.child(0)?.uint(),
                    source_type: pair
                        .child(1)?
                        .lookup(c"source_type", c"u")
                        .map(|v| v.uint()),
                    size: None,
                };
                if let Ok(s) = select_portal_stream(&[stream], sources) {
                    selected = Some(s.node_id);
                    break;
                }
            }
            let node = selected.ok_or_else(|| err("no matching stream"))?;
            let mut fds = Object(self.g, null_mut());
            let reply = self.call(
                PATH,
                CAST,
                c"OpenPipeWireRemote",
                &format!("(objectpath '{path}', @a{{sv}} {{}})"),
                c"(h)",
                Some(&mut fds.1),
            )?;
            if fds.1.is_null() {
                return Err(err("missing PipeWire fd"));
            }
            // SAFETY: reply is (h); get duplicates the fd for the caller.
            unsafe {
                let fd = (self.g.g_unix_fd_list_get)(
                    fds.1,
                    (self.g.g_variant_get_handle)(reply.child(0)?.1),
                    null_mut(),
                );
                if fd < 0 {
                    return Err(err("invalid PipeWire fd"));
                }
                Ok((OwnedFd::from_raw_fd(fd), node))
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
        pw_context_connect_fd: fn(Ptr, i32, Ptr, usize) -> Ptr;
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
        param: extern "C" fn(Ptr, u32, *const u32),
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
    // SPA_TYPE_Object, SPA_TYPE_OBJECT_Format, SPA_PARAM_EnumFormat.
    // Each SPA Id property is padded to an eight-byte boundary. Omit
    // modifier entirely; negotiate raw shared-memory video only.
    #[repr(C, align(8))]
    struct Format([u32; 22]);
    const VIDEO_FORMAT: u32 = 0x20001;
    const VIDEO_SIZE: u32 = 0x20003;
    fn offer(format: u32) -> Format {
        #[rustfmt::skip]
        let pod = [
            80, 15, 0x40003, 3, // size, Object, Format, EnumFormat
            1, 0, 4, 3, 2, 0,  // mediaType: video
            2, 0, 4, 3, 1, 0,  // mediaSubtype: raw
            VIDEO_FORMAT, 0, 4, 3, format, 0,
        ];
        Format(pod)
    }
    fn parse_format(words: &[u32]) -> Option<(Pixel, u32, u32)> {
        let [bytes, 15, 0x40003, 4, props @ ..] = words else {
            return None;
        };
        let mut fields = props;
        if usize::try_from(*bytes).ok()? != words.len().checked_sub(2)?.checked_mul(4)? {
            return None;
        }
        let (mut format, mut size) = (None, None);
        while let [key, _, len, ty, rest @ ..] = fields {
            let bytes = usize::try_from(*len).ok()?;
            match (*key, *ty, bytes, rest) {
                (VIDEO_FORMAT, 3, 4, [id, ..]) => format = spa_video_format(*id),
                (VIDEO_SIZE, 10, 8, [w, h, ..]) => size = Some((*w, *h)),
                _ => {}
            }
            fields = rest.get(bytes.div_ceil(8).checked_mul(2)?..)?;
        }
        if !fields.is_empty() {
            return None;
        }
        let (w, h) = size?;
        Some((format?, w, h))
    }
    #[test]
    fn negotiated_spa_format_requires_size_and_supported_id() {
        let mut words = offer(SPA_VIDEO_FORMAT_BGRX).0.to_vec();
        assert_eq!(parse_format(&words), None);
        words.extend([VIDEO_SIZE, 0, 8, 10, 1920, 1080]);
        words[0] = 104;
        words[3] = 4;
        assert_eq!(parse_format(&words), Some((Pixel::Bgrx8, 1920, 1080)));
        words[20] = SPA_VIDEO_FORMAT_I420;
        assert_eq!(parse_format(&words), None);
        words[20] = SPA_VIDEO_FORMAT_BGRA;
        words[24] = u32::MAX;
        assert_eq!(parse_format(&words), None);
    }

    struct Listener {
        pw: &'static Pw,
        sink: FrameSink,
        stream: Ptr,
        format: std::cell::Cell<Option<(Pixel, u32, u32)>>,
    }
    fn callback(user: Ptr, f: impl FnOnce(&Listener) -> Result<()>) {
        // SAFETY: no RT_PROCESS flag. All callbacks run serially on the
        // loop, which is joined before Listener goes out of scope.
        let listener = unsafe { &*user.cast::<Listener>() };
        match catch_unwind(AssertUnwindSafe(|| f(listener))) {
            Ok(Ok(())) => (),
            Ok(Err(e)) => listener.sink.fail(e),
            Err(_) => listener.sink.fail(err("panic in callback")),
        }
    }
    extern "C" fn state(user: Ptr, _: i32, new: i32, _: Str) {
        callback(user, |_| {
            if new < 0 {
                Err(Error::TargetClosed("PipeWire stream error".into()))
            } else {
                Ok(())
            }
        })
    }
    extern "C" fn param(user: Ptr, id: u32, pod: *const u32) {
        if id != 4 {
            return;
        }
        callback(user, |l| {
            l.format.set(None);
            if pod.is_null() {
                return Ok(());
            }
            // SAFETY: PipeWire provides a spa_pod with size bytes following its
            // eight-byte header for the duration of param_changed.
            let bytes = unsafe { *pod };
            if bytes > 65536 || bytes % 4 != 0 {
                return Err(err("invalid format pod"));
            }
            // SAFETY: header and body form one aligned POD validated above.
            let words = unsafe { std::slice::from_raw_parts(pod, 2 + bytes as usize / 4) };
            l.format.set(Some(
                parse_format(words).ok_or_else(|| err("invalid video format"))?,
            ));
            Ok(())
        })
    }
    extern "C" fn process(user: Ptr) {
        callback(user, |l| {
            // SAFETY: dequeue grants exclusive access until the guard requeues it.
            let buffer = unsafe { (l.pw.pw_stream_dequeue_buffer)(l.stream) };
            if buffer.is_null() {
                return Ok(());
            }
            struct Requeue<'a>(&'a Listener, *mut Buffer);
            impl Drop for Requeue<'_> {
                fn drop(&mut self) {
                    // SAFETY: this guard owns the sole dequeued buffer.
                    unsafe {
                        (self.0.pw.pw_stream_queue_buffer)(self.0.stream, self.1);
                    }
                }
            }
            let _guard = Requeue(l, buffer);
            let (fmt, w, h) = l.format.get().ok_or_else(|| err("missing format"))?;
            // SAFETY: these structures and the mapped region are owned by the
            // dequeued buffer. Check pointers, plane type and size before slicing.
            unsafe {
                let b = (*buffer)
                    .buffer
                    .as_ref()
                    .ok_or_else(|| err("empty buffer"))?;
                if b.count == 0 {
                    return Err(err("no video plane"));
                }
                let p = b.planes.as_ref().ok_or_else(|| err("missing plane"))?;
                if !matches!(p.kind, 1 | 2)
                    || p.data.is_null()
                    || p.max as usize > isize::MAX as usize
                {
                    return Err(err("unmapped or DMA-BUF plane"));
                }
                let chunk = p.chunk.as_ref().ok_or_else(|| err("missing chunk"))?;
                let mapped = std::slice::from_raw_parts(p.data, p.max as usize);
                let view =
                    pipewire_frame_view(fmt, w, h, chunk.offset, chunk.size, chunk.stride, mapped)?;
                let _ = l.sink.submit(&view);
            }
            Ok(())
        })
    }
    static EVENTS: StreamEvents = StreamEvents {
        version: 2,
        destroy: 0,
        state,
        control: 0,
        io: 0,
        param,
        add: 0,
        remove: 0,
        process,
        drained: 0,
        command: 0,
        trigger: 0,
    };
    struct Pipeline {
        pw: &'static Pw,
        event_loop: Ptr,
        context: Ptr,
        core: Ptr,
        stream: Ptr,
        running: bool,
    }
    impl Drop for Pipeline {
        fn drop(&mut self) {
            // SAFETY: stop joins callbacks before destruction. Destroying the
            // stream removes its listener; the core owns the transferred fd.
            unsafe {
                let p = self.pw;
                if self.running {
                    (p.pw_thread_loop_stop)(self.event_loop)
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
                (p.pw_thread_loop_destroy)(self.event_loop);
            }
        }
    }
    struct Portal;
    impl NativeBackend for Portal {
        fn start(
            &mut self,
            c: &NativeCaptureConfig,
            sink: FrameSink,
        ) -> Result<Box<dyn NativeSession>> {
            let NativeCaptureTarget::Portal { sources } = c.target else {
                return Err(Error::InvalidTarget(c.target.to_spec()));
            };
            if sink.is_stopped() {
                return Err(Error::TargetClosed("stopped".into()));
            }
            let address = address()?;
            let pw = Pw::load()?;
            let mut bus = Bus::open(&address, Some(sink.clone()))?;
            let (fd, node) = bus.remote(sources, c.cursor)?;
            // These locals outlive Pipeline, including on partial initialization.
            let mut listener = Listener {
                pw,
                sink,
                stream: null_mut(),
                format: Default::default(),
            };
            let mut hook = [0usize; 16]; // spa_hook: list, callbacks, removed, priv
                                         // SAFETY: create objects in dependency order before starting the
                                         // loop. The listener, event table and aligned hook stay put until join.
            unsafe {
                static INIT: Once = Once::new();
                INIT.call_once(|| (pw.pw_init)(null_mut(), null_mut()));
                let event_loop = (pw.pw_thread_loop_new)(c"flat-stream".as_ptr(), null_mut());
                if event_loop.is_null() {
                    return Err(err("PipeWire loop"));
                }
                let mut pipe = Pipeline {
                    pw,
                    event_loop,
                    context: null_mut(),
                    core: null_mut(),
                    stream: null_mut(),
                    running: false,
                };
                pipe.context =
                    (pw.pw_context_new)((pw.pw_thread_loop_get_loop)(event_loop), null_mut(), 0);
                if pipe.context.is_null() {
                    return Err(err("PipeWire context"));
                }
                pipe.core =
                    (pw.pw_context_connect_fd)(pipe.context, fd.into_raw_fd(), null_mut(), 0);
                if pipe.core.is_null() {
                    return Err(err("PipeWire remote"));
                }
                pipe.stream = (pw.pw_stream_new)(pipe.core, c"flat-stream".as_ptr(), null_mut());
                if pipe.stream.is_null() {
                    return Err(err("PipeWire stream"));
                }
                listener.stream = pipe.stream;
                (pw.pw_stream_add_listener)(
                    pipe.stream,
                    hook.as_mut_ptr().cast(),
                    &EVENTS,
                    std::ptr::addr_of_mut!(listener).cast(),
                );
                let offers = SPA_SUPPORTED_VIDEO_FORMATS.map(offer);
                let params = offers.each_ref().map(|o| o.0.as_ptr());
                if (pw.pw_stream_connect)(pipe.stream, 0, node, 1 | 4, params.as_ptr(), 5) < 0
                    || (pw.pw_thread_loop_start)(event_loop) < 0
                {
                    return Err(err("PipeWire connect"));
                }
                pipe.running = true;
                // Keep the private GMainContext on the native worker to receive Closed.
                loop {
                    bus.poll()?
                }
            }
        }
    }
    pub(crate) fn backend() -> Box<dyn NativeBackend> {
        Box::new(Portal)
    }
    pub(crate) fn probe() -> NativeProbe {
        let mut p = NativeProbe {
            backend: Some(NativeCaptureBackend::PipeWirePortal),
            permission: NativeCapturePermission::Prompt,
            ..Default::default()
        };
        let result = (|| {
            let address = address()?;
            Pw::load()?;
            Gio::load()?;
            p.api_present = true;
            let props = Bus::open(&address, None)?.properties()?;
            let version = props.lookup(c"version", c"u").map_or(0, |v| v.uint());
            let types = props
                .lookup(c"AvailableSourceTypes", c"u")
                .ok_or_else(|| err("missing portal source types"))?
                .uint();
            p.service_present = version > 0;
            p.screen = types & 1 != 0;
            p.window = types & 2 != 0;
            Ok::<_, Error>(())
        })();
        p.detail = result.err().map(|e| e.to_string());
        p
    }
}
