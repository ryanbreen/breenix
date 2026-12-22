//! breenfs-mkfs's peak resident set while it populates a large file, including its final commit.
//!
//! wait4(2) reports the child's maximum resident set, and a child the harness starts can be
//! charged with what its parent had resident when it was started. This case therefore has a test
//! binary of its own: the other mkfs cases' images are not resident beside it.
#![cfg(unix)]

use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::Command;

const MIB: usize = 1024 * 1024;

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn populate_peak_rss() {
    let scratch = Scratch(std::env::temp_dir().join(format!("breenfs-mkfs-rss-{}", std::process::id())));
    let tree = scratch.0.join("tree");
    fs::create_dir_all(&tree).unwrap();
    // Real writes so SEEK_DATA cannot skip the payload. A single file also catches a formatter
    // that only releases buffers between files.
    let chunk: Vec<u8> = (0..MIB).map(|i| i as u8).collect();
    let mut large = fs::File::create(tree.join("large")).unwrap();
    for _ in 0..320 {
        large.write_all(&chunk).unwrap();
    }
    drop(large);
    drop(chunk);
    let child = Command::new(env!("CARGO_BIN_EXE_breenfs-mkfs"))
        .arg("--size")
        .arg((512 * MIB).to_string())
        .arg("--populate")
        .arg(&tree)
        .arg("--extents")
        .arg(scratch.0.join("image"))
        .spawn()
        .unwrap();
    let pid = libc::pid_t::try_from(child.id()).unwrap();
    let mut status = 0;
    // SAFETY: rusage holds only integers (getrusage(2)), so a cleared value is a valid one.
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    // SAFETY: `pid` is this process's child and not yet reaped; both pointers are to live locals.
    assert_eq!(unsafe { libc::wait4(pid, &mut status, 0, &mut usage) }, pid);
    assert!(libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0, "mkfs wait status {status:#x}");
    // getrusage(2): ru_maxrss is in kilobytes on Linux and in bytes on macOS.
    let unit = if cfg!(target_os = "macos") { 1 } else { 1024 };
    let peak = usize::try_from(usage.ru_maxrss).unwrap() * unit;
    println!("mkfs peak RSS {:.3} MiB ({peak} bytes)", peak as f64 / MIB as f64);
    assert!(0 < peak && peak < 64 * MIB, "expected peak RSS below 64 MiB, got {peak} bytes");
}
