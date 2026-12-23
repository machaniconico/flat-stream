//! Spout2 shared DX11 textures. Protocol: SpoutGL/SpoutSenderNames.h,
//! SpoutSharedMemory.cpp and SpoutFrameCount.cpp. No SDK or DLL dependency.
use super::*;
use crate::{validate_raw_layout, NativePixelFormat};
use std::{
    ffi::{c_char, c_void, CString},
    ptr::{self, null_mut},
};

type P = *mut c_void;
type Result<T> = std::result::Result<T, Error>;
const LIST: &str = "SpoutSenderNames";
const CAPACITY: usize = 64 * 256;
const INFO: usize = 280;
#[link(name = "kernel32")]
extern "system" {
    fn CreateFileMappingA(
        file: P,
        security: P,
        protect: u32,
        high: u32,
        low: u32,
        name: *const c_char,
    ) -> P;
    fn OpenFileMappingA(access: u32, inherit: i32, name: *const c_char) -> P;
    fn MapViewOfFile(handle: P, access: u32, high: u32, low: u32, len: usize) -> P;
    fn UnmapViewOfFile(view: P) -> i32;
    fn CloseHandle(handle: P) -> i32;
    fn GetLastError() -> u32;
    fn CreateMutexA(security: P, owner: i32, name: *const c_char) -> P;
    fn WaitForSingleObject(handle: P, ms: u32) -> u32;
    fn ReleaseMutex(handle: P) -> i32;
    fn CreateSemaphoreA(security: P, initial: i32, max: i32, name: *const c_char) -> P;
    fn OpenSemaphoreA(access: u32, inherit: i32, name: *const c_char) -> P;
    fn ReleaseSemaphore(handle: P, n: i32, prev: *mut i32) -> i32;
}
#[link(name = "d3d11")]
extern "system" {
    fn D3D11CreateDevice(
        adapter: P,
        driver: u32,
        module: P,
        flags: u32,
        levels: P,
        count: u32,
        version: u32,
        device: *mut P,
        feature: P,
        context: *mut P,
    ) -> i32;
}
fn key(s: &str) -> Result<CString> {
    CString::new(s).map_err(|_| Error::InvalidName("NUL".into()))
}
fn failed() -> Error {
    Error::Backend(std::io::Error::last_os_error().to_string())
}
struct Handle(P);
// Kernel handles are process-wide. Guards never leave the acquiring thread.
unsafe impl Send for Handle {}
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}
struct Guard<'a> {
    mutex: &'a Handle,
}
impl Drop for Guard<'_> {
    fn drop(&mut self) {
        unsafe {
            ReleaseMutex(self.mutex.0);
        }
    }
}
impl Handle {
    fn new(p: P) -> Result<Self> {
        if p.is_null() {
            Err(failed())
        } else {
            Ok(Self(p))
        }
    }
    fn mutex(name: &str) -> Result<Self> {
        let name = key(name)?;
        Self::new(unsafe { CreateMutexA(null_mut(), 0, name.as_ptr()) })
    }
    fn acquire(&self, ms: u32) -> Result<Guard<'_>> {
        match unsafe { WaitForSingleObject(self.0, ms) } {
            0 | 128 => Ok(Guard { mutex: self }),
            _ => Err(Error::Backend("Spout mutex timeout".into())),
        }
    }
    fn count(&self, advance: bool) -> Option<i32> {
        let mut prev = 0;
        unsafe {
            if WaitForSingleObject(self.0, 0) != 0 {
                return None;
            }
            if ReleaseSemaphore(self.0, if advance { 2 } else { 1 }, &mut prev) == 0 {
                return None;
            }
        }
        Some(prev)
    }
}
struct Mapping {
    file: Handle,
    mutex: Handle,
    len: usize,
}
struct View(P);
impl Drop for View {
    fn drop(&mut self) {
        unsafe {
            UnmapViewOfFile(self.0);
        }
    }
}
impl Mapping {
    fn open(name: &str, len: usize, create: bool) -> Result<Self> {
        let mutex = Handle::mutex(&format!("{name}_mutex"))?;
        let id = key(name)?;
        let file = unsafe {
            if create {
                let p = CreateFileMappingA(-1isize as P, null_mut(), 4, 0, len as u32, id.as_ptr());
                let exists = GetLastError() == 183;
                let handle = Handle::new(p)?;
                if exists && name != LIST {
                    return Err(Error::NameInUse(name.into()));
                }
                handle
            } else {
                Handle::new(OpenFileMappingA(4, 0, id.as_ptr()))
                    .map_err(|_| Error::NotFound(name.into()))?
            }
        };
        Ok(Self { file, mutex, len })
    }
    fn access<T>(&self, write: bool, op: impl FnOnce(&mut [u8]) -> Result<T>) -> Result<T> {
        let _guard = self.mutex.acquire(100)?;
        let p = unsafe { MapViewOfFile(self.file.0, if write { 6 } else { 4 }, 0, 0, self.len) };
        if p.is_null() {
            return Err(failed());
        }
        let view = View(p);
        let mut bytes = vec![0u8; self.len];
        // A non-null mapping covers the requested fixed length. Never lend a Rust
        // reference into a mapping that another process can change.
        unsafe { ptr::copy_nonoverlapping(view.0.cast(), bytes.as_mut_ptr(), self.len) }
        let value = op(&mut bytes)?;
        if write {
            unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), view.0.cast(), self.len) }
        }
        Ok(value)
    }
    fn register(&self, name: &str, add: bool) -> Result<()> {
        self.access(true, |bytes| {
            // Preserve unknown/legacy encodings belonging to other senders.
            // The SDK stops reading at the first empty slot.
            let used = bytes
                .chunks_exact(256)
                .take_while(|s| s.first() != Some(&0))
                .count();
            let found = bytes
                .chunks_exact(256)
                .take(used)
                .position(|s| s.split(|&b| b == 0).next() == Some(name.as_bytes()));
            if add {
                if found.is_some() {
                    return Err(Error::NameInUse(name.into()));
                }
                let slot = bytes
                    .chunks_exact_mut(256)
                    .nth(used)
                    .ok_or_else(|| Error::Backend("Spout sender list full".into()))?;
                slot.fill(0);
                slot[..name.len()].copy_from_slice(name.as_bytes());
            } else if let Some(index) = found {
                bytes.copy_within((index + 1) * 256..used * 256, index * 256);
                bytes[(used - 1) * 256..used * 256].fill(0);
            }
            Ok(())
        })
    }
}
fn info(name: &str) -> Result<spout::SpoutTextureInfo> {
    Mapping::open(name, INFO, false)?.access(false, |v| spout::parse_texture_info(v))
}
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
// D3D11 device created without SINGLETHREADED. Each immediate context is
// exclusively owned by one publisher/receiver and is only used sequentially.
unsafe impl Send for Com {}
impl Drop for Com {
    fn drop(&mut self) {
        unsafe {
            call!(self,2,()->u32);
        }
    }
}
fn check(hr: i32) -> Result<()> {
    if hr < 0 {
        Err(Error::Backend(format!("D3D11 HRESULT {hr:#x}")))
    } else {
        Ok(())
    }
}
impl Com {
    fn new(p: P) -> Result<Self> {
        if p.is_null() {
            Err(Error::Backend("null COM interface".into()))
        } else {
            Ok(Self(p))
        }
    }
    fn out(f: impl FnOnce(*mut P) -> i32) -> Result<Self> {
        let mut p = null_mut();
        check(f(&mut p))?;
        Self::new(p)
    }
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
struct Device {
    device: Com,
    context: Com,
}
impl Device {
    fn new() -> Result<Self> {
        let mut ctx = null_mut();
        let device = Com::out(|out| unsafe {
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
                &mut ctx,
            )
        })?;
        Ok(Self {
            device,
            context: Com::new(ctx)?,
        })
    }
    fn create(&self, desc: &Texture) -> Result<Com> {
        // ID3D11Device::CreateTexture2D
        unsafe {
            Com::out(|p| call!(self.device,5,(*const Texture,P,*mut P)->i32,desc,null_mut(),p))
        }
    }
    fn read(
        &self,
        info: &spout::SpoutTextureInfo,
        f: &mut dyn FnMut(&RawFrameView<'_>),
    ) -> Result<()> {
        // OpenSharedResource returns the requested ID3D11Texture2D. Validate its
        // actual description, independently of the untrusted sender metadata.
        unsafe {
            let texture = Com::out(
                |p| call!(self.device,28,(P,*const Guid,*mut P)->i32,info.handle as i32 as isize as P,&guid(0x6f15aaf2_d208_4e89_9ab4_489535d34f9c),p),
            )?;
            let mut desc = Texture::default();
            call!(texture,10,(*mut Texture)->(),&mut desc);
            if (desc.w, desc.h, desc.array, desc.samples, desc.mips)
                != (info.width, info.height, 1, 1, 1)
            {
                return Err(Error::InvalidFrame("Spout dimensions".into()));
            }
            let format = match desc.format {
                28 => NativePixelFormat::Rgba8,
                87 => NativePixelFormat::Bgra8,
                88 => NativePixelFormat::Bgrx8,
                _ => return Err(Error::InvalidFrame("Spout format".into())),
            };
            desc.usage = 3;
            desc.cpu = 0x20000;
            desc.bind = 0;
            desc.misc = 0;
            let stage = self.create(&desc)?;
            call!(self.context,47,(P,P)->(),stage.0,texture.0);
            let mut map = Mapped::default();
            check(call!(self.context,14,(P,u32,u32,u32,*mut Mapped)->i32,stage.0,0,1,0,&mut map))?;
            struct Unmap<'a>(&'a Com, P);
            impl Drop for Unmap<'_> {
                fn drop(&mut self) {
                    unsafe { call!(self.0,15,(P,u32)->(),self.1,0) }
                }
            }
            let _mapped = Unmap(&self.context, stage.0);
            let stride = map.pitch as usize;
            let len = validate_raw_layout(desc.w, desc.h, stride, isize::MAX as usize)
                .map_err(|e| Error::InvalidFrame(e.to_string()))?;
            if map.data.is_null() {
                return Err(Error::InvalidFrame("null staging texture".into()));
            }
            f(&RawFrameView {
                width: desc.w,
                height: desc.h,
                format,
                stride,
                data: std::slice::from_raw_parts(map.data.cast(), len),
            });
            Ok(())
        }
    }
}
pub struct Backend;
impl TextureShareBackend for Backend {
    fn kind(&self) -> TextureShareKind {
        TextureShareKind::Spout
    }
    fn probe(&self) -> TextureShareProbe {
        let reason = Device::new().err().map(|e| e.to_string());
        TextureShareProbe {
            input: reason.is_none(),
            output: reason.is_none(),
            reason,
        }
    }
    fn senders(&self) -> Result<Vec<TextureSenderInfo>> {
        let names = Mapping::open(LIST, CAPACITY, false)?
            .access(false, |bytes| Ok(spout::parse_sender_names(bytes)))?;
        Ok(names
            .into_iter()
            .filter_map(|name| {
                let i = info(&name).ok()?;
                Some(TextureSenderInfo {
                    name,
                    width: i.width,
                    height: i.height,
                })
            })
            .collect())
    }
    fn open_receiver(&self, name: &str) -> Result<Box<dyn TextureReceiver>> {
        validate_texture_sender_name(name)?;
        info(name)?;
        Ok(Box::new(Reader {
            name: name.into(),
            access: Handle::mutex(&format!("{name}_SpoutAccessMutex"))?,
            device: Device::new()?,
            last: None,
        }))
    }
    fn open_publisher(&self, name: &str, w: u32, h: u32) -> Result<Box<dyn TexturePublisher>> {
        validate_texture_output_name(name)?;
        dimensions(w, h)?;
        if name == LIST {
            return Err(Error::NameInUse(name.into()));
        }
        let device = Device::new()?;
        let texture = device.create(&Texture {
            w,
            h,
            mips: 1,
            array: 1,
            format: 28,
            samples: 1,
            bind: 0x28,
            misc: 2,
            ..Default::default()
        })?;
        let mut shared = null_mut();
        // IDXGIResource::GetSharedHandle returns a non-NT handle owned by the texture.
        unsafe {
            let resource = Com::out(
                |p| call!(texture,0,(*const Guid,*mut P)->i32,&guid(0x035f3ab4_482e_4e50_b41f_8a7f8bd8960b),p),
            )?;
            check(call!(resource,8,(*mut P)->i32,&mut shared))?;
        }
        if shared.is_null() {
            return Err(Error::Backend("no shared handle".into()));
        }
        let list = Mapping::open(LIST, CAPACITY, true)?;
        let metadata = Mapping::open(name, INFO, true)?;
        let access = Handle::mutex(&format!("{name}_SpoutAccessMutex"))?;
        let id = key(&format!("{name}_Count_Semaphore"))?;
        let count = Handle::new(unsafe { CreateSemaphoreA(null_mut(), 1, i32::MAX, id.as_ptr()) })?;
        metadata.access(true, |bytes| {
            for (dst, v) in bytes
                .chunks_exact_mut(4)
                .zip([shared as usize as u32, w, h, 28])
            {
                dst.copy_from_slice(&v.to_le_bytes())
            }
            Ok(())
        })?;
        list.register(name, true)?;
        Ok(Box::new(Writer {
            list,
            _metadata: metadata,
            name: name.into(),
            device,
            texture,
            access,
            count,
            w,
            h,
        }))
    }
}
struct Writer {
    list: Mapping,
    _metadata: Mapping,
    name: String,
    device: Device,
    texture: Com,
    access: Handle,
    count: Handle,
    w: u32,
    h: u32,
}
impl Drop for Writer {
    fn drop(&mut self) {
        let _ = self.list.register(&self.name, false);
    }
}
impl TexturePublisher for Writer {
    fn publish(&mut self, data: &[u8], w: u32, h: u32) -> Result<()> {
        if (w, h) != (self.w, self.h) || data.len() != (w * h * 4) as usize {
            return Err(Error::InvalidFrame("Spout layout".into()));
        }
        let _guard = self.access.acquire(67)?;
        // UpdateSubresource copies the validated contiguous RGBA plane before return.
        unsafe {
            call!(self.device.context,48,(P,u32,P,*const u8,u32,u32)->(),self.texture.0,0,null_mut(),data.as_ptr(),4*w,0);
            call!(self.device.context,111,()->());
        }
        self.count.count(true);
        Ok(())
    }
}
struct Reader {
    name: String,
    device: Device,
    access: Handle,
    last: Option<(u32, i32)>,
}
impl TextureReceiver for Reader {
    fn receive(&mut self, timeout: Duration, f: &mut dyn FnMut(&RawFrameView<'_>)) -> Result<bool> {
        let start = std::time::Instant::now();
        let i = info(&self.name)?;
        let _guard = self.access.acquire(timeout.as_millis().min(67) as u32)?;
        let key = key(&format!("{}_Count_Semaphore", self.name))?;
        let serial = Handle::new(unsafe { OpenSemaphoreA(0x100002, 0, key.as_ptr()) })
            .ok()
            .and_then(|h| h.count(false))
            .map(|n| (i.handle, n));
        if serial.is_some() && serial == self.last {
            drop(_guard);
            std::thread::sleep(timeout.saturating_sub(start.elapsed()));
            return Ok(false);
        }
        self.device.read(&i, f)?;
        self.last = serial;
        Ok(true)
    }
}
