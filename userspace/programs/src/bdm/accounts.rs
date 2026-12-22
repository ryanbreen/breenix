//! Which accounts the login screen lists, what it shows first, and which new passwords
//! bdm accepts (`docs/users/login.md`, "Desktop logins"). These rules read text only, so
//! the host tests check them without a machine.
use crate::protocol::{Listed, Mode, MAX_NAME, MAX_SECRET};

/// The box account's uid: the layout's home row (`docs/users/layout.md`).
pub const BOX_UID: u32 = 1000;
/// The first uid the login screen lists.
pub const FIRST_UID: u32 = 1000;
/// `nobody`'s uid, the first one past the listed range.
pub const NOBODY_UID: u32 = 65534;
/// The fewest characters a new password has.
pub const MIN_CHARS: usize = 8;

/// An account name the login screen can show: 1 to 32 characters of POSIX's portable
/// file name set (`A-Z a-z 0-9 . _ -`), not starting with `-`.
fn portable(name: &[u8]) -> Option<&str> {
    let fits = !name.is_empty() && name.len() <= MAX_NAME && name[0] != b'-'
        && name.iter().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
    fits.then(|| std::str::from_utf8(name).ok()).flatten()
}

/// The full name a passwd comment gives: the text before its first comma, with control
/// characters left out, or the login name when that is empty or is not UTF-8 (the screen
/// draws text, and a name it would have to guess at is not shown).
fn full_name(comment: &[u8], login: &str) -> String {
    let first = comment.split(|&b| b == b',').next().unwrap_or_default();
    let name: String = std::str::from_utf8(first).unwrap_or("").chars().filter(|c| !c.is_control()).collect();
    let name = name.trim();
    if name.is_empty() { login.to_owned() } else { name.to_owned() }
}

/// The accounts with a uid from `FIRST_UID` up to but not including `NOBODY_UID` and a
/// login shell listed in `shells` (compared byte for byte), in the order of `passwd`. A
/// line without seven fields, a name the screen cannot show, and a name that appears
/// twice are left out.
pub fn listed(passwd: &[u8], shells: &[Vec<u8>]) -> Vec<Listed> {
    let rows: Vec<Vec<&[u8]>> = passwd.split(|&b| b == b'\n').map(|line| line.split(|&b| b == b':').collect::<Vec<_>>())
        .filter(|fields| fields.len() == 7).collect();
    let twice = |name: &[u8]| rows.iter().filter(|fields| fields[0] == name).count() > 1;
    rows.iter()
        .filter_map(|fields| {
            let digits = std::str::from_utf8(fields[2]).ok()?;
            let uid: u32 = digits.parse().ok().filter(|uid: &u32| uid.to_string() == digits)?;
            let login = portable(fields[0])?;
            let shown = (FIRST_UID..NOBODY_UID).contains(&uid) && !twice(fields[0])
                && shells.iter().any(|shell| shell == fields[6]);
            shown.then(|| Listed { login: login.to_owned(), full_name: full_name(fields[4], login), uid })
        })
        .collect()
}

/// What the login screen shows first, from the box account's shadow password field:
/// the first-boot form when it is empty or exactly `!` (the lock an install leaves), the
/// locked notice when an administrator locked it (`!` in front of anything), and the
/// login form otherwise, or when there is no box account to set up.
pub fn mode(box_field: Option<&[u8]>) -> Mode {
    match box_field {
        Some(b"" | b"!") => Mode::Setup,
        Some(field) if field.starts_with(b"!") => Mode::Locked,
        _ => Mode::Login,
    }
}

/// Whether bdm takes `secret` as a new password: at least `MIN_CHARS` characters
/// (Unicode scalar values; bytes that are not UTF-8 count one each), at most
/// `MAX_SECRET` bytes, and no NUL, which bu_crypt cannot hash.
pub fn acceptable(secret: &[u8]) -> bool {
    let chars = match std::str::from_utf8(secret) {
        Ok(text) => text.chars().count(),
        Err(_) => secret.len(),
    };
    chars >= MIN_CHARS && secret.len() <= MAX_SECRET && !secret.contains(&0)
}

/// The line bdm writes for one line of the greeter's output: bwm's and bgreet's own
/// lines as they are, because init forwards bwm's receipts to the serial console, and
/// any other line marked as the greeter's, so no greeter process writes a line that
/// reads as bdm's or init's. A line is cut at 1,024 bytes.
pub fn relayed(line: &[u8]) -> Vec<u8> {
    let line = &line[..line.len().min(1024)];
    let own = [&b"[bwm] "[..], b"[bgreet] ", b"VALUE bwm-"].iter().any(|prefix| line.starts_with(prefix));
    if own { line.to_vec() } else { [&b"[greeter] "[..], line].concat() }
}
