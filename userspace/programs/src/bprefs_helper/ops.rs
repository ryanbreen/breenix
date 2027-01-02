//! The operations, run through the existing account, network, and time
//! commands with an argument vector in place of a shell, as root with PATH as
//! the whole environment. A network or network time operation first publishes
//! its configuration file (a scratch file beside it, fsync, rename, and an
//! fsync of the directory), so the setting survives a reboot, then applies it
//! live.
use super::fixed_address;
use super::netchange::{self, Change};
use super::netconf::{self, Method};
use super::network_time;
use super::new_password;
use super::request::Request;
use super::timechange::{self, TimeChange};
use super::timeconf;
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
const IFQUERY: &str = "/usr/sbin/ifquery";
const HOSTNAME: &str = "/bin/hostname";
const DATE: &str = "/bin/date";
const SVC: &str = "/usr/bin/svc";
const PROC_NET_DEV: &str = "/proc/net/dev";
const PROC_DHCP: &str = "/proc/breenix/dhcp";
/// The time client's service in init's table.
const NTP_SERVICE: &[u8] = b"ntp";
/// The desktop's zone on a system without /etc/localtime, as a `TZ` value
/// (`breengel::local_time`).
const DESKTOP_ZONE: &str = "/etc/desktop-zone";
/// The desktop's settings, which bwm and `breengel::local_time` read.
const DESKTOP_SETTINGS: &str = "/etc/bwm.conf";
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
    run_in(None, program, args)
}

/// `run` with `zone` as the `TZ` the command reads local times in.
fn run_in(zone: Option<String>, program: &str, args: &[&[u8]]) -> Result<(), String> {
    let out = command(program)
        .envs(zone.map(|zone| ("TZ", zone)))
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

/// Run ifup on `iface` without ifdown before it, and answer whether its
/// commands worked. When ifup has the interface on record as configured, it
/// does nothing without --force, and with it the status is 0 also when a
/// command failed (ifup(8)). So ifup then gets an empty record of its own. The
/// one that it keeps still has the interface as configured. When ifquery cannot
/// read that record, ifup does not run.
fn ifup_as_it_is(iface: &str) -> Result<(), String> {
    let asked = command(IFQUERY).args(["--state", iface]).output().map_err(|e| format!("{IFQUERY}: {e}"))?;
    match netchange::on_record(asked.status.code(), &asked.stderr) {
        Some(true) => {}
        Some(false) => return run(IFUP, &[iface.as_bytes()]),
        None => return Err(failure(IFQUERY, asked.status, &asked.stderr)),
    }
    let record = format!("/run/bprefs-helper.{}", std::process::id());
    let up = run(IFUP, &[format!("--state-dir={record}").as_bytes(), iface.as_bytes()]);
    let _ = std::fs::remove_dir_all(&record);
    up
}

/// Configure `iface` by `method`: its stanza, then ifup. ifup's answer is
/// the operation's; when it fails, the file gets back what it held, so the
/// boot step does not apply a stanza that did not apply now.
///
/// For a static address, ifdown runs first, forced because the kernel, not
/// ifup, configured the interface at boot; it deconfigures with the new
/// stanza, and reports a step it cannot undo and goes on. Then the interface's DHCP
/// client ends, and it runs again if ifup sets no address. For DHCP, ifup runs
/// alone (`ifup_as_it_is`): it asks the kernel's client to renew, and a lease
/// replaces the interface's address and routes when it comes. Where the boot
/// fixed the address, as on ARM64 QEMU, the kernel has no client for IPv4, and
/// the change is refused before anything is written or asked for. ifup's answer
/// would not do there: the client for DHCPv6 takes the same request
/// (kernel/src/net/control.rs, dhcp_request), so it can succeed without a lease
/// of IPv4 to come.
fn interface(iface: &str, method: &Method) -> Result<(), String> {
    let devices = read_config(PROC_NET_DEV)?;
    if !netchange::devices(&devices).contains(&iface.as_bytes()) {
        return Err(format!("no such interface: {iface}"));
    }
    if *method == Method::Dhcp && netchange::lacks_dhcp_client(&read_config(PROC_DHCP)?, iface) {
        return Err(format!("{iface} has a fixed address from boot and no DHCP client"));
    }
    let existed = std::fs::symlink_metadata(netconf::INTERFACES).is_ok();
    let old = read_config(netconf::INTERFACES)?;
    publish(netconf::INTERFACES, &netchange::set_interface(&old, iface, method))?;
    let up = match method {
        Method::Dhcp => ifup_as_it_is(iface),
        Method::Static { .. } => {
            let _ = run(IFDOWN, &[b"--force", iface.as_bytes()]);
            // Where this fails, ifup's answer says what is wrong.
            let ended = fixed_address::end_dhcp(iface);
            let up = run(IFUP, &[iface.as_bytes()]);
            if up.is_err() && ended.is_ok() {
                let _ = fixed_address::or_dhcp(iface);
            }
            up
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

fn sync_dir(dir: &Path) -> Result<(), String> {
    std::fs::File::open(dir).and_then(|d| d.sync_all()).map_err(|e| format!("{}: {e}", dir.display()))
}

/// Point /etc/localtime at the zone `name` under /usr/share/zoneinfo. The zone
/// must be a compiled zone (a TZif file) that stays inside the zone directory
/// once its links are followed. The new link is made beside /etc/localtime and
/// renamed over it. UTC, and a zone in `timeconf::RULES` with no compiled file,
/// go to /etc/desktop-zone instead, and /etc/localtime is then removed. So a
/// crash leaves the old zone or the new one.
fn zone(name: &str) -> Result<(), String> {
    use std::os::unix::fs::symlink;
    let localtime = Path::new(timeconf::LOCALTIME);
    let Some(etc) = localtime.parent() else { return Err(format!("{}: not a file path", timeconf::LOCALTIME)) };
    let path = Path::new(timeconf::ZONEINFO).join(name);
    let rule = timeconf::RULES.iter().find(|(zone, _)| *zone == name && (name == timeconf::UTC || !path.exists()));
    if let Some((_, rule)) = rule {
        publish(DESKTOP_ZONE, format!("{rule}\n").as_bytes())?;
        match std::fs::remove_file(localtime) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("{}: {e}", timeconf::LOCALTIME)),
        }
        return sync_dir(etc);
    }
    let missing = || format!("no such time zone: {name}");
    let zoneinfo = std::fs::canonicalize(timeconf::ZONEINFO).map_err(|_| missing())?;
    let real = std::fs::canonicalize(&path).map_err(|_| missing())?;
    if !real.starts_with(&zoneinfo) {
        return Err(missing());
    }
    let mut magic = [0u8; 4];
    let compiled = std::fs::File::open(&real)
        .and_then(|mut file| {
            if !file.metadata()?.is_file() {
                return Err(std::io::ErrorKind::InvalidInput.into());
            }
            file.read_exact(&mut magic)
        })
        .is_ok_and(|()| &magic == b"TZif");
    if !compiled {
        return Err(format!("{name} is not a compiled time zone"));
    }
    let scratch = etc.join(".localtime.bprefs-helper");
    // A link a crashed helper left is not anyone's data.
    let _ = std::fs::remove_file(&scratch);
    if let Err(e) = symlink(&path, &scratch).and_then(|()| std::fs::rename(&scratch, localtime)) {
        let _ = std::fs::remove_file(&scratch);
        return Err(format!("{}: {e}", timeconf::LOCALTIME));
    }
    sync_dir(etc)
}

/// A file's bytes, if it exists.
fn snapshot(path: &str) -> Result<Option<Vec<u8>>, String> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => read_config(path).map(Some),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{path}: {e}")),
    }
}

/// Put back what `snapshot` saw.
fn put_back(path: &str, saved: &Option<Vec<u8>>) -> Result<(), String> {
    match saved {
        Some(bytes) => publish(path, bytes),
        None => match std::fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(format!("{path}: {e}")),
        },
    }
}

/// Turn network time on with `servers` (written to the servers file first),
/// or off, then restart or stop the time client through init. svc's answer
/// is the operation's; when it fails, the files get back what they held, so
/// the next boot does what this one does. When a later request came instead,
/// the files are that one's, and nothing goes back.
fn network_time(on: bool, servers: &[String]) -> Result<(), String> {
    let flag = snapshot(network_time::FLAG)?;
    let listed = snapshot(timeconf::SNTP_SERVERS)?;
    if on {
        let old = listed.clone().unwrap_or_default();
        publish(timeconf::SNTP_SERVERS, &timechange::servers_file(&old, servers))?;
    }
    let changed = publish(network_time::FLAG, timechange::flag_file(on))
        .and_then(|()| run(SVC, &[if on { b"restart" } else { b"stop" }, NTP_SERVICE]));
    let why = match changed {
        Err(why) if !why.contains(libbreenix::services::OVERTAKEN) => why,
        _ => return Ok(()),
    };
    let back: Vec<String> = [put_back(network_time::FLAG, &flag), if on { put_back(timeconf::SNTP_SERVERS, &listed) } else { Ok(()) }]
        .into_iter()
        .filter_map(Result::err)
        .collect();
    Err(if back.is_empty() { why } else { format!("{why}; {}", back.join("; ")) })
}

/// Set the clock to `local`, a local date and time date reads in the zone the
/// desktop shows. The time client notices by itself that somebody set the clock.
fn set_time(local: &str) -> Result<(), String> {
    run_in(breengel::local_time::session_zone(), DATE, &[b"-s", local.as_bytes()])
}

/// Give the desktop's settings the text that `with` makes of theirs.
fn desktop(with: impl FnOnce(&str) -> String) -> Result<(), String> {
    let settings = String::from_utf8(read_config(DESKTOP_SETTINGS)?).map_err(|_| format!("{DESKTOP_SETTINGS} is not UTF-8"))?;
    publish(DESKTOP_SETTINGS, with(&settings).as_bytes())
}

/// Carry out a change of the date and time, or of the desktop's settings.
fn time(change: &TimeChange) -> Result<(), String> {
    match change {
        TimeChange::Zone(name) => zone(name),
        TimeChange::NetworkTime { on, servers } => network_time(*on, servers),
        TimeChange::Time(local) => set_time(local),
        TimeChange::Hours24(on) => desktop(|settings| breengel::local_time::with_hours_24(settings, *on)),
        TimeChange::Light(on) => desktop(|settings| timechange::with_appearance(settings, *on)),
    }
}

/// Carry out `request` for the caller `caller`. The caller has been
/// authenticated and authorized, and the target rules hold.
pub fn perform(request: &Request<'_>, caller_uid: u32, caller: &[u8]) -> Result<(), String> {
    let login = request.login;
    if let Some(change) = &request.network {
        return network(change);
    }
    if let Some(change) = &request.time {
        return time(change);
    }
    match request.op {
        // Root needs no old password; anyone else's was checked as the
        // caller's password and is checked again by the update, which also keeps
        // to the minimum age of the password, as passwd does.
        Op::Password if caller_uid == 0 => chpasswd(caller, request.new_password),
        Op::Password => {
            let name = std::str::from_utf8(caller).map_err(|_| "account name is not UTF-8".to_string())?;
            let old = Secret(request.password.to_vec());
            let new = Secret(request.new_password.to_vec());
            new_password::renew(name, &old, &new)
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
        Op::Zone | Op::NetworkTime | Op::Time | Op::Hours | Op::Appearance => Err(format!("{}: the request has no time change", request.op.name())),
    }
}
