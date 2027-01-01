//! Private immutable RGBA ring. No path or OS error crosses this boundary.
use crate::texture_share::game_capture as storage;
use flat_core::browser_source::wire::{self, Action, Answer, Fault, Open, MAX};
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

#[derive(Debug, thiserror::Error)]
#[error("ring_error")]
pub struct BrowserHostError;
type Result<T> = std::result::Result<T, BrowserHostError>;
fn checked<T, E>(value: std::result::Result<T, E>) -> Result<T> {
    value.map_err(|_| BrowserHostError)
}

#[cfg(unix)]
mod platform {
    use super::*;
    use std::os::unix::fs::MetadataExt;
    pub fn directory(p: &Path) -> Result<(u64, u64)> {
        unsafe extern "C" {
            fn geteuid() -> u32;
        }
        let m = checked(storage::session(p))?;
        // SAFETY: geteuid takes no arguments and returns the effective uid.
        if m.mode() & 0o7777 != 0o700 || m.uid() != unsafe { geteuid() } {
            return Err(BrowserHostError);
        }
        Ok((m.dev(), m.ino()))
    }
    pub fn leaf(_p: &Path, f: &File) -> Result<()> {
        if checked(f.metadata())?.mode() & 0o7777 != 0o600 {
            return Err(BrowserHostError);
        }
        Ok(())
    }
}
#[cfg(windows)]
mod platform {
    use super::*;
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    fn identity(file: &File, slot: bool) -> Result<(u64, u64)> {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetFileInformationByHandle(h: *mut std::ffi::c_void, info: *mut u32) -> i32;
        }
        // BY_HANDLE_FILE_INFORMATION is thirteen consecutive DWORDs.
        let mut info = [0u32; 13];
        // SAFETY: the handle is live and the aligned output buffer spans the entire struct.
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), info.as_mut_ptr()) } == 0
            || info[0] & 0x400 != 0
            || slot && info[10] != 1
        {
            return Err(BrowserHostError);
        }
        Ok((
            info[7].into(),
            (u64::from(info[11]) << 32) | u64::from(info[12]),
        ))
    }
    pub fn directory(p: &Path) -> Result<(u64, u64)> {
        checked(storage::verify_session(p))?;
        identity(
            &checked(
                fs::OpenOptions::new()
                    .read(true)
                    .custom_flags(0x02200000)
                    .open(p),
            )?,
            false,
        )
    }
    pub fn leaf(p: &Path, f: &File) -> Result<()> {
        checked(storage::acl(p, "slot"))?;
        let other = checked(checked(storage::options())?.read(true).open(p))?;
        if identity(f, true)? != identity(&other, true)? {
            return Err(BrowserHostError);
        }
        Ok(())
    }
}
pub struct BrowserSessionDir {
    path: PathBuf,
    id: (u64, u64),
}
impl BrowserSessionDir {
    pub fn create(root: &Path) -> Result<Self> {
        let path = checked(storage::GameCaptureSessionDir::create_path(root, "browser"))?;
        let id = platform::directory(&path)?;
        Ok(Self { path, id })
    }
    pub fn path(&self) -> &Path {
        &self.path
    }
    pub fn verify(&self) -> Result<()> {
        verify(&self.path, self.id)
    }
}
fn verify(path: &Path, id: (u64, u64)) -> Result<()> {
    if platform::directory(path)? != id {
        return Err(BrowserHostError);
    }
    Ok(())
}
impl Drop for BrowserSessionDir {
    fn drop(&mut self) {
        if self.verify().is_err() {
            return;
        }
        for i in 0..3 {
            for ext in ["fsbr", "tmp"] {
                let path = self.path.join(format!("slot-{i}.{ext}"));
                if let Ok(Some((f, _))) = storage::open_slot(&path, true) {
                    if platform::leaf(&path, &f).is_ok() && self.verify().is_ok() {
                        let _ = fs::remove_file(path);
                    }
                }
            }
        }
        if self.verify().is_ok() {
            let _ = fs::remove_dir(&self.path);
        }
    }
}
pub struct BrowserFrame {
    pub generation: u64,
    pub seq: u64,
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}
// Dimensions are validated before construction. Comparing the entire expected
// header avoids deriving any allocation size from untrusted fields.
fn header(g: u64, s: u64, w: u32, h: u32) -> [u8; 48] {
    let mut b = [0; 48];
    b[..8].copy_from_slice(b"FSBR\x01\x00\x30\x00");
    b[8..16].copy_from_slice(&g.to_le_bytes());
    b[16..24].copy_from_slice(&s.to_le_bytes());
    b[24..28].copy_from_slice(&w.to_le_bytes());
    b[28..32].copy_from_slice(&h.to_le_bytes());
    b[32..36].copy_from_slice(&(w * 4).to_le_bytes());
    b[36] = 1;
    b[40..].copy_from_slice(&(u64::from(w) * 4 * u64::from(h)).to_le_bytes());
    b
}
pub fn read_browser_frame(
    dir: &Path,
    generation: u64,
    width: u32,
    height: u32,
    last_seq: u64,
) -> Result<Option<BrowserFrame>> {
    let id = platform::directory(dir)?;
    if !(1..=MAX).contains(&generation)
        || ![width, height]
            .into_iter()
            .all(|v| (64..=3840).contains(&v))
    {
        return Ok(None);
    }
    let size = u64::from(width) * 4 * u64::from(height);
    let mut candidates = Vec::new();
    for i in 0..3 {
        let p = dir.join(format!("slot-{i}.fsbr"));
        let Some((mut file, len)) = checked(storage::open_slot(&p, false))? else {
            continue;
        };
        platform::leaf(&p, &file)?;
        let mut b = [0; 48];
        if len != size + 48 || file.read_exact(&mut b).is_err() {
            continue;
        }
        let seq = u64::from_le_bytes(b[16..24].try_into().unwrap());
        if seq > last_seq
            && seq <= MAX
            && (seq - 1) % 3 == i
            && b == header(generation, seq, width, height)
        {
            candidates.push((seq, file))
        }
    }
    verify(dir, id)?;
    candidates.sort_by_key(|(seq, _)| *seq);
    while let Some((seq, mut file)) = candidates.pop() {
        let mut rgba = vec![0; checked(usize::try_from(size))?];
        if file.read_exact(&mut rgba).is_ok()
            && checked(file.metadata())?.len() == size + 48
            && rgba[3..].iter().step_by(4).all(|a| *a == 255)
        {
            verify(dir, id)?;
            return Ok(Some(BrowserFrame {
                generation,
                seq,
                width,
                height,
                rgba,
            }));
        }
    }
    Ok(None)
}

fn publish(dir: &Path, id: (u64, u64), o: &Open, seq: u64) -> Result<bool> {
    verify(dir, id)?;
    let i = (seq - 1) % 3;
    let tmp = dir.join(format!("slot-{i}.tmp"));
    let dest = dir.join(format!("slot-{i}.fsbr"));
    let parent = checked(storage::session(dir))?;
    let mut file = checked(
        checked(storage::options())?
            .write(true)
            .create_new(true)
            .open(&tmp),
    )?;
    let result = (|| {
        checked(storage::checked_file(&tmp, &file, &parent))?.ok_or(BrowserHostError)?;
        platform::leaf(&tmp, &file)?;
        checked(file.write_all(&header(o.generation, seq, o.width, o.height)))?;
        let mut row = vec![0; o.width as usize * 4];
        for y in 0..o.height {
            for (x, p) in row.chunks_exact_mut(4).enumerate() {
                p.copy_from_slice(&[
                    (x as u8).wrapping_add(seq as u8),
                    (y as u8).wrapping_add(o.generation as u8),
                    (x + y as usize + 17) as u8,
                    255,
                ]);
            }
            checked(file.write_all(&row))?;
        }
        checked(file.flush())?;
        if checked(storage::checked_file(&tmp, &file, &parent))?
            != Some(48 + u64::from(o.width) * 4 * u64::from(o.height))
        {
            return Err(BrowserHostError);
        }
        drop(file);
        if let Some((f, _)) = checked(storage::open_slot(&dest, true))? {
            platform::leaf(&dest, &f)?
        }
        verify(dir, id)?;
        match fs::rename(&tmp, &dest) {
            Ok(()) => Ok(true),
            Err(e) if cfg!(windows) && matches!(e.raw_os_error(), Some(5 | 32 | 33)) => Ok(false),
            Err(_) => Err(BrowserHostError),
        }
    })();
    if !matches!(result, Ok(true)) && verify(dir, id).is_ok() {
        let _ = fs::remove_file(tmp);
    }
    result
}

pub fn serve() -> io::Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if !(3..=4).contains(&args.len())
        || args[0] != "--stdio"
        || args[1] != "--session-dir"
        || args.get(3).is_some_and(|v| v != "--synthetic")
    {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let synthetic = args.len() == 4;
    let dir = Path::new(&args[2]);
    let id = platform::directory(dir).map_err(io::Error::other)?;
    if fs::read_dir(dir)?.next().is_some() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut output = io::stdout().lock();
    let mut input = io::stdin().lock();
    let (mut next, mut hello, mut open, mut stop) = (1, false, None, false);
    let (mut seq, mut now, mut last) = (0, 0, None);
    while let Some(bytes) = wire::line(&mut input)? {
        let reply = wire::respond(&bytes, &mut next, synthetic, |action| match action {
            Action::Hello if !hello => {
                hello = true;
                Ok(Answer::Hello(synthetic))
            }
            Action::Ping if hello => Ok(Answer::Empty),
            Action::Shutdown if hello => {
                stop = true;
                Ok(Answer::Empty)
            }
            Action::Open(o) if hello && open.is_none() => {
                // Never initialize a WebView without an audited egress and mute boundary.
                if !synthetic {
                    return Err(Fault::Unavailable);
                }
                let generation = o.generation;
                open = Some(o);
                Ok(Answer::Opened(generation))
            }
            Action::Step(t) if open.is_some() => {
                let o = open.as_ref().ok_or(Fault::State)?;
                if t < now {
                    return Err(Fault::Params);
                }
                now = t;
                if last.is_none_or(|prev| t - prev >= 1_000_000_000u64.div_ceil(o.fps.into()))
                    && publish(dir, id, o, seq + 1).map_err(|_| Fault::Ring)?
                {
                    seq += 1;
                    last = Some(t);
                }
                Ok(Answer::Seq(seq))
            }
            Action::Crash if open.is_some() => std::process::exit(1),
            _ => Err(Fault::State),
        });
        writeln!(output, "{reply}")?;
        output.flush()?;
        if stop {
            break;
        }
    }
    Ok(())
}
