//! bprof: drive the kernel profiling instrument (kernel/src/profile.rs), which a
//! kernel built with the `profile` feature has. The bench rig's profile mode
//! (scripts/bench-qemu-arm64.sh profile) runs each row as `bprof run`.
//!
//!   bprof start | stop | reset | status
//!   bprof dump FILE              write the stopped instrument's dump to FILE
//!   bprof run FILE -- PROG ARGS  reset, start, run PROG, stop, dump to FILE;
//!                                exits with PROG's status
//!   bprof paths MOUNT:INODE...   print MOUNT INODE PATH for each file found
use std::io::Write;
use std::process::{exit, Command};

const SYSCALL: u64 = 520;
const OP_START: u64 = 0;
const OP_STOP: u64 = 1;
const OP_RESET: u64 = 2;
const OP_DUMP_SIZE: u64 = 3;
const OP_DUMP_READ: u64 = 4;
const OP_STATUS: u64 = 5;
const OP_DUMP_PIN: u64 = 6;
const CHUNK: usize = 1 << 20;

fn call(op: u64, a1: u64, a2: u64, a3: u64) -> Result<u64, i64> {
    call5(op, a1, a2, a3, 0)
}

fn call5(op: u64, a1: u64, a2: u64, a3: u64, a4: u64) -> Result<u64, i64> {
    // SAFETY: the profile syscall reads its arguments as integers and writes
    // only into the buffer a dump read names.
    let value = unsafe { libbreenix::syscall::raw::syscall5(SYSCALL, op, a1, a2, a3, a4) };
    let signed = value as i64;
    if (-4095..0).contains(&signed) {
        Err(-signed)
    } else {
        Ok(value)
    }
}

fn checked(what: &str, op: u64) {
    if let Err(errno) = call(op, 0, 0, 0) {
        eprintln!("bprof: {what} failed: errno {errno} (is this a kernel built with the profile feature?)");
        exit(1);
    }
}

/// Write the dump to `path`. Each step names the contents pinned first, so a
/// reset or a new capture meanwhile fails the dump (ESTALE) instead of
/// splicing two captures.
fn dump(path: &str) {
    let pin = match call(OP_DUMP_PIN, 0, 0, 0) {
        Ok(pin) => pin,
        Err(errno) => {
            eprintln!("bprof: dump pin failed: errno {errno}");
            exit(1);
        }
    };
    let size = match call(OP_DUMP_SIZE, pin, 0, 0) {
        Ok(size) => size as usize,
        Err(errno) => {
            eprintln!("bprof: dump size failed: errno {errno}");
            exit(1);
        }
    };
    let mut bytes = Vec::with_capacity(size);
    let mut chunk = vec![0u8; CHUNK];
    while bytes.len() < size {
        match call5(OP_DUMP_READ, bytes.len() as u64, chunk.as_mut_ptr() as u64, CHUNK as u64, pin) {
            Ok(0) => break,
            Ok(read) => bytes.extend_from_slice(&chunk[..read as usize]),
            Err(errno) => {
                eprintln!("bprof: dump read at {} failed: errno {errno}", bytes.len());
                exit(1);
            }
        }
    }
    if bytes.len() != size {
        eprintln!("bprof: dump ended at {} of {size} bytes", bytes.len());
        exit(1);
    }
    let written = std::fs::File::create(path).and_then(|mut file| file.write_all(&bytes));
    if let Err(error) = written {
        eprintln!("bprof: cannot write {path}: {error}");
        exit(1);
    }
    eprintln!("bprof: wrote {size} bytes to {path}");
}

/// Print `MOUNT INODE PATH` for each regular file that `wanted` names as
/// `MOUNT:INODE`, found by walking the tree from `/` without following
/// symbolic links (the pseudo-filesystems /proc, /dev and /sys are skipped).
/// A file on mount M has M + 1 in the low 28 bits of st_dev (`device_number` in
/// kernel/src/fs/vfs/mod.rs). The dump names images only for files opened or
/// exec'd while started; this names the rest, such as a worker exec'd before
/// the capture. Unreadable directories are skipped.
fn paths(wanted: &[String]) {
    use std::os::unix::fs::MetadataExt;
    let mut want: Vec<(u64, u64)> = Vec::new();
    for word in wanted {
        let parsed = word
            .split_once(':')
            .and_then(|(mount, ino)| Some((mount.parse().ok()?, ino.parse().ok()?)));
        match parsed {
            Some(key) => want.push(key),
            None => usage(),
        }
    }
    let mut stack = vec![std::path::PathBuf::from("/")];
    while let Some(directory) = stack.pop() {
        if want.is_empty() {
            break;
        }
        let Ok(entries) = std::fs::read_dir(&directory) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(metadata) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if metadata.is_dir() {
                if !["/proc", "/dev", "/sys"].iter().any(|skip| path == std::path::Path::new(skip)) {
                    stack.push(path);
                }
                continue;
            }
            let device = metadata.dev() & 0xfff_ffff;
            if !metadata.is_file() || device == 0 {
                continue;
            }
            let key = (device - 1, metadata.ino());
            if let Some(index) = want.iter().position(|wanted| *wanted == key) {
                want.swap_remove(index);
                println!("{} {} {}", key.0, key.1, path.display());
            }
        }
    }
}

fn usage() -> ! {
    eprintln!(
        "usage: bprof start|stop|reset|status | dump FILE | run FILE -- PROG [ARGS...] | paths MOUNT:INODE..."
    );
    exit(2);
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("start") => checked("start", OP_START),
        Some("stop") => checked("stop", OP_STOP),
        Some("reset") => checked("reset", OP_RESET),
        Some("status") => match call(OP_STATUS, 0, 0, 0) {
            Ok(state) => println!("{}", if state == 1 { "started" } else { "stopped" }),
            Err(errno) => {
                eprintln!("bprof: status failed: errno {errno}");
                exit(1);
            }
        },
        Some("paths") => paths(&args[2..]),
        Some("dump") => match args.get(2) {
            Some(path) => dump(path),
            None => usage(),
        },
        Some("run") => {
            let (Some(path), Some("--")) = (args.get(2), args.get(3).map(String::as_str)) else {
                usage();
            };
            let Some(program) = args.get(4) else {
                usage();
            };
            // A run left started by an earlier, interrupted one is stopped first.
            if call(OP_STATUS, 0, 0, 0) == Ok(1) {
                checked("stop", OP_STOP);
            }
            checked("reset", OP_RESET);
            checked("start", OP_START);
            let status = Command::new(program).args(&args[5..]).status();
            checked("stop", OP_STOP);
            dump(path);
            match status {
                Ok(status) => exit(status.code().unwrap_or(1)),
                Err(error) => {
                    eprintln!("bprof: cannot run {program}: {error}");
                    exit(1);
                }
            }
        }
        _ => usage(),
    }
}
