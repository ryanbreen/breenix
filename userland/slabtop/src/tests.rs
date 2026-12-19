use super::*;
#[test]
fn sort_uses_slab_pages_and_object_counts_independently() {
    let mut caches=parse(b"slabinfo - version: 2.1\nwide 1 8 1024 4 2 : tunables 0 0 0 : slabdata 1 2 0\nsmall\xff 12 16 64 16 1 : tunables 0 0 0 : slabdata 1 1 0\n").unwrap();
    for key in b"aoun" {
        sort(&mut caches, *key);
        assert_eq!(caches[0].name, b"small\xff");
    }
    for key in b"cpsl" {
        sort(&mut caches, *key);
        assert_eq!(caches[0].name, b"wide");
    }
    let mut out = Vec::new();
    report(&caches, 4096, false, &mut out).unwrap();
    assert!(out.windows(8).any(|s| s == b"16K wide"));
    assert!(out.windows(7).any(|s| s == b"13 / 24"));
}
#[test]
fn rejects_truncated_and_incompatible_snapshots() {
    assert!(parse(b"slabinfo - version: 2.1\ncache 1 2 3 4 5\n").is_err());
    assert!(parse(b"slabinfo - version: 1.1\n").is_err());
}
