use std::{
    fs::OpenOptions,
    io::{self, Write},
    os::fd::AsRawFd,
};
#[path = "smbfsd/request_loop.rs"]
mod request_loop;
#[path = "smbfsd/shares.rs"]
mod shares;
fn run() -> Result<(), String> {
    let a: Vec<_> = std::env::args().skip(1).collect();
    if a.len() != 3 {
        return Err("usage: smbfsd //HOST/SHARE DIR OPTIONS".into());
    }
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
    let mut fs = smbfs::Namespace::new(connection);
    let mut dev = OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/ufs")
        .map_err(|e| format!("open /dev/ufs: {e}"))?;
    let fd = dev.as_raw_fd() as u32;
    unsafe { libbreenix::fs::mount(&a[0], &a[1], "ufs", 0, (&fd as *const u32).cast()) }
        .map_err(|e| format!("mount: {e}"))?;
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
    let args: Vec<_> = std::env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["--mount", source, directory, options] => {
            if let Err(e) = shares::mount_smb(source, directory, options, false) {
                eprintln!("mount: {e}");
                std::process::exit(32);
            }
            return;
        }
        ["--mount-all"] => {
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
