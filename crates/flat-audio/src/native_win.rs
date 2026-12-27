#![cfg(target_os = "windows")]
//! WASAPI render and process loopback. All owned COM interfaces stay in
//! the capture worker's MTA. The agile completion handler only signals it.
use crate::{
    AudioSink, NativeAudioBackend, NativeAudioBackendImpl, NativeAudioConfig,
    NativeAudioError as Error, NativeAudioProbe, NativeAudioSession, NativeAudioTarget as Target,
    NativeSampleFormat, RawAudioView,
};
use std::{
    ffi::{c_char, c_void},
    ptr::{null, null_mut},
    sync::{
        atomic::{AtomicU32, Ordering},
        mpsc, OnceLock,
    },
    thread,
    time::{Duration, Instant},
};
type P = *mut c_void;
type Result<T> = std::result::Result<T, Error>;
#[link(name = "ole32")]
extern "system" {
    fn CoInitializeEx(reserved: P, mode: u32) -> i32;
    fn CoUninitialize();
    fn CoCreateInstance(
        class: *const Guid,
        outer: P,
        context: u32,
        iid: *const Guid,
        out: *mut P,
    ) -> i32;
}
#[link(name = "kernel32")]
extern "system" {
    fn LoadLibraryExW(name: *const u16, file: P, flags: u32) -> P;
    fn GetProcAddress(module: P, name: *const c_char) -> P;
    fn GetModuleHandleW(name: *const u16) -> P;
    fn CreateEventW(attributes: P, manual: i32, initial: i32, name: *const u16) -> P;
    fn WaitForSingleObject(event: P, ms: u32) -> u32;
    fn CloseHandle(handle: P) -> i32;
}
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
const AUDCLNT_E_DEVICE_INVALIDATED: i32 = 0x88890004_u32 as i32;
const AUDCLNT_E_SERVICE_NOT_RUNNING: i32 = 0x88890010_u32 as i32;
const AUDCLNT_E_RESOURCES_INVALIDATED: i32 = 0x88890026_u32 as i32;
const AUDCLNT_E_ENDPOINT_CREATE_FAILED: i32 = 0x8889000F_u32 as i32;
const E_NOTFOUND: i32 = 0x80070490_u32 as i32;
const STABLE_SESSION_RESET: Duration = Duration::from_secs(2);

fn should_reset_retries(received_packet: bool, elapsed: Duration) -> bool {
    received_packet || elapsed >= STABLE_SESSION_RESET
}

fn reconnect_backoff(retries: u32) -> Duration {
    Duration::from_millis((100_u64 << retries.min(4)).min(1000))
}

fn is_recoverable_wasapi_hr(hr: i32) -> bool {
    matches!(
        hr,
        AUDCLNT_E_DEVICE_INVALIDATED
            | AUDCLNT_E_SERVICE_NOT_RUNNING
            | AUDCLNT_E_RESOURCES_INVALIDATED
            | AUDCLNT_E_ENDPOINT_CREATE_FAILED
    )
}

enum WasapiError {
    HResult(i32),
    NoDefaultEndpoint,
    Backend(String),
    Native(Error),
}

impl From<WasapiError> for Error {
    fn from(error: WasapiError) -> Self {
        Self::Backend(match error {
            WasapiError::HResult(hr) => format!("HRESULT {hr:#010x}"),
            WasapiError::NoDefaultEndpoint => {
                format!("no default render endpoint (HRESULT {E_NOTFOUND:#010x})")
            }
            WasapiError::Backend(message) => message,
            WasapiError::Native(error) => return error,
        })
    }
}

impl WasapiError {
    fn is_recoverable(&self) -> bool {
        match *self {
            Self::HResult(hr) => is_recoverable_wasapi_hr(hr),
            Self::NoDefaultEndpoint => true,
            _ => false,
        }
    }
}

type WasapiResult<T> = std::result::Result<T, WasapiError>;

fn check(hr: i32) -> WasapiResult<()> {
    if hr < 0 {
        Err(WasapiError::HResult(hr))
    } else {
        Ok(())
    }
}
struct Apartment;
impl Apartment {
    fn new() -> WasapiResult<Self> {
        // SAFETY: private worker or probe thread, balanced by Drop.
        unsafe { check(CoInitializeEx(null_mut(), 0))? }
        Ok(Self)
    }
}
impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: matches a successful MTA initialization on this thread.
        unsafe { CoUninitialize() }
    }
}
// Vtable indices and IIDs follow Windows SDK audioclient.h,
// mmdeviceapi.h and IUnknown.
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
    fn out(f: impl FnOnce(*mut P) -> i32) -> WasapiResult<Self> {
        let mut p = null_mut();
        check(f(&mut p))?;
        if p.is_null() {
            return Err(WasapiError::Backend("null COM object".into()));
        }
        Ok(Self(p))
    }
    fn query(&self, id: u128) -> WasapiResult<Self> {
        // SAFETY: all COM interfaces start with IUnknown::QueryInterface.
        unsafe { Self::out(|out| call!(self, 0, (*const Guid, *mut P) -> i32, &guid(id), out)) }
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
const CLIENT: u128 = 0x1cb9ad4c_dbfa_4c32_b178_c2f568a703b2;
const CAPTURE: u128 = 0xc8adbd64_e71e_48a0_a4de_185c395cd317;
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}
fn endpoint() -> WasapiResult<Com> {
    // SAFETY: IMMDeviceEnumerator::GetDefaultAudioEndpoint(eRender,eConsole).
    unsafe {
        let enumerator = Com::out(|out| {
            CoCreateInstance(
                &guid(0xbcde0395_e52f_467c_8e3d_c4579291692e),
                null_mut(),
                23,
                &guid(0xa95664d2_9614_4f35_a746_de8db63617e6),
                out,
            )
        })?;
        match Com::out(|out| call!(enumerator,4,(u32,u32,*mut P)->i32,0,0,out)) {
            // The last render device can be absent until it is plugged back in.
            Err(WasapiError::HResult(E_NOTFOUND)) => Err(WasapiError::NoDefaultEndpoint),
            result => result,
        }
    }
}

// PROPVARIANT VT_BLOB, followed by AUDIOCLIENT_ACTIVATION_PARAMS in
// caller-owned storage. The blob is borrowed only during activation.
#[repr(C)]
struct Variant {
    vt: u16,
    reserved: [u16; 3],
    length: u32,
    data: *const [u32; 3],
}
type Activate =
    unsafe extern "system" fn(*const u16, *const Guid, *const Variant, P, *mut P) -> i32;
fn activation_api() -> Option<Activate> {
    static API: OnceLock<Option<Activate>> = OnceLock::new();
    // SAFETY: load only from System32 and keep the module resident.
    *API.get_or_init(|| unsafe {
        let lib = LoadLibraryExW(wide("mmdevapi.dll").as_ptr(), null_mut(), 0x800);
        if lib.is_null() {
            return None;
        }
        let addr = GetProcAddress(lib, c"ActivateAudioInterfaceAsync".as_ptr());
        if addr.is_null() {
            None
        } else {
            Some(std::mem::transmute::<P, Activate>(addr))
        }
    })
}
fn supports_process() -> bool {
    // RtlGetVersion avoids manifest-dependent GetVersionEx results.
    // AUDIOCLIENT_ACTIVATION_PARAMS requires build 20348.
    unsafe {
        let lib = GetModuleHandleW(wide("ntdll.dll").as_ptr());
        if lib.is_null() {
            return false;
        }
        let addr = GetProcAddress(lib, c"RtlGetVersion".as_ptr());
        if addr.is_null() {
            return false;
        }
        let version = std::mem::transmute::<P, unsafe extern "system" fn(*mut u32) -> i32>(addr);
        let mut info = [0u32; 69]; // RTL_OSVERSIONINFOW
        info[0] = 276;
        version(info.as_mut_ptr()) == 0 && info[3] >= 20348 && activation_api().is_some()
    }
}
#[repr(C)]
struct CompletionTable {
    query: unsafe extern "system" fn(P, *const Guid, *mut P) -> i32,
    retain: unsafe extern "system" fn(P) -> u32,
    release: unsafe extern "system" fn(P) -> u32,
    complete: unsafe extern "system" fn(P, P) -> i32,
}
#[repr(C)]
struct Completion {
    table: &'static CompletionTable,
    refs: AtomicU32,
    tx: mpsc::Sender<()>,
}
static TABLE: CompletionTable = CompletionTable {
    query,
    retain,
    release,
    complete,
};
// SAFETY: COM holds a reference during each invocation. The last Release
// reclaims the box, even if activation finishes after a timeout.
unsafe extern "system" fn query(this: P, iid: *const Guid, out: *mut P) -> i32 {
    if out.is_null() || iid.is_null() {
        return 0x80004003u32 as i32;
    }
    *out = null_mut();
    if [
        guid(0x00000000_0000_0000_c000_000000000046), // IUnknown
        guid(0x94ea2b94_e9cc_49e0_c0ff_ee64ca8f5b90), // IAgileObject
        guid(0x41d949ab_9862_444a_80f6_c261334da5eb),
    ]
    .contains(&*iid)
    {
        retain(this);
        *out = this;
        0
    } else {
        0x80004002u32 as i32
    }
}
unsafe extern "system" fn retain(this: P) -> u32 {
    (*this.cast::<Completion>())
        .refs
        .fetch_add(1, Ordering::Relaxed)
        + 1
}
unsafe extern "system" fn release(this: P) -> u32 {
    let count = (*this.cast::<Completion>())
        .refs
        .fetch_sub(1, Ordering::AcqRel)
        - 1;
    if count == 0 {
        drop(Box::from_raw(this.cast::<Completion>()))
    }
    count
}
unsafe extern "system" fn complete(this: P, _: P) -> i32 {
    let _ = (*this.cast::<Completion>()).tx.send(());
    0
}
fn process_client(
    pid: u32,
    exclude: bool,
    sink: &AudioSink,
    timeout: Duration,
) -> WasapiResult<Com> {
    let activate = activation_api().ok_or_else(|| {
        WasapiError::Native(Error::Unsupported(
            "ActivateAudioInterfaceAsync unavailable".into(),
        ))
    })?;
    let params = [1, pid, u32::from(exclude)];
    let variant = Variant {
        vt: 65,
        reserved: [0; 3],
        length: 12,
        data: &params,
    };
    let (tx, rx) = mpsc::channel();
    let completion = Com(Box::into_raw(Box::new(Completion {
        table: &TABLE,
        refs: AtomicU32::new(1),
        tx,
    }))
    .cast());
    let path = wide(r"VAD\Process_Loopback");
    // SAFETY: activate returns an owned IActivateAudioInterfaceAsyncOperation.
    // Wait for ActivateCompleted before calling GetActivateResult.
    unsafe {
        let op =
            Com::out(|out| activate(path.as_ptr(), &guid(CLIENT), &variant, completion.0, out))?;
        let started = Instant::now();
        loop {
            if sink.is_stopped() {
                return Err(WasapiError::Native(Error::Stopped));
            }
            let remaining = timeout.saturating_sub(started.elapsed());
            match rx.recv_timeout(remaining.min(Duration::from_millis(25))) {
                Ok(()) => break,
                Err(mpsc::RecvTimeoutError::Timeout) if !remaining.is_zero() => continue,
                Err(e) => {
                    return Err(WasapiError::Backend(format!(
                        "process loopback activation: {e}"
                    )))
                }
            }
        }
        let mut status = 0;
        let mut result = null_mut();
        check(call!(op,3,(*mut i32,*mut P)->i32,&mut status,&mut result))?;
        check(status)?;
        if result.is_null() {
            return Err(WasapiError::Backend("empty activation result".into()));
        }
        Com(result).query(CLIENT)
    }
}
#[repr(C, packed(2))]
struct WaveFormat {
    tag: u16,
    channels: u16,
    rate: u32,
    bytes_per_second: u32,
    align: u16,
    bits: u16,
    extra: u16,
}
struct Event(P);
impl Drop for Event {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}
fn run(
    target: Target,
    sink: &AudioSink,
    ready: &mut Option<&mpsc::Sender<Result<()>>>,
    start_timeout: Duration,
) -> Result<()> {
    const MAX_RETRIES: u32 = 15;
    const STOP_POLL: Duration = Duration::from_millis(25);

    let mut retries = 0;
    while !sink.is_stopped() {
        let result = run_session(&target, sink, ready, &mut retries, start_timeout);
        if sink.is_stopped() {
            break;
        }
        let Err(error) = result else { return Ok(()) };
        if ready.is_some() || !error.is_recoverable() {
            return Err(error.into());
        }
        if retries == MAX_RETRIES {
            return Err(Error::Backend(format!(
                "WASAPI reconnect exhausted after {MAX_RETRIES} attempts: {}",
                Error::from(error)
            )));
        }

        let backoff = reconnect_backoff(retries);
        retries += 1;
        let wait = Instant::now();
        while !sink.is_stopped() {
            let remaining = backoff.saturating_sub(wait.elapsed());
            if remaining.is_zero() {
                break;
            }
            thread::sleep(remaining.min(STOP_POLL));
        }
    }
    if ready.is_some() {
        Err(Error::Stopped)
    } else {
        Ok(())
    }
}

fn run_session(
    target: &Target,
    sink: &AudioSink,
    ready: &mut Option<&mpsc::Sender<Result<()>>>,
    retries: &mut u32,
    start_timeout: Duration,
) -> WasapiResult<()> {
    let _apartment = Apartment::new()?;
    // SAFETY: event outlives the initialized IAudioClient, and the capture
    // client is released before the MTA is uninitialized.
    unsafe {
        let event = Event(CreateEventW(null_mut(), 0, 0, null()));
        if event.0.is_null() {
            return Err(WasapiError::Backend("CreateEventW".into()));
        }
        let client = match target {
            Target::WasapiProcess { pid } => process_client(*pid, false, sink, start_timeout)?,
            Target::WasapiExcludeProcess { pid } => {
                process_client(*pid, true, sink, start_timeout)?
            }
            Target::WasapiDefault => {
                let device = endpoint()?;
                Com::out(
                    |out| call!(device,3,(*const Guid,u32,P,*mut P)->i32,&guid(CLIENT),23,null_mut(),out),
                )?
            }
            _ => {
                return Err(WasapiError::Native(Error::Unsupported(format!(
                    "unsupported target: {}",
                    target.to_spec()
                ))))
            }
        };
        // Capture stereo IEEE float. AudioSink handles the requested output layout.
        let (rate, channels) = (48000, 2);
        let format = WaveFormat {
            tag: 3,
            channels,
            rate,
            bytes_per_second: rate * 8,
            align: 8,
            bits: 32,
            extra: 0,
        };
        let flags = 0x80000000 | 0x40000 | 0x20000; // AUTOCONVERTPCM | EVENTCALLBACK | LOOPBACK
        check(
            call!(client,3,(u32,u32,i64,i64,*const WaveFormat,*const Guid)->i32,0,flags,200000,0,&format,null()),
        )?;
        check(call!(client,13,(P)->i32,event.0))?;
        let capture =
            Com::out(|out| call!(client,14,(*const Guid,*mut P)->i32,&guid(CAPTURE),out))?;
        check(call!(client,10,()->i32))?;
        let started = Instant::now();
        if let Some(sender) = *ready {
            sender
                .send(Ok(()))
                .map_err(|_| WasapiError::Native(Error::Stopped))?;
            *ready = None;
        }
        let mut received_packet = false;
        let result = (|| {
            let mut zeros = Vec::new();
            while !sink.is_stopped() {
                // Probe even on timeout: an invalidated endpoint may stop signaling.
                match WaitForSingleObject(event.0, 100) {
                    0 | 258 => (),
                    _ => return Err(WasapiError::Backend("audio event wait".into())),
                }
                while !sink.is_stopped() {
                    let mut frames = 0;
                    check(call!(capture,5,(*mut u32)->i32,&mut frames))?;
                    if frames == 0 {
                        break;
                    }
                    let mut data = null_mut();
                    let mut flags = 0;
                    check(
                        call!(capture,3,(*mut P,*mut u32,*mut u32,P,P)->i32,&mut data,&mut frames,&mut flags,null_mut(),null_mut()),
                    )?;
                    if frames == 0 {
                        break;
                    }
                    let bytes = frames as usize * 8;
                    // GetBuffer owns frames * nBlockAlign bytes until ReleaseBuffer.
                    let packet = if flags & 2 != 0 {
                        zeros.resize(bytes, 0);
                        Some(zeros.as_slice())
                    } else if !data.is_null() {
                        Some(std::slice::from_raw_parts(data.cast::<u8>(), bytes))
                    } else {
                        None
                    };
                    let result = packet.map(|data| {
                        sink.submit(&RawAudioView {
                            format: NativeSampleFormat::F32,
                            sample_rate: rate,
                            channels,
                            data,
                        })
                    });
                    check(call!(capture,4,(u32)->i32,frames))?;
                    match result {
                        Some(Ok(_)) => received_packet = true,
                        Some(Err(Error::Stopped)) => break,
                        Some(Err(e)) => return Err(WasapiError::Native(e)),
                        None => return Err(WasapiError::Backend("null WASAPI packet".into())),
                    }
                }
                // A quiet endpoint can run without producing packets. The timeout
                // path probes the endpoint above before treating it as healthy.
                if should_reset_retries(received_packet, started.elapsed()) {
                    *retries = 0;
                }
            }
            Ok(())
        })();
        // An error can end the session before the next wait cycle completes.
        if should_reset_retries(received_packet, started.elapsed()) {
            *retries = 0;
        }
        if result.is_ok() {
            let _ = call!(client,11,()->i32);
        }
        result
    }
}
pub(crate) struct Backend;
impl NativeAudioBackendImpl for Backend {
    fn start(
        &mut self,
        c: &NativeAudioConfig,
        sink: AudioSink,
    ) -> Result<Box<dyn NativeAudioSession>> {
        let target = c.target.clone();
        let start_timeout = c.start_timeout;
        crate::native::capture_thread(sink, move |s, ready| {
            let mut startup = Some(ready);
            let result = run(target, s, &mut startup, start_timeout);
            if startup.is_some() {
                result
            } else {
                if let Err(error) = result {
                    s.fail(error);
                }
                Ok(())
            }
        })
    }
}
pub(crate) fn probe() -> NativeAudioProbe {
    let mut p = NativeAudioProbe {
        backend: Some(NativeAudioBackend::WasapiProcessLoopback),
        ..Default::default()
    };
    let result = Apartment::new().map(|_apartment| {
        p.api_present = true;
        p.per_app = supports_process();
        p.exclude = p.per_app;
        p.system = endpoint().is_ok();
        p.service_present = p.system || p.per_app;
    });
    p.detail = result.err().map(|e| Error::from(e).to_string());
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_packet_resets_retries_immediately() {
        assert!(should_reset_retries(true, Duration::ZERO));
    }

    #[test]
    fn a_quiet_session_resets_retries_at_two_seconds() {
        assert!(!should_reset_retries(false, Duration::from_millis(1999)));
        assert!(should_reset_retries(false, Duration::from_secs(2)));
        assert!(should_reset_retries(false, Duration::from_secs(3)));
    }

    #[test]
    fn reconnect_backoff_doubles_until_capped_at_one_second() {
        for (retries, millis) in [100, 200, 400, 800, 1000, 1000].into_iter().enumerate() {
            assert_eq!(
                reconnect_backoff(retries as u32),
                Duration::from_millis(millis)
            );
        }
        assert_eq!(reconnect_backoff(u32::MAX), Duration::from_secs(1));
    }

    #[test]
    fn startup_error_conversion_preserves_error_types() {
        for error in [
            Error::Unsupported("unsupported target".into()),
            Error::Stopped,
        ] {
            assert_eq!(Error::from(WasapiError::Native(error.clone())), error);
        }
    }
}
