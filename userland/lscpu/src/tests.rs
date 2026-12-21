use super::*;

/// lscpu(1) reads the system before it checks columns. The pinned reference
/// (util-linux 2.41.5) answers `lscpu -s missing -e=BOGUS` and `-C=BOGUS`
/// with its failure to read the root, not with the unknown column.
#[test]
fn reading_the_root_fails_before_an_unknown_column() {
    let missing = concat!(env!("CARGO_MANIFEST_DIR"), "/no-such-root");
    for columns in ["-e=BOGUS", "-p=BOGUS", "-C=BOGUS"] {
        let argv = ["lscpu", "-s", missing, columns].map(OsString::from);
        let error = run(argv.into_iter(), &mut bu_diag::Reports::default()).unwrap_err();
        assert!(
            !error.to_string_lossy().contains("unknown column"),
            "{columns}: {error:?}"
        );
    }
}
