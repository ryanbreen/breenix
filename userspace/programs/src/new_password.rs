//! A new password that the owner of an account chose in a form: the login screen's, for a
//! password that aged out, or Preferences'. `bu_shadow::renew` asks as passwd does at a
//! terminal. Here both passwords are known before it asks, and nobody reads the output of
//! the program, so it is quiet: the reason to refuse is this function's error, which never
//! holds a password.
use bu_accounts::parse::{PasswordAge, Shadow};
use bu_login::session::Secret;
use std::path::Path;

/// The prompt of `bu_shadow::renew` for the old password. Every other one is for the new.
const OLD: &str = "Current password: ";

/// Whether the minimum age of the password (shadow(5)) still holds it. A password that has
/// to change can, and so can one from a day to come, which a wrong clock wrote.
fn held(row: &Shadow<'_>, today: u32) -> bool {
    let early = |(last, min): (u32, u32)| last <= today && today < last.saturating_add(min);
    row.password_age(today) == PasswordAge::Current && row.last_change.zip(row.minimum).is_some_and(early)
}

/// Replace `name`'s password `old` with `new`, which the caller has found long enough.
pub fn renew(name: &str, old: &Secret, new: &Secret) -> Result<(), String> {
    if old.0 == new.0 {
        return Err("the new password must differ from the old one".into());
    }
    let accounts = bu_accounts::Database::read_for_login(Path::new("/"))?;
    if accounts.shadow(name).is_some_and(|row| held(&row, bu_accounts::today())) {
        return Err("you must wait longer to change your password".into());
    }
    // Whether it came to ask for the old password, and for the new one.
    let (mut tried, mut chosen) = (false, false);
    let result = bu_shadow::renew(name, true, &mut |prompt| {
        let answer = if prompt == OLD { &old.0 } else { &new.0 };
        tried |= prompt == OLD;
        chosen |= prompt != OLD;
        Ok(Secret(answer.clone()))
    });
    match result {
        Err(_) if tried && !chosen => Err("the old password is wrong, or the account is locked or has expired".into()),
        result => result,
    }
}
