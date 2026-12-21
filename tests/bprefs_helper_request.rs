//! bprefs-helper's request parser: the field counts, limits, and character
//! rules, so a malformed request is refused before anything privileged runs.
#[path = "../userspace/programs/src/bprefs_helper/wire.rs"]
mod wire;
#[path = "../userspace/programs/src/bprefs_helper/request.rs"]
mod request;
// The test uses the framing only, not the process half.
#[allow(dead_code)]
#[path = "../userspace/programs/src/bprefs/helper_client.rs"]
mod helper_client;

use request::{op, parse, OPS};
use wire::{Op, MAX_SECRET};

/// A request as Preferences writes it, so the parser is tested against the
/// app's own framing.
fn encode(fields: &[&[u8]]) -> Vec<u8> {
    let mut out = Vec::new();
    helper_client::frame(&mut out, fields).expect("a Vec takes every write");
    out
}

#[test]
fn operation_names_are_a_fixed_list() {
    for each in OPS {
        assert_eq!(op(each.name().as_bytes()), Some(each));
    }
    for name in [&b""[..], b"PASSWORD", b"password ", b"useradd", b"set-admin\0", b"\xff"] {
        assert_eq!(op(name), None, "{name:?}");
    }
    assert!(!Op::Password.needs_admin());
    assert!(OPS.iter().filter(|op| **op != Op::Password).all(|op| op.needs_admin()));
}

#[test]
fn each_operation_reads_its_fields() {
    let input = encode(&[b"old secret", b"new secret"]);
    let r = parse(Op::Password, &input).unwrap();
    assert_eq!((r.password, r.new_password, r.login), (&b"old secret"[..], &b"new secret"[..], &b""[..]));
    let input = encode(&[b"mine", b"ua", b"12345678"]);
    let r = parse(Op::SetPassword, &input).unwrap();
    assert_eq!((r.login, r.new_password), (&b"ua"[..], &b"12345678"[..]));
    let input = encode(&[b"", b"new_one", "Zoë Q. Public".as_bytes(), b"password1", b"1"]);
    let r = parse(Op::AddUser, &input).unwrap();
    assert_eq!((r.login, r.full_name, r.admin), (&b"new_one"[..], "Zoë Q. Public".as_bytes(), true));
    let input = encode(&[b"pw", b"gone"]);
    let r = parse(Op::RemoveUser, &input).unwrap();
    assert_eq!(r.login, b"gone");
    let input = encode(&[b"pw", b"ub", b"0"]);
    let r = parse(Op::SetAdmin, &input).unwrap();
    assert_eq!((r.login, r.admin), (&b"ub"[..], false));
}

#[test]
fn passwords_keep_their_bytes() {
    let odd = b"\xff\xfe pass:word \x80";
    let input = encode(&[odd, odd]);
    let r = parse(Op::Password, &input).unwrap();
    assert_eq!((r.password, r.new_password), (&odd[..], &odd[..]));
    let longest = vec![b'p'; MAX_SECRET];
    assert!(parse(Op::Password, &encode(&[&longest, &longest])).is_ok());
}

#[test]
fn field_framing_must_be_exact() {
    let good = encode(&[b"pw", b"ua"]);
    assert!(parse(Op::RemoveUser, &good).is_ok());
    assert_eq!(parse(Op::RemoveUser, &good[..good.len() - 1]), Err("truncated field"));
    assert_eq!(parse(Op::RemoveUser, &good[..3]), Err("truncated field length"));
    assert_eq!(parse(Op::RemoveUser, &encode(&[b"pw"])), Err("too few fields"));
    assert_eq!(parse(Op::RemoveUser, &encode(&[b"pw", b"ua", b""])), Err("too many fields"));
    assert_eq!(parse(Op::RemoveUser, b""), Err("too few fields"));
    let mut trailing = good.clone();
    trailing.push(0);
    assert_eq!(parse(Op::RemoveUser, &trailing), Err("too many fields"));
    let mut huge = u32::MAX.to_le_bytes().to_vec();
    huge.extend_from_slice(b"pw");
    assert_eq!(parse(Op::RemoveUser, &huge), Err("truncated field"));
    assert_eq!(parse(Op::RemoveUser, &vec![0; request::MAX_REQUEST + 1]), Err("request too large"));
}

#[test]
fn secrets_are_bounded_and_single_line() {
    let long = vec![b'p'; MAX_SECRET + 1];
    assert_eq!(parse(Op::Password, &encode(&[&long, b"newsecret"])), Err("password too long"));
    assert_eq!(parse(Op::Password, &encode(&[b"pw", &long])), Err("password too long"));
    assert_eq!(parse(Op::Password, &encode(&[b"pw", b"short12"])), Err("new password too short"));
    for bad in [&b"newsecret\n"[..], b"new\rsecret", b"new\0secret"] {
        assert_eq!(parse(Op::SetPassword, &encode(&[b"pw", b"ua", bad])), Err("password holds a line break or NUL"));
    }
    assert_eq!(parse(Op::RemoveUser, &encode(&[b"p\nw", b"ua"])), Err("password holds a line break or NUL"));
}

#[test]
fn account_names_are_never_options_or_paths() {
    for bad in [&b""[..], b"-r", b"--help", b"a/b", b"a b", b"a:b", b"\xffname", b"sam\n", &[b'a'; 33][..]] {
        assert_eq!(parse(Op::RemoveUser, &encode(&[b"pw", bad])), Err("malformed account name"), "{bad:?}");
    }
    for good in [&b"a"[..], b"_svc", b"first.last", b"user-2", &[b'a'; 32][..]] {
        assert!(parse(Op::RemoveUser, &encode(&[b"pw", good])).is_ok(), "{good:?}");
    }
}

#[test]
fn full_names_and_flags_are_checked() {
    // The refusal, or no refusal when the request parses.
    let add = |name: &[u8], flag: &[u8]| parse(Op::AddUser, &encode(&[b"", b"x", name, b"password1", flag])).err();
    assert_eq!(add(b"", b"0"), None);
    assert_eq!(add(b"A:B", b"0"), Some("malformed full name"));
    assert_eq!(add(b"A\tB", b"0"), Some("malformed full name"));
    assert_eq!(add(b"\xff", b"0"), Some("full name is not UTF-8"));
    assert_eq!(add(&[b'n'; 257], b"0"), Some("malformed full name"));
    for flag in [&b""[..], b"2", b"yes", b"01", b"1 "] {
        assert_eq!(add(b"Name", flag), Some("malformed administrator flag"));
    }
}
