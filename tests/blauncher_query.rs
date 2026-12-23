#[path = "../userspace/programs/src/blauncher/query.rs"]
mod query;

#[test]
fn only_text_that_changes_the_query_searches_again() {
    // A new search selects the first program, so Return's own text must not start one: the
    // program that failed to start stays selected for another try.
    let (mut bytes, mut len) = ([0; 64], 0);
    for text in ["\r", "\n", "\t", ""] {
        assert!(!query::append(&mut bytes, &mut len, text), "unchanged query: {text:?}");
        assert_eq!(len, 0);
    }
    assert!(query::append(&mut bytes, &mut len, "Log"));
    assert_eq!(&bytes[..len], b"Log");
    bytes.fill(b'a'); len = 63;
    assert!(!query::append(&mut bytes, &mut len, "x"));
    assert_eq!(len, 63);
}

#[test]
fn paste_stops_at_line_end_and_drops_controls() {
    let (mut bytes, mut len) = ([0; 64], 0);
    query::paste(&mut bytes, &mut len, b"Pick\x01er\t!\rignored\n");
    assert_eq!(&bytes[..len], b"Picker!");
    query::paste(&mut bytes, &mut len, b" next\nignored");
    assert_eq!(&bytes[..len], b"Picker! next");
}

#[test]
fn paste_respects_utf8_and_all_64_bytes() {
    let (mut bytes, mut len) = ([b'a'; 64], 62);
    query::paste(&mut bytes, &mut len, "éx".as_bytes());
    assert_eq!(len, 64);
    assert_eq!(&bytes[62..len], "é".as_bytes());
    len = 63;
    query::paste(&mut bytes, &mut len, "é".as_bytes());
    assert_eq!(len, 63);
}
