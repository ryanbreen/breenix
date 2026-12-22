//! Who may ask bprefs-helper for what. Preferences and the helper share these
//! rules, so the screen and the privileged side agree about who is an
//! administrator. The helper's answer is the one that counts.
//!
//! An administrator is root or a member of wheel, the users design's
//! administrators' group: named in wheel's member list in /etc/group, or with
//! wheel as the primary group in /etc/passwd. Accounts are compared by their
//! names' bytes.

pub const WHEEL_GID: u32 = 10;
/// The first account ID the users pane lists and the helper acts on.
pub const FIRST_USER_UID: u32 = 1000;
/// nobody's ID, the first one past the user range.
pub const NOBODY_UID: u32 = 65534;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Account {
    pub name: Vec<u8>,
    pub uid: u32,
    pub gid: u32,
    pub full_name: Vec<u8>,
}

impl Account {
    /// Whether the account is a person's: its ID is in the user range.
    pub fn is_user(&self) -> bool {
        (FIRST_USER_UID..NOBODY_UID).contains(&self.uid)
    }
}

fn number(field: &[u8]) -> Option<u32> {
    if field.is_empty() || !field.iter().all(u8::is_ascii_digit) {
        return None;
    }
    std::str::from_utf8(field).ok()?.parse().ok()
}

/// The well-formed rows of /etc/passwd, in file order. A row with too few
/// fields or a non-numeric ID is skipped, as the account tools skip it.
pub fn accounts(passwd: &[u8]) -> Vec<Account> {
    passwd
        .split(|&b| b == b'\n')
        .filter_map(|row| {
            let f: Vec<&[u8]> = row.split(|&b| b == b':').collect();
            if f.len() != 7 || f[0].is_empty() {
                return None;
            }
            // GECOS: the full name is the first comma-separated subfield.
            let full = f[4].split(|&b| b == b',').next().unwrap_or_default();
            Some(Account { name: f[0].to_vec(), uid: number(f[2])?, gid: number(f[3])?, full_name: full.to_vec() })
        })
        .collect()
}

/// The names wheel's row in /etc/group lists.
pub fn wheel_listed(group: &[u8]) -> Vec<Vec<u8>> {
    for row in group.split(|&b| b == b'\n') {
        let f: Vec<&[u8]> = row.split(|&b| b == b':').collect();
        if f.len() == 4 && number(f[2]) == Some(WHEEL_GID) {
            return f[3].split(|&b| b == b',').filter(|m| !m.is_empty()).map(<[u8]>::to_vec).collect();
        }
    }
    Vec::new()
}

/// Whether `account` is a member of wheel.
pub fn in_wheel(account: &Account, listed: &[Vec<u8>]) -> bool {
    account.gid == WHEEL_GID || listed.contains(&account.name)
}

/// The accounts that are members of wheel, in /etc/passwd order.
pub fn administrators(passwd: &[u8], group: &[u8]) -> Vec<Account> {
    let listed = wheel_listed(group);
    accounts(passwd).into_iter().filter(|a| in_wheel(a, &listed)).collect()
}

/// The account whose ID is `uid`, the first if several share it.
pub fn by_uid(passwd: &[u8], uid: u32) -> Option<Account> {
    accounts(passwd).into_iter().find(|a| a.uid == uid)
}

/// Whether the account with ID `uid` is an administrator.
pub fn is_admin(uid: u32, passwd: &[u8], group: &[u8]) -> bool {
    uid == 0 || by_uid(passwd, uid).is_some_and(|a| in_wheel(&a, &wheel_listed(group)))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The caller is not an administrator.
    NotAdmin,
    /// The caller's ID names no account.
    UnknownCaller,
    /// The target names no account.
    NoSuchUser,
    /// The target is a system account, outside the user range.
    NotAUser,
    /// An administrator asked to remove their own account.
    Yourself,
    /// The target is the last member of wheel.
    LastAdmin,
    /// An account with that name exists.
    Exists,
    /// A manual time while network time is on, which the time client would
    /// undo.
    NetworkTimeOn,
    /// A password change named an account with another user ID than the caller's.
    NotYours,
}

impl Refusal {
    /// What the person at the screen reads.
    pub fn message(self) -> &'static str {
        match self {
            Refusal::NotAdmin => "only administrators can change other accounts",
            Refusal::UnknownCaller => "your user ID has no account",
            Refusal::NoSuchUser => "no such user",
            Refusal::NotAUser => "system accounts cannot be changed here",
            Refusal::Yourself => "you cannot remove your own account",
            Refusal::LastAdmin => "the last administrator cannot be removed or demoted",
            Refusal::Exists => "an account with that name already exists",
            Refusal::NetworkTimeOn => "turn network time off before setting the time",
            Refusal::NotYours => "you can change only your own account's password",
        }
    }
    /// What the person reads when the change asked for is a network setting
    /// rather than an account.
    pub fn network_message(self) -> &'static str {
        match self {
            Refusal::NotAdmin => "only administrators can change the network settings",
            other => other.message(),
        }
    }
    /// What the person reads when the change asked for is the date, the
    /// time, or the zone.
    pub fn time_message(self) -> &'static str {
        match self {
            Refusal::NotAdmin => "only administrators can change the date and time",
            other => other.message(),
        }
    }
    /// The reason in the authentication log (`result=refused:<reason>`).
    pub fn reason(self) -> &'static str {
        match self {
            Refusal::NotAdmin => "not-admin",
            Refusal::UnknownCaller => "unknown-caller",
            Refusal::NoSuchUser => "no-such-user",
            Refusal::NotAUser => "not-a-user",
            Refusal::Yourself => "yourself",
            Refusal::LastAdmin => "last-admin",
            Refusal::Exists => "exists",
            Refusal::NetworkTimeOn => "network-time-on",
            Refusal::NotYours => "not-yours",
        }
    }
}

/// The clock rule: a manual time is taken only while network time is off.
pub fn check_manual_time(network_time_on: bool) -> Result<(), Refusal> {
    if network_time_on {
        Err(Refusal::NetworkTimeOn)
    } else {
        Ok(())
    }
}

/// The account a `password` request changes: `login`, which must be an account with the
/// caller's user ID, so of two logins that share an ID it is the one named, not the first.
pub fn own_account(caller_uid: u32, login: &[u8], passwd: &[u8]) -> Result<Vec<u8>, Refusal> {
    let account = accounts(passwd).into_iter().find(|a| a.name == login).ok_or(Refusal::NoSuchUser)?;
    if account.uid != caller_uid {
        return Err(Refusal::NotYours);
    }
    Ok(account.name)
}

/// The authority rule, checked before the password: an operation that needs
/// an administrator is refused to anyone else without asking.
pub fn authorize(needs_admin: bool, caller_uid: u32, passwd: &[u8], group: &[u8]) -> Result<(), Refusal> {
    if caller_uid != 0 && by_uid(passwd, caller_uid).is_none() {
        return Err(Refusal::UnknownCaller);
    }
    if needs_admin && !is_admin(caller_uid, passwd, group) {
        return Err(Refusal::NotAdmin);
    }
    Ok(())
}

/// What the operation would do to its target, checked against the account
/// files as they are after authentication.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    /// Set the target's password.
    SetPassword,
    /// Create the target.
    Add,
    /// Remove the target.
    Remove,
    /// Make the target an administrator (true) or not (false).
    Admin(bool),
}

/// The target rules: the account exists and is a person's (or, to add, does
/// not exist yet), the caller cannot remove their own account, and wheel
/// keeps its last member.
pub fn check_target(change: Change, caller_uid: u32, target: &[u8], passwd: &[u8], group: &[u8]) -> Result<(), Refusal> {
    let all = accounts(passwd);
    let found = all.iter().find(|a| a.name == target);
    if change == Change::Add {
        return if found.is_some() { Err(Refusal::Exists) } else { Ok(()) };
    }
    let account = found.ok_or(Refusal::NoSuchUser)?;
    if !account.is_user() {
        return Err(Refusal::NotAUser);
    }
    if change == Change::Remove && account.uid == caller_uid {
        return Err(Refusal::Yourself);
    }
    if matches!(change, Change::Remove | Change::Admin(false)) {
        let admins = administrators(passwd, group);
        if admins.len() == 1 && admins[0].name == target {
            return Err(Refusal::LastAdmin);
        }
    }
    Ok(())
}
