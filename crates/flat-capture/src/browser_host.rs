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
    pub fn same(p: &Path, file: &File) -> Result<bool> {
        match checked(storage::options())?.read(true).open(p) {
            Ok(other) => Ok(identity(file, false)? == identity(&other, true)?),
            Err(e) if e.kind() == io::ErrorKind::NotFound || sharing(&e) => Ok(false),
            Err(_) => Err(BrowserHostError),
        }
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
        for (prefix, count, suffix) in [("slot", 3, "fsbr"), ("audio", 8, "fsba")] {
            for i in 0..count {
                for ext in [suffix, "tmp"] {
                    let path = self.path.join(format!("{prefix}-{i}.{ext}"));
                    if let Ok(Some((f, _))) = storage::open_slot(&path, true) {
                        if platform::leaf(&path, &f).is_ok() && self.verify().is_ok() {
                            let _ = fs::remove_file(path);
                        }
                    }
                }
            }
        }
        if self.verify().is_ok() {
            let _ = fs::remove_dir(&self.path);
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum BrowserVideoFormat {
    Opaque = 1,
    Premultiplied = 2,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrowserRingReadPoint {
    BeforeOpen,
    AfterOpen,
    BeforePayload,
}
type Hook = Box<dyn FnMut(BrowserRingReadPoint, &Path)>;
thread_local! {static HOOK:std::cell::RefCell<Option<Hook>>=const{std::cell::RefCell::new(None)};}
#[doc(hidden)]
pub fn with_browser_ring_read_hook_for_test<R>(
    hook: impl FnMut(BrowserRingReadPoint, &Path) + 'static,
    read: impl FnOnce() -> R,
) -> R {
    struct Restore(Option<Hook>);
    impl Drop for Restore {
        fn drop(&mut self) {
            HOOK.replace(self.0.take());
        }
    }
    let _guard = Restore(HOOK.replace(Some(Box::new(hook))));
    read()
}
fn point(at: BrowserRingReadPoint, p: &Path) {
    HOOK.with_borrow_mut(|h| {
        if let Some(f) = h {
            f(at, p)
        }
    })
}

fn candidate(p: &Path, id: (u64, u64)) -> Result<Option<(File, u64)>> {
    let dir = p.parent().ok_or(BrowserHostError)?;
    let parent = checked(storage::session(dir))?;
    let valid_path = || -> Result<bool> {
        let m = match fs::symlink_metadata(p) {
            Ok(m) => m,
            Err(e) if e.kind() == io::ErrorKind::NotFound || sharing(&e) => return Ok(false),
            Err(_) => return Err(BrowserHostError),
        };
        checked(storage::check_leaf(&m, &parent))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if m.mode() & 0o7777 != 0o600 {
                return Err(BrowserHostError);
            }
        }
        Ok(true)
    };
    if !valid_path()? {
        return Ok(None);
    }
    point(BrowserRingReadPoint::BeforeOpen, p);
    verify(dir, id)?;
    let Ok(file) = checked(storage::options())?.read(true).open(p) else {
        valid_path()?;
        return Ok(None);
    };
    point(BrowserRingReadPoint::AfterOpen, p);
    verify(dir, id)?;
    if !valid_path()? {
        return Ok(None);
    }
    let len = match storage::checked_file(p, &file, &parent) {
        Ok(Some(n)) => n,
        Ok(None) => return Ok(None),
        Err(_) if !valid_path()? => return Ok(None),
        Err(_) => return Err(BrowserHostError),
    };
    #[cfg(windows)]
    if !platform::same(p, &file)? {
        return Ok(None);
    }
    let result = platform::leaf(p, &file);
    #[cfg(windows)]
    if !platform::same(p, &file)? {
        return Ok(None);
    }
    result?;
    Ok(Some((file, len)))
}
fn sharing(e: &io::Error) -> bool {
    cfg!(windows) && matches!(e.raw_os_error(), Some(32 | 33))
}

#[derive(Debug, Clone, PartialEq)]
pub struct BrowserPcmBlock {
    pub generation: u64,
    pub epoch: u64,
    pub seq: u64,
    pub samples: Vec<f32>,
}
fn pcm_header(g: u64, e: u64, s: u64, n: u32) -> [u8; 48] {
    let mut b = [0; 48];
    b[..8].copy_from_slice(b"FSBA\x01\x00\x30\x00");
    b[8..16].copy_from_slice(&g.to_le_bytes());
    b[16..24].copy_from_slice(&e.to_le_bytes());
    b[24..32].copy_from_slice(&s.to_le_bytes());
    b[32..36].copy_from_slice(&48000u32.to_le_bytes());
    b[36] = 2;
    b[38] = 1;
    b[40..44].copy_from_slice(&n.to_le_bytes());
    b[44..].copy_from_slice(&(n * 8).to_le_bytes());
    b
}
pub fn read_browser_pcm(
    dir: &Path,
    generation: u64,
    epoch: u64,
    last_seq: u64,
) -> Result<Vec<BrowserPcmBlock>> {
    let id = platform::directory(dir)?;
    let mut blocks = Vec::new();
    for i in 0..8 {
        let p = dir.join(format!("audio-{i}.fsba"));
        let Some((mut file, len)) = candidate(&p, id)? else {
            continue;
        };
        let mut b = [0; 48];
        if !(56..=3888).contains(&len) || file.read_exact(&mut b).is_err() {
            continue;
        }
        let seq = u64::from_le_bytes(b[24..32].try_into().unwrap());
        let n = u32::from_le_bytes(b[40..44].try_into().unwrap());
        if ![generation, epoch, seq]
            .into_iter()
            .all(|v| (1..=MAX).contains(&v))
            || seq <= last_seq
            || (seq - 1) % 8 != i
            || !(1..=480).contains(&n)
            || len != 48 + u64::from(n) * 8
            || b != pcm_header(generation, epoch, seq, n)
        {
            continue;
        }
        point(BrowserRingReadPoint::BeforePayload, &p);
        verify(dir, id)?;
        let mut data = vec![0; n as usize * 8];
        if file.read_exact(&mut data).is_err() || !file.metadata().is_ok_and(|m| m.len() == len) {
            continue;
        }
        let samples = data
            .chunks_exact(4)
            .map(|v| {
                let x = f32::from_le_bytes(v.try_into().unwrap());
                if x.is_normal() {
                    x.clamp(-1., 1.)
                } else {
                    0.
                }
            })
            .collect();
        blocks.push(BrowserPcmBlock {
            generation,
            epoch,
            seq,
            samples,
        });
    }
    verify(dir, id)?;
    blocks.sort_by_key(|b| b.seq);
    if let Some(i) = blocks.windows(2).rposition(|p| p[0].seq + 1 != p[1].seq) {
        blocks.drain(..=i);
    }
    Ok(blocks)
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
fn header(g: u64, s: u64, w: u32, h: u32, format: u32) -> [u8; 48] {
    let mut b = [0; 48];
    b[..8].copy_from_slice(b"FSBR\x01\x00\x30\x00");
    b[8..16].copy_from_slice(&g.to_le_bytes());
    b[16..24].copy_from_slice(&s.to_le_bytes());
    b[24..28].copy_from_slice(&w.to_le_bytes());
    b[28..32].copy_from_slice(&h.to_le_bytes());
    b[32..36].copy_from_slice(&(w * 4).to_le_bytes());
    b[36] = format as u8;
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
    read_browser_frame_with_format(
        dir,
        generation,
        width,
        height,
        last_seq,
        BrowserVideoFormat::Opaque,
    )
}
pub fn read_browser_frame_with_format(
    dir: &Path,
    generation: u64,
    width: u32,
    height: u32,
    last_seq: u64,
    format: BrowserVideoFormat,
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
        let Some((mut file, len)) = candidate(&p, id)? else {
            continue;
        };

        let mut b = [0; 48];
        if len != size + 48 || file.read_exact(&mut b).is_err() {
            continue;
        }
        let seq = u64::from_le_bytes(b[16..24].try_into().unwrap());
        if seq > last_seq
            && seq <= MAX
            && (seq - 1) % 3 == i
            && b == header(generation, seq, width, height, format as u32)
        {
            candidates.push((seq, file, p))
        }
    }
    verify(dir, id)?;
    candidates.sort_by_key(|(seq, _, _)| *seq);
    while let Some((seq, mut file, p)) = candidates.pop() {
        point(BrowserRingReadPoint::BeforePayload, &p);
        verify(dir, id)?;
        let mut rgba = vec![0; checked(usize::try_from(size))?];
        if file.read_exact(&mut rgba).is_ok()
            && file.metadata().is_ok_and(|m| m.len() == size + 48)
            && rgba.chunks_exact(4).all(|p| match format {
                BrowserVideoFormat::Opaque => p[3] == 255,
                BrowserVideoFormat::Premultiplied => p[..3].iter().all(|&c| c <= p[3]),
            })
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
    verify(dir, id)?;
    Ok(None)
}

fn publish(dir: &Path, id: (u64, u64), o: &Open, seq: u64) -> Result<bool> {
    let i = (seq - 1) % 3;
    let delta = if o.css.is_empty() {
        [0; 4]
    } else {
        o.css
            .bytes()
            .fold(2166136261u32, |h, b| {
                (h ^ u32::from(b)).wrapping_mul(16777619)
            })
            .to_le_bytes()
    };
    commit(
        dir,
        id,
        format!("slot-{i}"),
        "fsbr",
        48 + u64::from(o.width) * 4 * u64::from(o.height),
        |file| {
            checked(file.write_all(&header(
                o.generation,
                seq,
                o.width,
                o.height,
                o.video_format,
            )))?;
            let mut row = vec![0; o.width as usize * 4];
            for y in 0..o.height {
                for (x, p) in row.chunks_exact_mut(4).enumerate() {
                    p.copy_from_slice(&[
                        (x as u8).wrapping_add(seq as u8),
                        (y as u8).wrapping_add(o.generation as u8),
                        (x + y as usize + 17) as u8,
                        255,
                    ]);
                    if o.video_format == 2 {
                        let v = x % 4;
                        let a = [0u8, 64, 128, 255][v].wrapping_add(if matches!(v, 1 | 2) {
                            delta[3]
                        } else {
                            0
                        });
                        p[3] = a;
                        for j in 0..3 {
                            p[j] = ((u16::from(p[j].wrapping_add(delta[j])) * u16::from(a) + 127)
                                / 255) as u8;
                        }
                    }
                }
                checked(file.write_all(&row))?;
            }
            Ok(())
        },
    )
}
fn publish_audio(dir: &Path, id: (u64, u64), g: u64, e: u64, s: u64) -> Result<bool> {
    commit(
        dir,
        id,
        format!("audio-{}", (s - 1) % 8),
        "fsba",
        3888,
        |file| {
            let left = if s % 2 == 1 { 0.25f32 } else { -0.25 };
            checked(file.write_all(&pcm_header(g, e, s, 480)))?;
            checked(
                file.write_all(
                    &[left.to_le_bytes(), (-left / 2.).to_le_bytes()]
                        .concat()
                        .repeat(480),
                ),
            )
        },
    )
}
fn commit(
    dir: &Path,
    id: (u64, u64),
    stem: String,
    ext: &str,
    len: u64,
    write: impl FnOnce(&mut File) -> Result<()>,
) -> Result<bool> {
    verify(dir, id)?;
    let tmp = dir.join(format!("{stem}.tmp"));
    let dest = dir.join(format!("{stem}.{ext}"));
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
        write(&mut file)?;
        checked(file.flush())?;
        if checked(storage::checked_file(&tmp, &file, &parent))? != Some(len) {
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
    let mut active = true;
    let (mut epoch, mut enabled, mut audio_seq, mut audio_now, mut audio_last) =
        (0, false, 0, 0, None);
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
            Action::Visibility(value) if open.as_ref().is_some_and(|o| o.video_format == 2) => {
                active = value;
                Ok(Answer::Empty)
            }
            Action::Gate(e, on) if open.as_ref().is_some_and(|o| o.audio_ring) => {
                if e <= epoch {
                    return Err(Fault::Params);
                }
                (epoch, enabled, audio_seq, audio_now, audio_last) = (e, on, 0, 0, None);
                Ok(Answer::Epoch(e))
            }
            Action::AudioStep(t) if open.as_ref().is_some_and(|o| o.audio_ring) => {
                if t < audio_now {
                    return Err(Fault::Params);
                }
                audio_now = t;
                if enabled && audio_last.is_none_or(|prev| t - prev >= 10_000_000) {
                    if audio_seq >= MAX {
                        return Err(Fault::Host);
                    }
                    if publish_audio(
                        dir,
                        id,
                        open.as_ref().ok_or(Fault::State)?.generation,
                        epoch,
                        audio_seq + 1,
                    )
                    .map_err(|_| Fault::Ring)?
                    {
                        audio_seq += 1;
                        audio_last = Some(t);
                    }
                }
                Ok(Answer::Seq(audio_seq))
            }
            Action::Step(t) if open.is_some() => {
                let o = open.as_ref().ok_or(Fault::State)?;
                if t < now {
                    return Err(Fault::Params);
                }
                now = t;
                if seq >= MAX {
                    return Err(Fault::Host);
                }
                if active
                    && last.is_none_or(|prev| t - prev >= 1_000_000_000u64.div_ceil(o.fps.into()))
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
