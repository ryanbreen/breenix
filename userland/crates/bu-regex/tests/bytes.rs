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
