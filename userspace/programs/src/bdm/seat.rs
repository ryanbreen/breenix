//! The seat and the runtime directories that go with it.
//!
//! `/dev/seat0` decides who may take the display, claim the compositor, read input,
//! and play sound; assigning it revokes those four rights from its previous owner
//! (`kernel/src/fs/devfs/seat.rs`). bdm gives it to `greeter` while no session
//! runs and to the session's account while one does. The account also gets
//! `/run/bwm` (bwm's sockets, 0700) and `/run/user/<uid>` (0700). A directory an
//! account owned is moved aside and then emptied by a child that has become that
//! account, so a symbolic link planted inside it cannot make root remove anything
//! else, and the account cannot hold bdm up by stopping that child.
use super::pids;
use bu_accounts::Account;
use libbreenix::process::{self, ForkResult};
use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::{chown, MetadataExt, PermissionsExt};
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};

pub const BWM_DIR: &str = "/run/bwm";

pub struct Seat(libbreenix::seat::Seat);

impl Seat {
    pub fn open() -> Result<Seat, String> {
        libbreenix::seat::Seat::open().map(Seat).map_err(|e| format!("open /dev/seat0: {e:?}"))
    }
    /// The descriptor, which a session's child closes before it execs.
    pub fn fd(&self) -> libbreenix::types::Fd {
        self.0.fd()
    }
    pub fn assign(&self, who: &str, uid: u32, gid: u32) -> Result<(), String> {
        self.0.assign(uid, gid).map_err(|e| format!("SEAT_ASSIGN to {who} ({uid}:{gid}): {e:?}"))?;
        println!("[bdm] seat {who}");
        Ok(())
    }
}

/// Where an account's directory goes before it is emptied: a new name directly in
/// `/run`, which only root may change, so the account can neither reach it by its
/// old path nor keep bdm from using the old path again.
fn stale_name() -> String {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    format!("/run/{STALE_PREFIX}{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed))
}

/// The start of a moved-aside directory's name in `/run`.
const STALE_PREFIX: &str = ".bdm-stale-";

/// Remove `path` and what is under it. A directory owned by an account other than
/// root is first renamed out of the way, which frees `path` at once, and then
/// emptied as that account within `EMPTY_MS`. When that fails, the renamed
/// directory is left behind and reported; `path` is free either way.
pub fn clear(path: &str) -> Result<(), String> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(format!("{path}: {e}")),
    };
    if !meta.is_dir() {
        return fs::remove_file(path).map_err(|e| format!("remove {path}: {e}"));
    }
    if meta.uid() == 0 {
        return fs::remove_dir_all(path).map_err(|e| format!("remove {path}: {e}"));
    }
    let stale = stale_name();
    fs::rename(path, &stale).map_err(|e| format!("move {path} aside: {e}"))?;
    empty_as(meta.uid(), meta.gid(), &stale).map_err(|why| format!("{path}, moved to {stale}: {why}"))?;
    fs::remove_dir(&stale).map_err(|e| format!("remove {stale}: {e}"))
}

/// Try again to remove the directories an earlier `clear` moved aside and could not
/// empty, reporting each that is still there.
pub fn collect_stale() {
    let Ok(entries) = fs::read_dir("/run") else { return };
    for entry in entries.flatten() {
        let stale = entry.path();
        if !entry.file_name().as_encoded_bytes().starts_with(STALE_PREFIX.as_bytes()) {
            continue;
        }
        let Some(stale) = stale.to_str().map(str::to_owned) else { continue };
        let Ok(meta) = fs::symlink_metadata(&stale) else { continue };
        let removed = if !meta.is_dir() {
            fs::remove_file(&stale).map_err(|e| e.to_string())
        } else if meta.uid() == 0 {
            fs::remove_dir_all(&stale).map_err(|e| e.to_string())
        } else {
            empty_as(meta.uid(), meta.gid(), &stale).and_then(|()| fs::remove_dir(&stale).map_err(|e| e.to_string()))
        };
        if let Err(why) = removed {
            println!("[bdm] {stale} remains: {why}");
        }
    }
}

/// How long the child emptying an account's directory may take.
const EMPTY_MS: u64 = 2_000;

fn now_ms() -> u64 {
    libbreenix::time::now_monotonic().map_or(0, |t| (t.as_nanos() / 1_000_000) as u64)
}

/// Empty `path` in a child that has become `uid`:`gid` with no other groups. The
/// account may signal that child, so a stop, a kill, or a child still running
/// after `EMPTY_MS` is a failure, and a stopped or late child is killed.
fn empty_as(uid: u32, gid: u32, path: &str) -> Result<(), String> {
    let child = match process::fork().map_err(|e| format!("fork: {e:?}"))? {
        ForkResult::Child => {
            if bu_sys::accounts::session::take_identity("the directory's owner", uid, gid, &[]).is_err() {
                process::exit(1);
            }
            process::exit(if empty_tree(Path::new(path)).is_ok() { 0 } else { 1 });
        }
        ForkResult::Parent(child) => child.raw(),
    };
    let end = now_ms() + EMPTY_MS;
    let failure = loop {
        match pids::wait(child, process::WNOHANG | process::WUNTRACED) {
            Ok(Some(status)) if status & 0xff == 0x7f => break format!("its emptying child (uid {uid}) was stopped"),
            Ok(Some(0)) => return Ok(()),
            Ok(Some(status)) => return Err(format!("it could not be emptied as uid {uid} (wait status {status})")),
            Ok(None) if now_ms() >= end => break format!("its emptying child (uid {uid}) ran past {EMPTY_MS} ms"),
            Ok(None) => {
                let _ = libbreenix::time::sleep_ms(10);
            }
            Err(4) => (),
            Err(errno) => return Err(format!("wait for its emptying child: errno {errno}")),
        }
    };
    // SIGKILL ends a stopped process too; reap it if it is gone by the next look.
    pids::kill(child, libbreenix::signal::SIGKILL);
    let end = now_ms() + EMPTY_MS;
    while matches!(pids::wait(child, process::WNOHANG), Ok(None) | Err(4)) && now_ms() < end {
        let _ = libbreenix::time::sleep_ms(10);
    }
    Err(failure)
}

/// Empty `dir` as its owner. Each directory goes to mode 0700 before it is read, so
/// one the account left without write or search permission empties too; a symbolic
/// link is removed as a link (the entry's own type, as lstat gives it).
fn empty_tree(dir: &Path) -> std::io::Result<()> {
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            empty_tree(&entry.path())?;
            fs::remove_dir(entry.path())?;
        } else {
            fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}

/// A new directory at `path`, owned by `account`, mode 0700.
fn make_private(path: &str, account: &Account) -> Result<(), String> {
    fs::create_dir(path).map_err(|e| format!("create {path}: {e}"))?;
    chown(path, Some(account.uid), Some(account.gid)).map_err(|e| format!("chown {path}: {e}"))?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).map_err(|e| format!("chmod {path}: {e}"))
}

/// A fresh `/run/bwm` of `account`'s, mode 0700: the login screen's, for `greeter`.
pub fn prepare_bwm(account: &Account) -> Result<(), String> {
    clear(BWM_DIR)?;
    make_private(BWM_DIR, account)
}

/// `/run/bwm` and `/run/user/<uid>` for a session of `account`. A runtime directory
/// left by an earlier session of the same account is kept when it is still the
/// account's private directory.
pub fn prepare(account: &Account, runtime: &str) -> Result<(), String> {
    prepare_bwm(account)?;
    if !Path::new("/run/user").exists() {
        fs::create_dir("/run/user").map_err(|e| format!("create /run/user: {e}"))?;
        fs::set_permissions("/run/user", fs::Permissions::from_mode(0o755)).map_err(|e| format!("chmod /run/user: {e}"))?;
    }
    let kept = fs::symlink_metadata(runtime).is_ok_and(|m| m.is_dir() && m.uid() == account.uid && m.mode() & 0o7777 == 0o700);
    if !kept {
        clear(runtime)?;
        make_private(runtime, account)?;
    }
    Ok(())
}
