//! One writer, three immutable committed files. A reader keeps the selected
//! file open through unpacking, even if the writer wraps during a scan.
#![forbid(unsafe_code)]
use super::{TextureReceiver, TextureShareError as Error};
use crate::{NativeCaptureTarget, NativePixelFormat, RawFrameView};
use flat_core::game_capture::*;
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
#[cfg(windows)]
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::{
    fs::{self, File, Metadata, OpenOptions},
    io::{self, BufRead, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};

fn storage() -> Error {
    Error::Backend("game capture storage".into())
}
fn invalid() -> Error {
    Error::InvalidFrame("game capture slot".into())
}
fn local<T>(r: io::Result<T>) -> Result<T, Error> {
    r.map_err(|_| storage())
}
pub(crate) fn regular(m: &Metadata) -> bool {
    #[cfg(windows)]
    if m.file_attributes() & 0x400 != 0 {
        return false;
    }
    !m.is_symlink() && (m.is_file() || m.is_dir())
}
pub(crate) fn directory(p: &Path) -> Result<Metadata, Error> {
    if !p.is_absolute() {
        return Err(storage());
    }
    for part in p.ancestors() {
        let m = local(fs::symlink_metadata(part))?;
        if !m.is_dir() || !regular(&m) {
            return Err(storage());
        }
    }
    local(fs::symlink_metadata(p))
}
pub(crate) fn session(p: &Path) -> Result<Metadata, Error> {
    let m = directory(p)?;
    #[cfg(unix)]
    if m.mode() & 0o7077 != 0 {
        return Err(storage());
    }
    Ok(m)
}
pub(crate) fn verify_session(p: &Path) -> Result<(), Error> {
    session(p)?;
    #[cfg(windows)]
    acl(p, "directory")?;
    Ok(())
}

pub struct GameCaptureSessionDir {
    path: PathBuf,
}
impl GameCaptureSessionDir {
    pub fn create(root: &Path) -> Result<Self, Error> {
        let dir = Self { path: Self::create_path(root, "game")? };
        verify_session(&dir.path)?;
        Ok(dir)
    }
    pub(crate) fn create_path(root: &Path, kind: &str) -> Result<PathBuf, Error> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        directory(root)?;
        let root = local(root.canonicalize())?;
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|_| storage())?
            .as_nanos();
        let path = root.join(format!("flat-{kind}-{}-{stamp}-{n}", std::process::id()));
        #[cfg(unix)]
        local(fs::DirBuilder::new().mode(0o700).create(&path))?;
        #[cfg(windows)]
        acl(&path, "create")?;
        #[cfg(not(any(unix, windows)))]
        return Err(storage());
        Ok(path)
    }
    pub fn path(&self) -> &Path {
        &self.path
    }
}
impl Drop for GameCaptureSessionDir {
    fn drop(&mut self) {
        if session(&self.path).is_err() {
            return;
        }
        for i in 0..GAME_CAPTURE_RING_SLOTS {
            for ext in ["tmp", "fsgc"] {
                let _ = fs::remove_file(self.path.join(format!("slot-{i}.{ext}")));
            }
        }
        let _ = fs::remove_dir(&self.path);
    }
}
pub fn game_capture_helper_command(
    executable: &Path,
    dir: &GameCaptureSessionDir,
    synthetic: bool,
) -> Result<Command, Error> {
    let m = local(fs::symlink_metadata(executable))?;
    if !executable.is_absolute() || !regular(&m) || !m.is_file() {
        return Err(storage());
    }
    verify_session(dir.path())?;
    let mut cmd = Command::new(executable);
    flat_core::probe::apply_no_window(&mut cmd);
    cmd.arg("--stdio")
        .arg("--session-dir")
        .arg(dir.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    if synthetic {
        cmd.arg("--synthetic");
    }
    Ok(cmd)
}
pub(crate) fn options() -> Result<OpenOptions, Error> {
    #[cfg_attr(not(any(unix, windows)), allow(unused_mut))]
    let mut o = OpenOptions::new();
    #[cfg(unix)]
    {
        let flags = if cfg!(all(
            target_os = "linux",
            any(target_arch = "x86", target_arch = "x86_64")
        )) {
            0x20000 | 0x800
        } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
            0x8000 | 0x800
        } else if cfg!(target_os = "macos") {
            0x100 | 0x4
        } else {
            return Err(storage());
        };
        o.mode(0o600).custom_flags(flags);
    }
    #[cfg(windows)]
    o.custom_flags(0x00200000).share_mode(7);
    Ok(o)
}
pub(crate) fn check_leaf(m: &Metadata, _dir: &Metadata) -> Result<(), Error> {
    if !regular(m) || !m.is_file() {
        return Err(storage());
    }
    #[cfg(unix)]
    if m.mode() & 0o7177 != 0 || m.uid() != _dir.uid() || m.nlink() != 1 {
        return Err(storage());
    }
    Ok(())
}
pub(crate) fn checked_file(p: &Path, file: &File, dir: &Metadata) -> Result<Option<u64>, Error> {
    let opened = local(file.metadata())?;
    let current = local(fs::symlink_metadata(p))?;
    check_leaf(&current, dir)?;
    #[cfg(unix)]
    if (opened.dev(), opened.ino()) != (current.dev(), current.ino()) {
        return Ok(None);
    }
    check_leaf(&opened, dir)?;
    Ok(Some(opened.len()))
}
pub(crate) fn open_slot(path: &Path, writing: bool) -> Result<Option<(File, u64)>, Error> {
    let dir = session(path.parent().ok_or_else(storage)?)?;
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        m => check_leaf(&local(m)?, &dir)?,
    }
    let file = local(options()?.read(true).open(path))?;
    match checked_file(path, &file, &dir)? {
        Some(len) => Ok(Some((file, len))),
        None if writing => Err(storage()),
        None => Ok(None),
    }
}
fn index(seq: u64) -> usize {
    ((seq - 1) % GAME_CAPTURE_RING_SLOTS as u64) as usize
}
fn publish(
    dir: &Path,
    width: u32,
    height: u32,
    pixel_format: GamePixelFormat,
    seq: u64,
) -> Result<(), Error> {
    let stride = width.checked_mul(4).ok_or_else(invalid)?;
    let payload_len = u64::from(stride) * u64::from(height);
    let header = encode_game_capture_frame_header(&GameCaptureFrameHeader {
        width,
        height,
        pixel_format,
        frame_seq: seq,
        shared_handle: 0,
        flags: GAME_CAPTURE_FLAG_CPU_PAYLOAD,
        data_offset: 56,
        stride_bytes: stride,
        payload_len,
    })
    .map_err(|_| invalid())?;
    let format = pixel_format.into();
    commit_frame(dir, &header, seq, stride, height, format)
}
fn commit_frame(
    dir: &Path,
    header: &[u8],
    seq: u64,
    stride: u32,
    height: u32,
    format: GamePixelFormatV2,
) -> Result<(), Error> {
    let payload_len = u64::from(stride) * u64::from(height);
    let i = index(seq);
    let dest = dir.join(format!("slot-{i}.fsgc"));
    let tmp = dir.join(format!("slot-{i}.tmp"));
    let parent = session(dir)?;
    let mut file = local(options()?.create_new(true).write(true).open(&tmp))?;
    let commit = || -> Result<(), Error> {
        checked_file(&tmp, &file, &parent)?.ok_or_else(storage)?;
        #[cfg(windows)]
        acl(&tmp, "slot")?;
        local(file.write_all(header))?;
        let mut row = vec![0; stride as usize];
        for y in 0..height {
            for (x, px) in row
                .chunks_exact_mut(format.bytes_per_pixel() as usize)
                .enumerate()
            {
                match format {
                    GamePixelFormatV2::Rgb10a2Unorm => {
                        let code = [0u32, 497, 594, 769, 923, 1023][x % 6];
                        px.copy_from_slice(
                            &(code | (code << 10) | (code << 20) | (3 << 30)).to_le_bytes(),
                        );
                    }
                    GamePixelFormatV2::Rgba16Float => {
                        let half = [0u16, 0x3c00, 0x4113, 0x4a40, 0x5240, 0x57d0][x % 6];
                        for (pair, value) in px.chunks_exact_mut(2).zip([half, half, half, 0x3c00])
                        {
                            pair.copy_from_slice(&value.to_le_bytes())
                        }
                    }
                    _ => {
                        px.copy_from_slice(&[
                            (seq as u8).wrapping_add(x as u8),
                            0x40u8.wrapping_add(y as u8),
                            0xc0,
                            0xff,
                        ]);
                        if format == GamePixelFormatV2::Bgra8 {
                            px.swap(0, 2)
                        }
                    }
                }
            }
            local(file.write_all(&row))?;
        }
        local(file.flush())?;
        if checked_file(&tmp, &file, &parent)? != Some(payload_len + header.len() as u64) {
            return Err(storage());
        }
        drop(file);
        if open_slot(&dest, true)?.is_some() {
            #[cfg(windows)]
            acl(&dest, "slot")?;
        }
        local(fs::rename(&tmp, &dest))
    };
    let result = commit();
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

fn cpu_header(
    bytes: &[u8],
    len: u64,
    slot: usize,
) -> Result<GameCaptureFrameHeader, GameCaptureFrameError> {
    let h = decode_game_capture_frame_header(bytes, len)?;
    if index(h.frame_seq) != slot {
        return Err(GameCaptureFrameError::Sequence);
    }
    if h.flags == GAME_CAPTURE_FLAG_DX11_HANDLE {
        return Err(GameCaptureFrameError::UnsupportedHandle);
    }
    Ok(h)
}

pub struct GameCaptureReceiver {
    dir: PathBuf,
    cursor: u64,
    v2: bool,
    info: Option<GameCaptureV2FrameInfo>,
}
struct Candidate {
    file: File,
    h: CpuLayout,
}

#[derive(Clone, Copy)]
struct CpuLayout {
    width: u32,
    height: u32,
    stride_bytes: u32,
    frame_seq: u64,
    pixel_format: GamePixelFormatV2,
    info: Option<GameCaptureV2FrameInfo>,
}
impl Candidate {
    fn unpack(mut self) -> Result<Vec<u8>, Error> {
        let tight = self.h.width as usize * 4;
        let size = tight
            .checked_mul(self.h.height as usize)
            .ok_or_else(invalid)?;
        let mut pixels = Vec::new();
        pixels.try_reserve_exact(size).map_err(|_| invalid())?;
        pixels.resize(size, 0);
        if let Some(info) = self
            .h
            .info
            .filter(|v| v.color_space != GameColorSpace::SdrSrgb)
        {
            let h = self.h;
            let mut input = vec![0; h.stride_bytes as usize];
            for row in pixels.chunks_exact_mut(tight) {
                self.file.read_exact(&mut input).map_err(|_| invalid())?;
                for (px, src) in row
                    .chunks_exact_mut(4)
                    .zip(input.chunks_exact(h.pixel_format.bytes_per_pixel() as usize))
                {
                    px.copy_from_slice(
                        &tone_map_game_hdr_pixel(
                            h.pixel_format,
                            info.color_space,
                            src,
                            info.sdr_white_nits.ok_or_else(invalid)?,
                        )
                        .map_err(|_| invalid())?,
                    );
                }
            }
            return Ok(pixels);
        }
        let mut padding = [0; 256];
        for row in pixels.chunks_exact_mut(tight) {
            self.file.read_exact(row).map_err(|_| invalid())?;
            self.file
                .read_exact(&mut padding[..self.h.stride_bytes as usize - tight])
                .map_err(|_| invalid())?;
            if self.h.pixel_format == GamePixelFormatV2::Bgra8 {
                for p in row.chunks_exact_mut(4) {
                    p.swap(0, 2)
                }
            }
        }
        Ok(pixels)
    }
}
impl GameCaptureReceiver {
    pub fn open(session_dir: &Path, last_delivered: u64) -> Result<Self, Error> {
        verify_session(session_dir)?;
        Ok(Self {
            dir: session_dir.into(),
            cursor: last_delivered,
            v2: false,
            info: None,
        })
    }
    pub fn open_v2(session_dir: &Path, last_delivered: u64) -> Result<Self, Error> {
        Ok(Self {
            v2: true,
            ..Self::open(session_dir, last_delivered)?
        })
    }
    pub fn last_v2_frame_info(&self) -> Option<GameCaptureV2FrameInfo> {
        self.info
    }
    fn candidate(&self, i: usize) -> Result<Option<Candidate>, Error> {
        let path = self.dir.join(format!("slot-{i}.fsgc"));
        let Some((mut file, len)) = open_slot(&path, false)? else {
            return Ok(None);
        };
        let h = if self.v2 {
            let mut bytes = [0; GAME_CAPTURE_FRAME_HEADER_BYTES_V2];
            file.read_exact(&mut bytes).map_err(|_| invalid())?;
            let h = decode_game_capture_frame_header_v2(&bytes, len)
                .and_then(|h| {
                    if h.flags != GAME_CAPTURE_FLAG_CPU_PAYLOAD {
                        Err(GameCaptureFrameErrorV2::UnsupportedHandle)
                    } else if index(h.frame_seq) != i {
                        Err(GameCaptureFrameErrorV2::Sequence)
                    } else {
                        Ok(h)
                    }
                })
                .map_err(|_| invalid())?;
            CpuLayout {
                width: h.width,
                height: h.height,
                frame_seq: h.frame_seq,
                stride_bytes: h.stride_bytes,
                pixel_format: h.pixel_format,
                info: Some(GameCaptureV2FrameInfo {
                    frame_seq: h.frame_seq,
                    graphics_api: h.graphics_api,
                    color_space: h.color_space,
                    sdr_white_nits: (h.color_space != GameColorSpace::SdrSrgb)
                        .then_some(h.sdr_white_nits),
                }),
            }
        } else {
            let mut bytes = [0; GAME_CAPTURE_FRAME_HEADER_BYTES];
            file.read_exact(&mut bytes).map_err(|_| invalid())?;
            let h = cpu_header(&bytes, len, i).map_err(|_| invalid())?;
            CpuLayout {
                width: h.width,
                height: h.height,
                frame_seq: h.frame_seq,
                stride_bytes: h.stride_bytes,
                pixel_format: h.pixel_format.into(),
                info: None,
            }
        };
        if h.frame_seq <= self.cursor {
            return Ok(None);
        }
        #[cfg(windows)]
        acl(&path, "slot")?;
        Ok(Some(Candidate { file, h }))
    }
}
impl TextureReceiver for GameCaptureReceiver {
    fn receive(
        &mut self,
        timeout: Duration,
        f: &mut dyn FnMut(&RawFrameView<'_>),
    ) -> Result<bool, Error> {
        let start = Instant::now();
        loop {
            let mut candidates = Vec::new();
            let mut errors = std::array::from_fn::<_, GAME_CAPTURE_RING_SLOTS, _>(|_| None);
            for (i, e) in errors.iter_mut().enumerate() {
                match self.candidate(i) {
                    Ok(Some(c)) => candidates.push(c),
                    Ok(None) => (),
                    Err(err) => *e = Some(err),
                }
            }
            candidates.sort_unstable_by_key(|c| std::cmp::Reverse(c.h.frame_seq));
            for c in candidates {
                let h = c.h;
                match c.unpack() {
                    Ok(data) => {
                        f(&RawFrameView {
                            width: h.width,
                            height: h.height,
                            stride: h.width as usize * 4,
                            format: NativePixelFormat::Rgba8,
                            data: &data,
                        });
                        self.cursor = h.frame_seq;
                        self.info = h.info;
                        return Ok(true);
                    }
                    Err(err) => errors[index(h.frame_seq)] = Some(err),
                }
            }
            if let Some(err) = errors.into_iter().flatten().next() {
                return Err(err);
            }
            let left = timeout.saturating_sub(start.elapsed());
            if left.is_zero() {
                return Ok(false);
            }
            std::thread::sleep(left.min(Duration::from_millis(5)));
        }
    }
}

use GameCaptureHelperPhase as Phase;
use GameCaptureRpcCall as Call;
use GameCaptureRpcError as RpcError;
use GameCaptureRpcResult as Reply;
struct Helper {
    dir: PathBuf,
    synthetic: bool,
    v2: bool,
    phase: Option<Phase>,
    sequence: u64,
    latest: u64,
}
impl Helper {
    fn execute(&mut self, call: Call) -> Result<Reply, RpcError> {
        match call {
            Call::Hello { protocol_version } => {
                if protocol_version
                    != if self.v2 {
                        GAME_CAPTURE_WIRE_VERSION_V2
                    } else {
                        GAME_CAPTURE_WIRE_VERSION
                    }
                {
                    return Err(RpcError::UnsupportedVersion);
                }
                self.phase = Some(Phase::Ready);
                Ok(Reply::Hello {
                    synthetic: self.synthetic,
                })
            }
            Call::AttachTarget { target } => match target {
                GameCaptureHelperTarget::Synthetic if self.synthetic => {
                    self.phase = Some(Phase::Attached);
                    Ok(Reply::AttachTarget)
                }
                GameCaptureHelperTarget::Window { source_spec }
                    if !self.synthetic
                        && matches!(
                            NativeCaptureTarget::parse(&source_spec),
                            Ok(NativeCaptureTarget::WgcWindow { .. })
                        ) =>
                {
                    Err(RpcError::UnsignedHook)
                }
                _ => Err(RpcError::InvalidParams),
            },
            Call::PublishSyntheticFrame {
                width,
                height,
                pixel_format,
            } => {
                let frame_seq = self.sequence.checked_add(1).ok_or(RpcError::Transport)?;
                publish(&self.dir, width, height, pixel_format, frame_seq)
                    .map_err(|_| RpcError::Transport)?;
                self.sequence = frame_seq;
                self.latest = frame_seq;
                Ok(Reply::PublishSyntheticFrame { frame_seq })
            }
            Call::Status => Ok(Reply::Status {
                phase: self.phase.ok_or(RpcError::InvalidState)?,
                frame_seq: self.latest,
            }),
            Call::Detach => {
                self.phase = Some(Phase::Ready);
                self.latest = 0;
                Ok(Reply::Detach)
            }
            Call::Shutdown => Ok(Reply::Shutdown),
        }
    }
    fn execute_v2(&mut self, call: GameCaptureRpcCallV2) -> Result<Reply, RpcError> {
        match call {
            GameCaptureRpcCallV2::Common(call) => self.execute(call),
            GameCaptureRpcCallV2::Publish(frame) => {
                let frame_seq = self.sequence.checked_add(1).ok_or(RpcError::Transport)?;
                let h = frame.header(frame_seq)?;
                let bytes =
                    encode_game_capture_frame_header_v2(&h).map_err(|_| RpcError::Transport)?;
                commit_frame(
                    &self.dir,
                    &bytes,
                    frame_seq,
                    h.stride_bytes,
                    h.height,
                    h.pixel_format,
                )
                .map_err(|_| RpcError::Transport)?;
                self.sequence = frame_seq;
                self.latest = frame_seq;
                Ok(Reply::PublishSyntheticFrame { frame_seq })
            }
        }
    }
    fn serve(&mut self) -> io::Result<u8> {
        let mut input = io::stdin().lock();
        let mut output = io::stdout().lock();
        let mut prior = 0;
        let mut line = Vec::with_capacity(GAME_CAPTURE_RPC_MAX_LINE_BYTES + 2);
        loop {
            line.clear();
            if input
                .by_ref()
                .take((GAME_CAPTURE_RPC_MAX_LINE_BYTES + 2) as u64)
                .read_until(b'\n', &mut line)?
                == 0
            {
                return Ok(0);
            }
            let request = if self.v2 {
                decode_game_capture_request_v2(&line, Some((prior, self.phase)))
                    .map(|r| (r.id, self.execute_v2(r.call)))
            } else {
                decode_game_capture_helper_request(&line, prior, self.phase)
                    .map(|r| (r.id, self.execute(r.call)))
            };
            let reply = match request {
                Ok((id, result)) => GameCaptureRpcReply {
                    id: Some(id),
                    result,
                },
                Err(e) => GameCaptureRpcReply {
                    id: e.id,
                    result: Err(e.error),
                },
            };
            prior = reply.id.unwrap_or(prior);
            let encode = if self.v2 {
                encode_game_capture_reply_v2
            } else {
                encode_game_capture_reply
            };
            let Ok(bytes) = encode(&reply) else {
                return Ok(1);
            };
            output.write_all(&bytes)?;
            output.flush()?;
            match reply.result {
                Ok(Reply::Shutdown) => return Ok(0),
                Err(
                    RpcError::InvalidRequest
                    | RpcError::Transport
                    | RpcError::UnsupportedVersion
                    | RpcError::ParseError,
                ) => return Ok(1),
                _ => (),
            }
        }
    }
}
#[doc(hidden)]
pub fn run_game_capture_helper() -> u8 {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if !(3..=5).contains(&args.len())
        || args.get(4).is_some_and(|x| x != "--wire-v2")
        || args[0] != "--stdio"
        || args[1] != "--session-dir"
        || args.get(3).is_some_and(|x| x != "--synthetic")
    {
        return 2;
    }
    let dir = PathBuf::from(&args[2]);
    if verify_session(&dir).is_err() || fs::read_dir(&dir).map_or(true, |mut d| d.next().is_some())
    {
        return 2;
    }
    Helper {
        dir,
        synthetic: args.len() >= 4,
        v2: args.len() == 5,
        phase: None,
        sequence: 0,
        latest: 0,
    }
    .serve()
    .unwrap_or(1)
}

#[cfg(windows)]
pub(crate) fn acl(path: &Path, action: &str) -> Result<(), Error> {
    crate::game_windows::acl(path, action)
        .then_some(())
        .ok_or_else(storage)
}
