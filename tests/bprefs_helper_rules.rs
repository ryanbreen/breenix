//! The refusal rules bprefs-helper applies, and Preferences shows, over
//! account files given as text.
#[path = "../userspace/programs/src/bprefs_helper/rules.rs"]
mod rules;

use rules::{authorize, check_target, own_account, Change, Refusal};

const PASSWD: &[u8] = b"root:x:0:0:root:/root:/bin/bsh\n\
nobody:x:65534:65534:nobody:/nonexistent:/bin/nologin\n\
daemon:x:2:2:daemon:/:/bin/nologin\n\
sam:x:1000:1000:Sam Q,Room 1:/home/sam:/bin/bsh\n\
ua:x:2001:2001:Users suite fixture:/home/ua:/bin/bsh\n\
op:x:2005:10:Primary wheel:/home/op:/bin/bsh\n\
broken:x:12x:1:bad:/:/bin/bsh\n";
const GROUP: &[u8] = b"root:x:0:\nwheel:x:10:sam,ghost\nua:x:2001:\n";

#[test]
fn accounts_skip_malformed_rows_and_keep_the_first_gecos_subfield() {
    let all = rules::accounts(PASSWD);
    assert_eq!(all.iter().map(|a| a.name.as_slice()).collect::<Vec<_>>(), [&b"root"[..], b"nobody", b"daemon", b"sam", b"ua", b"op"]);
    assert_eq!(all[3].full_name, b"Sam Q");
    let users: Vec<_> = all.iter().filter(|a| a.is_user()).map(|a| a.uid).collect();
    assert_eq!(users, [1000, 2001, 2005]);
}

#[test]
fn administrators_are_root_and_wheel_by_list_or_primary_group() {
    assert!(rules::is_admin(0, PASSWD, GROUP));
    assert!(rules::is_admin(1000, PASSWD, GROUP));
    assert!(rules::is_admin(2005, PASSWD, GROUP));
    assert!(!rules::is_admin(2001, PASSWD, GROUP));
    assert!(!rules::is_admin(4242, PASSWD, GROUP));
    // A listed name with no account is no administrator.
    let names: Vec<_> = rules::administrators(PASSWD, GROUP).into_iter().map(|a| a.name).collect();
    assert_eq!(names, [b"sam".to_vec(), b"op".to_vec()]);
    assert!(rules::administrators(PASSWD, b"wheel:x:11:sam\n").iter().all(|a| a.name == b"op"));
}

#[test]
fn authority_comes_before_any_password() {
    assert_eq!(authorize(true, 2001, PASSWD, GROUP), Err(Refusal::NotAdmin));
    assert_eq!(authorize(false, 2001, PASSWD, GROUP), Ok(()));
    assert_eq!(authorize(true, 1000, PASSWD, GROUP), Ok(()));
    assert_eq!(authorize(true, 0, PASSWD, GROUP), Ok(()));
    assert_eq!(authorize(false, 4242, PASSWD, GROUP), Err(Refusal::UnknownCaller));
}

/// DEV-635(2)(a): `password` changes the login it names, which must carry the caller's ID,
/// not whichever login with that ID comes first.
#[test]
fn a_password_change_acts_on_the_named_login_of_the_caller() {
    let passwd = [PASSWD, b"samtoo:x:1000:1000:Sam Too:/home/samtoo:/bin/bsh\n"].concat();
    assert_eq!(own_account(1000, b"samtoo", &passwd), Ok(b"samtoo".to_vec()));
    assert_eq!(own_account(1000, b"sam", &passwd), Ok(b"sam".to_vec()));
    assert_eq!(own_account(0, b"root", &passwd), Ok(b"root".to_vec()));
    assert_eq!(own_account(1000, b"ua", &passwd), Err(Refusal::NotYours));
    assert_eq!(own_account(1000, b"missing", &passwd), Err(Refusal::NoSuchUser));
}

#[test]
fn targets_must_be_user_accounts() {
    assert_eq!(check_target(Change::SetPassword, 0, b"ua", PASSWD, GROUP), Ok(()));
    assert_eq!(check_target(Change::SetPassword, 0, b"missing", PASSWD, GROUP), Err(Refusal::NoSuchUser));
    for system in [&b"root"[..], b"daemon", b"nobody"] {
        for change in [Change::SetPassword, Change::Remove, Change::Admin(true), Change::Admin(false)] {
            assert_eq!(check_target(change, 0, system, PASSWD, GROUP), Err(Refusal::NotAUser));
        }
    }
    assert_eq!(check_target(Change::Add, 0, b"fresh", PASSWD, GROUP), Ok(()));
    assert_eq!(check_target(Change::Add, 0, b"daemon", PASSWD, GROUP), Err(Refusal::Exists));
}

#[test]
fn nobody_removes_themselves() {
    assert_eq!(check_target(Change::Remove, 1000, b"sam", PASSWD, GROUP), Err(Refusal::Yourself));
    assert_eq!(check_target(Change::Remove, 1000, b"ua", PASSWD, GROUP), Ok(()));
    assert_eq!(check_target(Change::Remove, 0, b"ua", PASSWD, GROUP), Ok(()));
}

#[test]
fn wheel_keeps_its_last_member() {
    let one = b"wheel:x:10:sam\n";
    let passwd: Vec<u8> = PASSWD.split(|&b| b == b'\n').filter(|row| !row.starts_with(b"op:")).flat_map(|row| [row, b"\n"].concat()).collect();
    assert_eq!(check_target(Change::Remove, 0, b"sam", &passwd, one), Err(Refusal::LastAdmin));
    assert_eq!(check_target(Change::Admin(false), 0, b"sam", &passwd, one), Err(Refusal::LastAdmin));
    // Making the last one an administrator again is allowed.
    assert_eq!(check_target(Change::Admin(true), 0, b"sam", &passwd, one), Ok(()));
    // With a second member either may go.
    assert_eq!(check_target(Change::Remove, 0, b"sam", PASSWD, GROUP), Ok(()));
    assert_eq!(check_target(Change::Admin(false), 0, b"op", PASSWD, GROUP), Ok(()));
    // A non-member's removal does not count against wheel.
    assert_eq!(check_target(Change::Remove, 0, b"ua", &passwd, one), Ok(()));
}

#[test]
fn messages_and_log_reasons_are_distinct() {
    let all = [Refusal::NotAdmin, Refusal::UnknownCaller, Refusal::NoSuchUser, Refusal::NotAUser, Refusal::Yourself, Refusal::LastAdmin, Refusal::Exists, Refusal::NotYours, Refusal::NetworkTimeOn];
    let reasons: std::collections::BTreeSet<_> = all.iter().map(|r| r.reason()).collect();
    let messages: std::collections::BTreeSet<_> = all.iter().map(|r| r.message()).collect();
    assert_eq!((reasons.len(), messages.len()), (all.len(), all.len()));
    assert!(reasons.iter().all(|r| r.bytes().all(|b| b.is_ascii_lowercase() || b == b'-')));
    // A network change names what was asked for; the other refusals read the same.
    assert_eq!(Refusal::NotAdmin.network_message(), "only administrators can change the network settings");
    assert!(all.iter().skip(1).all(|r| r.network_message() == r.message()));
    // So does a date, time, or zone change.
    assert_eq!(Refusal::NotAdmin.time_message(), "only administrators can change the date and time");
    assert!(all.iter().skip(1).all(|r| r.time_message() == r.message()));
}

#[test]
fn a_manual_time_waits_for_network_time_to_be_off() {
    assert_eq!(rules::check_manual_time(true), Err(Refusal::NetworkTimeOn));
    assert_eq!(rules::check_manual_time(false), Ok(()));
    assert_eq!(Refusal::NetworkTimeOn.message(), "turn network time off before setting the time");
    assert_eq!(Refusal::NetworkTimeOn.reason(), "network-time-on");
}
