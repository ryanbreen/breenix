use std::{
    fs::{File, OpenOptions},
    io::{self, Write},
    os::fd::AsRawFd,
};
#[path = "smbfsd/request_loop.rs"]
mod request_loop;
#[path = "smbfsd/shares.rs"]
mod shares;
/// From now on, errors go to `log`: whoever started the daemon is about to
/// leave.
fn log_errors(log: &File) -> Result<(), String> {
    let fd = |f: &dyn AsRawFd| libbreenix::types::Fd::from_raw(f.as_raw_fd() as u64);
    libbreenix::io::dup2(fd(log), fd(&io::stderr())).map_err(|e| format!("standard error: {e}"))?;
    Ok(())
}
fn run() -> Result<(), String> {
    let mut a: Vec<_> = std::env::args().skip(1).collect();
    // A program that starts the daemon by itself keeps its messages.
    let detached = a.first().is_some_and(|a| a == "--serve");
    if detached {
        a.remove(0);
    }
    if a.len() != 3 {
        return Err("usage: smbfsd //HOST/SHARE DIR OPTIONS".into());
    }
    // The kernel's log, for when whoever started the daemon has left. All that
    // can fail comes before READY, which says that the share is mounted.
    let log = if detached {
        let log = OpenOptions::new().write(true).open("/dev/kmsg");
        Some(log.map_err(|e| format!("open /dev/kmsg: {e}"))?)
    } else {
        None
    };
    let o = smbfs::parse_mount_options(&a[0], &a[2]).map_err(str::to_owned)?;
    let c = smbfs::read_credentials(&o.credfile).map_err(str::to_owned)?;
    let creds = libsmb::auth::ntlm::Credentials {
        user: &c.username,
        password: &c.password,
        domain: &c.domain,
        workstation: "BREENIX",
    };
    let cap = if o.smb302 {
        libsmb::DialectCap::Smb302
    } else {
        libsmb::DialectCap::Default
    };
    let connection = smbfs::Connection::connect(&o.host, o.port, &o.share, &creds, cap)
        .map_err(|_| "SMB connection or authentication failed")?;
    let dialect = connection.dialect();
    let encrypted = connection.encrypted();
    let flags = if connection.read_only() { libbreenix::fs::MS_RDONLY } else { 0 };
    let mut fs = smbfs::Namespace::new(connection).owned_by(o.uid, o.gid);
    let mut dev = OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/ufs")
        .map_err(|e| format!("open /dev/ufs: {e}"))?;
    let fd = dev.as_raw_fd() as u32;
    unsafe { libbreenix::fs::mount(&a[0], &a[1], "ufs", flags, (&fd as *const u32).cast()) }
        .map_err(|e| format!("mount: {e}"))?;
    if let Some(log) = log {
        log_errors(&log)?;
    }
    let mut stdout = io::stdout();
    writeln!(
        stdout,
        "READY dialect=0x{dialect:04x} encrypted={}",
        u8::from(encrypted)
    )
    .and_then(|_| stdout.flush())
    .map_err(|e| e.to_string())?;
    request_loop::serve_requests(
        &mut dev,
        |request, now| {
            let result = fs.serve(request, now);
            (result, fs.recovery_count())
        },
        || unsafe {
            extern "C" {
                fn __breenix_malloc_release_cached() -> usize;
            }
            __breenix_malloc_release_cached();
        },
    )
}

fn main() {
    // mount(8) runs these two helper forms for SMB, so the portable mount
    // command needs no SMB code. Each prints mount's own diagnostics.
    // Read the arguments as bytes: a mount point need not be UTF-8.
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let words: Vec<_> = args.iter().map(|a| a.as_os_str()).collect();
    match words.as_slice() {
        [mode, fields @ ..] if *mode == "--mount" && fields.len() == 3 => {
            let text: Option<Vec<&str>> = fields.iter().map(|f| f.to_str()).collect();
            let result = match text.as_deref() {
                Some([source, directory, options]) => {
                    shares::mount_smb(source, directory, options)
                }
                _ => Err("invalid SMB configuration encoding".to_owned()),
            };
            if let Err(e) = result {
                eprintln!("mount: {e}");
                std::process::exit(32);
            }
            return;
        }
        [mode] if *mode == "--mount-all" => {
            let failed = shares::mount_all_from(std::path::Path::new("/etc/shares")).is_err();
            let flushed = io::stdout().flush().is_ok();
            std::process::exit(i32::from(failed || !flushed));
        }
        _ => {}
    }
    if let Err(e) = run() {
        eprintln!("smbfsd: {e}");
        std::process::exit(1);
    }
}
