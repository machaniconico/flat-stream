//! Process and pipe ownership for Windows FFmpeg sessions.
//! All kernel objects are non-inheritable. Only Command's Stdio duplicates
//! cross the process boundary.
use super::{
    spawn_error, win_plan::*, FfmpegConfig, FfmpegOutput, OutputError, OutputStats, OutputTarget,
};
use std::{
    ffi::c_void,
    fs::{File, OpenOptions},
    io::{self, Read},
    mem::size_of,
    os::windows::{
        fs::OpenOptionsExt,
        io::{AsHandle, AsRawHandle, FromRawHandle, OwnedHandle},
        process::CommandExt,
    },
    path::Path,
    process::{Child, Command, Stdio},
    ptr::{null, null_mut},
    sync::{
        atomic::{AtomicU64, AtomicUsize, Ordering},
        mpsc, Arc, Mutex, Weak,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

type Handle = *mut c_void;
#[repr(C)]
struct SecurityAttributes {
    size: u32,
    descriptor: Handle,
    inherit: i32,
}
#[repr(C)]
struct Overlapped {
    internal: usize,
    high: usize,
    offset: [u32; 2],
    event: Handle,
}
#[repr(C)]
#[derive(Default)]
struct JobLimits {
    times: [i64; 2],
    flags: u32,
    min: usize,
    max: usize,
    active: u32,
    affinity: usize,
    priority: u32,
    scheduling: u32,
    counters: [u64; 6],
    memory: [usize; 4],
}
#[repr(C)]
#[derive(Default)]
struct JobAccounting {
    times: [i64; 4],
    faults: u32,
    total: u32,
    active: u32,
    terminated: u32,
}
#[repr(C)]
#[derive(Default)]
struct ThreadEntry {
    size: u32,
    usage: u32,
    id: u32,
    pid: u32,
    base: i32,
    delta: i32,
    flags: u32,
}
#[repr(C)]
#[derive(Default)]
struct FileIdInfo {
    volume: u64,
    id: [u8; 16],
}
#[repr(C)]
#[derive(Default)]
struct FileInfo {
    attributes: u32,
    times: [u32; 6],
    volume: u32,
    size: [u32; 2],
    links: u32,
    high: u32,
    low: u32,
}

#[link(name = "kernel32")]
extern "system" {
    fn CreateNamedPipeW(
        name: *const u16,
        access: u32,
        mode: u32,
        instances: u32,
        out: u32,
        input: u32,
        timeout: u32,
        attrs: *const SecurityAttributes,
    ) -> Handle;
    fn CreateEventW(attrs: Handle, manual: i32, initial: i32, name: *const u16) -> Handle;
    fn ConnectNamedPipe(pipe: Handle, op: *mut Overlapped) -> i32;
    fn WriteFile(
        file: Handle,
        data: *const u8,
        len: u32,
        written: *mut u32,
        op: *mut Overlapped,
    ) -> i32;
    fn GetOverlappedResult(file: Handle, op: *mut Overlapped, count: *mut u32, wait: i32) -> i32;
    fn CancelIoEx(file: Handle, op: *const Overlapped) -> i32;
    fn WaitForSingleObject(handle: Handle, timeout: u32) -> u32;
    fn GetNamedPipeClientProcessId(pipe: Handle, pid: *mut u32) -> i32;
    fn GetCurrentProcess() -> Handle;
    fn OpenProcess(access: u32, inherit: i32, pid: u32) -> Handle;
    fn IsProcessInJob(process: Handle, job: Handle, result: *mut i32) -> i32;
    fn CreateJobObjectW(attrs: Handle, name: *const u16) -> Handle;
    fn SetInformationJobObject(job: Handle, class: u32, info: *const JobLimits, len: u32) -> i32;
    fn AssignProcessToJobObject(job: Handle, process: Handle) -> i32;
    fn QueryInformationJobObject(
        job: Handle,
        class: u32,
        info: *mut JobAccounting,
        len: u32,
        returned: *mut u32,
    ) -> i32;
    fn TerminateJobObject(job: Handle, code: u32) -> i32;
    fn CreateToolhelp32Snapshot(flags: u32, pid: u32) -> Handle;
    fn Thread32First(snapshot: Handle, entry: *mut ThreadEntry) -> i32;
    fn Thread32Next(snapshot: Handle, entry: *mut ThreadEntry) -> i32;
    fn OpenThread(access: u32, inherit: i32, id: u32) -> Handle;
    fn ResumeThread(thread: Handle) -> u32;
    fn GetFileInformationByHandleEx(
        file: Handle,
        class: u32,
        info: *mut FileIdInfo,
        size: u32,
    ) -> i32;
    fn GetFileInformationByHandle(file: Handle, info: *mut FileInfo) -> i32;
    fn SetFileInformationByHandle(file: Handle, class: u32, info: *const i32, size: u32) -> i32;
}
#[link(name = "advapi32")]
extern "system" {
    fn OpenProcessToken(process: Handle, access: u32, token: *mut Handle) -> i32;
    fn GetTokenInformation(
        token: Handle,
        class: u32,
        info: Handle,
        len: u32,
        needed: *mut u32,
    ) -> i32;
    fn InitializeAcl(acl: Handle, size: u32, revision: u32) -> i32;
    fn AddAccessAllowedAce(acl: Handle, revision: u32, mask: u32, sid: Handle) -> i32;
    fn InitializeSecurityDescriptor(sd: Handle, revision: u32) -> i32;
    fn SetSecurityDescriptorDacl(sd: Handle, present: i32, acl: Handle, defaulted: i32) -> i32;
}
#[link(name = "bcrypt")]
extern "system" {
    fn BCryptGenRandom(provider: Handle, buf: *mut u8, len: u32, flags: u32) -> i32;
}

fn check(ok: i32) -> io::Result<()> {
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}
// Only called with fresh handles owned by the caller (never pseudo-handles).
unsafe fn own(h: Handle) -> io::Result<OwnedHandle> {
    if h.is_null() || h as isize == -1 {
        Err(io::Error::last_os_error())
    } else {
        Ok(unsafe { OwnedHandle::from_raw_handle(h) })
    }
}
fn io_error(stream: &'static str) -> impl FnOnce(io::Error) -> OutputError {
    move |source| OutputError::Io { stream, source }
}
fn failed(status: impl ToString, stderr: String) -> OutputError {
    OutputError::FfmpegFailed {
        status: status.to_string(),
        stderr,
    }
}

pub(super) fn identity(f: &File) -> Option<FileIdentity> {
    let mut id = FileIdInfo::default();
    let mut info = FileInfo::default();
    const FILE_ID_INFO: u32 = 18;
    unsafe {
        if GetFileInformationByHandleEx(
            f.as_raw_handle(),
            FILE_ID_INFO,
            &mut id,
            size_of::<FileIdInfo>() as u32,
        ) != 0
        {
            Some(FileIdentity {
                volume: id.volume,
                id: u128::from_le_bytes(id.id),
            })
        } else if GetFileInformationByHandle(f.as_raw_handle(), &mut info) != 0 {
            Some(FileIdentity {
                volume: info.volume.into(),
                id: (u128::from(info.high) << 32) | u128::from(info.low),
            })
        } else {
            None
        }
    }
}
pub(super) fn matches_identity(path: &Path, id: FileIdentity) -> bool {
    match OpenOptions::new()
        .access_mode(0x80)
        .share_mode(7)
        .open(path)
    {
        Ok(f) => identity(&f) == Some(id),
        Err(e) => e.kind() != io::ErrorKind::NotFound,
    }
}
fn open_output(path: &Path) -> io::Result<(Option<FileIdentity>, bool)> {
    let (file, created) = match OpenOptions::new().write(true).create_new(true).open(path) {
        Ok(f) => (f, true),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            (OpenOptions::new().write(true).open(path)?, false)
        }
        Err(e) => return Err(e),
    };
    Ok((identity(&file), created))
}
pub(super) fn rollback(path: &Path, recorded: Option<FileIdentity>, created: bool) {
    if !created || recorded.is_none() {
        return;
    }
    // DELETE | FILE_READ_ATTRIBUTES, sharing read, write and delete.
    let Ok(file) = OpenOptions::new()
        .access_mode(0x10080)
        .share_mode(7)
        .open(path)
    else {
        return;
    };
    let Ok(meta) = file.metadata() else { return };
    if may_delete_on_rollback(created, recorded, identity(&file), meta.len()) {
        unsafe {
            const FILE_DISPOSITION_INFO: u32 = 4;
            SetFileInformationByHandle(file.as_raw_handle(), FILE_DISPOSITION_INFO, &1, 4);
        }
    }
}

// TOKEN_GROUPS starts with a DWORD padded to pointer alignment. TOKEN_USER
// starts directly with SID_AND_ATTRIBUTES. Keep the returned SID in its buffer.
fn token_sid(token: &OwnedHandle, logon: bool) -> io::Result<Vec<usize>> {
    let class = if logon { 28 } else { 1 };
    let mut size = 0;
    unsafe {
        GetTokenInformation(token.as_raw_handle(), class, null_mut(), 0, &mut size);
    }
    if size == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut data = vec![0usize; (size as usize).div_ceil(size_of::<usize>())];
    unsafe {
        check(GetTokenInformation(
            token.as_raw_handle(),
            class,
            data.as_mut_ptr().cast(),
            size,
            &mut size,
        ))?;
    }
    if logon && (data[0] as u32 == 0 || data.len() < 2) {
        return Err(io::Error::other("no logon SID"));
    }
    Ok(data)
}
fn with_sid<T>(use_sid: impl FnOnce(Handle) -> io::Result<T>) -> io::Result<T> {
    let mut token = null_mut();
    unsafe {
        check(OpenProcessToken(GetCurrentProcess(), 8, &mut token))?;
    }
    let token = unsafe { own(token)? };
    let (data, index) = match token_sid(&token, true) {
        Ok(data) => (data, 1),
        Err(_) => (token_sid(&token, false)?, 0),
    };
    use_sid(data[index] as Handle)
}
const PIPE_BUFFER: u32 = 64 * 1024;
const FILE_GENERIC_READ: u32 = 0x120089;
fn create_pipe(name: &str) -> io::Result<OwnedHandle> {
    let wide: Vec<_> = name.encode_utf16().chain([0]).collect();
    with_sid(|sid| {
        // Absolute SECURITY_DESCRIPTOR and ACL storage, pointer/DWORD aligned.
        let mut sd = [0usize; 5];
        let mut acl = [0u32; 32];
        let descriptor = sd.as_mut_ptr().cast();
        let acl = acl.as_mut_ptr().cast();
        unsafe {
            check(InitializeAcl(acl, 128, 2))?;
            check(AddAccessAllowedAce(acl, 2, FILE_GENERIC_READ, sid))?;
            check(InitializeSecurityDescriptor(descriptor, 1))?;
            check(SetSecurityDescriptorDacl(descriptor, 1, acl, 0))?;
            let attrs = SecurityAttributes {
                size: size_of::<SecurityAttributes>() as u32,
                descriptor,
                inherit: 0,
            };
            const PIPE_ACCESS_OUTBOUND: u32 = 2;
            const FILE_FLAG_FIRST_PIPE_INSTANCE: u32 = 0x0008_0000;
            const FILE_FLAG_OVERLAPPED: u32 = 0x4000_0000;
            const PIPE_REJECT_REMOTE_CLIENTS: u32 = 8;
            own(CreateNamedPipeW(
                wide.as_ptr(),
                PIPE_ACCESS_OUTBOUND | FILE_FLAG_FIRST_PIPE_INSTANCE | FILE_FLAG_OVERLAPPED,
                PIPE_REJECT_REMOTE_CLIENTS,
                1,
                PIPE_BUFFER,
                0,
                0,
                &attrs,
            ))
        }
    })
}
static SEQUENCE: AtomicU64 = AtomicU64::new(0);
pub(super) struct Pipe {
    handle: Arc<OwnedHandle>,
    event: OwnedHandle,
}
fn new_pipe() -> io::Result<(String, Pipe)> {
    let seq = SEQUENCE.fetch_add(1, Ordering::Relaxed);
    for attempt in 0..=3 {
        let mut nonce = [0; 8];
        if unsafe { BCryptGenRandom(null_mut(), nonce.as_mut_ptr(), 8, 2) } != 0 {
            return Err(io::Error::other("pipe nonce unavailable"));
        }
        let name = audio_pipe_name(std::process::id(), seq, u64::from_le_bytes(nonce));
        match create_pipe(&name) {
            Err(e) if attempt < 3 && matches!(e.raw_os_error(), Some(5 | 80 | 183 | 231)) => {
                continue
            }
            result => {
                let handle = Arc::new(result?);
                let event = unsafe { own(CreateEventW(null_mut(), 1, 0, null()))? };
                return Ok((name, Pipe { handle, event }));
            }
        }
    }
    unreachable!()
}
pub(super) fn audio_pipe(_index: usize) -> Result<(String, Pipe), OutputError> {
    #[cfg(test)]
    inject(Fault::Pipe(_index))?;
    new_pipe().map_err(io_error("audio pipe"))
}

const CREATE_SUSPENDED: u32 = 4;
const CREATE_NO_WINDOW: u32 = 0x08000000;
const POLL: Duration = Duration::from_millis(5);

fn deadlines() -> Deadlines {
    #[cfg(any(test, feature = "test-helpers"))]
    if let Some(d) = LIMITS.get() {
        return d;
    }
    Deadlines::default()
}
#[cfg(any(test, feature = "test-helpers"))]
thread_local! {pub(super) static LIMITS:std::cell::Cell<Option<Deadlines>>=const{std::cell::Cell::new(None)};}

// Command does not expose PROCESS_INFORMATION.hThread. A newly created
// suspended process has only its initial thread, and cannot yet launch a shim.
fn resume(pid: u32) -> io::Result<()> {
    unsafe {
        let snapshot = own(CreateToolhelp32Snapshot(4, 0))?;
        let mut entry = ThreadEntry {
            size: size_of::<ThreadEntry>() as u32,
            ..Default::default()
        };
        check(Thread32First(snapshot.as_raw_handle(), &mut entry))?;
        while entry.pid != pid {
            check(Thread32Next(snapshot.as_raw_handle(), &mut entry))?;
        }
        let thread = own(OpenThread(2, 0, entry.id))?;
        if ResumeThread(thread.as_raw_handle()) == u32::MAX {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}
fn wait(child: &mut Child, deadline: Instant) -> Result<std::process::ExitStatus, OutputError> {
    loop {
        if let Some(status) = child.try_wait().map_err(io_error("ffmpeg wait"))? {
            return Ok(status);
        }
        if Instant::now() >= deadline {
            return Err(OutputError::TimedOut);
        }
        thread::sleep(POLL);
    }
}
struct Process {
    child: Child,
    job: Arc<OwnedHandle>,
    reap: Duration,
    reap_attempted: bool,
}
impl Process {
    fn suspended(bin: &str, cmd: &mut Command) -> Result<Self, OutputError> {
        const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x2000;
        let job = unsafe { own(CreateJobObjectW(null_mut(), null())) }.map_err(io_error("job"))?;
        let limits = JobLimits {
            flags: JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            ..Default::default()
        };
        unsafe {
            check(SetInformationJobObject(
                job.as_raw_handle(),
                9,
                &limits,
                size_of::<JobLimits>() as u32,
            ))
        }
        .map_err(io_error("job limits"))?;
        let flags = CREATE_SUSPENDED | CREATE_NO_WINDOW;
        #[cfg(test)]
        SPAWNS.with_borrow_mut(|calls| calls.push(flags));
        let mut child = cmd
            .creation_flags(flags)
            .spawn()
            .map_err(|e| spawn_error(bin, e))?;
        let reap = deadlines().reap;
        if let Err(e) = unsafe {
            check(AssignProcessToJobObject(
                job.as_raw_handle(),
                child.as_raw_handle(),
            ))
        } {
            let _ = child.kill();
            let _ = wait(&mut child, Instant::now() + reap);
            return Err(io_error("job assignment")(e));
        }
        Ok(Self {
            child,
            job: Arc::new(job),
            reap,
            reap_attempted: false,
        })
    }
    fn resume(&self) -> Result<(), OutputError> {
        resume(self.child.id()).map_err(io_error("resume FFmpeg"))
    }
    fn terminate(&mut self) {
        unsafe {
            TerminateJobObject(self.job.as_raw_handle(), 1);
        }
        self.reap();
    }
    fn reap(&mut self) -> bool {
        // Drop must not start another full reap budget if this attempt times out.
        self.reap_attempted = true;
        let deadline = Instant::now() + self.reap;
        let exited = wait(&mut self.child, deadline).is_ok();
        // TerminateJobObject is asynchronous. Include shim descendants
        // in the same reap budget as the direct child.
        while Instant::now() < deadline {
            let mut info = JobAccounting::default();
            if unsafe {
                QueryInformationJobObject(
                    self.job.as_raw_handle(),
                    1,
                    &mut info,
                    size_of::<JobAccounting>() as u32,
                    null_mut(),
                )
            } == 0
            {
                break;
            }
            if info.active == 0 {
                return exited;
            }
            thread::sleep(POLL);
        }
        false
    }
}
impl Drop for Process {
    fn drop(&mut self) {
        if !self.reap_attempted && !matches!(self.child.try_wait(), Ok(Some(_))) {
            self.terminate();
        }
    }
}

const STDERR_LIMIT: usize = 64 * 1024;
fn reader(
    mut pipe: impl Read + Send + 'static,
    limit: usize,
) -> Result<JoinHandle<String>, OutputError> {
    thread::Builder::new()
        .spawn(move || {
            let mut bytes = Vec::new();
            let _ = (&mut pipe).take(limit as u64).read_to_end(&mut bytes);
            let _ = io::copy(&mut pipe, &mut io::sink());
            String::from_utf8_lossy(&bytes).into_owned()
        })
        .map_err(io_error("ffmpeg reader"))
}
pub(super) fn probe(bin: &str, cmd: &mut Command) -> Result<String, OutputError> {
    run_bounded(bin, cmd, deadlines().probe)
}
pub(super) fn run_bounded(
    bin: &str,
    cmd: &mut Command,
    timeout: Duration,
) -> Result<String, OutputError> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut p = Process::suspended(bin, cmd)?;
    let stdout = reader(p.child.stdout.take().unwrap(), 4 * 1024 * 1024)?;
    let stderr = match reader(p.child.stderr.take().unwrap(), STDERR_LIMIT) {
        Ok(h) => h,
        Err(e) => {
            p.terminate();
            let _ = join_until(stdout, Instant::now() + p.reap);
            return Err(e);
        }
    };
    let result = p
        .resume()
        .and_then(|()| wait(&mut p.child, Instant::now() + timeout));
    // Close any descendants still holding the probe's redirected handles.
    p.terminate();
    let deadline = Instant::now() + p.reap;
    let stdout = join_until(stdout, deadline);
    let stderr = join_until(stderr, deadline);
    let status = result?;
    let stdout = stdout.ok_or(OutputError::TimedOut)?;
    let stderr = stderr.ok_or(OutputError::TimedOut)?;
    if status.success() {
        Ok(stdout)
    } else {
        Err(failed(status, stderr))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ShutdownReason {
    EmptyComplete,
    Timeout,
    Stopped,
}
struct Control {
    job: Arc<OwnedHandle>,
    // Keep the process ID reserved even if a late cancellation completion
    // outlives the caller's bounded join.
    _child: OwnedHandle,
    pid: u32,
    limits: Deadlines,
    pipes: Vec<Weak<OwnedHandle>>,
    failure: Mutex<Option<ShutdownReason>>,
}
impl Control {
    fn failure(&self) -> Option<ShutdownReason> {
        *self.failure.lock().unwrap_or_else(|e| e.into_inner())
    }
    fn check(&self) -> Result<(), OutputError> {
        match self.failure() {
            None | Some(ShutdownReason::EmptyComplete) => Ok(()),
            Some(ShutdownReason::Timeout) => Err(OutputError::TimedOut),
            Some(ShutdownReason::Stopped) => {
                Err(failed("input closed", "FFmpeg input failed".into()))
            }
        }
    }
    fn abort(&self, why: ShutdownReason) {
        let mut failure = self.failure.lock().unwrap_or_else(|e| e.into_inner());
        if failure.is_some() {
            return;
        }
        *failure = Some(why);
        drop(failure);
        for pipe in self.pipes.iter().filter_map(Weak::upgrade) {
            let _ = cancel(&pipe);
        }
        unsafe {
            TerminateJobObject(self.job.as_raw_handle(), 1);
        }
    }
    fn verify(&self, pipe: Handle) -> io::Result<()> {
        let mut pid = 0;
        unsafe {
            check(GetNamedPipeClientProcessId(pipe, &mut pid))?;
        }
        if accept_client(pid, self.pid, false) {
            return Ok(());
        }
        let process = unsafe { own(OpenProcess(0x1000, 0, pid))? };
        let mut member = 0;
        unsafe {
            check(IsProcessInJob(
                process.as_raw_handle(),
                self.job.as_raw_handle(),
                &mut member,
            ))?;
        }
        if accept_client(pid, self.pid, member != 0) {
            Ok(())
        } else {
            Err(io::ErrorKind::PermissionDenied.into())
        }
    }
}
fn cancel(pipe: &OwnedHandle) -> io::Result<()> {
    if unsafe { CancelIoEx(pipe.as_raw_handle(), null()) } == 0 {
        let error = io::Error::last_os_error();
        if classify(
            PipeOp::Cancel,
            error.raw_os_error().unwrap_or_default() as u32,
        ) != PipeOutcome::NothingToCancel
        {
            return Err(error);
        }
    }
    Ok(())
}
impl Pipe {
    fn operation(
        &self,
        control: &Control,
        bytes: Option<&[u8]>,
        deadline: Instant,
    ) -> io::Result<usize> {
        let h = self.handle.as_raw_handle();
        let mut op = Overlapped {
            internal: 0,
            high: 0,
            offset: [0; 2],
            event: self.event.as_raw_handle(),
        };
        let request = &raw mut op;
        let mut count = 0;
        // Serialize issuance with abort, never with the actual wait. Only this
        // worker issues operations on h, one at a time.
        {
            let gate = control.failure.lock().unwrap_or_else(|e| e.into_inner());
            if gate.is_some() {
                return Err(io::ErrorKind::Interrupted.into());
            }
            let (kind, ok) = unsafe {
                match bytes {
                    Some(data) => (
                        PipeOp::Write,
                        WriteFile(
                            h,
                            data.as_ptr(),
                            data.len().min(PIPE_BUFFER as usize) as u32,
                            &mut count,
                            request,
                        ),
                    ),
                    None => (PipeOp::Connect, ConnectNamedPipe(h, request)),
                }
            };
            if ok != 0 {
                return Ok(count as usize);
            }
            let error = io::Error::last_os_error();
            match classify(kind, error.raw_os_error().unwrap_or_default() as u32) {
                PipeOutcome::Connected => return Ok(0),
                PipeOutcome::Pending => {}
                _ => return Err(error),
            }
        }
        // Nothing may return or move op/data between ERROR_IO_PENDING and
        // GetOverlappedResult, even when CancelIoEx loses the race.
        let ms = deadline
            .saturating_duration_since(Instant::now())
            .as_nanos()
            .div_ceil(1_000_000)
            .min(u32::MAX as u128 - 1) as u32;
        let wait = unsafe { WaitForSingleObject(self.event.as_raw_handle(), ms) };
        if wait != 0 {
            control.abort(if wait == 258 {
                ShutdownReason::Timeout
            } else {
                ShutdownReason::Stopped
            });
        }
        unsafe {
            check(GetOverlappedResult(h, request, &mut count, 1))?;
        }
        Ok(count as usize)
    }
    fn run(
        &self,
        control: &Control,
        audio: bool,
        rx: mpsc::Receiver<(Instant, Vec<u8>)>,
        pending: &AtomicUsize,
    ) -> io::Result<()> {
        // Even an empty input must remain open until FFmpeg opens it on finish.
        let first = rx.recv().ok();
        if audio {
            let since = first.as_ref().map_or_else(Instant::now, |v| v.0);
            self.operation(control, None, since + control.limits.connect)?;
            control.verify(self.handle.as_raw_handle())?;
        }
        for (_, bytes) in first.into_iter().chain(rx) {
            let mut rest = &bytes[..];
            while !rest.is_empty() {
                let n =
                    self.operation(control, Some(rest), Instant::now() + control.limits.stall)?;
                if n == 0 {
                    return Err(io::ErrorKind::WriteZero.into());
                }
                rest = &rest[n..];
            }
            pending.fetch_sub(bytes.len(), Ordering::Relaxed);
        }
        Ok(())
    }
}

pub(super) struct InputWriter {
    sender: Option<mpsc::Sender<(Instant, Vec<u8>)>>,
    pending: Arc<AtomicUsize>,
    worker: JoinHandle<()>,
    control: Arc<Control>,
}
impl InputWriter {
    fn spawn(pipe: Pipe, audio: bool, control: Arc<Control>) -> Result<Self, OutputError> {
        let (sender, rx) = mpsc::channel();
        let pending = Arc::new(AtomicUsize::new(0));
        let counter = pending.clone();
        let state = control.clone();
        let worker = thread::Builder::new()
            .spawn(move || {
                if pipe.run(&state, audio, rx, &counter).is_err() {
                    state.abort(ShutdownReason::Stopped);
                }
            })
            .map_err(io_error("input worker"))?;
        Ok(Self {
            sender: Some(sender),
            pending,
            worker,
            control,
        })
    }
    pub(super) fn send(&self, bytes: Vec<u8>) -> Result<(), OutputError> {
        self.control.check()?;
        if bytes.is_empty() {
            return Ok(());
        }
        let sender = self.sender.as_ref().ok_or(OutputError::AlreadyFinished)?;
        let len = bytes.len();
        self.pending.fetch_add(len, Ordering::Relaxed);
        if sender.send((Instant::now(), bytes)).is_err() {
            self.pending.fetch_sub(len, Ordering::Relaxed);
            self.control.check()?;
            return Err(failed("input closed", "FFmpeg input failed".into()));
        }
        Ok(())
    }
    pub(super) fn backlogged(&self, bytes: usize, limit: usize) -> bool {
        !self.worker.is_finished()
            && self.pending.load(Ordering::Relaxed) > limit.saturating_sub(bytes)
    }
}

pub(super) struct Session {
    process: Process,
    control: Arc<Control>,
    stderr: Option<JoinHandle<String>>,
}
impl Session {
    pub(super) fn check(&mut self) -> Result<(), OutputError> {
        self.control.check()?;
        if let Some(status) = self
            .process
            .child
            .try_wait()
            .map_err(io_error("ffmpeg wait"))?
        {
            return Err(failed(status, "FFmpeg exited before finish".into()));
        }
        Ok(())
    }
}

pub(super) fn start(
    mut cmd: Command,
    config: FfmpegConfig,
    target: OutputTarget,
    pipes: Vec<Pipe>,
    reserved: Option<FileIdentity>,
) -> Result<FfmpegOutput, OutputError> {
    // Use a local read end for Stdio so video also supports cancellable writes.
    let (name, video) = new_pipe().map_err(io_error("video pipe"))?;
    let stdin = File::open(name).map_err(io_error("video stdin"))?;
    cmd.stdin(Stdio::from(stdin));
    let (file_id, created) = match &target {
        OutputTarget::File(_) if reserved.is_some() => (reserved, false),
        OutputTarget::File(path) => open_output(path).map_err(io_error("output file"))?,
        _ => (None, false),
    };
    let path = match &target {
        OutputTarget::File(path) => Some(path.clone()),
        _ => None,
    };
    let result = (|| {
        let mut process = Process::suspended(&config.ffmpeg_bin, &mut cmd)?;
        drop(cmd);
        let control = Arc::new(Control {
            job: process.job.clone(),
            _child: process
                .child
                .as_handle()
                .try_clone_to_owned()
                .map_err(io_error("child handle"))?,
            pid: process.child.id(),
            limits: deadlines(),
            pipes: std::iter::once(&video)
                .chain(&pipes)
                .map(|p| Arc::downgrade(&p.handle))
                .collect(),
            failure: Mutex::new(None),
        });
        let stderr = Some(reader(process.child.stderr.take().unwrap(), STDERR_LIMIT)?);
        let session = Session {
            process,
            control: control.clone(),
            stderr,
        };
        let mut output = FfmpegOutput {
            config,
            target,
            session,
            video: None,
            audio: Vec::new(),
            finished: false,
            stats: OutputStats {
                encode_dropped_frames: Some(0),
                ..OutputStats::new()
            },
            progress: None,
            file_id,
        };
        output.progress = output
            .session
            .process
            .child
            .stdout
            .take()
            .map(super::progress::Reader::start);
        output.video = Some(InputWriter::spawn(video, false, control.clone())?);
        for pipe in pipes {
            #[cfg(test)]
            inject(Fault::Thread(output.audio.len()))?;
            output
                .audio
                .push(InputWriter::spawn(pipe, true, control.clone())?);
        }
        output.session.process.resume()?;
        Ok(output)
    })();
    if result.is_err() {
        if let Some(path) = path {
            rollback(&path, file_id, created);
        }
    }
    result
}
impl FfmpegOutput {
    fn close_inputs(&mut self) {
        for input in self.video.iter_mut().chain(&mut self.audio) {
            input.sender.take();
        }
    }
    fn shutdown(&mut self, abort: bool) -> Result<String, OutputError> {
        if self.finished {
            return Ok(String::new());
        }
        self.finished = true;
        if abort {
            self.session.control.abort(ShutdownReason::Stopped);
        }
        self.close_inputs();
        let reaped = !abort || self.session.process.reap();
        let deadline = Instant::now() + self.session.control.limits.stall;
        for input in self.video.take().into_iter().chain(self.audio.drain(..)) {
            if join_until(input.worker, deadline).is_none() {
                self.session.control.abort(ShutdownReason::Stopped);
            }
        }
        let stderr = match self
            .session
            .stderr
            .take()
            .and_then(|h| join_until(h, deadline))
        {
            Some(text) => text,
            None => {
                self.session.control.abort(ShutdownReason::Timeout);
                String::new()
            }
        };
        if !reaped {
            return Err(OutputError::ReapFailed);
        }
        Ok(stderr)
    }
    pub fn finish(mut self) -> Result<OutputStats, OutputError> {
        self.close_inputs();
        let timeout = match &self.target {
            OutputTarget::File(path) => record_finish_deadline(
                self.config.record_format,
                path.metadata().map_or(0, |m| m.len()),
            ),
            _ => self.session.control.limits.stream_finish,
        };
        let deadline = Instant::now() + timeout;
        let result = wait(&mut self.session.process.child, deadline);
        let abort = !matches!(&result, Ok(status) if status.success());
        // A successful child may exit without opening an unused audio
        // input. Cancel pending connects before joining empty writers.
        if !abort && self.stats.audio_blocks == 0 && self.stats.video_frames == 0 {
            self.session.control.abort(ShutdownReason::EmptyComplete);
        }
        let stderr = self.shutdown(abort)?;
        let status = result?;
        if self.session.control.failure() == Some(ShutdownReason::Timeout) {
            return Err(OutputError::TimedOut);
        }
        if !status.success() {
            return Err(failed(
                status,
                self.config.failure_detail(&self.target, &stderr),
            ));
        }
        self.session.control.check()?;
        self.stats.finish();
        Ok(self.stats.clone())
    }
}
fn join_until<T>(worker: JoinHandle<T>, deadline: Instant) -> Option<T> {
    while !worker.is_finished() {
        if Instant::now() >= deadline {
            return None;
        }
        thread::sleep(POLL);
    }
    worker.join().ok()
}
impl Drop for FfmpegOutput {
    fn drop(&mut self) {
        let _ = self.shutdown(true);
    }
}

#[cfg(test)]
#[derive(Clone, Copy, PartialEq, Eq)]
enum Fault {
    Pipe(usize),
    Thread(usize),
}
#[cfg(test)]
thread_local! {static SPAWNS:std::cell::RefCell<Vec<u32>>=const{std::cell::RefCell::new(Vec::new())};static FAULT:std::cell::Cell<Option<Fault>>=const{std::cell::Cell::new(None)};}
#[cfg(test)]
fn inject(fault: Fault) -> Result<(), OutputError> {
    if FAULT.get() == Some(fault) {
        return Err(io_error("injected failure")(io::Error::other("injected")));
    }
    Ok(())
}

#[cfg(feature = "test-helpers")]
pub mod test_support {
    use super::*;
    #[link(name = "kernel32")]
    extern "system" {
        fn GetProcessHandleCount(process: Handle, count: *mut u32) -> i32;
    }
    pub fn handle_count() -> u32 {
        let mut count = 0;
        unsafe {
            check(GetProcessHandleCount(GetCurrentProcess(), &mut count)).unwrap();
        }
        count
    }
    pub fn exited(pid: u32) -> bool {
        unsafe {
            own(OpenProcess(0x100000, 0, pid)).map_or_else(
                |e| e.raw_os_error() == Some(87),
                |h| WaitForSingleObject(h.as_raw_handle(), 0) == 0,
            )
        }
    }
    pub fn set_deadlines(d: Deadlines) {
        LIMITS.set(Some(d));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flat_core::{VideoCodec, VideoEncoderKind};
    use std::fs;
    #[link(name = "advapi32")]
    extern "system" {
        fn GetSecurityInfo(
            h: Handle,
            kind: u32,
            info: u32,
            owner: *mut Handle,
            group: *mut Handle,
            dacl: *mut Handle,
            sacl: *mut Handle,
            sd: *mut Handle,
        ) -> u32;
        fn GetAce(acl: Handle, index: u32, ace: *mut Handle) -> i32;
        fn EqualSid(a: Handle, b: Handle) -> i32;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn LocalFree(ptr: Handle) -> Handle;
    }
    #[test]
    fn win_pipe_dacl_and_first_instance() {
        let (name, pipe) = new_pipe().unwrap();
        assert!(create_pipe(&name).is_err());
        let client = File::open(&name).unwrap();
        let mut acl = null_mut();
        let mut sd = null_mut();
        unsafe {
            assert_eq!(
                GetSecurityInfo(
                    client.as_raw_handle(),
                    6,
                    4,
                    null_mut(),
                    null_mut(),
                    &mut acl,
                    null_mut(),
                    &mut sd
                ),
                0
            );
            assert!(!acl.is_null());
            assert_eq!(*acl.cast::<u16>().add(2), 1);
            let mut ace = null_mut();
            check(GetAce(acl, 0, &mut ace)).unwrap();
            assert_eq!(*ace.cast::<u8>(), 0);
            assert_eq!(*ace.cast::<u32>().add(1), FILE_GENERIC_READ);
            with_sid(|sid| check(EqualSid(sid, ace.add(8)))).unwrap();
            LocalFree(sd);
        }
        drop(client);
        drop(pipe);
        assert!(File::open(name).is_err());
    }
    #[test]
    fn win_no_window_flag_on_all_spawns() {
        let dir = tempfile::tempdir().unwrap();
        SPAWNS.with_borrow_mut(Vec::clear);
        let _ = super::super::usable("ffmpeg", VideoEncoderKind::Nvenc, VideoCodec::H264, None, false);
        let out =
            FfmpegOutput::record_mp4(FfmpegConfig::new(160, 90, 10), dir.path().join("flags.mp4"))
                .unwrap();
        drop(out);
        SPAWNS.with_borrow(|calls| assert_eq!(calls, &[0x08000004; 3]));
    }
    #[test]
    fn win_pipe_or_thread_creation_failure_rolls_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rollback.mp4");
        let mut config = FfmpegConfig::new(160, 90, 10);
        config.record_audio_tracks = 63;
        for fault in [Fault::Pipe(3), Fault::Thread(3)] {
            for existing in [false, true] {
                if existing {
                    fs::write(&path, b"untouched").unwrap();
                }
                FAULT.set(Some(fault));
                let now = Instant::now();
                assert!(matches!(
                    FfmpegOutput::record_mp4(config.clone(), &path),
                    Err(OutputError::Io {
                        stream: "injected failure",
                        ..
                    })
                ));
                FAULT.set(None);
                assert!(now.elapsed() < Duration::from_secs(3));
                if existing {
                    assert_eq!(fs::read(&path).unwrap(), b"untouched");
                } else {
                    assert!(!path.exists());
                }
                drop(FfmpegOutput::record_mp4(config.clone(), &path).unwrap());
                fs::remove_file(&path).unwrap();
            }
        }
    }
    #[test]
    fn win_path_errors_leave_existing_files_intact() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("existing.mp4");
        let start = |p: &Path| FfmpegOutput::record_mp4(FfmpegConfig::new(160, 90, 10), p);
        assert!(start(&dir.path().join("absent/x.mp4")).is_err());
        assert!(matches!(
            start(Path::new(r"\\.\PhysicalDrive0")),
            Err(OutputError::InvalidConfig(_))
        ));
        fs::write(&path, b"original").unwrap();
        let lock = OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&path)
            .unwrap();
        assert!(start(&path).is_err());
        drop(lock);
        let original = path.metadata().unwrap().permissions();
        let mut readonly = original.clone();
        readonly.set_readonly(true);
        fs::set_permissions(&path, readonly).unwrap();
        assert!(start(&path).is_err());
        fs::set_permissions(&path, original).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"original");
        fs::remove_file(&path).unwrap();
        let (id, created) = open_output(&path).unwrap();
        fs::rename(&path, dir.path().join("old.mp4")).unwrap();
        File::create(&path).unwrap();
        rollback(&path, id, created);
        assert!(path.exists());
        drop(start(&path).unwrap());
    }
    #[test]
    fn stderr_reader_discards_overflow() {
        let data = vec![b'a'; 16 * 1024 * 1024];
        assert_eq!(
            reader(io::Cursor::new(data), STDERR_LIMIT)
                .unwrap()
                .join()
                .unwrap()
                .len(),
            STDERR_LIMIT
        );
    }
}
