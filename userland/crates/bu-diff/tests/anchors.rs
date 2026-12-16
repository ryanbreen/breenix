use bu_diff::*;

#[test]
fn repeated_anchor_between_replacements() {
    let a = "a\na\na\n}\na\na\na\n".repeat(8);
    let b = a.replace('a', "b");
    assert_eq!(
        compare(a.as_bytes(), b.as_bytes(), &Options::default()).distance(),
        96
    );
}
