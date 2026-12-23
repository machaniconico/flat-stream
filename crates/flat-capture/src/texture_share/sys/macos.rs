//! SyphonMetalClient and SyphonMetalServer, resolved only from an installed
//! framework. All Objective-C "new"/"init" results are owned until Drop.
use super::*;
use crate::{validate_raw_layout, NativePixelFormat};
use std::{
    ffi::{c_char, c_void, CStr, CString},
    ptr::null_mut,
    sync::OnceLock,
};
type P = *mut c_void;
type Str = *const c_char;
type Result<T> = std::result::Result<T, Error>;
#[link(name = "objc")]
extern "C" {
    fn objc_getClass(name: Str) -> P;
    fn sel_registerName(name: Str) -> P;
    fn objc_msgSend();
    fn objc_release(obj: P);
    fn objc_autoreleasePoolPush() -> P;
    fn objc_autoreleasePoolPop(pool: P);
    fn dlopen(path: Str, flags: i32) -> P;
    fn dlsym(handle: P, name: Str) -> P;
}
#[link(name = "Metal", kind = "framework")]
extern "C" {
    fn MTLCreateSystemDefaultDevice() -> P;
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
struct Pool(P);
impl Pool {
    fn new() -> Self {
        Self(unsafe { objc_autoreleasePoolPush() })
    }
}
impl Drop for Pool {
    fn drop(&mut self) {
        unsafe { objc_autoreleasePoolPop(self.0) }
    }
}
struct Owned(P);
// Only retained Metal objects and Syphon clients/servers cross threads.
// Each endpoint has a single owner and all calls are serialized by &mut self.
unsafe impl Send for Owned {}
impl Owned {
    fn new(obj: P) -> Result<Self> {
        if obj.is_null() {
            Err(failure("Syphon object unavailable"))
        } else {
            Ok(Self(obj))
        }
    }
}
impl Drop for Owned {
    fn drop(&mut self) {
        unsafe { objc_release(self.0) }
    }
}

fn framework() -> Result<P> {
    static LIB: OnceLock<usize> = OnceLock::new();
    // Keep the image loaded for the lifetime of the Objective-C classes.
    let handle = *LIB.get_or_init(|| {
        let mut paths = Vec::new();
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe
                .parent()
                .filter(|p| p.ends_with("Contents/MacOS") && p.is_absolute())
            {
                if let Some(contents) = dir.parent().filter(|p| {
                    p.parent()
                        .and_then(|a| a.extension())
                        .is_some_and(|ext| ext == "app")
                }) {
                    paths.push(contents.join("Frameworks/Syphon.framework/Syphon"));
                }
            }
        }
        paths.push("/Library/Frameworks/Syphon.framework/Syphon".into());
        for path in paths {
            if let Ok(path) = CString::new(path.as_os_str().as_encoded_bytes()) {
                let lib = unsafe { dlopen(path.as_ptr(), 6) };
                if !lib.is_null() {
                    return lib as usize;
                }
            }
        }
        0
    });
    if handle == 0 {
        return Err(Error::Unsupported(
            "Syphon.framework が見つかりません。".into(),
        ));
    }
    for name in [
        c"SyphonMetalClient",
        c"SyphonMetalServer",
        c"SyphonServerDirectory",
    ] {
        class(name)?;
    }
    Ok(handle as P)
}
fn device() -> Result<Owned> {
    framework()?;
    Owned::new(unsafe { MTLCreateSystemDefaultDevice() })
}
fn string(dict: P, key: Str, lib: P) -> Option<String> {
    // The two SyphonServerDescription keys are exported NSString * constants.
    // Bound conversion even when the peer supplied a very long label.
    unsafe {
        let symbol = dlsym(lib, key);
        if symbol.is_null() {
            return None;
        }
        let value = msg!(dict,c"objectForKey:",(P)->P,*symbol.cast::<P>());
        if value.is_null() {
            return Some(String::new());
        }
        if msg!(value,c"isKindOfClass:",(P)->i8,class(c"NSString").ok()?) == 0 {
            return None;
        }
        let n = msg!(value,c"lengthOfBytesUsingEncoding:",(usize)->usize,4);
        if n > 255 {
            return None;
        }
        let mut bytes = [0u8; 256];
        if msg!(value,c"getCString:maxLength:encoding:",(*mut u8,usize,usize)->i8,bytes.as_mut_ptr(),bytes.len(),4)
            == 0
        {
            return None;
        }
        std::str::from_utf8(bytes.get(..n)?).ok().map(str::to_owned)
    }
}
fn directory(mut visit: impl FnMut(String, P) -> Result<bool>) -> Result<()> {
    let lib = framework()?;
    // The autoreleased directory snapshot stays alive throughout the visit.
    unsafe {
        let dir = msg!(class(c"SyphonServerDirectory")?,c"sharedDirectory",()->P);
        let list = msg!(dir,c"servers",()->P);
        let count = msg!(list,c"count",()->usize);
        for i in 0..count.min(64) {
            let dict = msg!(list,c"objectAtIndex:",(usize)->P,i);
            let Some(name) = string(dict, c"SyphonServerDescriptionNameKey".as_ptr(), lib) else {
                continue;
            };
            let Some(app) = string(dict, c"SyphonServerDescriptionAppNameKey".as_ptr(), lib) else {
                continue;
            };
            if let Some(label) = syphon::server_label(&app, &name) {
                if visit(label, dict)? {
                    break;
                }
            }
        }
    }
    Ok(())
}
#[repr(C)]
struct Region {
    origin: [usize; 3],
    size: [usize; 3],
}
#[repr(C)]
struct Rect {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}
fn region(w: u32, h: u32) -> Region {
    Region {
        origin: [0; 3],
        size: [w as usize, h as usize, 1],
    }
}
pub struct Backend;
impl TextureShareBackend for Backend {
    fn kind(&self) -> TextureShareKind {
        TextureShareKind::Syphon
    }
    fn probe(&self) -> TextureShareProbe {
        let _pool = Pool::new();
        let reason = device().err().map(|e| e.to_string());
        TextureShareProbe {
            input: reason.is_none(),
            output: reason.is_none(),
            reason,
        }
    }
    fn senders(&self) -> Result<Vec<TextureSenderInfo>> {
        let _pool = Pool::new();
        let mut result = Vec::new();
        directory(|name, _| {
            result.push(TextureSenderInfo {
                name,
                width: 0,
                height: 0,
            });
            Ok(false)
        })?;
        Ok(result)
    }
    fn open_receiver(&self, sender: &str) -> Result<Box<dyn TextureReceiver>> {
        validate_texture_sender_name(sender)?;
        let _pool = Pool::new();
        let device = device()?;
        let mut client = None;
        directory(|label, dict| {
            if label != sender {
                return Ok(false);
            }
            unsafe {
                let alloc = msg!(class(c"SyphonMetalClient")?,c"alloc",()->P);
                client = Some(Owned::new(
                    msg!(alloc,c"initWithServerDescription:device:options:newFrameHandler:",(P,P,P,P)->P,dict,device.0,null_mut(),null_mut()),
                )?);
            }
            Ok(true)
        })?;
        let client = client.ok_or_else(|| Error::NotFound(sender.into()))?;
        if unsafe { msg!(client.0, c"isValid", () -> i8) } == 0 {
            return Err(Error::NotFound(sender.into()));
        }
        Ok(Box::new(Reader {
            client,
            name: sender.into(),
        }))
    }
    fn open_publisher(&self, name: &str, w: u32, h: u32) -> Result<Box<dyn TexturePublisher>> {
        validate_texture_output_name(name)?;
        dimensions(w, h)?;
        let _pool = Pool::new();
        let device = device()?;
        directory(|label, _| {
            if label == name || label.ends_with(&format!(": {name}")) {
                return Err(Error::NameInUse(name.into()));
            }
            Ok(false)
        })?;
        let text = CString::new(name).map_err(|_| Error::InvalidName(name.into()))?;
        unsafe {
            let label = msg!(class(c"NSString")?,c"stringWithUTF8String:",(Str)->P,text.as_ptr());
            let queue = Owned::new(msg!(device.0,c"newCommandQueue",()->P))?;
            // RGBA8Unorm, single mip, CPU writable, shader readable.
            let desc = msg!(class(c"MTLTextureDescriptor")?,c"texture2DDescriptorWithPixelFormat:width:height:mipmapped:",(usize,usize,usize,i8)->P,70,w as usize,h as usize,0);
            let texture = Owned::new(msg!(device.0,c"newTextureWithDescriptor:",(P)->P,desc))?;
            let alloc = msg!(class(c"SyphonMetalServer")?,c"alloc",()->P);
            let server = Owned::new(
                msg!(alloc,c"initWithName:device:options:",(P,P,P)->P,label,device.0,null_mut()),
            )?;
            Ok(Box::new(Writer {
                server,
                texture,
                queue,
                w,
                h,
            }))
        }
    }
}
struct Writer {
    server: Owned,
    texture: Owned,
    queue: Owned,
    w: u32,
    h: u32,
}
impl Drop for Writer {
    fn drop(&mut self) {
        let _pool = Pool::new();
        unsafe { msg!(self.server.0,c"stop",()->()) }
    }
}
impl TexturePublisher for Writer {
    fn publish(&mut self, data: &[u8], w: u32, h: u32) -> Result<()> {
        if (w, h) != (self.w, self.h) || data.len() != (w * h * 4) as usize {
            return Err(Error::InvalidFrame("Syphon layout".into()));
        }
        let _pool = Pool::new();
        // replaceRegion copies the entire validated plane. Complete the command
        // before allowing another write to the same Metal texture.
        unsafe {
            let buffer = msg!(self.queue.0,c"commandBuffer",()->P);
            if buffer.is_null() {
                return Err(failure("Metal command buffer"));
            }
            msg!(self.texture.0,c"replaceRegion:mipmapLevel:withBytes:bytesPerRow:",(Region,usize,*const u8,usize)->(),region(w,h),0,data.as_ptr(),w as usize*4);
            let rect = Rect {
                x: 0.,
                y: 0.,
                w: w as f64,
                h: h as f64,
            };
            msg!(self.server.0,c"publishFrameTexture:onCommandBuffer:imageRegion:flipped:",(P,P,Rect,i8)->(),self.texture.0,buffer,rect,0);
            msg!(buffer,c"commit",()->());
            msg!(buffer,c"waitUntilCompleted",()->());
            if msg!(buffer,c"status",()->usize) != 4 {
                return Err(failure("Metal publish failed"));
            }
        }
        Ok(())
    }
}
struct Reader {
    client: Owned,
    name: String,
}
impl Drop for Reader {
    fn drop(&mut self) {
        let _pool = Pool::new();
        unsafe { msg!(self.client.0,c"stop",()->()) }
    }
}
impl TextureReceiver for Reader {
    fn receive(&mut self, timeout: Duration, f: &mut dyn FnMut(&RawFrameView<'_>)) -> Result<bool> {
        let _pool = Pool::new();
        unsafe {
            if msg!(self.client.0,c"isValid",()->i8) == 0 {
                return Err(Error::NotFound(self.name.clone()));
            }
            if msg!(self.client.0,c"hasNewFrame",()->i8) == 0 {
                std::thread::sleep(timeout);
                return Ok(false);
            }
            let image = Owned::new(msg!(self.client.0,c"newFrameImage",()->P))?;
            let width = u32::try_from(msg!(image.0,c"width",()->usize))
                .map_err(|_| failure("Metal width"))?;
            let height = u32::try_from(msg!(image.0,c"height",()->usize))
                .map_err(|_| failure("Metal height"))?;
            dimensions(width, height)?;
            let format = match msg!(image.0,c"pixelFormat",()->usize) {
                70 | 71 => NativePixelFormat::Rgba8,
                80 | 81 => NativePixelFormat::Bgra8,
                _ => return Err(Error::InvalidFrame("Metal pixel format".into())),
            };
            let stride = width as usize * 4;
            let len = validate_raw_layout(width, height, stride, isize::MAX as usize)
                .map_err(|e| Error::InvalidFrame(e.to_string()))?;
            // Syphon's IOSurface-backed image is CPU readable. Reject private or
            // memoryless textures rather than issuing an invalid getBytes call.
            if msg!(image.0,c"storageMode",()->usize) > 1 {
                return Err(failure("private Metal texture"));
            }
            let mut bytes = vec![0u8; len];
            msg!(image.0,c"getBytes:bytesPerRow:fromRegion:mipmapLevel:",(*mut u8,usize,Region,usize)->(),bytes.as_mut_ptr(),stride,region(width,height),0);
            f(&RawFrameView {
                format,
                width,
                height,
                stride,
                data: &bytes,
            });
            Ok(true)
        }
    }
}
