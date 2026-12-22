//! The operations, run through the existing account and network commands with
//! an argument vector in place of a shell, as root with PATH as the whole
//! environment. A network operation first publishes its configuration file
//! (a scratch file beside it, fsync, rename, and an fsync of the directory),
//! so the setting survives a reboot, then applies it live.
use super::netchange::{self, Change};
use super::netconf::{self, Method};
use super::request::Request;
use super::wire::Op;
use bu_login::session::Secret;
use std::ffi::OsStr;
use std::io::{Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::process::{Command, Stdio};

pub const PATH: &str = "/usr/sbin:/usr/bin:/sbin:/bin";
const USERADD: &str = "/usr/sbin/useradd";
const USERDEL: &str = "/usr/sbin/userdel";
const USERMOD: &str = "/usr/sbin/usermod";
const CHPASSWD: &str = "/usr/sbin/chpasswd";
const GPASSWD: &str = "/usr/bin/gpasswd";
const IFUP: &str = "/usr/sbin/ifup";
const IFDOWN: &str = "/usr/sbin/ifdown";
const HOSTNAME: &str = "/bin/hostname";
const PROC_NET_DEV: &str = "/proc/net/dev";
/// The largest configuration file the helper rewrites.
const FILE_LIMIT: u64 = 1024 * 1024;

fn command(program: &str) -> Command {
    let mut command = Command::new(program);
    command.env_clear().env("PATH", PATH).current_dir("/").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
    command
}

/// What a command said when it failed: its last line on standard error, or
/// its status.
fn failure(program: &str, status: std::process::ExitStatus, stderr: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr);
    match text.lines().map(str::trim).rfind(|l| !l.is_empty()) {
        Some(line) => line.to_string(),
        None => format!("{program}: {status}"),
    }
}

fn run(program: &str, args: &[&[u8]]) -> Result<(), String> {
    let out = command(program)
        .args(args.iter().map(|a| OsStr::from_bytes(a)))
        .output()
        .map_err(|e| format!("{program}: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(failure(program, out.status, &out.stderr))
    }
}

/// Set `login`'s password through chpasswd, which hashes it at the default
/// cost. The `login:password` line is built in one buffer of its exact size
/// and wiped when it has been written.
fn chpasswd(login: &[u8], password: &[u8]) -> Result<(), String> {
    let mut child = command(CHPASSWD).stdin(Stdio::piped()).spawn().map_err(|e| format!("{CHPASSWD}: {e}"))?;
    let mut line = Vec::with_capacity(login.len() + password.len() + 2);
    line.extend_from_slice(login);
    line.push(b':');
    line.extend_from_slice(password);
    line.push(b'\n');
    let line = Secret(line);
    let written = child.stdin.take().map(|mut stdin| stdin.write_all(&line.0));
    drop(line);
    let out = child.wait_with_output().map_err(|e| format!("{CHPASSWD}: {e}"))?;
    match written {
        Some(Ok(())) if out.status.success() => Ok(()),
        Some(Err(e)) if out.status.success() => Err(format!("{CHPASSWD}: {e}")),
        _ => Err(failure(CHPASSWD, out.status, &out.stderr)),
    }
}

/// A configuration file's bytes, empty when it does not exist yet.
fn read_config(path: &str) -> Result<Vec<u8>, String> {
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("{path}: {e}")),
    };
    let mut data = Vec::new();
    file.take(FILE_LIMIT + 1).read_to_end(&mut data).map_err(|e| format!("{path}: {e}"))?;
    if data.len() as u64 > FILE_LIMIT {
        return Err(format!("{path}: too large"));
    }
    Ok(data)
}

/// Replace `path` with `bytes`, mode 0644: a scratch file in the same
/// directory, written and synced, renamed over the file, and the directory
/// synced, so a crash leaves the old file or the new one. The directories are
/// root's, so nobody else can put a link at the scratch name.
fn publish(path: &str, bytes: &[u8]) -> Result<(), String> {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    let target = Path::new(path);
    let (Some(dir), Some(name)) = (target.parent(), target.file_name()) else {
        return Err(format!("{path}: not a file path"));
    };
    std::fs::DirBuilder::new().recursive(true).mode(0o755).create(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let mut scratch_name = std::ffi::OsString::from(".");
    scratch_name.push(name);
    scratch_name.push(".bprefs-helper");
    let scratch = dir.join(scratch_name);
    // A scratch file a crashed helper left is not anyone's data.
    let _ = std::fs::remove_file(&scratch);
    let written = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o644)
        .open(&scratch)
        .and_then(|mut file| file.write_all(bytes).and_then(|()| file.sync_all()))
        .and_then(|()| std::fs::rename(&scratch, target));
    if let Err(e) = written {
        let _ = std::fs::remove_file(&scratch);
        return Err(format!("{path}: {e}"));
    }
    std::fs::File::open(dir).and_then(|d| d.sync_all()).map_err(|e| format!("{}: {e}", dir.display()))
}

/// Configure `iface` by `method`: its stanza, then ifup. ifup's answer is
/// the operation's; when it fails, the file gets back what it held, so the
/// boot step does not apply a stanza that did not apply now.
///
/// For a static address, ifdown runs first, forced because the kernel, not
/// ifup, configured the interface at boot; it deconfigures with the new
/// stanza, and reports a step it cannot undo and goes on. For DHCP, ifup runs
/// alone: it asks the kernel's client to renew, and a lease replaces the
/// interface's address and routes when it comes. Where the kernel runs a
/// client only for other drivers (an address fixed at boot, as on ARM64 QEMU),
/// it refuses that request before changing the interface, so the interface
/// keeps its address (kernel/src/net/control.rs, dhcp_request).
fn interface(iface: &str, method: &Method) -> Result<(), String> {
    let devices = read_config(PROC_NET_DEV)?;
    if !netchange::devices(&devices).contains(&iface.as_bytes()) {
        return Err(format!("no such interface: {iface}"));
    }
    let existed = std::fs::symlink_metadata(netconf::INTERFACES).is_ok();
    let old = read_config(netconf::INTERFACES)?;
    publish(netconf::INTERFACES, &netchange::set_interface(&old, iface, method))?;
    let up = match method {
        Method::Dhcp => run(IFUP, &[b"--force", iface.as_bytes()]),
        Method::Static { .. } => {
            let _ = run(IFDOWN, &[b"--force", iface.as_bytes()]);
            run(IFUP, &[iface.as_bytes()])
        }
    };
    let Err(why) = up else { return Ok(()) };
    let back = if existed {
        publish(netconf::INTERFACES, &old)
    } else {
        std::fs::remove_file(netconf::INTERFACES).map_err(|e| format!("{}: {e}", netconf::INTERFACES))
    };
    Err(match back {
        Ok(()) => why,
        Err(e) => format!("{why}; {e}"),
    })
}

/// Carry out a network change.
fn network(change: &Change) -> Result<(), String> {
    match change {
        Change::Interface { iface, method } => interface(iface, method),
        Change::Nameservers(servers) => {
            let old = read_config(netconf::RESOLV_CONF)?;
            publish(netconf::RESOLV_CONF, &netchange::set_nameservers(&old, servers))
        }
        Change::Hostname(name) => {
            publish(netchange::HOSTNAME, &netchange::hostname_file(name))?;
            run(HOSTNAME, &[name.as_bytes()])
        }
    }
}

/// Carry out `request` for the caller `caller`. The caller has been
/// authenticated and authorized, and the target rules hold.
pub fn perform(request: &Request<'_>, caller_uid: u32, caller: &[u8]) -> Result<(), String> {
    let login = request.login;
    if let Some(change) = &request.network {
        return network(change);
    }
    match request.op {
        // Root needs no old password; anyone else's was checked as the
        // caller's password and is checked again by the update.
        Op::Password if caller_uid == 0 => chpasswd(caller, request.new_password),
        Op::Password => {
            let name = std::str::from_utf8(caller).map_err(|_| "account name is not UTF-8".to_string())?;
            let old = Secret(request.password.to_vec());
            let new = Secret(request.new_password.to_vec());
            bu_shadow::renew(name, &old, &new)
        }
        Op::SetPassword => chpasswd(login, request.new_password),
        Op::AddUser => {
            run(USERADD, &[b"-m", b"-s", b"/bin/bsh", b"-c", request.full_name, login])?;
            // A half-made account is removed again, so a failed add leaves no account.
            let rest = chpasswd(login, request.new_password).and_then(|()| {
                if request.admin { run(USERMOD, &[b"-aG", b"wheel", login]) } else { Ok(()) }
            });
            if rest.is_err() {
                let _ = run(USERDEL, &[b"-r", login]);
            }
            rest
        }
        Op::RemoveUser => run(USERDEL, &[b"-r", login]),
        Op::SetAdmin if request.admin => run(USERMOD, &[b"-aG", b"wheel", login]),
        Op::SetAdmin => run(GPASSWD, &[b"-d", login, b"wheel"]),
        // `parse` gives each of these its change, handled above.
        Op::Interface | Op::Dns | Op::Hostname => Err(format!("{}: the request has no network change", request.op.name())),
    }
}
