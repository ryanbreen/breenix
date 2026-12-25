//! setconsole(8). TIOCCONS(2const) moves the writes to the system console to a
//! terminal, until the open description that asked closes (contract §1.2). So a
//! route leaves a child behind that keeps the terminal open. The child waits on
//! a FIFO for the next command, which asks it to let go.
use bu_sys::{process, shell};
use bu_vt as vt;
use std::{
    ffi::{OsStr, OsString},
    fs::{self, File},
    io::{self, IsTerminal, Read, Write},
    os::{
        fd::AsFd,
        unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt},
    },
    process::ExitCode,
};

const NAME: &str = "setconsole";
/// Only root can write in /run.
const GATE: &str = "/run/setconsole";
/// The lock that a command holds from its request until the child of the route it
/// replaces is gone and its own child waits. So a route and its child change together.
const TURN: &str = "/run/setconsole.lock";
/// flock(2)'s exclusive lock. bu-sys names it only on the hosts.
const LOCK_EX: i32 = 2;

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let args: Vec<_> = argv.skip(1).collect();
    let p = vt::options(
        NAME,
        env!("CARGO_PKG_VERSION"),
        &args,
        [bu_run::Spec::new("reset", Some('r'), bu_run::Flag)],
        "[-r | DEVICE]
Send the output of the system console to DEVICE, or to /dev/tty.
  -r, --reset    Send it to its usual place again",
    );
    let reset = p.options.iter().any(|o| o.name == "reset");
    let path = match (reset, p.operands.as_slice()) {
        (true, []) => OsStr::new("/dev/console"),
        (false, []) => OsStr::new("/dev/tty"),
        (false, [device]) => device,
        (true, _) => bu_run::fail(NAME, "--reset takes no device", 1),
        (false, _) => bu_run::fail(NAME, "expected at most one device", 1),
    };
    // Not blocking, so that a FIFO is refused and not waited for.
    let device = vt::checked(NAME, path, bu_sys::console::open(path.as_ref(), bu_sys::console::Access::Write, true));
    if device.is_terminal() && vt::state(&device).is_err() {
        // A pseudo-terminal, whose master sees no hangup while the child has it open.
        let mut msg = path.to_owned();
        msg.push(": use a virtual console such as /dev/tty2");
        bu_run::fail(NAME, msg, 1)
    }
    let turn = vt::checked(NAME, TURN, turn());
    vt::checked(NAME, path, vt::redirect(&device));
    // The request succeeded, so a child that still waits holds no route.
    vt::checked(NAME, GATE, release());
    if !vt::checked(NAME, path, is_console(&device)) {
        vt::checked(NAME, GATE, hold(device, turn));
    }
    ExitCode::SUCCESS
}

/// Whether this is one of the two devices whose writes a route moves. The
/// request on them resets the route.
fn is_console(device: &File) -> io::Result<bool> {
    let device = device.metadata()?.rdev();
    Ok(["/dev/console", "/dev/tty0"].iter().any(|name| fs::metadata(name).is_ok_and(|m| m.rdev() == device)))
}

/// Wait for the commands that came first. The lock lasts as long as the file is open.
fn turn() -> io::Result<File> {
    let turn = File::options().write(true).create(true).mode(0o600).open(TURN)?;
    process::flock(turn.as_fd(), LOCK_EX)?;
    Ok(turn)
}

/// Ask the child of an earlier route to close its terminal, and wait until it has.
fn release() -> io::Result<()> {
    // Without a reader this open fails with ENXIO (POSIX open()).
    let gate = File::options().write(true).custom_flags(bu_sys::OpenFlags::NONBLOCK as i32).open(GATE);
    let mut gate = match gate {
        Ok(gate) => gate,
        Err(e) if e.kind() == io::ErrorKind::NotFound || e.raw_os_error() == Some(bu_sys::errno::ENXIO) => {
            return Ok(())
        }
        Err(e) => return Err(e),
    };
    match gate.write_all(b"\n") {
        Err(e) if e.kind() != io::ErrorKind::BrokenPipe => return Err(e),
        _ => process::flock(gate.as_fd(), LOCK_EX),
    }
}

/// Leave a child behind that keeps `device` open until `release`. It holds the
/// lock on the gate for as long, and no other file.
fn hold(device: File, turn: File) -> io::Result<()> {
    match bu_sys::make_node(GATE.as_ref(), bu_sys::S_IFIFO | 0o600, 0) {
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
        _ => (),
    }
    // Open for writing too, so that the open does not wait and the read below
    // meets no end of file.
    let gate = File::options().read(true).write(true).open(GATE)?;
    if !gate.metadata()?.file_type().is_fifo() {
        return Err(io::Error::other("not a FIFO"));
    }
    process::flock(gate.as_fd(), LOCK_EX)?;
    let (mut detached, attached) = io::pipe()?;
    if let shell::Fork::Parent(_) = shell::fork()? {
        // End of file: the child has left this session, whose end could stop it, and
        // has closed what this command inherited.
        drop(attached);
        return detached.read(&mut [0]).map(drop);
    }
    // The child. It has no one to report to.
    let _ = process::setsid();
    let _ = std::env::set_current_dir("/");
    let _ = bu_sys::launch::redirect(&gate, 0);
    let _ = bu_sys::launch::redirect(&device, 1);
    let _ = bu_sys::launch::redirect(&attached, 2);
    drop((gate, device, turn, detached, attached));
    let _ = bu_sys::accounts::session::close_from(3);
    // Only the gate and the terminal are left once this closes the pipe.
    let gate = io::stdin();
    let _ = bu_sys::launch::redirect(&gate, 2);
    let _ = gate.lock().read(&mut [0]);
    // Close the terminal before the lock goes with the gate.
    bu_sys::launch::redirect(&gate, 1)
}
