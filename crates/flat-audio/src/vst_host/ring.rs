use flat_core::audio_plugin_protocol::{decode_pcm, encode_pcm, Fault, ShmPcmHeader};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};
use Fault::Ring;

struct Session(PathBuf);
impl Drop for Session {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.0.join("pcm"));
        let _ = fs::remove_dir(&self.0);
    }
}

pub(super) struct ShmPcmRing {
    file: File,
    pub header: ShmPcmHeader,
    // Drop the file before its directory.
    session: Option<Session>,
}

impl ShmPcmRing {
    pub fn create(root: &Path, header: ShmPcmHeader) -> Result<Self, Fault> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut dir = fs::DirBuilder::new();
        let mut options = OpenOptions::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
            dir.mode(0o700);
            options.mode(0o600);
        }
        for _ in 0..16 {
            let path = root.join(format!(
                "flat-pcm-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match dir.create(&path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(_) => return Err(Ring),
            }
            let session = Session(path);
            let mut file = options
                .read(true)
                .write(true)
                .create_new(true)
                .open(session.0.join("pcm"))
                .map_err(|_| Ring)?;
            file.set_len(header.file_len()).map_err(|_| Ring)?;
            file.write_all(&header.encode()).map_err(|_| Ring)?;
            return Ok(Self {
                file,
                header,
                session: Some(session),
            });
        }
        Err(Ring)
    }
    pub fn path(&self) -> Result<String, Fault> {
        self.session
            .as_ref()
            .ok_or(Ring)?
            .0
            .join("pcm")
            .into_os_string()
            .into_string()
            .map_err(|_| Ring)
    }
    pub fn open(path: &str, header: ShmPcmHeader) -> Result<Self, Fault> {
        if !fs::symlink_metadata(path).map_err(|_| Ring)?.is_file() {
            return Err(Ring);
        }
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .map_err(|_| Ring)?;
        let mut ring = Self {
            file,
            header,
            session: None,
        };
        ring.verify(header)?;
        Ok(ring)
    }
    fn verify(&mut self, expected: ShmPcmHeader) -> Result<(), Fault> {
        let meta = self.file.metadata().map_err(|_| Ring)?;
        if !meta.is_file() || meta.len() != expected.file_len() {
            return Err(Ring);
        }
        let mut bytes = [0; 48];
        self.file
            .rewind()
            .and_then(|_| self.file.read_exact(&mut bytes))
            .map_err(|_| Ring)?;
        if ShmPcmHeader::decode(bytes) != expected {
            return Err(Ring);
        }
        Ok(())
    }
    fn write(&mut self, offset: u64, bytes: &[u8]) -> Result<(), Fault> {
        self.file
            .seek(SeekFrom::Start(offset))
            .and_then(|_| self.file.write_all(bytes))
            .map_err(|_| Ring)
    }
    pub fn publish(&mut self, h: ShmPcmHeader, pcm: &[f32]) -> Result<(), Fault> {
        if pcm.is_empty()
            || pcm.len() > h.block_frames as usize * h.channels as usize
            || !pcm.chunks_exact(h.channels as usize).remainder().is_empty()
        {
            return Err(Ring);
        }
        if h.flags == 1 {
            self.write(h.in_offset, &encode_pcm(pcm))?;
            self.write(
                h.out_offset,
                &0x7fc00000_u32.to_le_bytes().repeat(pcm.len()),
            )?;
        } else {
            self.write(h.out_offset, &encode_pcm(pcm))?;
        }
        self.write(0, &h.encode())?;
        self.header = h;
        Ok(())
    }
    pub fn receive(&mut self, h: ShmPcmHeader, frames: u32) -> Result<Vec<f32>, Fault> {
        if !(1..=h.block_frames).contains(&frames) {
            return Err(Ring);
        }
        self.verify(h)?;
        let mut bytes = vec![0; frames as usize * h.channels as usize * 4];
        let (offset, fault) = if h.flags == 1 {
            (h.in_offset, Fault::Input)
        } else {
            (h.out_offset, Fault::Output)
        };
        self.file
            .seek(SeekFrom::Start(offset))
            .and_then(|_| self.file.read_exact(&mut bytes))
            .map_err(|_| Ring)?;
        decode_pcm(&bytes, fault)
    }
}
