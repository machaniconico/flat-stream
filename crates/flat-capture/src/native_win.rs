use crate::{NativeCaptureError as Error, NativePixelFormat as Pixel, RawFrameView};
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WgcDisplay {
    pub handle: isize,
    pub primary: bool,
    pub left: i32,
    pub top: i32,
}

pub fn order_wgc_displays(mut displays: Vec<WgcDisplay>) -> Vec<WgcDisplay> {
    displays.sort_unstable_by_key(|d| (!d.primary, d.left, d.top, d.handle));
    displays.truncate(64);
    displays
}
pub fn wgc_frame_view(
    tw: u32,
    th: u32,
    cw: i32,
    ch: i32,
    pitch: u32,
    data: &[u8],
) -> Result<RawFrameView<'_>, Error> {
    let invalid = |_| Error::Backend("invalid WGC dimensions".into());
    crate::native::checked_view(
        Pixel::Bgra8,
        tw.min(u32::try_from(cw).map_err(invalid)?),
        th.min(u32::try_from(ch).map_err(invalid)?),
        usize::try_from(pitch).map_err(invalid)?,
        data,
    )
}

#[cfg(target_os = "windows")]
pub(crate) mod sys {
    use super::*;
    use crate::{
        FrameSink, NativeBackend, NativeCaptureBackend, NativeCaptureConfig,
        NativeCapturePermission, NativeCaptureTarget as Target, NativeProbe, NativeSession,
    };
    use std::{
        ffi::c_void,
        io,
        panic::{catch_unwind, AssertUnwindSafe},
        ptr::null_mut,
        sync::{Arc, OnceLock},
        time::Duration,
    };
    type P = *mut c_void;
    type Result<T> = std::result::Result<T, Error>;
    const LOAD_LIBRARY_SEARCH_SYSTEM32: u32 = 0x800;
    #[derive(Clone, Copy, PartialEq, Eq)]
    #[repr(C)]
    struct Guid(u32, u16, u16, [u8; 8]);
    const fn guid(n: u128) -> Guid {
        Guid(
            (n >> 96) as u32,
            (n >> 80) as u16,
            (n >> 64) as u16,
            (n as u64).to_be_bytes(),
        )
    }
    #[repr(C)]
    #[derive(Default, PartialEq, Clone, Copy)]
    struct Size(i32, i32);
    #[repr(C)]
    #[derive(Default)]
    struct Monitor {
        size: u32,
        rect: [i32; 4],
        work: [i32; 4],
        flags: u32,
    }
    #[repr(C)]
    #[derive(Default)]
    struct Texture {
        w: u32,
        h: u32,
        mips: u32,
        array: u32,
        format: u32,
        samples: u32,
        quality: u32,
        usage: u32,
        bind: u32,
        cpu: u32,
        misc: u32,
    }
    #[repr(C)]
    struct Mapped {
        data: P,
        pitch: u32,
        depth: u32,
    }
    impl Default for Mapped {
        fn default() -> Self {
            Self {
                data: null_mut(),
                pitch: 0,
                depth: 0,
            }
        }
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn LoadLibraryExW(name: *const u16, file: P, flags: u32) -> P;
    }
    #[link(name = "user32")]
    extern "system" {
        fn IsWindow(hwnd: isize) -> i32;
        fn EnumDisplayMonitors(
            dc: P,
            rect: P,
            callback: extern "system" fn(isize, P, P, isize) -> i32,
            data: isize,
        ) -> i32;
        fn GetMonitorInfoW(monitor: isize, info: *mut Monitor) -> i32;
    }
    #[link(name = "runtimeobject")]
    extern "system" {
        fn RoInitialize(kind: u32) -> i32;
        fn RoUninitialize();
        fn WindowsCreateString(src: *const u16, len: u32, out: *mut P) -> i32;
        fn WindowsDeleteString(s: P) -> i32;
        fn RoGetActivationFactory(name: P, iid: *const Guid, out: *mut P) -> i32;
    }
    #[link(name = "d3d11")]
    extern "system" {
        fn D3D11CreateDevice(
            adapter: P,
            driver: u32,
            software: P,
            flags: u32,
            levels: P,
            count: u32,
            version: u32,
            device: *mut P,
            feature: P,
            context: *mut P,
        ) -> i32;
        fn CreateDirect3D11DeviceFromDXGIDevice(dxgi: P, device: *mut P) -> i32;
    }
    fn check(hr: i32) -> Result<()> {
        if hr < 0 {
            Err(Error::Backend(format!("HRESULT {hr:#010x}")))
        } else {
            Ok(())
        }
    }
    struct Apartment;
    impl Apartment {
        fn new() -> Result<Self> {
            // SAFETY: private worker or probe thread, balanced by Drop.
            unsafe { check(RoInitialize(1))? }
            Ok(Self)
        }
    }
    impl Drop for Apartment {
        fn drop(&mut self) {
            // SAFETY: matches a successful MTA initialization on this thread.
            unsafe { RoUninitialize() }
        }
    }
    // Vtable indices and IIDs follow Windows SDK Graphics.Capture,
    // windows.graphics.capture.interop.h, dxgi.h and d3d11.h.
    struct Com(P);
    macro_rules! call {
        ($obj:expr, $slot:literal, ($($ty:ty),*) -> $out:ty $(, $arg:expr)*) => {{
            let this = $obj.0;
            let vtable = *(this as *const *const P);
            let method = std::mem::transmute::<P, unsafe extern "system" fn(P, $($ty),*) -> $out>(
                *vtable.add($slot)
            );
            method(this, $($arg),*)
        }}
    }
    impl Com {
        fn out(f: impl FnOnce(*mut P) -> i32) -> Result<Self> {
            let mut p = null_mut();
            check(f(&mut p))?;
            if p.is_null() {
                return Err(Error::Backend("null COM object".into()));
            }
            Ok(Self(p))
        }
        fn query(&self, id: u128) -> Result<Self> {
            // SAFETY: all COM interfaces start with IUnknown::QueryInterface.
            unsafe { Self::out(|out| call!(self, 0, (*const Guid, *mut P) -> i32, &guid(id), out)) }
        }
        fn close(&self) {
            if let Ok(c) = self.query(0x30d5a829_7fa4_4026_83bb_d75bae4ea99e) {
                // SAFETY: IClosable::Close follows IInspectable.
                unsafe {
                    call!(c, 6, () -> i32);
                }
            }
        }
    }
    impl Drop for Com {
        fn drop(&mut self) {
            // SAFETY: exactly one Release per owned reference.
            unsafe {
                call!(self, 2, () -> u32);
            }
        }
    }
    struct Closable(Com);
    impl Drop for Closable {
        fn drop(&mut self) {
            self.0.close()
        }
    }
    fn load_wgc_runtime() -> io::Result<()> {
        let name: Vec<_> = "GraphicsCapture.dll".encode_utf16().chain([0]).collect();
        // SAFETY: name is NUL-terminated and the loader searches System32.
        let module =
            unsafe { LoadLibraryExW(name.as_ptr(), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
        if module.is_null() {
            return Err(io::Error::last_os_error());
        }
        // Keep this loader reference until process exit so WGC's asynchronous
        // teardown can finish even after the last WinRT apartment exits.
        Ok(())
    }
    fn ensure_wgc_runtime(
        runtime: &OnceLock<Result<()>>,
        load: impl FnOnce() -> io::Result<()>,
    ) -> Result<()> {
        runtime
            .get_or_init(|| {
                load().map_err(|err| {
                    Error::Unsupported(format!("loading GraphicsCapture.dll: {err}"))
                })
            })
            .clone()
    }
    fn factory(class: &str, id: u128) -> Result<Com> {
        let name: Vec<_> = format!("Windows.Graphics.Capture.{class}")
            .encode_utf16()
            .collect();
        let mut s = null_mut();
        // SAFETY: WindowsCreateString copies these bounded class literals.
        unsafe {
            check(WindowsCreateString(
                name.as_ptr(),
                name.len() as u32,
                &mut s,
            ))?;
            let result = Com::out(|out| RoGetActivationFactory(s, &guid(id), out));
            WindowsDeleteString(s);
            result.map_err(|_| Error::Unsupported(class.into()))
        }
    }
    fn factories() -> Result<(Com, Com)> {
        static RUNTIME: OnceLock<Result<()>> = OnceLock::new();
        ensure_wgc_runtime(&RUNTIME, load_wgc_runtime)?;
        let session = factory(
            "GraphicsCaptureSession",
            0x2224a540_5974_49aa_b232_0882536f4cb5,
        )?;
        let mut supported = false;
        // SAFETY: IGraphicsCaptureSessionStatics::IsSupported.
        unsafe { check(call!(session, 6, (*mut bool) -> i32, &mut supported))? }
        if !supported {
            return Err(Error::Unsupported("WGC".into()));
        }
        Ok((
            factory(
                "GraphicsCaptureItem",
                0x3628e81b_3cac_4c60_b7f4_23ce0e0c3356,
            )?,
            factory(
                "Direct3D11CaptureFramePool",
                0x589b103f_6bbc_5df5_a991_02e28b3b66d5,
            )?,
        ))
    }
    pub(crate) fn probe() -> NativeProbe {
        let result = Apartment::new().and_then(|_apt| factories().map(drop));
        NativeProbe {
            backend: Some(NativeCaptureBackend::WindowsGraphicsCapture),
            api_present: result.is_ok(),
            service_present: result.is_ok(),
            screen: true,
            window: true,
            permission: NativeCapturePermission::Granted,
            detail: result.err().map(|e| e.to_string()),
        }
    }
    struct Enumeration<'a> {
        sink: &'a FrameSink,
        displays: Vec<WgcDisplay>,
    }
    extern "system" fn monitor(handle: isize, _: P, _: P, data: isize) -> i32 {
        // SAFETY: EnumDisplayMonitors calls synchronously with our stack data.
        let state = unsafe { &mut *(data as *mut Enumeration<'_>) };
        catch_unwind(AssertUnwindSafe(|| {
            let mut m = Monitor {
                size: std::mem::size_of::<Monitor>() as u32,
                ..Default::default()
            };
            // SAFETY: monitor handle from enumeration, writable MONITORINFO.
            if unsafe { GetMonitorInfoW(handle, &mut m) } != 0 {
                state.displays.push(WgcDisplay {
                    handle,
                    primary: m.flags & 1 != 0,
                    left: m.rect[0],
                    top: m.rect[1],
                });
            }
            1
        }))
        .unwrap_or_else(|_| {
            state.sink.fail(Error::Backend("panic in callback".into()));
            0
        })
    }
    fn item(api: &Com, target: &Target, sink: &FrameSink) -> Result<Com> {
        let id = guid(0x79c3f95b_31f7_4ec2_a464_632ef5d30760);
        let invalid = || Error::InvalidTarget(target.to_spec());
        // SAFETY: IGraphicsCaptureItemInterop slots 3/4 take validated handles,
        // the IGraphicsCaptureItem IID and an owned interface output.
        unsafe {
            if let Target::WgcWindow { hwnd } = *target {
                if hwnd > u64::from(u32::MAX) || IsWindow(hwnd as isize) == 0 {
                    return Err(invalid());
                }
                return Com::out(
                    |out| call!(api, 3, (isize, *const Guid, *mut P) -> i32, hwnd as isize, &id, out),
                );
            }
            let mut state = Enumeration {
                sink,
                displays: vec![],
            };
            if EnumDisplayMonitors(
                null_mut(),
                null_mut(),
                monitor,
                std::ptr::addr_of_mut!(state) as isize,
            ) == 0
            {
                return Err(Error::Backend("monitor enumeration failed".into()));
            }
            let displays = order_wgc_displays(state.displays);
            let d = match target {
                Target::PrimaryDisplay { .. } => displays.iter().find(|d| d.primary),
                Target::WgcDisplay { index } => displays.get(*index as usize),
                _ => None,
            }
            .ok_or_else(invalid)?;
            Com::out(|out| call!(api, 4, (isize, *const Guid, *mut P) -> i32, d.handle, &id, out))
        }
    }
    // Agile TypedEventHandler<GraphicsCaptureItem, IInspectable>. WinRT
    // owns an Arc count while registered and during any in-flight invocation.
    #[repr(C)]
    struct Delegate {
        vt: &'static Vtable,
        sink: FrameSink,
    }
    #[repr(C)]
    struct Vtable {
        query: extern "system" fn(*const Delegate, *const Guid, *mut P) -> i32,
        add: extern "system" fn(*const Delegate) -> u32,
        release: extern "system" fn(*const Delegate) -> u32,
        invoke: extern "system" fn(*const Delegate, P, P) -> i32,
    }
    extern "system" fn query(d: *const Delegate, id: *const Guid, out: *mut P) -> i32 {
        // SAFETY: WinRT passes a valid IID and writable interface slot.
        unsafe {
            *out = null_mut();
            if [
                guid(0x00000000_0000_0000_c000_000000000046),
                guid(0x94ea2b94_e9cc_49e0_c0ff_ee64ca8f5b90),
                guid(0xe9c610c0_a68c_5bd9_8021_8589346eeee2),
            ]
            .contains(&*id)
            {
                add(d);
                *out = d.cast_mut().cast();
                0
            } else {
                0x80004002u32 as i32
            }
        }
    }
    extern "system" fn add(d: *const Delegate) -> u32 {
        // SAFETY: caller holds a live COM reference backed by Arc.
        unsafe {
            Arc::increment_strong_count(d);
            let reference = std::mem::ManuallyDrop::new(Arc::from_raw(d));
            Arc::strong_count(&reference) as u32
        }
    }
    extern "system" fn release(d: *const Delegate) -> u32 {
        // SAFETY: balance one add; delegate contains no user destructors.
        let reference = unsafe { Arc::from_raw(d) };
        Arc::strong_count(&reference).saturating_sub(1) as u32
    }
    extern "system" fn invoke(d: *const Delegate, _: P, _: P) -> i32 {
        // SAFETY: the invoking thread holds a delegate reference.
        let sink = unsafe { &(*d).sink };
        if catch_unwind(AssertUnwindSafe(|| {
            sink.fail(Error::TargetClosed("WGC item".into()))
        }))
        .is_err()
        {
            sink.fail(Error::Backend("panic in callback".into()))
        }
        0
    }
    struct Closed<'a>(&'a Com, i64);
    impl Drop for Closed<'_> {
        fn drop(&mut self) {
            // SAFETY: remove the token before releasing the item.
            unsafe {
                call!(self.0, 9, (i64) -> i32, self.1);
            }
        }
    }
    struct Device {
        device: Com,
        context: Com,
        winrt: Com,
        staging: Option<(Size, Com)>,
    }
    impl Device {
        fn new() -> Result<Self> {
            let mut context = null_mut();
            // SAFETY: hardware D3D11 device with BGRA support. The outputs
            // each carry one reference; query the WinRT device's actual IID.
            unsafe {
                let device = Com::out(|out| {
                    D3D11CreateDevice(
                        null_mut(),
                        1,
                        null_mut(),
                        32,
                        null_mut(),
                        0,
                        7,
                        out,
                        null_mut(),
                        &mut context,
                    )
                })?;
                let context = Com(context);
                let dxgi = device.query(0x54ec77fa_1377_44e6_8c32_88fd5f44c84c)?;
                let winrt = Com::out(|out| CreateDirect3D11DeviceFromDXGIDevice(dxgi.0, out))?
                    .query(0xa37624ab_8d5f_4650_9d3e_9eae3d9bc670)?;
                Ok(Self {
                    device,
                    context,
                    winrt,
                    staging: None,
                })
            }
        }
        fn read(&mut self, frame: &Com, sink: &FrameSink) -> Result<Size> {
            // SAFETY: frame is IDirect3D11CaptureFrame. Query the surface for
            // IDirect3DDxgiInterfaceAccess before retrieving ID3D11Texture2D.
            unsafe {
                let mut size = Size::default();
                check(call!(frame, 8, (*mut Size) -> i32, &mut size))?;
                let surface = Com::out(|out| call!(frame, 6, (*mut P) -> i32, out))?;
                let access = surface.query(0xa9b3d012_3df2_4ee3_b8d1_8695f457d3c1)?;
                let texture = Com::out(
                    |out| call!(access, 3, (*const Guid, *mut P) -> i32, &guid(0x6f15aaf2_d208_4e89_9ab4_489535d34f9c), out),
                )?;
                let mut desc = Texture::default();
                call!(texture, 10, (*mut Texture) -> (), &mut desc);
                if desc.format != 87 || !flat_core::canvas_size_supported(desc.w, desc.h) {
                    return Err(Error::Backend("invalid WGC texture".into()));
                }
                let key = Size(desc.w as i32, desc.h as i32);
                if self.staging.as_ref().is_none_or(|(s, _)| *s != key) {
                    desc.usage = 3;
                    desc.cpu = 0x20000;
                    desc.bind = 0;
                    desc.misc = 0;
                    let stage = Com::out(
                        |out| call!(self.device, 5, (*const Texture, P, *mut P) -> i32, &desc, null_mut(), out),
                    )?;
                    self.staging = Some((key, stage));
                }
                let (_, stage) = self
                    .staging
                    .as_ref()
                    .ok_or_else(|| Error::Backend("missing staging texture".into()))?;
                call!(self.context, 47, (P, P) -> (), stage.0, texture.0);
                let mut map = Mapped::default();
                check(
                    call!(self.context, 14, (P, u32, u32, u32, *mut Mapped) -> i32, stage.0, 0, 1, 0, &mut map),
                )?;
                struct Unmap<'a>(&'a Com, P);
                impl Drop for Unmap<'_> {
                    fn drop(&mut self) {
                        // SAFETY: balances the successful Map on this context.
                        unsafe { call!(self.0, 15, (P, u32) -> (), self.1, 0) }
                    }
                }
                let _mapped = Unmap(&self.context, stage.0);
                let len = crate::validate_raw_layout(
                    desc.w,
                    desc.h,
                    map.pitch as usize,
                    isize::MAX as usize,
                )
                .map_err(|e| Error::Backend(e.to_string()))?;
                if map.data.is_null() {
                    return Err(Error::Backend("null WGC texture".into()));
                }
                let data = std::slice::from_raw_parts(map.data.cast(), len);
                let view = wgc_frame_view(desc.w, desc.h, size.0, size.1, map.pitch, data)?;
                let _ = sink.submit(&view);
                Ok(size)
            }
        }
    }
    struct Wgc;
    pub(crate) fn backend() -> Box<dyn NativeBackend> {
        Box::new(Wgc)
    }
    impl NativeBackend for Wgc {
        fn start(
            &mut self,
            config: &NativeCaptureConfig,
            sink: FrameSink,
        ) -> Result<Box<dyn NativeSession>> {
            if sink.is_stopped() {
                return Err(Error::TargetClosed("stopped".into()));
            }
            let _apt = Apartment::new()?;
            let (interop, statics) = factories()?;
            let item = item(&interop, &config.target, &sink)?;
            let mut device = Device::new()?;
            let mut size = Size::default();
            let mut token = 0;
            let delegate = Arc::new(Delegate {
                vt: &Vtable {
                    query,
                    add,
                    release,
                    invoke,
                },
                sink: sink.clone(),
            });
            // SAFETY: SDK WinRT interfaces are acquired above by IID. No COM
            // object leaves the MTA worker. Close each frame before Recreate.
            unsafe {
                check(call!(item, 7, (*mut Size) -> i32, &mut size))?;
                if !valid(size) {
                    return Err(Error::InvalidTarget(config.target.to_spec()));
                }
                check(
                    call!(item, 8, (P, *mut i64) -> i32, Arc::as_ptr(&delegate).cast_mut().cast(), &mut token),
                )?;
                let _closed = Closed(&item, token);
                // CreateFreeThreaded, B8G8R8A8_UNORM, double buffered.
                let pool = Closable(Com::out(
                    |out| call!(statics, 6, (P, i32, i32, Size, *mut P) -> i32, device.winrt.0, 87, 2, size, out),
                )?);
                let session = Closable(Com::out(
                    |out| call!(pool.0, 10, (P, *mut P) -> i32, item.0, out),
                )?);
                if let Ok(cursor) = session.0.query(0x2c39ae40_7d2e_5044_804e_8b6799d4cf9e) {
                    check(call!(cursor, 7, (bool) -> i32, config.cursor))?
                }
                check(call!(session.0, 6, () -> i32))?;
                while !sink.is_stopped() {
                    let mut p = null_mut();
                    check(call!(pool.0, 7, (*mut P) -> i32, &mut p))?;
                    if p.is_null() {
                        std::thread::sleep(Duration::from_millis(2));
                        continue;
                    }
                    let frame = Closable(Com(p));
                    let result = device.read(&frame.0, &sink);
                    drop(frame);
                    match result {
                        Ok(next) if next != size && valid(next) => {
                            check(
                                call!(pool.0, 6, (P, i32, i32, Size) -> i32, device.winrt.0, 87, 2, next),
                            )?;
                            size = next
                        }
                        Err(e) => sink.fail(e),
                        _ => (),
                    }
                }
            }
            Err(Error::TargetClosed("stopped".into()))
        }
    }
    fn valid(size: Size) -> bool {
        size.0 > 0 && size.1 > 0 && flat_core::canvas_size_supported(size.0 as u32, size.1 as u32)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn wgc_runtime_load_failure_preserves_win32_error() {
            const ERROR_MOD_NOT_FOUND: i32 = 126;
            let runtime = OnceLock::new();
            let result = ensure_wgc_runtime(&runtime, || {
                Err(io::Error::from_raw_os_error(ERROR_MOD_NOT_FOUND))
            });
            assert!(matches!(
                &result,
                Err(Error::Unsupported(detail))
                    if detail.contains("GraphicsCapture.dll") && detail.contains("126")
            ));
            assert_eq!(
                ensure_wgc_runtime(&runtime, || panic!("runtime load result must be cached")),
                result
            );
        }
    }
}
