//! TIOCCONS(2const) with the Breenix last-close rule (contract §1.2).
//! Keep exactly the installing description alive until reset. One local
//! connection ends that hold, without a PID file, polling or signals.
use bu_vt as vt;
use std::{
    ffi::OsStr,
    fs::{self, DirBuilder, File},
    io::{self, Read, Write},
    os::{
        fd::AsFd,
        unix::{
            fs::{DirBuilderExt, MetadataExt},
            net::{UnixListener, UnixStream},
            process::CommandExt,
        },
    },
    process::{Command, ExitCode, Stdio},
};

// Private runtime state under init's root-owned runtime directory.
const DIR: &str = "/run/breenix/setconsole";
const SOCKET: &str = "/run/breenix/setconsole/close";
const LOCK: &str = "/run/breenix/setconsole/lock";

fn hold() -> io::Result<()> {
    // stdin is the target, stdout the startup acknowledgement, stderr null.
    // Drop any extra descriptors inherited from the shell.
    libbreenix::io::close_range(3, u32::MAX).map_err(|e| io::Error::other(e.to_string()))?;
    let socket = UnixListener::bind(SOCKET)?;
    io::stdout().write_all(b"+")?;
    io::stdout().flush()?;
    let (mut peer, _) = socket.accept()?;
    // Release stdin before acknowledging, even if the caller immediately
    // runs deallocvt. Redirection has already been reset by the caller.
    bu_sys::launch::redirect(&File::open("/dev/null")?, 0)?;
    peer.write_all(b"-")
}

fn release_holder() -> io::Result<()> {
    match UnixStream::connect(SOCKET) {
        Ok(mut peer) => {
            let mut ack = [0];
            peer.read_exact(&mut ack)?;
            if ack != *b"-" {
                return Err(io::Error::other("invalid reset acknowledgement"));
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => {}
        Err(e) => return Err(e),
    }
    fs::remove_file(SOCKET)
}

fn apply(device: &OsStr) -> io::Result<()> {
    let target = vt::open(device, false)?;
    let dev = target.metadata()?.rdev();
    let reset =
        dev == fs::metadata("/dev/console")?.rdev() || dev == fs::metadata("/dev/tty0")?.rdev();
    // /dev/tty can open a PTY slave. A detached holder would keep the
    // master from seeing hangup at logout. Check the actual descriptor
    // before TIOCCONS changes the route (console contract §4.1).
    if !reset {
        vt::state(&target).map_err(|e| {
            if e.raw_os_error() == Some(bu_sys::errno::ENOTTY) {
                io::Error::other("use a virtual console such as /dev/tty2")
            } else {
                e
            }
        })?;
    }
    match DirBuilder::new().mode(0o700).create(DIR) {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        result => result?,
    }
    let meta = fs::symlink_metadata(DIR)?;
    if !meta.is_dir() || meta.uid() != 0 || meta.mode() & 0o077 != 0 {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let lock = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(LOCK)?;
    bu_sys::lock_exclusive(lock.as_fd())?;
    // A failed install (including EBUSY) must leave the previous owner
    // alone. A successful install can retire a holder left by a direct
    // ioctl reset outside setconsole.
    vt::redirect(&target)?;
    release_holder()?;
    if reset {
        return Ok(());
    }
    let mut cmd = Command::new(std::env::current_exe()?);
    cmd.arg0("setconsole-holder")
        .arg("--hold-stdin")
        .current_dir("/")
        .env_clear()
        .stdin(target)
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    bu_sys::launch::new_session(&mut cmd, false);
    let mut child = cmd.spawn()?;
    drop(cmd);
    let mut ack = [0];
    if child.stdout.take().unwrap().read_exact(&mut ack).is_err() || ack != *b"+" {
        let _ = child.wait();
        return Err(io::Error::other("cannot retain the console destination"));
    }
    Ok(())
}

pub fn main(mut argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    let name = argv.next();
    let args: Vec<_> = argv.collect();
    if args.len() == 1
        && args[0] == "--hold-stdin"
        && name.is_some_and(|n| n == "setconsole-holder")
        && bu_sys::user_ids() == (0, 0)
    {
        std::process::exit(i32::from(hold().is_err()))
    }
    let p = vt::options(
        "setconsole",
        env!("CARGO_PKG_VERSION"),
        &args,
        [bu_run::Spec::new("reset", Some('r'), bu_run::Flag)],
        "[-r | DEVICE]
Route console writes to a virtual console (default /dev/tty). Serial retains its copy.
Pseudo-terminals are unsupported. Over SSH, specify a device such as /dev/tty2.
  -r, --reset  End redirection, like selecting /dev/console",
    );
    let device = match (p.options.is_empty(), p.operands.as_slice()) {
        (true, [path]) => *path,
        (true, []) => OsStr::new("/dev/tty"),
        (false, []) => OsStr::new("/dev/console"),
        _ => bu_run::fail("setconsole", "expected a device or --reset", 1),
    };
    if bu_sys::user_ids() != (0, 0) {
        bu_run::fail("setconsole", "root privileges required", 1)
    }
    vt::checked("setconsole", device, apply(device));
    ExitCode::SUCCESS
}
