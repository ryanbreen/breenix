use super::*;
#[test]
fn intersect_selectors() {
    let sel = Selection {
        users: vec![85, 90],
        ttys: vec![b"pts/3".to_vec()],
        commands: vec![b"a\xff".to_vec()],
        pids: vec![44],
    };
    assert!(sel.matches(44, b"a\xff", Some(90), "pts/3"));
    assert!(!sel.matches(44, b"a\xff", None, "pts/3"));
    assert!(!sel.matches(44, b"a\xff", Some(85), "pts/30"));
    assert!(!sel.matches(44, b"a\xfe", Some(85), "pts/3"));
}
