use bu_pcre::{Error, Regex};

#[test]
fn restart_dotall_and_look_behind_by_units() {
    let text = b"a\xff\xc3\xa9x";
    let re = Regex::new("(?s).*(x)").unwrap();
    assert_eq!(
        re.captures_bytes(text).unwrap().unwrap(),
        [Some(2..5), Some(4..5)]
    );
    assert_eq!(re.find_at_bytes(text, 3), Err(Error::InvalidOffset));
    let re = Regex::new_bytes(b"(?<=\xff)(.)").unwrap();
    assert_eq!(
        re.captures_at_bytes(text, 2).unwrap().unwrap(),
        [Some(2..4), Some(2..4)]
    );
    assert!(!re.is_match_bytes(b"\xc3\xbfZ").unwrap());
}
