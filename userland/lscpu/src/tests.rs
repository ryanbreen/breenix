use super::*;
use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

/// lscpu(1) reads the system before it checks columns. bcapture's records
/// of the pinned reference (util-linux 2.41.5, the missing-root cases in
/// suite/golden/ORACLE) answer `lscpu -s no-such-root` with -e=BOGUS,
/// -p=BOGUS, and -C=BOGUS by failing to read the root, not with the unknown
/// column. lscpu names the file it reads in the reference's words.
#[test]
fn reading_the_root_fails_before_an_unknown_column() {
    let missing = concat!(env!("CARGO_MANIFEST_DIR"), "/no-such-root");
    for columns in ["-e=BOGUS", "-p=BOGUS", "-C=BOGUS"] {
        let argv = ["lscpu", "-s", missing, columns].map(OsString::from);
        let error = run(argv.into_iter(), &mut bu_diag::Reports::default()).unwrap_err();
        assert_eq!(
            error,
            OsString::from(format!(
                "failed to determine number of CPUs: {missing}/proc/cpuinfo: No such file or directory"
            )),
            "{columns}"
        );
    }
}

/// A root whose name is not UTF-8 comes back in the diagnostic unchanged.
#[test]
fn a_missing_root_keeps_its_bytes() {
    let missing = OsStr::from_bytes(b"no-such-\xff-root");
    let argv = [OsStr::new("lscpu"), OsStr::new("-s"), missing, OsStr::new("-e=BOGUS")].map(OsString::from);
    let error = run(argv.into_iter(), &mut bu_diag::Reports::default()).unwrap_err();
    assert_eq!(
        error.as_bytes(),
        b"failed to determine number of CPUs: no-such-\xff-root/proc/cpuinfo: No such file or directory"
    );
}
