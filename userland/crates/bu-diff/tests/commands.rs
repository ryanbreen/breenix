use bu_diff::*;

#[test]
fn loose_partial_keeps_original_context() {
    let result = apply_partial(
        b"a  b\nold\nwrong\n",
        b"@@ -1,2 +1,2 @@\n a b\n-old\n+new\n@@ -3 +3 @@\n-other\n+last\n",
        PatchOptions::default(),
        true,
    )
    .unwrap();
    assert_eq!(result.applied.bytes, b"a  b\nnew\nwrong\n");
    assert_eq!(result.rejected, vec![2]);
}
