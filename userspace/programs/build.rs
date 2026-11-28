use std::{env, fs, path::PathBuf};

fn main() {
    let root = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("manifest directory"))
        .join("../..");
    println!("cargo:rerun-if-changed={}", root.join("rust-fork.toml").display());
    // The linker argument names a stable path even when its contents change.
    println!("cargo:rerun-if-changed=linker.ld");
    println!("cargo:rerun-if-changed=linker-hosted.ld");
    println!("cargo:rerun-if-env-changed=BREENIX_RUST_FORK_LIBRARY");
    println!("cargo:rerun-if-env-changed=BREENIX_RUST_FORK_DEV");
    let target = env::var("TARGET").expect("Cargo target");
    let hosted = target.ends_with("-breenix-hosted");
    let status = std::process::Command::new(root.join("scripts/rust-fork.sh"))
        .arg(if hosted { "hosted-library" } else { "verify" })
        .status()
        .expect("validate the pinned Rust library");
    assert!(status.success(), "Rust library pin validation failed");
    // libc is built separately by build.sh and linked as a native archive.
    // Cargo otherwise considers these binaries fresh when only libc changes.
    let arch = env::var("CARGO_CFG_TARGET_ARCH").expect("target architecture");
    let libc_target = if hosted && arch == "x86_64" {
        "x86_64-breenix-c".to_string()
    } else {
        format!("{arch}-breenix")
    };
    // A staged sysroot names its own archive; the default build uses libc's target directory.
    println!("cargo:rerun-if-env-changed=BREENIX_LIBC_ARCHIVE");
    let archive = env::var_os("BREENIX_LIBC_ARCHIVE").map(PathBuf::from).unwrap_or_else(|| {
        PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("manifest directory")).join(format!(
            "../../libs/libbreenix-libc/target/{libc_target}/release/libc.a"
        ))
    });
    println!("cargo:rerun-if-changed={}", archive.display());
    if hosted {
        println!("cargo:rerun-if-changed=target/hosted/bunwind/{target}/release/libbunwind.a");
    }

    // Discover C-library functions used by the thread, IPC, terminal, networking and
    // Rust std suites so each can call the functions present, or report those it lacks.
    const PREFIXES: &[&str] = &["pthread_", "sched_", "sig", "mq_", "sem", "shm", "msg"];
    const OTHERS: &[&str] = &[
        "raise", "sysconf", "__errno_location", "exit", "getpid", "close", "pipe", "read", "write", "kill",
        "open", "unlink", "stat", "fstat", "lseek", "ftruncate", "mmap", "munmap", "umask", "poll", "select",
        "mkfifo", "ftok", "ioctl", "isatty", "posix_openpt", "grantpt", "unlockpt", "ptsname", "tcgetattr",
        "tcsetattr", "tcflush", "tcdrain", "tcflow", "tcsendbreak", "tcgetpgrp", "tcsetpgrp", "tcgetsid",
        "cfgetispeed", "cfgetospeed", "cfsetispeed", "cfsetospeed", "setsid", "getsid", "setpgid", "getpgid",
        "socket", "socketpair", "bind", "listen", "accept", "accept4", "connect", "send", "recv",
        "sendto", "recvfrom", "sendmsg", "recvmsg", "shutdown", "setsockopt", "getsockopt", "getsockname",
        "getpeername", "fcntl", "epoll_create1", "epoll_ctl", "epoll_wait", "getaddrinfo", "freeaddrinfo",
        "getnameinfo", "gai_strerror", "inet_pton", "inet_ntop", "execvp", "setuid", "setgid", "chroot",
        "realpath", "fdopendir", "unlinkat",
    ];
    println!("cargo:rustc-check-cfg=cfg(libc_has, values(any()))");
    // The programs this crate builds link this archive, so a missing one is a build error,
    // rather than a build that treats each probed function as absent.
    let bytes = fs::read(&archive)
        .unwrap_or_else(|error| panic!("cannot read libc archive {}: {error}", archive.display()));
    for name in archive_symbols(&bytes) {
        let wanted = PREFIXES.iter().any(|p| name.starts_with(p)) || OTHERS.contains(&name.as_str());
        if wanted && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
            println!("cargo:rustc-cfg=libc_has=\"{name}\"");
        }
    }
}

/// The names in a GNU ar archive's symbol index (the `/` or `/SYM64/` member): a
/// big-endian count, that many member offsets, then the names, each NUL-terminated.
fn archive_symbols(bytes: &[u8]) -> Vec<String> {
    const HEADER: usize = 60;
    if !bytes.starts_with(b"!<arch>\n") || bytes.len() < 8 + HEADER {
        return Vec::new();
    }
    let header = &bytes[8..8 + HEADER];
    let name = String::from_utf8_lossy(&header[..16]);
    let width = match name.trim_end() {
        "/" => 4,
        "/SYM64/" => 8,
        _ => return Vec::new(),
    };
    let Some(size) = String::from_utf8_lossy(&header[48..58]).trim().parse::<usize>().ok() else {
        return Vec::new();
    };
    let Some(body) = bytes.get(8 + HEADER..8 + HEADER + size) else { return Vec::new() };
    let Some(count) = body.get(..width).map(|b| b.iter().fold(0usize, |n, &x| n << 8 | x as usize)) else {
        return Vec::new();
    };
    let Some(names) = body.get(width + count * width..) else { return Vec::new() };
    names
        .split(|&b| b == 0)
        .filter(|n| !n.is_empty())
        .take(count)
        .map(|n| String::from_utf8_lossy(n).into_owned())
        .collect()
}
