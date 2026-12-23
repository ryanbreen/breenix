#[path = "../../crates/bu-man/tests/host/mod.rs"]
mod host;
use host::Host;

use std::{
    fs,
    os::unix::fs::{MetadataExt, PermissionsExt},
};

const BIN: &str = env!("CARGO_BIN_EXE_catman");
const INDEX: &str = "wonderland-man-index 1\n\
    E\ta\t1\t1\t1700000000\t0\tA\t\t\t\tone\n\
    E\tb\t5\t5\t1700000000\t0\tA\t\t\t\ttwo\n";

fn sample(test: &str) -> Host {
    let host = Host::new(test);
    let text = |name: &str| format!(".TH {name} 1\n.SH NAME\n{name} \\- caf\\('e\n");
    host.file("m/man1/a.1", text("a"))
        .file("m/man5/b.5", text("b"))
        .file("m/index.db", INDEX)
        .touch("m/man1/a.1", 1_700_000_000);
    host
}

fn text(host: &Host, file: &str) -> String {
    let text = bu_man::page::decompress(&host.read(file)[..], Some("gz")).unwrap();
    String::from_utf8(text).unwrap()
}

#[test]
fn conventions() {
    Host::new("catman").conventions(BIN, "catman");
}

#[test]
fn formatted_pages_keep_their_source_time() {
    let host = sample("catman-text");
    assert_eq!(host.run(BIN, &["-M", "m", "1"]).0, 0);
    let formatted = text(&host, "m/cat1/a.1.gz");
    assert!(
        formatted.contains("\nN\u{8}NA\u{8}AM\u{8}ME\u{8}E\n       a - caf\u{e9}\n"),
        "{formatted}"
    );
    let time = fs::metadata(host.path("m/cat1/a.1.gz")).unwrap().mtime();
    assert_eq!(time, 1_700_000_000);
    assert!(!host.exists("m/cat5"));
    // As old as its source, a page is left alone. A newer source replaces it.
    host.file("m/cat1/a.1.gz", "kept")
        .touch("m/cat1/a.1.gz", 1_700_000_000);
    host.run(BIN, &["-M", "m", "1"]);
    assert_eq!(host.read("m/cat1/a.1.gz"), b"kept");
    host.touch("m/man1/a.1", 1_700_000_050);
    host.run(BIN, &["-M", "m", "1"]);
    assert_eq!(text(&host, "m/cat1/a.1.gz"), formatted);
}

#[test]
fn variables_choose_what_to_format() {
    let host = sample("catman-variables");
    let variables = [("MANPATH", "m"), ("MANSECT", "7:5")];
    assert_eq!(host.with(BIN, &[], &variables, b"").0, 0);
    assert!(host.exists("m/cat5/b.5.gz") && !host.exists("m/cat1"));
}

/// The reference ends with 0 after either message.
#[test]
fn problems() {
    let host = sample("catman-problems");
    fs::remove_file(host.path("m/index.db")).unwrap();
    let path = host.path("m");
    let err = format!("catman: cannot read database {path}/index.db: No such file or directory\n");
    assert_eq!(host.run(BIN, &["-M", "m"]), (1, String::new(), err));
    host.file("m/index.db", INDEX).directory("m/cat1");
    fs::set_permissions(host.path("m/cat1"), fs::Permissions::from_mode(0o555)).unwrap();
    // Permissions do not stop the superuser.
    if fs::write(host.path("m/cat1/trial"), "").is_err() {
        let err = format!("catman: cannot write within {path}/cat1: Permission denied\n");
        assert_eq!(host.run(BIN, &["-M", "m", "1"]), (1, String::new(), err));
    }
    fs::set_permissions(host.path("m/cat1"), fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn a_page_that_fails_keeps_its_last_text() {
    let host = sample("catman-failed");
    for bad in [".ab stop here\n", ".so man1/a.1\n"] {
        host.file("m/man1/a.1", ".SH NAME\na \\- one\n".to_owned() + bad)
            .file("m/cat1/a.1.gz", "kept")
            .touch("m/cat1/a.1.gz", 1_600_000_000);
        let (status, _, err) = host.run(BIN, &["-M", "m", "1", "5"]);
        assert_eq!(status, 3);
        assert!(err.contains("catman: cannot format a: "), "{err}");
        assert_eq!(host.read("m/cat1/a.1.gz"), b"kept");
        // The others are still formatted.
        assert!(host.exists("m/cat5/b.5.gz"));
    }
}
