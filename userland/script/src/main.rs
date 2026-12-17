#[cfg(not(target_os = "freebsd"))]
mod log;
#[cfg(not(target_os = "freebsd"))]
mod options;
#[cfg(not(target_os = "freebsd"))]
#[cfg_attr(target_os = "linux", path = "linux.rs")]
#[cfg_attr(target_os = "macos", path = "macos.rs")]
mod platform;
#[cfg(not(target_os = "freebsd"))]
mod record;

#[cfg(not(target_os = "freebsd"))]
fn main() -> std::process::ExitCode {
    record::main()
}

// FreeBSD has a PTY allocator, but no verified mode or signal tables yet.
#[cfg(target_os = "freebsd")]
fn main() -> std::io::Result<()> {
    Err(std::io::ErrorKind::Unsupported.into())
}
