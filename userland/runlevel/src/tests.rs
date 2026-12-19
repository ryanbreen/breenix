use super::*;

#[test]
fn fallback_needs_a_pair_of_levels() {
    assert_eq!(fallback(b"N 3\n"), Some([b'N', b'3']));
    assert_eq!(fallback(b"3 5\n"), Some([b'3', b'5']));
    assert_eq!(fallback(b""), None);
}
