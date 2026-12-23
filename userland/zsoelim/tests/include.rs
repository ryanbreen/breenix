#[path = "../../crates/bu-man/tests/host/mod.rs"]
mod host;
use host::Host;

const BIN: &str = env!("CARGO_BIN_EXE_zsoelim");

#[test]
fn conventions() {
    let host = Host::new("zsoelim");
    host.conventions(BIN, "zsoelim");
    assert_eq!(host.run(BIN, &["-h"]), host.run(BIN, &["--help"]));
}

/// The reference stops at the second operand, and counts a line too few after
/// a page's first request.
#[test]
fn several_files() {
    let host = Host::new("zsoelim-files");
    host.file("a", "'\\\" t\n.so inc\nafter\n")
        .file("b", "last\n")
        .file("inc", "included\n");
    let text = "'\\\" t\n.lf 2 a\n.lf 1 inc\nincluded\n.lf 3 a\nafter\n.lf 1 b\nlast\n";
    assert_eq!(
        host.run(BIN, &["a", "b"]),
        (0, text.to_owned(), String::new())
    );
}

#[test]
fn compressed_files_and_loops() {
    let host = Host::new("zsoelim-gzip");
    let mut packed = Vec::new();
    bu_flate::encode(
        &mut &b"zipped\n"[..],
        &mut packed,
        bu_flate::Format::Gzip,
        6,
        None,
        0,
    )
    .unwrap();
    host.file("inc.1.gz", packed)
        .file("a", ".so inc.1\n")
        .file("loop", "x\n.so loop\n");
    let (status, out, _) = host.run(BIN, &["a"]);
    assert!(status == 0 && out.contains("\nzipped\n"), "{out}");
    // A file that includes itself ends with an error.
    let (status, _, err) = host.run(BIN, &["loop"]);
    assert!(
        status != 0 && err.starts_with("zsoelim: "),
        "{status} {err}"
    );
}
