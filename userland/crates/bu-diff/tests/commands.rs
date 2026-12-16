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

#[test]
fn consecutive_hunks_can_share_unchanged_context() {
    let delta = b"@@ -1,4 +1,4 @@\n-A\n+a\n x\n x\n x\n@@ -6,5 +6,5 @@\n x\n x\n x\n-B\n+b\n e\n";
    let r = apply(b"A\nx\nx\nx\nB\ne\n", delta, PatchOptions::default()).unwrap();
    assert_eq!(r.bytes, b"a\nx\nx\nx\nb\ne\n");
    assert_eq!(r.hunks[1].offset, -4);
}
