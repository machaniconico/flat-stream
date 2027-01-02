//! Fixed local utilities for game capture. Never evaluate a selector or file
//! name as script, and keep utility output out of user-visible errors.
#![deny(unsafe_code)]
use crate::{devices::game_window_pid, NativeCaptureTarget};
use std::{
    ffi::OsStr,
    io::Read,
    os::windows::fs::MetadataExt,
    path::Path,
    process::{Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

fn utility(script: &'static str, data: &OsStr, timeout: Duration) -> Option<String> {
    const LIMIT: u64 = 256 * 1024;
    let start = Instant::now();
    let path = Path::new(r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe");
    for part in path.ancestors() {
        let m = part.symlink_metadata().ok()?;
        if m.file_attributes() & 0x400 != 0 || (part == path) != m.is_file() {
            return None;
        }
    }
    let mut cmd = Command::new(path);
    flat_core::probe::apply_no_window(&mut cmd);
    let mut child = cmd
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            script,
        ])
        .env("FLAT_CAPTURE_DATA", data)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let pipe = child.stdout.take();
    let (tx, rx) = mpsc::sync_channel(1);
    let read = thread::Builder::new().spawn(move || {
        let mut bytes = Vec::new();
        if let Some(pipe) = pipe {
            if pipe.take(LIMIT + 1).read_to_end(&mut bytes).is_ok() && bytes.len() <= LIMIT as usize
            {
                let _ = tx.send(bytes);
            }
        }
    });
    let output = read.ok().and_then(|_| {
        rx.recv_timeout(timeout.saturating_sub(start.elapsed()))
            .ok()
    });
    if output.is_some() {
        while start.elapsed() < timeout {
            match child.try_wait() {
                Ok(Some(status)) if status.success() => return String::from_utf8(output?).ok(),
                Ok(None) => thread::sleep(Duration::from_millis(5)),
                _ => break,
            }
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    None
}

pub(crate) fn acl(path: &Path, action: &str) -> bool {
    let Some(path) = path.to_str() else {
        return false;
    };
    let path = path.strip_prefix(r"\\?\").unwrap_or(path);
    if path.as_bytes().get(1) != Some(&b':') || path.contains(['\r', '\n']) {
        return false;
    }
    match action {
        "directory" | "slot" => return verification::verify(path, action == "slot"),
        "create" => (),
        _ => return false,
    }
    let input = format!("{action}\n{path}");
    utility(
        include_str!("game_acl.ps1"),
        OsStr::new(&input),
        Duration::from_secs(3),
    )
    .is_some_and(|s| s.trim() == "OK")
}

// Keep the unsafe boundary local to verification. Creation still installs the
// protected DACL atomically with DirectoryInfo.Create in game_acl.ps1.
#[allow(unsafe_code)]
mod verification {
    use std::{
        ffi::c_void,
        mem::size_of,
        os::windows::io::{FromRawHandle, OwnedHandle},
        ptr::{addr_of, null_mut},
    };

    type Ptr = *mut c_void;

    const DRIVE_FIXED: u32 = 3;
    const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    const SE_FILE_OBJECT: i32 = 1;
    const OWNER_SECURITY_INFORMATION: u32 = 1;
    const DACL_SECURITY_INFORMATION: u32 = 4;
    const SE_DACL_PROTECTED: u16 = 0x1000;
    const TOKEN_QUERY: u32 = 8;
    const TOKEN_USER: i32 = 1;
    const WIN_LOCAL_SYSTEM_SID: i32 = 22;
    const ACL_SIZE_INFORMATION: i32 = 2;
    const ACCESS_ALLOWED_ACE_TYPE: u8 = 0;
    const OBJECT_INHERIT_ACE: u8 = 1;
    const NO_PROPAGATE_INHERIT_ACE: u8 = 4;
    const INHERIT_ONLY_ACE: u8 = 8;
    const INHERITED_ACE: u8 = 0x10;
    const FILE_ALL_ACCESS: u32 = 0x001f_01ff;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetDriveTypeW(root: *const u16) -> u32;
        fn GetVolumeInformationW(
            root: *const u16,
            name: *mut u16,
            name_len: u32,
            serial: *mut u32,
            max_component: *mut u32,
            flags: *mut u32,
            fs: *mut u16,
            fs_len: u32,
        ) -> i32;
        fn GetFileAttributesW(path: *const u16) -> u32;
        fn GetCurrentProcess() -> Ptr;
        fn LocalFree(memory: Ptr) -> Ptr;
    }

    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn GetNamedSecurityInfoW(
            path: *const u16,
            object: i32,
            info: u32,
            owner: *mut Ptr,
            group: *mut Ptr,
            dacl: *mut Ptr,
            sacl: *mut Ptr,
            descriptor: *mut Ptr,
        ) -> u32;
        fn OpenProcessToken(process: Ptr, access: u32, token: *mut Ptr) -> i32;
        fn GetTokenInformation(token: Ptr, class: i32, data: Ptr, len: u32, used: *mut u32) -> i32;
        fn CreateWellKnownSid(kind: i32, domain: Ptr, sid: Ptr, len: *mut u32) -> i32;
        fn EqualSid(left: *const c_void, right: *const c_void) -> i32;
        fn IsValidSid(sid: *const c_void) -> i32;
        fn GetSecurityDescriptorControl(sd: Ptr, control: *mut u16, revision: *mut u32) -> i32;
        fn GetAclInformation(acl: Ptr, data: *mut AclSize, len: u32, class: i32) -> i32;
        fn GetAce(acl: Ptr, index: u32, ace: *mut *const AllowedAce) -> i32;
    }

    struct Descriptor(Ptr);
    impl Drop for Descriptor {
        fn drop(&mut self) {
            // SAFETY: GetNamedSecurityInfoW transfers one LocalFree allocation.
            unsafe { LocalFree(self.0) };
        }
    }

    // SECURITY_MAX_SID_SIZE = 8-byte header and up to 15 DWORD subauthorities.
    type SidBuffer = [u32; 17];
    #[repr(C)]
    struct TokenUser {
        sid: Ptr,
        attributes: u32,
    }
    #[repr(C)]
    struct UserBuffer {
        user: TokenUser,
        storage: SidBuffer,
    }
    #[repr(C)]
    #[derive(Default)]
    struct AclSize {
        count: u32,
        used: u32,
        free: u32,
    }
    #[repr(C)]
    struct AllowedAce {
        kind: u8,
        flags: u8,
        size: u16,
        mask: u32,
        sid_start: u32,
    }

    pub(super) fn verify(path: &str, slot: bool) -> bool {
        let [drive, b':', b'\\', ..] = path.as_bytes() else {
            return false;
        };
        if !drive.is_ascii_alphabetic() || path.contains(['\r', '\n', '\0']) {
            return false;
        }
        let root = [u16::from(*drive), u16::from(b':'), u16::from(b'\\'), 0];
        let path: Vec<_> = path.encode_utf16().chain([0]).collect();
        let mut fs = [0u16; 261];
        // SAFETY: both names are terminated, and fs_len counts writable WCHARs.
        unsafe {
            if GetDriveTypeW(root.as_ptr()) != DRIVE_FIXED
                || GetVolumeInformationW(
                    root.as_ptr(),
                    null_mut(),
                    0,
                    null_mut(),
                    null_mut(),
                    null_mut(),
                    fs.as_mut_ptr(),
                    fs.len() as u32,
                ) == 0
            {
                return false;
            }
            let name = String::from_utf16_lossy(fs.split(|&c| c == 0).next().unwrap());
            if !name.eq_ignore_ascii_case("NTFS") && !name.eq_ignore_ascii_case("ReFS") {
                return false;
            }
            let attrs = GetFileAttributesW(path.as_ptr());
            if attrs == u32::MAX
                || attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0
                || (attrs & FILE_ATTRIBUTE_DIRECTORY != 0) == slot
            {
                return false;
            }
        }

        let (mut owner, mut acl, mut sd) = (null_mut(), null_mut(), null_mut());
        // SAFETY: the owner and DACL point into the returned descriptor. Keep
        // its guard alive through all reads, including early rejection paths.
        unsafe {
            if GetNamedSecurityInfoW(
                path.as_ptr(),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                &mut owner,
                null_mut(),
                &mut acl,
                null_mut(),
                &mut sd,
            ) != 0
                || sd.is_null()
            {
                return false;
            }
            let descriptor = Descriptor(sd);
            let mut control = 0;
            if owner.is_null()
                || acl.is_null()
                || GetSecurityDescriptorControl(descriptor.0, &mut control, &mut 0) == 0
                || (control & SE_DACL_PROTECTED != 0) == slot
            {
                return false;
            }
            check_access(owner, acl, slot)
        }
    }

    // SAFETY: owner and acl must be live outputs of GetNamedSecurityInfoW.
    unsafe fn check_access(owner: Ptr, acl: Ptr, slot: bool) -> bool {
        let mut token = null_mut();
        let mut user = std::mem::MaybeUninit::<UserBuffer>::uninit();
        let mut system: SidBuffer = [0; 17];
        let mut system_len = size_of::<SidBuffer>() as u32;
        let system_sid = system.as_mut_ptr().cast();
        let mut size = AclSize::default();
        // SAFETY: OwnedHandle closes the TOKEN_QUERY handle. TokenUser and
        // LocalSystem each have aligned, maximum-sized backing storage here.
        unsafe {
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
                return false;
            }
            let _token = OwnedHandle::from_raw_handle(token);
            if GetTokenInformation(
                token,
                TOKEN_USER,
                user.as_mut_ptr().cast(),
                size_of::<UserBuffer>() as u32,
                &mut 0,
            ) == 0
                || CreateWellKnownSid(
                    WIN_LOCAL_SYSTEM_SID,
                    null_mut(),
                    system_sid,
                    &mut system_len,
                ) == 0
                || GetAclInformation(
                    acl,
                    &mut size,
                    size_of::<AclSize>() as u32,
                    ACL_SIZE_INFORMATION,
                ) == 0
            {
                return false;
            }
            // Only the returned TOKEN_USER prefix and actual SID were written.
            let user_sid = (*user.as_ptr()).user.sid;
            if user_sid.is_null() || EqualSid(owner, user_sid) == 0 {
                return false;
            }
            let (mut seen_user, mut seen_system) = (false, false);
            for i in 0..size.count {
                let mut ace = std::ptr::null();
                // GetAce returns a DWORD-aligned ACE_HEADER. Check its type
                // and length before accessing the mask and variable-length SID.
                if GetAce(acl, i, &mut ace) == 0
                    || ace.is_null()
                    || (*ace).kind != ACCESS_ALLOWED_ACE_TYPE
                    || (*ace).size < 16
                {
                    return false;
                }
                let flags = (*ace).flags;
                if (flags & INHERITED_ACE != 0) != slot
                    || flags & (NO_PROPAGATE_INHERIT_ACE | INHERIT_ONLY_ACE) != 0
                    || !slot && flags & OBJECT_INHERIT_ACE == 0
                    || (*ace).mask != FILE_ALL_ACCESS
                {
                    return false;
                }
                // Eight bytes precede the SID, whose fixed header is another eight.
                let sid = addr_of!((*ace).sid_start).cast::<u8>();
                let count = *sid.add(1);
                if 16 + 4 * u16::from(count) > (*ace).size || IsValidSid(sid.cast()) == 0 {
                    return false;
                }
                let is_user = EqualSid(sid.cast(), user_sid) != 0;
                let is_system = EqualSid(sid.cast(), system_sid) != 0;
                if !is_user && !is_system {
                    return false;
                }
                seen_user |= is_user;
                seen_system |= is_system;
            }
            seen_user && seen_system
        }
    }
}

#[derive(Clone)]
pub struct GameWindowOwner {
    hwnd: u64,
    pid: u32,
    created: Option<u64>,
}
const INVENTORY: &str = r#"
$ErrorActionPreference='Stop'
[Console]::OutputEncoding=[Text.UTF8Encoding]::new($false)
$selected=[uint32]$env:FLAT_CAPTURE_DATA
foreach ($p in (Get-Process)) {
  $ticks=0
  if ($p.Id -eq $selected) { try { $ticks=$p.StartTime.ToUniversalTime().Ticks } catch {} }
  [Console]::WriteLine(('{0} {1} {2}' -f $p.Id,$ticks,$p.ProcessName))
}
"#;
impl GameWindowOwner {
    pub fn pin(
        target: &NativeCaptureTarget,
        selected: &mut Option<String>,
        running: &mut Vec<String>,
    ) -> Option<Self> {
        let NativeCaptureTarget::WgcWindow { hwnd } = *target else {
            return None;
        };
        let pid = game_window_pid(hwnd)?;
        let mut created = None;
        if let Some(rows) = utility(
            INVENTORY,
            OsStr::new(&pid.to_string()),
            Duration::from_millis(750),
        ) {
            for row in rows.lines() {
                let mut fields = row.splitn(3, ' ');
                let (Some(id), Some(ticks), Some(name)) =
                    (fields.next(), fields.next(), fields.next())
                else {
                    continue;
                };
                if id.parse() == Ok(pid) {
                    *selected = Some(name.to_owned());
                    created = ticks.parse().ok().filter(|&n| n != 0);
                }
                running.push(name.to_owned());
            }
        }
        Some(Self { hwnd, pid, created })
    }
    pub fn matches(&self, target: &NativeCaptureTarget) -> bool {
        matches!(target,NativeCaptureTarget::WgcWindow{hwnd} if *hwnd==self.hwnd)
            && game_window_pid(self.hwnd) == Some(self.pid)
    }
    pub fn verify(&self, target: &NativeCaptureTarget) -> bool {
        if !self.matches(target) {
            return false;
        }
        if let Some(created) = self.created {
            let result = utility(
                r#"$ErrorActionPreference='Stop'; (Get-Process -Id ([uint32]$env:FLAT_CAPTURE_DATA)).StartTime.ToUniversalTime().Ticks"#,
                OsStr::new(&self.pid.to_string()),
                Duration::from_millis(750),
            );
            if result
                .and_then(|s| s.trim().parse::<u64>().ok())
                .is_some_and(|t| t != created)
            {
                return false;
            }
        }
        self.matches(target)
    }
}

// Probe a single app-managed registration in both hives. No enumeration of
// third-party manifests or loading of a registered library.
pub fn game_layer_registration(
    manifest: &Path,
    bits: u16,
) -> Result<Option<Vec<u32>>, std::io::Error> {
    let input = format!(
        "{bits}\n{}",
        manifest.to_str().ok_or(std::io::ErrorKind::InvalidInput)?
    );
    let output=utility(r#"
$ErrorActionPreference='Stop'
$bits,$name=$env:FLAT_CAPTURE_DATA -split "$([char]10)",2
$loader=[IO.Path]::Combine([Environment]::SystemDirectory,'vulkan-1.dll')
if (![IO.File]::Exists($loader)) { 'unsupported'; exit 0 }
$v=[Diagnostics.FileVersionInfo]::GetVersionInfo($loader)
if ([Version]::new($v.FileMajorPart,$v.FileMinorPart,$v.FileBuildPart) -lt [Version]'1.3.295') { 'unsupported'; exit 0 }
$view=if ($bits -eq '64') {'Registry64'} else {'Registry32'}
foreach ($hive in 'CurrentUser','LocalMachine') {
  $base=[Microsoft.Win32.RegistryKey]::OpenBaseKey($hive,$view)
  $key=$base.OpenSubKey('SOFTWARE\Khronos\Vulkan\ImplicitLayers',$false)
  if ($key -and $key.GetValueNames() -contains $name) {
    if ($key.GetValueKind($name) -ne 'DWord') {exit 1}
    if ($key.GetValue($name) -eq 0) { '0' } else { '1' }
  }
}
"#,OsStr::new(&input),Duration::from_secs(3)).ok_or(std::io::ErrorKind::Other)?;
    if output.trim() == "unsupported" {
        return Ok(None);
    }
    output
        .lines()
        .map(|line| {
            line.parse()
                .map_err(|_| std::io::ErrorKind::InvalidData.into())
        })
        .collect::<Result<Vec<_>, _>>()
        .map(Some)
}
