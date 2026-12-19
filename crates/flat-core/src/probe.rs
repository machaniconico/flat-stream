use std::{
    io::Read,
    process::{Command, Stdio},
    sync::mpsc,
    thread,
    time::Duration,
};

fn apply_no_window(cmd: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    #[cfg(not(windows))]
    let _ = cmd;
}

// Drain only the relevant pipe concurrently. A descendant holding the pipe open
// must not prevent the caller from returning, even after the probe exits.
pub fn probe(program: &str, args: &[&str], stderr: bool) -> Option<String> {
    let mut cmd = Command::new(program);
    apply_no_window(&mut cmd);
    let mut child = cmd
        .args(args)
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(if stderr {
            Stdio::null()
        } else {
            Stdio::piped()
        })
        .stderr(if stderr {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .spawn()
        .ok()?;
    let stdout = child.stdout.take();
    let errors = child.stderr.take();
    let (tx, rx) = mpsc::channel();
    let reader = thread::Builder::new().spawn(move || {
        const LIMIT: u64 = 4 * 1024 * 1024;
        let mut bytes = Vec::new();
        let result = match (stdout, errors) {
            (Some(pipe), _) => pipe.take(LIMIT + 1).read_to_end(&mut bytes),
            (_, Some(pipe)) => pipe.take(LIMIT + 1).read_to_end(&mut bytes),
            _ => return,
        };
        if result.is_ok() && bytes.len() <= LIMIT as usize {
            let _ = tx.send(bytes);
        }
    });
    let bytes = reader
        .ok()
        .and_then(|_| rx.recv_timeout(Duration::from_millis(800)).ok());
    // FFmpeg exits unsuccessfully for the dummy input even on successful discovery.
    let _ = child.kill();
    let _ = child.wait();
    bytes.map(|data| String::from_utf8_lossy(&data).into_owned())
}
