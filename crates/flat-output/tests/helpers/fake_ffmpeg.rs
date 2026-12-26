//! The test copies this helper under a mode-specific name, so simultaneous
//! tests never have to change PATH or share process-wide environment flags.
#[cfg(not(windows))]
fn main() {}

#[cfg(windows)]
fn main() {
    use std::{
        env,
        fs::{self, File, OpenOptions},
        io::{self, Write},
        os::windows::fs::OpenOptionsExt,
        process::{self, Command},
        thread,
        time::Duration,
    };
    let exe = env::current_exe().unwrap();
    let mode = exe.file_stem().unwrap().to_str().unwrap();
    let args: Vec<_> = env::args().skip(1).collect();
    let hang = || thread::sleep(Duration::from_secs(90));
    if args.iter().any(|a| a == "-encoders") && mode != "probe" {
        println!(" V..... libx264");
        return;
    }
    let _lock = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .share_mode(0)
        .open(exe.with_extension("running"))
        .unwrap();
    let paths: Vec<_> = args
        .iter()
        .filter_map(|s| s.strip_prefix("file:"))
        .collect();
    match mode {
        "exit" => process::exit(22),
        "probe" | "never" => hang(),
        "foreign" => {
            fs::write(exe.with_extension("pipe"), paths[0]).unwrap();
            hang();
        }
        "shim" => {
            let mut cmd = Command::new("ffmpeg");
            flat_core::probe::apply_no_window(&mut cmd);
            let mut child = cmd.args(args).spawn().unwrap();
            fs::write(exe.with_extension("pid"), child.id().to_string()).unwrap();
            process::exit(child.wait().unwrap().code().unwrap_or(1));
        }
        "partial" | "stall" | "race" => {
            let _reader = File::open(paths[0]).unwrap();
            fs::write(exe.with_extension("ready"), b"1").unwrap();
            hang();
        }
        "flood" => {
            io::stderr()
                .write_all(&vec![b'x'; 16 * 1024 * 1024])
                .unwrap();
            let readers: Vec<_> = paths.iter().map(|path| File::open(path).unwrap()).collect();
            io::copy(&mut io::stdin(), &mut io::sink()).unwrap();
            for mut pipe in readers {
                io::copy(&mut pipe, &mut io::sink()).unwrap();
            }
        }
        _ => panic!("unknown test mode"),
    }
}
