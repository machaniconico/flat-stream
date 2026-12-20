use super::{ring_mapping_name, UNITY};
use crate::virtual_cam::{
    protocol, validate_virtual_camera_device_for, VirtualCameraBackend, VirtualCameraConfig,
};
use crate::{ffmpeg::validate_frame, OutputError};
use flat_render::Frame;
use std::{
    ptr,
    sync::atomic::{AtomicU32, Ordering},
};

type Handle = *mut std::ffi::c_void;
#[link(name = "kernel32")]
extern "system" {
    fn CreateFileMappingW(
        file: Handle,
        attrs: Handle,
        protect: u32,
        high: u32,
        low: u32,
        name: *const u16,
    ) -> Handle;
    fn OpenFileMappingW(access: u32, inherit: i32, name: *const u16) -> Handle;
    fn MapViewOfFile(mapping: Handle, access: u32, high: u32, low: u32, size: usize) -> *mut u8;
    fn UnmapViewOfFile(view: *mut u8) -> i32;
    fn CloseHandle(handle: Handle) -> i32;
    fn CreateEventW(attrs: Handle, manual: i32, initial: i32, name: *const u16) -> Handle;
    fn OpenEventW(access: u32, inherit: i32, name: *const u16) -> Handle;
    fn OpenMutexW(access: u32, inherit: i32, name: *const u16) -> Handle;
    fn WaitForSingleObject(handle: Handle, timeout: u32) -> u32;
    fn ReleaseMutex(handle: Handle) -> i32;
    fn SetEvent(handle: Handle) -> i32;
}

fn wide(name: &str) -> Vec<u16> {
    name.encode_utf16().chain([0]).collect()
}
fn error(action: &str) -> OutputError {
    OutputError::InvalidConfig(format!(
        "virtual camera {action} failed: {}",
        std::io::Error::last_os_error()
    ))
}
struct Owned(Handle);
// Kernel handles and views are process-wide. Only one writer owns them.
unsafe impl Send for Owned {}
impl Drop for Owned {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

struct View(*mut u8);
unsafe impl Send for View {}
impl View {
    fn map(handle: &Owned, size: usize) -> Result<Self, OutputError> {
        // FILE_MAP_WRITE. Always request the exact size so a short mapping fails.
        let p = unsafe { MapViewOfFile(handle.0, 2, 0, 0, size) };
        if p.is_null() {
            return Err(error("MapViewOfFile"));
        }
        Ok(Self(p))
    }
}
impl Drop for View {
    fn drop(&mut self) {
        unsafe {
            UnmapViewOfFile(self.0);
        }
    }
}

struct Ring {
    view: View,
    _mapping: Owned,
    slot: usize,
    stamp: u32,
}
impl Ring {
    fn new(device: &str, slot: usize) -> Result<Self, OutputError> {
        let size = slot
            .checked_mul(3)
            .and_then(|v| v.checked_add(8))
            .and_then(|n| u32::try_from(n).ok())
            .ok_or_else(|| OutputError::InvalidConfig("camera ring too large".into()))?;
        let name = wide(&ring_mapping_name(device));
        // INVALID_HANDLE_VALUE, PAGE_READWRITE. Never attach a second producer.
        let mapping = Owned(unsafe {
            CreateFileMappingW(
                -1isize as Handle,
                ptr::null_mut(),
                4,
                0,
                size,
                name.as_ptr(),
            )
        });
        if mapping.0.is_null() {
            return Err(error("CreateFileMappingW"));
        }
        if std::io::Error::last_os_error().raw_os_error() == Some(183) {
            return Err(OutputError::InvalidConfig(
                "virtual camera mapping already in use".into(),
            ));
        }
        let view = View::map(&mapping, size as usize)?;
        // Offset 4 holds immutable slot size, followed by three FSCM packets.
        unsafe {
            view.0.add(4).cast::<u32>().write(slot as u32);
        }
        Ok(Self {
            view,
            _mapping: mapping,
            slot,
            stamp: 0,
        })
    }
    fn publish(&mut self, packet: &[u8]) {
        assert_eq!(packet.len(), self.slot);
        // Readers copy slot (stamp/2 - 1) % 3 between identical nonzero even
        // acquire loads of the aligned publication word. Odd means in progress.
        let next = self.stamp.checked_add(2).unwrap_or(2);
        let index = ((next / 2 - 1) % 3) as usize;
        unsafe {
            let word = &*self.view.0.cast::<AtomicU32>();
            word.swap(self.stamp + 1, Ordering::AcqRel);
            ptr::copy_nonoverlapping(
                packet.as_ptr(),
                self.view.0.add(8 + index * self.slot),
                self.slot,
            );
            self.stamp = next;
            word.store(self.stamp, Ordering::Release);
        }
    }
}

// UnityCapture slot zero uses its own receiver-created mapping, mutex and
// auto-reset events (UnityCapture/Source/shared.inl). The receiver may
// connect after streaming starts, so retry the handshake without blocking.
struct Unity {
    _want: Owned,
    receiver: Option<(Owned, Owned, View)>,
}
impl Unity {
    fn new() -> Result<Self, OutputError> {
        let want = Owned(unsafe {
            CreateEventW(ptr::null_mut(), 0, 0, wide("UnityCapture_Want").as_ptr())
        });
        if want.0.is_null() {
            return Err(error("UnityCapture_Want"));
        }
        Ok(Self {
            _want: want,
            receiver: None,
        })
    }
    fn publish(&mut self, frame: &Frame) -> Result<(), OutputError> {
        // SYNCHRONIZE | MUTEX_MODIFY_STATE, EVENT_MODIFY_STATE, FILE_MAP_WRITE.
        if self.receiver.is_none() {
            let mutex =
                Owned(unsafe { OpenMutexW(0x100001, 0, wide("UnityCapture_Mutx").as_ptr()) });
            if mutex.0.is_null() {
                return Ok(());
            }
            let sent = Owned(unsafe { OpenEventW(2, 0, wide("UnityCapture_Sent").as_ptr()) });
            let data = Owned(unsafe { OpenFileMappingW(2, 0, wide("UnityCapture_Data").as_ptr()) });
            if sent.0.is_null() || data.0.is_null() {
                return Ok(());
            }
            self.receiver = Some((mutex, sent, View::map(&data, 32 + frame.data.len())?));
        }
        let (mutex, sent, view) = self.receiver.as_ref().unwrap();
        let row = frame.width as usize * 4;
        let fields = [frame.width, frame.height, frame.width, 0, 0, 0, 1000];
        // Receiver expects bottom-up RGBA8 with stride in pixels. The first
        // DWORD is its capacity and must remain untouched.
        unsafe {
            match WaitForSingleObject(mutex.0, 0) {
                0 | 0x80 => {}
                258 => return Ok(()),
                _ => return Err(error("UnityCapture mutex")),
            }
            let cap = view.0.cast::<u32>().read_volatile();
            if cap as usize >= frame.data.len() {
                ptr::copy_nonoverlapping(
                    fields.as_ptr(),
                    view.0.cast::<u32>().add(1),
                    fields.len(),
                );
                for (i, line) in frame.data.chunks_exact(row).rev().enumerate() {
                    ptr::copy_nonoverlapping(line.as_ptr(), view.0.add(32 + i * row), row);
                }
            }
            if ReleaseMutex(mutex.0) == 0 {
                return Err(error("UnityCapture mutex release"));
            }
            if cap != 0 && (cap as usize) < frame.data.len() {
                return Err(OutputError::InvalidConfig(
                    "UnityCapture buffer too small".into(),
                ));
            }
            if cap as usize >= frame.data.len() && SetEvent(sent.0) == 0 {
                return Err(error("UnityCapture_Sent"));
            }
        }
        Ok(())
    }
}

pub struct VirtualCameraOutput {
    config: VirtualCameraConfig,
    sequence: u64,
    buffers: Option<(Ring, Option<Unity>)>,
}
impl VirtualCameraOutput {
    pub fn start(config: VirtualCameraConfig) -> Result<Self, OutputError> {
        validate_virtual_camera_device_for(
            &config.device,
            VirtualCameraBackend::WindowsSharedMemory,
        )?;
        let size = protocol::payload_len(config.width, config.height, config.fps)? as usize;
        let unity = if config.device == UNITY {
            if size > 3840 * 2160 * 8 {
                return Err(OutputError::InvalidConfig(
                    "frame exceeds UnityCapture capacity".into(),
                ));
            }
            Some(Unity::new()?)
        } else {
            None
        };
        let ring = Ring::new(&config.device, protocol::HEADER_LEN + size)?;
        Ok(Self {
            config,
            sequence: 0,
            buffers: Some((ring, unity)),
        })
    }
    pub fn device(&self) -> &str {
        &self.config.device
    }
    pub fn is_live(&mut self) -> bool {
        self.buffers.is_some()
    }
    pub fn write_frame(&mut self, frame: &Frame) -> Result<(), OutputError> {
        let (ring, unity) = self.buffers.as_mut().ok_or(OutputError::AlreadyFinished)?;
        validate_frame(frame, self.config.width, self.config.height)?;
        let packet = protocol::encode(
            frame,
            self.config.fps,
            self.sequence,
            protocol::PixelFormat::Bgra,
        )?;
        ring.publish(&packet);
        if let Some(sender) = unity {
            sender.publish(frame)?;
        }
        self.sequence = self.sequence.wrapping_add(1);
        Ok(())
    }
    pub fn stop(&mut self) -> Result<(), OutputError> {
        self.buffers = None;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_wraps_and_releases_mapping() {
        let cfg = VirtualCameraConfig {
            device: format!("Flat Stream Test {}", std::process::id()),
            width: 2,
            height: 2,
            fps: 30,
        };
        let mut output = VirtualCameraOutput::start(cfg.clone()).unwrap();
        assert!(VirtualCameraOutput::start(cfg.clone()).is_err());
        for i in 0..5 {
            output
                .write_frame(&Frame::filled(2, 2, [i, 2, 3, 4]))
                .unwrap();
            let ring = &output.buffers.as_ref().unwrap().0;
            // Single-threaded test with no outstanding writer.
            let packet = unsafe {
                let base = ring.view.0;
                assert_eq!(
                    base.cast::<AtomicU32>()
                        .as_ref()
                        .unwrap()
                        .load(Ordering::Acquire),
                    2 * (u32::from(i) + 1)
                );
                let size = base.add(4).cast::<u32>().read() as usize;
                assert_eq!(size, protocol::HEADER_LEN + 16);
                std::slice::from_raw_parts(base.add(8 + usize::from(i % 3) * size), size)
            };
            let decoded = protocol::decode(packet).unwrap();
            assert_eq!(decoded.sequence, u64::from(i));
            assert_eq!(decoded.payload, [3, 2, i, 4].repeat(4));
        }
        output.stop().unwrap();
        assert!(!output.is_live());
        assert!(VirtualCameraOutput::start(cfg).is_ok());
    }
}
