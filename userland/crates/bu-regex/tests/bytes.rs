use bu_regex::{Error, Options, Regex};

#[test]
fn invalid_literals_and_backrefs_stop_at_noncharacters() {
    let re = Regex::new_bytes(b"(\xff)\\1.*x", Options::default()).unwrap();
    let text = b"\xff\xff\x80x\xff\xff\xc3\xa9x";
    assert_eq!(
        re.captures_bytes(text).unwrap().unwrap(),
        [Some(4..9), Some(4..5)]
    );
    assert_eq!(re.find_at_bytes(text, 7), Err(Error::Offset));
    let re = Regex::new_bytes(b"\x82", Options::default()).unwrap();
    assert_eq!(re.find_at_bytes(b"\xe2\x82", 1), Ok(Some(1..2)));
    assert!(!re.is_match_bytes(b"\xe2\x82\xac").unwrap());
}

#[test]
fn malformed_bracket_members_only_supply_range_endpoints() {
    let find = |pattern: &[u8]| {
        Regex::new_bytes(pattern, Options::default())
            .unwrap()
            .find_bytes(b"\xe9\xc3\xa9 ")
            .unwrap()
    };
    assert_eq!(find(b"[\x80-\xff]"), Some(1..3));
    assert_eq!(find(b"[\xe9 ]"), Some(3..4));
    assert_eq!(find(b"[^\xa0]"), Some(1..3));
}

#[test]
fn assertions_count_latin1_letters_without_consuming_them() {
    let find = |pattern| {
        Regex::new(pattern, Options::default())
            .unwrap()
            .find_bytes(b"r\xe9sum\xe9 sum")
            .unwrap()
    };
    assert_eq!(find(r"\<sum\>"), Some(7..10));
    assert_eq!(find(r"\bsum\b"), Some(7..10));
    assert_eq!(find(r"\Bsum\B"), Some(2..5));
    assert_eq!(find(r"\w+"), Some(0..1));
}
