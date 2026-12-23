//! Expectations observed from the reference (acl 2.3.2) in the pinned image.
use super::*;

fn near(text: &str, with_perms: bool) -> Result<usize, SpecError> {
    match parse_spec(text.as_bytes(), with_perms, true) {
        Err(SpecError::Near(at)) => Ok(at),
        Err(e) => Err(e),
        Ok(entries) => panic!("{text} parsed as {entries:?}"),
    }
}

#[test]
fn setfacl_arguments_stop_where_the_reference_does() {
    for (text, at) in [
        ("X", 1),
        ("u:5:rwq", 7),
        ("u:5:rw,,g::r", 8),
        ("u:,g:,o:", 3),
        ("m:4321:r", 4),
        ("o:4321:r", 4),
        ("u:4321:47", 9),
        ("u:4321:rr", 9),
        ("u:4321:r7", 9),
        ("us:4321:r", 1),
        ("U:4321:r", 1),
        (",o::r", 1),
        ("de:o::r", 1),
        ("d:d:o::r", 3),
        ("u:4321:R", 8),
        ("u:4321:8", 8),
        (" u:4321:r", 1),
        ("u:4321:rwx X", 12),
        ("u:4321:r#c", 9),
    ] {
        assert_eq!(near(text, true), Ok(at), "{text}");
    }
    assert_eq!(near("u:5:r", false), Ok(5));
    for text in ["u:4321", "u:4321:", "g::"] {
        assert_eq!(near(text, true), Err(SpecError::Incomplete), "{text}");
    }
    assert_eq!(parse_spec(b"d:u:4321:r", true, false), Err(SpecError::Near(1)));
}

#[test]
fn setfacl_arguments_read_each_spelling() {
    let one = |text: &str, with_perms| parse_spec(text.as_bytes(), with_perms, true).unwrap();
    let perm = |bits| Some(Perm { bits, search: false });
    let entry = |default, tag, id, perm| SpecEntry { default, tag, id, perm };
    assert_eq!(one("user:4321:r", true), [entry(false, USER, 4321, perm(4))]);
    assert_eq!(one("4321:r", true), [entry(false, USER, 4321, perm(4))]);
    assert_eq!(one("u : 5 : r", true), [entry(false, USER, 5, perm(4))]);
    assert_eq!(one("u:4321: r ", true), [entry(false, USER, 4321, perm(4))]);
    assert_eq!(one("u:\\061\\062:7", true), [entry(false, USER, 12, perm(7))]);
    assert_eq!(one("u:0x10:-", true), [entry(false, USER, 16, perm(0))]);
    assert_eq!(one("o::r,", true), [entry(false, OTHER, UNDEFINED, perm(4))]);
    assert_eq!(one("m:r", true), [entry(false, MASK, UNDEFINED, perm(4))]);
    assert_eq!(one("mask::r", true), [entry(false, MASK, UNDEFINED, perm(4))]);
    assert_eq!(one("default:o::r", true), [entry(true, OTHER, UNDEFINED, perm(4))]);
    assert_eq!(one("g::", false), [entry(false, GROUP_OBJ, UNDEFINED, None)]);
    assert_eq!(one("u:4321,", false), [entry(false, USER, 4321, None)]);
    assert_eq!(one("m", false), [entry(false, MASK, UNDEFINED, None)]);
    assert_eq!(
        one("u:4321:X", true),
        [entry(false, USER, 4321, Some(Perm { bits: 0, search: true }))]
    );
}

fn acl(entries: &[(u16, u32, u16)]) -> Acl {
    let mut acl = Acl(entries.iter().map(|&(t, i, p)| Entry::new(t, i, p)).collect());
    acl.sort();
    acl
}

#[test]
fn the_check_names_the_entry_the_reference_names() {
    // chacl reports these indexes as they are; setfacl adds one.
    let u = (USER_OBJ, 0, 7);
    let g = (GROUP_OBJ, 0, 5);
    let o = (OTHER, 0, 5);
    let named = (USER, 4321, 4);
    assert_eq!(acl(&[u]).check(), Err((Problem::Missing, 1)));
    assert_eq!(acl(&[u, g]).check(), Err((Problem::Missing, 2)));
    assert_eq!(acl(&[u, o]).check(), Err((Problem::Missing, 1)));
    assert_eq!(acl(&[g, o]).check(), Err((Problem::Missing, 0)));
    assert_eq!(acl(&[u, g, o, named]).check(), Err((Problem::Missing, 3)));
    assert_eq!(
        acl(&[u, g, o, (MASK, 0, 4), named, (USER, 4321, 2)]).check(),
        Err((Problem::Duplicate, 2))
    );
    assert_eq!(acl(&[u, (USER_OBJ, 0, 4), g, o]).check(), Err((Problem::Multiple, 1)));
    assert_eq!(acl(&[u, g, o]).check(), Ok(()));
    assert_eq!(acl(&[u, g, o, (MASK, 0, 4)]).check(), Ok(()));
}

#[test]
fn stored_form_round_trips() {
    let acl = acl(&[(USER_OBJ, 0, 6), (USER, 4321, 6), (GROUP_OBJ, 0, 4), (GROUP, 4322, 1), (MASK, 0, 7), (OTHER, 0, 0)]);
    let bytes = acl.encode();
    assert_eq!(&bytes[..4], &[2, 0, 0, 0]);
    assert_eq!(&bytes[12..20], &[2, 0, 6, 0, 0xe1, 0x10, 0, 0]);
    assert_eq!(Acl::decode(&bytes), Some(acl.clone()));
    assert_eq!(Acl::decode(&bytes[..bytes.len() - 1]), None);
    assert_eq!(acl.mode_bits(), 0o670);
    assert_eq!(acl.group_class(), 7);
    assert_eq!(short_text(&acl, "", true), "u::rw-,u:4321:rw-,g::r--,g:4322:--x,m::rwx,o::---");
    assert_eq!(long_entry(&acl.0[3], true), "group:4322:--x");
}

#[test]
fn chacl_text_reads_entries_in_order() {
    let text = b"u::rwx, g::r-x ,o::r--,u:4327:r--,m::r-x";
    let read = from_text(text).unwrap();
    assert_eq!(read.0[3], Entry::new(USER, 4327, 4));
    assert_eq!(read.0.len(), 5);
    for bad in ["bogus", "u::rwx,g::r-x,o::r-x,x::r", "u::rwx,g::r-x,o::r-x,u:4321", "u::rwq"] {
        assert_eq!(from_text(bad.as_bytes()), None, "{bad}");
    }
}
