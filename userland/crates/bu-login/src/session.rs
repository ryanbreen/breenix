//! Starting a session as an account, shared by login, su, runuser, sulogin,
//! vlock, and sudo (`docs/users/design.md`, section 3, "Identity, PAM-free").
//! There is no pluggable module layer: each program authenticates its own way,
//! then reads the account files through these checks and becomes the account
//! through bu-sys.
//!
//! 1. `inspect` and `validate`: a strict passwd entry, a shadow line, not
//!    expired, and a shell listed in `/etc/shells`.
//! 2. `grant_terminal`: the session's terminal becomes the account's, mode
//!    0620, group tty. The system console stays root's 0600.
//! 3. `take_identity`: supplementary groups, then the group IDs, then the user
//!    IDs, each read back; for a target other than root, regaining uid 0 must
//!    then fail.
use bu_accounts::{parse, today, Account, Database, Result};
use bu_sys::accounts::session as sys;
pub use bu_sys::accounts::session::{groups, real_uid, Secret};
use std::{
    fs,
    os::{
        fd::{AsFd, BorrowedFd},
        unix::fs::{fchown, MetadataExt, PermissionsExt},
    },
    path::Path,
};

/// The group that owns terminals (`docs/users/design.md`, section 4).
pub const TTY_GROUP: u32 = 5;
/// The group whose members may become root through su and the default sudo policy.
pub const WHEEL_GROUP: u32 = 10;
/// The PATH an administrative command receives (sudo resets to it).
pub const SECURE_PATH: &str = "/usr/sbin:/usr/bin:/sbin:/bin";

/// `/etc/login.defs`: one `KEY value` per line, `#` comments. A missing or
/// unreadable file, or a malformed value, keeps the secure default.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LoginDefs {
    /// The file creation mask a session starts with (`UMASK`, octal; default 022).
    pub umask: u32,
    /// Whether login accepts uid 0 on a remote line, a pseudo-terminal
    /// (`ROOT_LOGIN yes`; default no). Root logs in on the local console and
    /// virtual terminals with its own password whatever this says.
    pub root_login: bool,
    /// Seconds a refused authentication waits before it answers (`FAIL_DELAY`; default 2).
    pub fail_delay: u32,
}
impl Default for LoginDefs {
    fn default() -> Self {
        Self {
            umask: 0o022,
            root_login: false,
            fail_delay: 2,
        }
    }
}
impl LoginDefs {
    pub fn parse(text: &str) -> Self {
        let mut defs = Self::default();
        for line in text.lines() {
            let line = line.trim();
            if line.starts_with('#') {
                continue;
            }
            let mut words = line.split_whitespace();
            let (Some(key), Some(value), None) = (words.next(), words.next(), words.next()) else {
                continue;
            };
            match key {
                "UMASK" => {
                    if let Ok(mask) = u32::from_str_radix(value, 8) {
                        if mask <= 0o777 {
                            defs.umask = mask;
                        }
                    }
                }
                "ROOT_LOGIN" => defs.root_login = value == "yes",
                "FAIL_DELAY" => {
                    if let Ok(seconds) = value.parse::<u32>() {
                        defs.fail_delay = seconds.min(60);
                    }
                }
                _ => {}
            }
        }
        defs
    }
    pub fn read(root: &Path) -> Self {
        fs::read_to_string(root.join("etc/login.defs"))
            .map(|text| Self::parse(&text))
            .unwrap_or_default()
    }
    /// Wait the failure delay. The wait is fixed: it does not depend on why
    /// the authentication failed.
    pub fn fail_wait(&self) {
        std::thread::sleep(std::time::Duration::from_secs(u64::from(self.fail_delay)));
    }
}

/// The login shells `/etc/shells` lists: absolute paths, one per line.
pub fn shells(root: &Path) -> Vec<String> {
    fs::read_to_string(root.join("etc/shells"))
        .unwrap_or_default()
        .lines()
        .map(str::trim)
        .filter(|line| !line.starts_with('#') && parse::absolute(line.as_bytes()))
        .map(str::to_owned)
        .collect()
}

/// An account that passed `validate`, with its shadow password field.
pub struct Entry {
    pub account: Account,
    hash: String,
    password_usable: bool,
}
impl Entry {
    /// Whether `password` is this account's: a SHA-512-crypt hash that has
    /// not aged out matches it. Locked, `*`, empty and other hashes do not match.
    pub fn password_matches(&self, password: &[u8]) -> bool {
        self.password_usable && self.secret_matches(password)
    }
    /// Whether `password` matches the stored hash, whatever its age. A caller
    /// that uses this must act on `Status::age` itself.
    pub fn secret_matches(&self, password: &[u8]) -> bool {
        // crypt(5): the setting is the hash up to its last `$`, and hashing
        // the password with it yields the whole hash again.
        let Some(end) = self.hash.rfind('$').filter(|_| self.hash.starts_with("$6$")) else {
            return false;
        };
        let Ok(made) = bu_crypt::crypt(password, &self.hash[..end]) else {
            return false;
        };
        // Compare each byte, so the time does not tell where they differ.
        made.len() == self.hash.len()
            && made
                .bytes()
                .zip(self.hash.bytes())
                .fold(0, |diff, (a, b)| diff | (a ^ b))
                == 0
    }
    /// Whether the account's password is locked or unset, so that no input
    /// can match it.
    pub fn password_locked(&self) -> bool {
        !self.hash.starts_with("$6$")
    }
}

/// What the account files say about one account, before any policy.
pub struct Status {
    pub entry: Entry,
    pub expired: bool,
    /// The login shell is listed in `/etc/shells`.
    pub shell_listed: bool,
    pub age: parse::PasswordAge,
}

/// Look up `name` for a program whose policy differs from `validate`'s, such
/// as runuser, which root uses to run service accounts.
pub fn inspect(root: &Path, name: &str) -> Result<Status> {
    let db = Database::read_for_login(root)?;
    let account = db.account(name).ok_or("unknown or malformed account")?;
    let shadow = db.shadow(name).ok_or("no usable shadow entry")?;
    let today = today();
    let shell_listed = shells(root).contains(&account.shell);
    Ok(Status {
        expired: shadow.expired(today),
        shell_listed,
        age: shadow.password_age(today),
        entry: Entry {
            account,
            hash: std::str::from_utf8(shadow.fields[1]).unwrap_or("").to_owned(),
            password_usable: shadow.password_allowed(today),
        },
    })
}

/// Whether a row of the shadow file names `name` with a password in it,
/// whether or not `inspect` can check it: a second field that is not empty
/// and does not start with `!` or `*` (shadow(5)). The file is read as bytes,
/// whatever its mode, so a hash of another method still counts. A file that
/// that cannot be read holds no password.
pub fn holds_password(root: &Path, name: &str) -> bool {
    let Ok(text) = fs::read(root.join("etc/shadow")) else {
        return false;
    };
    text.split(|&b| b == b'\n').any(|row| {
        let mut fields = row.split(|&b| b == b':');
        fields.next() == Some(name.as_bytes())
            && fields.next().is_some_and(|field| {
                !field.is_empty() && !field.starts_with(b"!") && !field.starts_with(b"*")
            })
    })
}

/// The account `name` may start a session at all. Each refusal says why, for
/// the authentication log; programs show the user only a generic message.
pub fn validate(root: &Path, name: &str) -> Result<Entry> {
    let status = inspect(root, name)?;
    if status.expired {
        return Err("account expired".into());
    }
    if !status.shell_listed {
        return Err("login shell not listed in /etc/shells".into());
    }
    Ok(status.entry)
}

/// Look up an account (for a caller's name) without session checks.
pub fn account_by_uid(root: &Path, uid: u32) -> Option<Account> {
    let db = Database::read_for_login(root).ok()?;
    db.passwd
        .lines()
        .filter_map(|l| parse::Passwd::parse(l.as_bytes()))
        .find(|p| p.uid == uid)
        .and_then(|p| db.account(std::str::from_utf8(p.fields[0]).ok()?))
}

/// The real user's name for a log record, or the number when no account names it.
pub fn caller_name(root: &Path) -> String {
    let uid = real_uid();
    account_by_uid(root, uid).map(|a| a.name).unwrap_or_else(|| uid.to_string())
}

/// Whether login may start a root session on the terminal named `tty`
/// (`terminal_name`): on the local console and virtual terminals whatever
/// `ROOT_LOGIN` says, on another line only under `ROOT_LOGIN yes`.
pub fn root_may_log_in(defs: &LoginDefs, tty: &str) -> bool {
    let local = tty == "console"
        || tty.strip_prefix("tty").is_some_and(|n| matches!(n, "1" | "2" | "3" | "4" | "5" | "6"));
    local || defs.root_login
}

/// The terminal's device number, when `fd` is a character device.
fn device(fd: BorrowedFd<'_>) -> Option<fs::Metadata> {
    let file = fs::File::from(fd.try_clone_to_owned().ok()?);
    let meta = file.metadata().ok()?;
    (meta.mode() & 0o170000 == 0o020000).then_some(meta)
}

/// The session's terminal by name: `console`, `tty1`..`tty6` or `pts/N`;
/// no name when `fd` is not one of them.
pub fn terminal_name(fd: BorrowedFd<'_>) -> Option<String> {
    let rdev = device(fd)?.rdev();
    let same = |path: &Path| fs::metadata(path).is_ok_and(|m| m.rdev() == rdev);
    if same(Path::new("/dev/console")) {
        return Some("console".into());
    }
    if let Some(n) = (1..=6).find(|n| same(Path::new(&format!("/dev/tty{n}")))) {
        return Some(format!("tty{n}"));
    }
    let mut pts = fs::read_dir("/dev/pts").into_iter().flatten().flatten();
    if let Some(name) = pts.find_map(|entry| {
        let name = entry.file_name().into_string().ok()?;
        same(&entry.path()).then(|| format!("pts/{name}"))
    }) {
        return Some(name);
    }
    // macOS names its terminals /dev/ttysNNN. The generic /dev/tty names
    // the caller's terminal, not a device of its own, so it is skipped.
    fs::read_dir("/dev").ok()?.flatten().find_map(|entry| {
        let name = entry.file_name().into_string().ok()?;
        (name.starts_with("tty") && name != "tty" && same(&entry.path())).then_some(name)
    })
}

/// The name of the terminal on standard input, as `terminal_name` gives it.
pub fn stdin_terminal() -> Option<String> {
    terminal_name(std::io::stdin().as_fd())
}

/// Give the terminal on `fd` to the account, mode 0620, group tty. The system
/// console is root's 0600 and is not given away.
pub fn grant_terminal(fd: BorrowedFd<'_>, account: &Account) -> Result<()> {
    match terminal_name(fd).as_deref() {
        None => Err("standard input is not a terminal".into()),
        Some("console") => Ok(()),
        Some(_) => set_terminal(fd, account.uid),
    }
}

/// Return the terminal on `fd` to root (getty does this when it serves the
/// terminal again).
pub fn return_terminal(fd: BorrowedFd<'_>) -> Result<()> {
    match terminal_name(fd).as_deref() {
        None | Some("console") => Ok(()),
        Some(_) => set_terminal(fd, 0),
    }
}

fn set_terminal(fd: BorrowedFd<'_>, uid: u32) -> Result<()> {
    fchown(fd, Some(uid), Some(TTY_GROUP)).map_err(|e| format!("fchown terminal: {e}"))?;
    let file = fs::File::from(fd.try_clone_to_owned().map_err(|e| e.to_string())?);
    file.set_permissions(fs::Permissions::from_mode(0o620))
        .map_err(|e| format!("fchmod terminal: {e}"))
}

/// The owner of the terminal on `fd`.
pub fn terminal_owner(fd: BorrowedFd<'_>) -> Option<u32> {
    let file = fs::File::from(fd.try_clone_to_owned().ok()?);
    file.metadata().ok().map(|m| m.uid())
}

/// Take the account's groups, then its group IDs, then its user IDs.
pub fn take_identity(account: &Account) -> Result<()> {
    sys::take_identity(&account.name, account.uid, account.gid, &account.groups)
}

/// A login environment, replacing the caller's: HOME, USER, LOGNAME, SHELL,
/// PATH and a TERM made of printable characters.
pub fn login_environment(account: &Account, term: Option<&str>) -> Vec<String> {
    let path = if account.uid == 0 {
        "/usr/sbin:/usr/bin:/sbin:/bin:/usr/local/bin"
    } else {
        "/usr/bin:/bin:/usr/local/bin"
    };
    let mut environment = vec![
        format!("HOME={}", account.home),
        format!("USER={}", account.name),
        format!("LOGNAME={}", account.name),
        format!("SHELL={}", account.shell),
        format!("PATH={path}"),
    ];
    if let Some(term) = term.filter(|t| !t.is_empty() && t.bytes().all(|b| b.is_ascii_graphic())) {
        environment.push(format!("TERM={term}"));
    }
    environment
}

/// Enter the account's home, or `/` with a message when it is unavailable.
pub fn enter_home(account: &Account) -> Result<()> {
    if std::env::set_current_dir(&account.home).is_err() {
        eprintln!("home directory {} is not available; starting in /", account.home);
        std::env::set_current_dir("/").map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn login_defs_keep_secure_defaults() {
        assert_eq!(LoginDefs::parse(""), LoginDefs::default());
        let defs = LoginDefs::parse("# site\nUMASK 027\nROOT_LOGIN yes\nFAIL_DELAY 3\n");
        assert_eq!((defs.umask, defs.root_login, defs.fail_delay), (0o027, true, 3));
        let defs = LoginDefs::parse("UMASK 99\nROOT_LOGIN Yes\nFAIL_DELAY -1\nROOT_LOGIN yes extra\n");
        assert_eq!(defs, LoginDefs::default());
    }

    #[test]
    fn root_logs_in_locally_and_remotely_only_when_permitted() {
        let shipped = LoginDefs::parse("ROOT_LOGIN no\n");
        for tty in ["console", "tty1", "tty6"] {
            assert!(root_may_log_in(&shipped, tty), "{tty}");
        }
        for tty in ["pts/0", "tty7", "tty", "ttyS0", "-"] {
            assert!(!root_may_log_in(&shipped, tty), "{tty}");
        }
        assert!(root_may_log_in(&LoginDefs::parse("ROOT_LOGIN yes\n"), "pts/3"));
    }

    #[test]
    fn a_hash_matches_only_its_own_password() {
        let hash = bu_crypt::crypt(b"secret", "$6$rounds=1000$saltsalt").unwrap();
        let entry = Entry {
            account: Account {
                name: "ua".into(),
                uid: 2001,
                gid: 2001,
                gecos: String::new(),
                home: "/home/ua".into(),
                shell: "/bin/sh".into(),
                groups: vec![2001],
            },
            hash,
            password_usable: true,
        };
        assert!(entry.password_matches(b"secret"));
        assert!(!entry.password_matches(b"secreT") && !entry.password_locked());
    }
}
