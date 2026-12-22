//! The test-only login switch (`docs/users/login.md`, "Desktop logins"): a file,
//! `/run/breenix/test-login`, naming one fixture account whose session bdm starts
//! without the login screen. bdm honours it only in a suite boot, only from root,
//! and only for an account the test image lists as a fixture, so a shipped image
//! cannot use it. Each refusal names its reason for bdm's
//! `[bdm] test-login ignored: <reason>` line.

/// What `fstat` says about an open file.
#[derive(Clone, Copy, Debug)]
pub struct Facts {
    pub regular: bool,
    pub uid: u32,
    pub gid: u32,
    /// The permission bits and the set-ID and sticky bits.
    pub mode: u32,
    pub links: u64,
}

/// The account name the switch names, or why it is ignored.
///
/// `latch` is the kernel's suite latch: test-control's STATE answered 1. `switch` and `contents` are the switch file's; `list` and `fixtures`
/// are the fixture record's.
pub fn decide(latch: bool, switch: &Facts, contents: &[u8], list: &Facts, fixtures: &[u8]) -> Result<String, &'static str> {
    if !latch {
        return Err("not a suite boot");
    }
    if !switch.regular {
        return Err("not a regular file");
    }
    if switch.uid != 0 || switch.gid != 0 {
        return Err("not owned by root:root");
    }
    if switch.mode & !0o600 != 0 {
        return Err("mode is not 0600 or stricter");
    }
    if switch.links != 1 {
        return Err("more than one link");
    }
    let name = account_name(contents).ok_or("not one account name")?;
    if !list.regular || list.uid != 0 || list.mode & 0o022 != 0 {
        return Err("the fixture record is not root's");
    }
    if !listed(fixtures, name) {
        return Err("not a test fixture account");
    }
    Ok(name.to_owned())
}

/// One account name, alone or followed by one newline: 1 to 32 portable
/// characters (`A-Z a-z 0-9 . _ -`, POSIX's portable file name set), not starting
/// with `-`.
fn account_name(contents: &[u8]) -> Option<&str> {
    let name = contents.strip_suffix(b"\n").unwrap_or(contents);
    let portable = |b: &u8| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-');
    if name.is_empty() || name.len() > 32 || name[0] == b'-' || !name.iter().all(portable) {
        return None;
    }
    std::str::from_utf8(name).ok()
}

/// Whether the fixture record has a `passwd NAME:...` line for `name`.
fn listed(fixtures: &[u8], name: &str) -> bool {
    fixtures.split(|&b| b == b'\n').any(|line| {
        line.strip_prefix(b"passwd ")
            .and_then(|row| row.split(|&b| b == b':').next())
            .is_some_and(|account| account == name.as_bytes())
    })
}
