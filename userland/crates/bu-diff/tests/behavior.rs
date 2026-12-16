use bu_diff::*;

#[test]
fn newline_in_whitespace_modes() {
    for space in [Space::Changes, Space::All, Space::Exact] {
        let options = Options {
            space,
            ..Default::default()
        };
        assert_eq!(
            compare(b"a", b"a\n", &options).different(),
            space == Space::Exact
        );
    }
}
