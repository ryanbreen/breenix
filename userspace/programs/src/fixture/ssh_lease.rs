//! Disposable, peer-restricted SSH account and listener for test boots.

use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader};
use std::net::Ipv4Addr;
use std::os::unix::fs::{chown, OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use breenix_suite::suite::{case_diagnostic, case_ms_left, CaseResult};
use libbreenix::accounts::{self, Account, UserAdd};
use libbreenix::syscall::{nr, raw};
use libbreenix::{errno::Errno, error::Error, process, signal};

const SETTINGS: &str = "/etc/breenix/test-ssh/transfer";

fn drain_lease_children() -> Result<(), String> {
    let deadline = Instant::now() + Duration::from_millis(case_ms_left().saturating_sub(250).min(1250));
    let child_exit = signal::sigmask(signal::SIGCHLD);
    let mut previous = 0;
    // Block before waitpid checks for a live child, so an exit before
    // sigtimedwait stays pending and wakes it immediately.
    signal::sigprocmask(signal::SIG_BLOCK, Some(&child_exit), Some(&mut previous))
        .map_err(|error| format!("block SSH child-exit signal: {error}"))?;
    let result = loop {
        match process::waitpid(-1, core::ptr::null_mut(), process::WNOHANG) {
            Err(Error::Os(Errno::ECHILD)) => break Ok(()),
            Err(Error::Os(Errno::EINTR)) => continue,
            Err(error) => break Err(format!("reap SSH lease child: {error}")),
            Ok(pid) if pid.raw() != 0 => continue,
            Ok(_) => {}
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break Err("SSH lease descendants did not exit before account removal".into());
        }
        // Breenix's rt_sigtimedwait takes a pair of signed 64-bit timespec fields.
        let timeout = [left.as_secs() as i64, i64::from(left.subsec_nanos())];
        let ret = unsafe {
            raw::syscall4(nr::SIGTIMEDWAIT, &child_exit as *const u64 as u64, 0,
                          timeout.as_ptr() as u64, 8)
        };
        match Error::from_syscall(ret as i64) {
            // On timeout, do a final reap in case the exit met the deadline.
            Ok(_) | Err(Error::Os(Errno::EINTR | Errno::EAGAIN)) => {}
            Err(error) => break Err(format!("wait for SSH child-exit signal: {error}")),
        }
    };
    let restore = signal::sigprocmask(signal::SIG_SETMASK, Some(&previous), None)
        .map_err(|error| format!("restore signal mask after SSH lease: {error}"));
    result.and(restore)
}

fn field<'a>(settings: &'a str, prefix: &str) -> Result<&'a str, String> {
    settings
        .lines()
        .find_map(|line| line.strip_prefix(prefix))
        .filter(|value| !value.is_empty())
        .ok_or_else(|| format!("missing {prefix}in transfer fixture settings"))
}

fn nonce() -> Result<String, String> {
    let mut random = [0u8; 16];
    let mut filled = 0;
    while filled < random.len() {
        match libbreenix::crypto::rand::getrandom_bytes(&mut random[filled..]) {
            Ok(n) if n > 0 => filled += n,
            _ => return Err("cannot get a transfer nonce".into()),
        }
    }
    Ok(random.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn authorize(account: &Account, key: &str) -> std::io::Result<()> {
    let ssh = Path::new(&account.home).join(".ssh");
    fs::create_dir(&ssh)?;
    fs::set_permissions(&ssh, fs::Permissions::from_mode(0o700))?;
    let keys = ssh.join("authorized_keys");
    use std::io::Write;
    writeln!(
        OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&keys)?,
        "{key}"
    )?;
    for path in [&ssh, &keys] {
        chown(path, Some(account.uid), Some(account.gid))?;
    }
    Ok(())
}

fn observe(
    child: &mut Child,
    log: File,
    nonce: &str,
    account: &Account,
    peer: Ipv4Addr,
    ready_record: &str,
    end_record: &str,
) -> Result<(), String> {
    let mut log = BufReader::new(log);
    let mut fingerprint = None;
    let mut end = None;
    loop {
        let exited = child.try_wait().map_err(|error| error.to_string())?;
        loop {
            let mut line = String::new();
            if log
                .read_line(&mut line)
                .map_err(|error| error.to_string())?
                == 0
            {
                break;
            }
            if !line.ends_with('\n') {
                log.seek_relative(-(line.len() as i64))
                    .map_err(|error| error.to_string())?;
                break;
            }
            if let Some(record) = line.strip_prefix("sshd: host key ED25519 ") {
                fingerprint = record.split_whitespace().next().map(str::to_owned);
            } else if line.starts_with("sshd: listening on ") {
                let fp = fingerprint
                    .as_deref()
                    .ok_or("sshd did not report its host key")?;
                case_diagnostic(&format!(
                    "{ready_record} nonce={nonce} fp={fp} peer={peer} user={} uid={} gid={}",
                    account.name, account.uid, account.gid
                ));
            } else if let Some(record) = line.strip_prefix("sshd: lease-end ") {
                end = Some(record.trim_end().to_owned());
            }
        }
        if let Some(status) = exited {
            let end = end.ok_or("sshd exited without its lease-end record")?;
            case_diagnostic(&format!("{end_record} nonce={nonce} {end}"));
            if status.success() && end == "reason=done refused=0" {
                return Ok(());
            }
            return Err(format!("SSH lease failed: {end}"));
        }
        if case_ms_left() < 1_500 {
            return Err("sshd did not end the SSH lease".into());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn lease(
    account: &Account,
    peer: Ipv4Addr,
    nonce: &str,
    ready_record: &str,
    end_record: &str,
) -> Result<(), String> {
    let done = Path::new(&account.home).join(format!(".transfer-done-{nonce}"));
    let log_path = format!("/tmp/transfer-{nonce}.log");
    let output = OpenOptions::new()
        .create_new(true)
        .append(true)
        .mode(0o600)
        .open(&log_path)
        .map_err(|error| error.to_string())?;
    let errors = output.try_clone().map_err(|error| error.to_string())?;
    let result = (|| {
        let log = File::open(&log_path).map_err(|error| error.to_string())?;
        let mut child = Command::new("/usr/sbin/sshd")
            // -e keeps the log out of syslog.
            .args(["-e", "--allow-peer", &peer.to_string(), "--lease-done"])
            .arg(done)
            .stdin(Stdio::null())
            .stdout(output)
            .stderr(errors)
            .spawn()
            .map_err(|error| error.to_string())?;
        let result = observe(
            &mut child,
            log,
            nonce,
            account,
            peer,
            ready_record,
            end_record,
        );
        if result.is_err() && child.try_wait().ok().flatten().is_none() {
            let _ = child.kill();
        }
        result
    })();
    let cleanup = fs::remove_file(&log_path).map_err(|error| error.to_string());
    result.and(cleanup)
}

pub fn with_listener(
    ready_record: &str,
    end_record: &str,
    verify: impl FnOnce(&Account, &str) -> CaseResult,
) -> CaseResult {
    let root = Path::new("/");
    let settings = fs::read_to_string(SETTINGS).map_err(|error| format!("{SETTINGS}: {error}"))?;
    let user = field(&settings, "user ")?;
    let key = field(&settings, "key ")?;
    let peer = field(&settings, "peer ")?
        .parse()
        .map_err(|_| "invalid transfer peer".to_owned())?;
    let uid = field(&settings, "uid ")?
        .parse()
        .ok()
        .filter(|uid| (1000..=60000).contains(uid))
        .ok_or("invalid transfer uid")?;
    let nonce = nonce()?;
    // A connection process can exit on disconnect before its unprivileged
    // channel child. Adopt those children here, before launching the listener.
    let was_subreaper = process::get_child_subreaper()
        .map_err(|error| format!("read SSH lease reaper setting: {error}"))?;
    process::set_child_subreaper(true)
        .map_err(|error| format!("adopt SSH lease descendants: {error}"))?;
    let result = (|| -> CaseResult {
        let account = accounts::useradd(
            root,
            user,
            &UserAdd {
                uid: Some(uid),
                shell: Some("/bin/bsh".into()),
                create_home: true,
                ..UserAdd::default()
            },
        )?;
        let served = authorize(&account, key)
            .map_err(|error| error.to_string())
            .and_then(|()| lease(&account, peer, &nonce, ready_record, end_record));
        let revoked = fs::remove_file(Path::new(&account.home).join(".ssh/authorized_keys"))
            .map_err(|error| format!("revoke transfer key: {error}"));
        drain_lease_children()?;
        let result = served.map_err(Into::into).and_then(|()| verify(&account, &nonce));
        let cleanup = accounts::userdel(root, user, true);
        result
            .and(revoked.map_err(Into::into))
            .and(cleanup.map_err(Into::into))
    })();
    let restore = process::set_child_subreaper(was_subreaper)
        .map_err(|error| format!("restore SSH lease reaper setting: {error}"));
    result.and(restore.map_err(Into::into))
}
