use crate::{NativeCaptureError as Error, NativePixelFormat as Pixel, RawFrameView};
// SCStream.h SCFrameStatus: Complete = 0, Idle, Blank, Suspended, Started, Stopped.
// SCError.h SCStreamError: UserDeclined = -3801, MissingEntitlements = -3803,
// UserStopped = -3817, SystemStoppedStream = -3821.
pub const SCK_PIXEL_FORMAT_BGRA: u32 = 0x4247_5241; // 'BGRA'
pub const SCK_FRAME_STATUS_COMPLETE: i64 = 0;
pub const SCK_FRAME_STATUS_IDLE: i64 = 1;
pub const SCK_FRAME_STATUS_BLANK: i64 = 2;
pub const SCK_FRAME_STATUS_SUSPENDED: i64 = 3;
pub const SCK_FRAME_STATUS_STARTED: i64 = 4;
pub const SCK_FRAME_STATUS_STOPPED: i64 = 5;
pub const SCK_ERROR_USER_DECLINED: i64 = -3801;
pub const SCK_ERROR_MISSING_ENTITLEMENTS: i64 = -3803;
pub const SCK_ERROR_USER_STOPPED: i64 = -3817;
pub const SCK_ERROR_SYSTEM_STOPPED: i64 = -3821;

pub fn sck_supported(major: u32, minor: u32) -> bool {
    (major, minor) >= (12, 3)
}
pub fn sck_frame_has_image(status: i64) -> bool {
    status == SCK_FRAME_STATUS_COMPLETE
}
pub fn sck_pixel_format(code: u32) -> Option<Pixel> {
    (code == SCK_PIXEL_FORMAT_BGRA).then_some(Pixel::Bgra8)
}
pub fn sck_frame_view(
    code: u32,
    w: usize,
    h: usize,
    stride: usize,
    data: &[u8],
) -> Result<RawFrameView<'_>, Error> {
    let invalid = |_| Error::Backend("invalid SCK dimensions".into());
    crate::native::checked_view(
        sck_pixel_format(code).ok_or_else(|| Error::Backend("invalid SCK format".into()))?,
        u32::try_from(w).map_err(invalid)?,
        u32::try_from(h).map_err(invalid)?,
        stride,
        data,
    )
}
pub fn sck_error(code: i64, message: &str) -> Error {
    let text = format!("{message} ({code})");
    match code {
        SCK_ERROR_USER_DECLINED | SCK_ERROR_MISSING_ENTITLEMENTS => Error::PermissionDenied(text),
        SCK_ERROR_USER_STOPPED | SCK_ERROR_SYSTEM_STOPPED => Error::TargetClosed(text),
        _ => Error::Backend(text),
    }
}

#[cfg(target_os = "macos")]
pub(crate) mod sys {
    use super::*;
    use crate::{
        FrameSink, NativeBackend, NativeCaptureBackend, NativeCaptureConfig,
        NativeCapturePermission, NativeCaptureTarget as Target, NativeProbe, NativeSession,
        NATIVE_STOP_TIMEOUT,
    };
    use std::{
        collections::HashMap,
        ffi::{c_char, c_void, CStr},
        panic::{catch_unwind, AssertUnwindSafe},
        ptr::null_mut,
        sync::{mpsc, Arc, Mutex, OnceLock},
        time::{Duration, Instant},
    };
    type P = *mut c_void;
    type Str = *const c_char;
    type Result<T> = std::result::Result<T, Error>;
    #[repr(C)]
    struct Time {
        value: i64,
        scale: i32,
        flags: u32,
        epoch: i64,
    }
    #[link(name = "objc")]
    extern "C" {
        fn objc_getClass(name: Str) -> P;
        fn objc_getProtocol(name: Str) -> P;
        fn objc_allocateClassPair(base: P, name: Str, extra: usize) -> P;
        fn objc_registerClassPair(class: P);
        fn class_addProtocol(class: P, protocol: P) -> bool;
        fn class_addMethod(class: P, sel: P, imp: P, types: Str) -> bool;
        fn sel_registerName(name: Str) -> P;
        fn objc_msgSend();
        fn objc_retain(obj: P) -> P;
        fn objc_release(obj: P);
        fn objc_autoreleasePoolPush() -> P;
        fn objc_autoreleasePoolPop(pool: P);
        fn dlopen(path: Str, flags: i32) -> P;
        fn dlsym(handle: P, name: Str) -> P;
        static _NSConcreteStackBlock: u8;
        fn dispatch_queue_create(label: Str, attr: P) -> P;
        fn dispatch_release(queue: P);
    }
    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGMainDisplayID() -> u32;
        fn CGPreflightScreenCaptureAccess() -> bool;
        fn CGRequestScreenCaptureAccess() -> bool;
    }
    #[link(name = "CoreMedia", kind = "framework")]
    extern "C" {
        fn CMSampleBufferGetSampleAttachmentsArray(sample: P, create: u8) -> P;
        fn CMSampleBufferGetImageBuffer(sample: P) -> P;
    }
    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFArrayGetCount(array: P) -> isize;
        fn CFArrayGetValueAtIndex(array: P, index: isize) -> P;
        fn CFDictionaryGetValue(dict: P, key: P) -> P;
    }
    #[link(name = "CoreVideo", kind = "framework")]
    extern "C" {
        fn CVPixelBufferLockBaseAddress(buffer: P, flags: u64) -> i32;
        fn CVPixelBufferUnlockBaseAddress(buffer: P, flags: u64) -> i32;
        fn CVPixelBufferGetPixelFormatType(buffer: P) -> u32;
        fn CVPixelBufferGetWidth(buffer: P) -> usize;
        fn CVPixelBufferGetHeight(buffer: P) -> usize;
        fn CVPixelBufferGetBytesPerRow(buffer: P) -> usize;
        fn CVPixelBufferGetBaseAddress(buffer: P) -> P;
        fn CVPixelBufferGetDataSize(buffer: P) -> usize;
    }
    // Cast objc_msgSend to the exact nonvariadic signature at each call.
    // None of these selectors return a structure.
    macro_rules! msg {
        ($obj:expr, $sel:literal, ($($ty:ty),*) -> $ret:ty $(, $arg:expr)*) => {{
            let send = std::mem::transmute::<*const (), unsafe extern "C" fn(P, P, $($ty),*) -> $ret>(
                objc_msgSend as *const ()
            );
            send($obj, sel_registerName($sel.as_ptr()), $($arg),*)
        }}
    }
    fn failure(message: &str) -> Error {
        Error::Backend(message.into())
    }
    fn class(name: &CStr) -> Result<P> {
        // SAFETY: static NUL-terminated Objective-C class name.
        let ptr = unsafe { objc_getClass(name.as_ptr()) };
        if ptr.is_null() {
            Err(Error::Unsupported(name.to_string_lossy().into_owned()))
        } else {
            Ok(ptr)
        }
    }
    fn framework() -> Result<usize> {
        static STATUS: OnceLock<usize> = OnceLock::new();
        let version = flat_core::probe::probe("/usr/bin/sw_vers", &["-productVersion"], false)
            .unwrap_or_default();
        let mut parts = version
            .trim()
            .split('.')
            .map(|s| s.parse().unwrap_or_default());
        if !sck_supported(
            parts.next().unwrap_or_default(),
            parts.next().unwrap_or_default(),
        ) {
            return Err(Error::Unsupported("requires macOS 12.3".into()));
        }
        let key = *STATUS.get_or_init(|| {
            // SAFETY: load by absolute path and keep loaded for class and
            // attachment-key lifetimes. The exported variable is NSString *.
            unsafe {
                let h = dlopen(
                    c"/System/Library/Frameworks/ScreenCaptureKit.framework/ScreenCaptureKit"
                        .as_ptr(),
                    2,
                );
                if h.is_null() {
                    return 0;
                }
                let p = dlsym(h, c"SCStreamFrameInfoStatus".as_ptr());
                if p.is_null() {
                    0
                } else {
                    *p.cast::<usize>()
                }
            }
        });
        if key == 0 {
            return Err(Error::Unsupported("ScreenCaptureKit".into()));
        }
        for name in [
            c"SCShareableContent",
            c"SCStream",
            c"SCContentFilter",
            c"SCStreamConfiguration",
        ] {
            class(name)?;
        }
        Ok(key)
    }
    pub(crate) fn probe() -> NativeProbe {
        let result = framework();
        // SAFETY: preflight never requests permission.
        let granted = result.is_ok() && unsafe { CGPreflightScreenCaptureAccess() };
        NativeProbe {
            backend: Some(NativeCaptureBackend::ScreenCaptureKit),
            api_present: result.is_ok(),
            service_present: result.is_ok(),
            screen: true,
            window: true,
            permission: if granted {
                NativeCapturePermission::Granted
            } else {
                NativeCapturePermission::Prompt
            },
            detail: result.err().map(|e| e.to_string()),
        }
    }
    struct Pool(P);
    impl Drop for Pool {
        fn drop(&mut self) {
            // SAFETY: popped on the worker that created the pool.
            unsafe { objc_autoreleasePoolPop(self.0) }
        }
    }
    struct Owned(P);
    impl Drop for Owned {
        fn drop(&mut self) {
            // SAFETY: balances alloc/init, new, or objc_retain.
            unsafe { objc_release(self.0) }
        }
    }
    fn owned(p: P) -> Result<Owned> {
        if p.is_null() {
            Err(failure("nil SCK object"))
        } else {
            Ok(Owned(p))
        }
    }
    fn ns_error(e: P) -> Error {
        if e.is_null() {
            return failure("ScreenCaptureKit failed");
        }
        // SAFETY: borrowed NSError delivered by the framework.
        unsafe { sck_error(msg!(e, c"code", () -> i64), "ScreenCaptureKit") }
    }
    // Completion blocks copy a reference-counted sender. Even a late
    // completion after cancellation can safely release its retained result.
    struct Content(usize);
    impl Drop for Content {
        fn drop(&mut self) {
            // SAFETY: retained SCShareableContent is immutable across queues.
            unsafe { objc_release(self.0 as P) }
        }
    }
    type Reply = mpsc::Sender<Result<Content>>;
    #[repr(C)]
    struct Block {
        isa: P,
        flags: i32,
        reserved: i32,
        invoke: P,
        descriptor: &'static Descriptor,
        reply: *const Reply,
    }
    #[repr(C)]
    struct Descriptor {
        reserved: usize,
        size: usize,
        copy: extern "C" fn(*mut Block, *const Block),
        dispose: extern "C" fn(*const Block),
    }
    extern "C" fn copy(_: *mut Block, src: *const Block) {
        // SAFETY: Blocks ABI has already copied the raw field. Retain it.
        unsafe { Arc::increment_strong_count((*src).reply) }
    }
    extern "C" fn dispose(block: *const Block) {
        // SAFETY: the Blocks runtime calls dispose once per copy.
        let _ = catch_unwind(AssertUnwindSafe(|| unsafe {
            Arc::decrement_strong_count((*block).reply)
        }));
    }
    extern "C" fn completed(block: *const Block, content: P, error: P) {
        // SAFETY: the block retains its sender through invocation.
        let tx = unsafe { &*(*block).reply };
        let result = catch_unwind(AssertUnwindSafe(|| {
            if !error.is_null() {
                return Err(ns_error(error));
            }
            // SAFETY: retain the optional borrowed result across the queue hop.
            Ok(Content(unsafe { objc_retain(content) } as usize))
        }))
        .unwrap_or_else(|_| Err(failure("panic in callback")));
        let _ = tx.send(result);
    }
    extern "C" fn finished(block: *const Block, error: P) {
        completed(block, null_mut(), error)
    }
    fn completion(invoke: P, sink: Option<&FrameSink>, send: impl FnOnce(P)) -> Result<Content> {
        let (tx, rx) = mpsc::channel();
        let reply = Arc::new(tx);
        let mut block = Block {
            isa: std::ptr::addr_of!(_NSConcreteStackBlock).cast_mut().cast(),
            flags: 1 << 25,
            reserved: 0,
            invoke,
            descriptor: &Descriptor {
                reserved: 0,
                size: std::mem::size_of::<Block>(),
                copy,
                dispose,
            },
            reply: Arc::as_ptr(&reply),
        };
        let start = Instant::now();
        send(std::ptr::addr_of_mut!(block).cast());
        loop {
            if let Some(s) = sink {
                if s.is_stopped() {
                    return Err(Error::TargetClosed("stopped".into()));
                }
            } else if start.elapsed() >= NATIVE_STOP_TIMEOUT {
                return Err(Error::Timeout(2000));
            }
            match rx.recv_timeout(Duration::from_millis(10)) {
                Ok(result) => return result,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(failure("completion disconnected"))
                }
                _ => (),
            }
        }
    }
    fn filter(target: &Target, sink: &FrameSink) -> Result<Owned> {
        let api = class(c"SCShareableContent")?;
        // SAFETY: completion block takes SCShareableContent and NSError.
        // Collection elements are borrowed while content is retained.
        unsafe {
            let content = completion(
                completed as *const () as P,
                Some(sink),
                |b| msg!(api, c"getShareableContentWithCompletionHandler:", (P) -> (), b),
            )?;
            let invalid = || Error::InvalidTarget(target.to_spec());
            if content.0 == 0 {
                return Err(invalid());
            }
            let (is_window, wanted) = match *target {
                Target::PrimaryDisplay { .. } => (false, CGMainDisplayID()),
                Target::SckDisplay { display_id } => (false, display_id),
                Target::SckWindow { window_id } => (true, window_id),
                _ => return Err(invalid()),
            };
            let items = if is_window {
                msg!(content.0 as P, c"windows", () -> P)
            } else {
                msg!(content.0 as P, c"displays", () -> P)
            };
            for i in 0..msg!(items, c"count", () -> usize) {
                let item = msg!(items, c"objectAtIndex:", (usize) -> P, i);
                let id = if is_window {
                    msg!(item, c"windowID", () -> u32)
                } else {
                    msg!(item, c"displayID", () -> u32)
                };
                if id != wanted {
                    continue;
                }
                let filter = msg!(class(c"SCContentFilter")?, c"alloc", () -> P);
                return if is_window {
                    owned(msg!(filter, c"initWithDesktopIndependentWindow:", (P) -> P, item))
                } else {
                    let empty = msg!(class(c"NSArray")?, c"array", () -> P);
                    owned(
                        msg!(filter, c"initWithDisplay:excludingWindows:", (P, P) -> P, item, empty),
                    )
                };
            }
            Err(invalid())
        }
    }
    struct Output {
        key: usize,
        sink: FrameSink,
    }
    impl Output {
        fn frame(&self, sample: P) -> Result<()> {
            if sample.is_null() {
                return Err(failure("missing sample"));
            }
            // SAFETY: sample and attachments stay borrowed for this callback.
            // Only lock complete BGRA image buffers, with kCVPixelBufferLock_ReadOnly.
            unsafe {
                let attachments = CMSampleBufferGetSampleAttachmentsArray(sample, 0);
                if attachments.is_null() || CFArrayGetCount(attachments) == 0 {
                    return Ok(());
                }
                let status =
                    CFDictionaryGetValue(CFArrayGetValueAtIndex(attachments, 0), self.key as P);
                if status.is_null()
                    || !sck_frame_has_image(msg!(status, c"integerValue", () -> i64))
                {
                    return Ok(());
                }
                let buf = CMSampleBufferGetImageBuffer(sample);
                if buf.is_null() {
                    return Err(failure("missing image"));
                }
                let code = CVPixelBufferGetPixelFormatType(buf);
                if sck_pixel_format(code).is_none() || CVPixelBufferLockBaseAddress(buf, 1) != 0 {
                    return Err(failure("invalid pixel buffer"));
                }
                struct Unlock(P);
                impl Drop for Unlock {
                    fn drop(&mut self) {
                        // SAFETY: matches successful read lock, including on unwind.
                        unsafe {
                            CVPixelBufferUnlockBaseAddress(self.0, 1);
                        }
                    }
                }
                let _guard = Unlock(buf);
                let ptr = CVPixelBufferGetBaseAddress(buf);
                let len = CVPixelBufferGetDataSize(buf);
                if ptr.is_null() || len > isize::MAX as usize {
                    return Err(failure("invalid pixel data"));
                }
                let data = std::slice::from_raw_parts(ptr.cast(), len);
                let v = sck_frame_view(
                    code,
                    CVPixelBufferGetWidth(buf),
                    CVPixelBufferGetHeight(buf),
                    CVPixelBufferGetBytesPerRow(buf),
                    data,
                )?;
                let _ = self.sink.submit(&v);
            }
            Ok(())
        }
    }
    type Entry = Arc<Mutex<Option<Output>>>;
    fn registry() -> &'static Mutex<HashMap<usize, Entry>> {
        static OUTPUTS: OnceLock<Mutex<HashMap<usize, Entry>>> = OnceLock::new();
        OUTPUTS.get_or_init(Default::default)
    }
    fn callback(obj: P, f: impl FnOnce(&Output) -> Result<()>) {
        let entry = registry()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&(obj as usize))
            .cloned();
        if let Some(entry) = entry {
            let guard = entry.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(output) = guard.as_ref() {
                if let Err(error) = catch_unwind(AssertUnwindSafe(|| f(output)))
                    .unwrap_or_else(|_| Err(failure("panic in callback")))
                {
                    output.sink.fail(error)
                }
            }
        }
    }
    extern "C" fn sample(obj: P, _: P, _: P, buf: P, kind: isize) {
        if kind == 0 {
            callback(obj, |o| o.frame(buf))
        }
    }
    extern "C" fn stopped(obj: P, _: P, _: P, error: P) {
        callback(obj, |_| Err(ns_error(error)))
    }
    fn output_class() -> Result<P> {
        static CLASS: OnceLock<usize> = OnceLock::new();
        let ptr = *CLASS.get_or_init(|| {
            // SAFETY: register exactly once with the SCStreamOutput and
            // SCStreamDelegate method encodings. Function addresses are static.
            unsafe {
                let cls = objc_allocateClassPair(
                    objc_getClass(c"NSObject".as_ptr()),
                    c"FlatStreamCaptureOutput".as_ptr(),
                    0,
                );
                if cls.is_null() {
                    return 0;
                }
                for name in [c"SCStreamOutput", c"SCStreamDelegate"] {
                    let protocol = objc_getProtocol(name.as_ptr());
                    if protocol.is_null() || !class_addProtocol(cls, protocol) {
                        return 0;
                    }
                }
                if !class_addMethod(
                    cls,
                    sel_registerName(c"stream:didOutputSampleBuffer:ofType:".as_ptr()),
                    sample as *const () as P,
                    c"v@:@^{opaqueCMSampleBuffer=}q".as_ptr(),
                ) || !class_addMethod(
                    cls,
                    sel_registerName(c"stream:didStopWithError:".as_ptr()),
                    stopped as *const () as P,
                    c"v@:@@".as_ptr(),
                ) {
                    return 0;
                }
                objc_registerClassPair(cls);
                cls as usize
            }
        }) as P;
        if ptr.is_null() {
            Err(failure("SCK output class"))
        } else {
            Ok(ptr)
        }
    }
    struct Stream {
        stream: Owned,
        output: Owned,
        queue: P,
    }
    impl Drop for Stream {
        fn drop(&mut self) {
            // Drain an in-flight submit and prevent late callbacks reaching the sink.
            let entry = registry()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&(self.output.0 as usize));
            if let Some(e) = entry {
                e.lock().unwrap_or_else(|e| e.into_inner()).take();
            }
            // SAFETY: keep stream, receiver and serial queue alive through removal.
            unsafe {
                let _ = completion(
                    finished as *const () as P,
                    None,
                    |b| msg!(self.stream.0, c"stopCaptureWithCompletionHandler:", (P) -> (), b),
                );
                let _ = msg!(self.stream.0, c"removeStreamOutput:type:error:", (P, isize, P) -> bool, self.output.0, 0, null_mut());
                dispatch_release(self.queue);
            }
        }
    }
    struct Sck;
    pub(crate) fn backend() -> Box<dyn NativeBackend> {
        Box::new(Sck)
    }
    impl NativeBackend for Sck {
        fn start(
            &mut self,
            c: &NativeCaptureConfig,
            sink: FrameSink,
        ) -> Result<Box<dyn NativeSession>> {
            let key = framework()?;
            if sink.is_stopped() {
                return Err(Error::TargetClosed("stopped".into()));
            }
            // SAFETY: only explicit starts request permission. All receivers are
            // retained locally and selectors match the 12.3 SCStream API.
            unsafe {
                let _pool = Pool(objc_autoreleasePoolPush());
                if !CGPreflightScreenCaptureAccess() && !CGRequestScreenCaptureAccess() {
                    return Err(Error::PermissionDenied("screen recording".into()));
                }
                let filter = filter(&c.target, &sink)?;
                let cfg = owned(msg!(class(c"SCStreamConfiguration")?, c"new", () -> P))?;
                msg!(cfg.0, c"setWidth:", (usize) -> (), c.width as usize);
                msg!(cfg.0, c"setHeight:", (usize) -> (), c.height as usize);
                msg!(cfg.0, c"setPixelFormat:", (u32) -> (), SCK_PIXEL_FORMAT_BGRA);
                msg!(cfg.0, c"setShowsCursor:", (bool) -> (), c.cursor);
                let interval = Time {
                    value: 1,
                    scale: c.fps as i32,
                    flags: 1,
                    epoch: 0,
                };
                msg!(cfg.0, c"setMinimumFrameInterval:", (Time) -> (), interval);
                let output = owned(msg!(output_class()?, c"new", () -> P))?;
                let alloc = msg!(class(c"SCStream")?, c"alloc", () -> P);
                let stream = owned(
                    msg!(alloc, c"initWithFilter:configuration:delegate:", (P, P, P) -> P, filter.0, cfg.0, output.0),
                )?;
                let queue = dispatch_queue_create(c"flat.capture.frames".as_ptr(), null_mut());
                if queue.is_null() {
                    return Err(failure("SCK queue"));
                }
                let active = Stream {
                    stream,
                    output,
                    queue,
                };
                let obj = active.output.0;
                let stream = active.stream.0;
                registry().lock().unwrap_or_else(|e| e.into_inner()).insert(
                    obj as usize,
                    Arc::new(Mutex::new(Some(Output {
                        key,
                        sink: sink.clone(),
                    }))),
                );
                let mut error = null_mut();
                let added = msg!(stream, c"addStreamOutput:type:sampleHandlerQueue:error:", (P, isize, P, *mut P) -> i8, obj, 0, queue, &mut error)
                    != 0;
                if !added {
                    return Err(ns_error(error));
                }
                completion(
                    finished as *const () as P,
                    Some(&sink),
                    |b| msg!(stream, c"startCaptureWithCompletionHandler:", (P) -> (), b),
                )?;
                while !sink.is_stopped() {
                    std::thread::sleep(Duration::from_millis(10))
                }
                drop(active);
            }
            Err(Error::TargetClosed("stopped".into()))
        }
    }
}
