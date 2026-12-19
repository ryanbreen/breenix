use super::*;

#[test]
fn fallback_reads_only_the_current_level() {
    for input in [b"3\n".as_slice(), b"5\n", b"S\n", b"3 5\n", b"N 3\n"] {
        assert_eq!(fallback(input), Some([b'N', input[0]]));
    }
    assert_eq!(fallback(b""), None);
}
