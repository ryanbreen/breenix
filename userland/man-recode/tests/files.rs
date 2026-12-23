#[path = "../../crates/bu-man/tests/host/mod.rs"]
mod host;
use host::Host;

use std::{
    fs,
    os::unix::fs::{symlink, PermissionsExt},
};

const BIN: &str = env!("CARGO_BIN_EXE_man-recode");
const LATIN: &[u8] = b"'\\\" -*- coding: ISO-8859-1 -*-\ncaf\xe9\n";
const UTF8: &str = "'\\\" -*- coding: UTF-8 -*-\ncaf\u{e9}\n";

#[test]
fn conventions() {
    let host = Host::new("man-recode");
    host.conventions(BIN, "man-recode");
    for args in [
        &["-t", "UTF-8", "--in-place"][..],
        &["-t", "UTF-8", "--in-place", "--suffix=.x", "p"],
    ] {
        assert_eq!(host.run(BIN, args).0, 1);
    }
}

/// The reference leaves a file only its owner can read, and puts a file in
/// the place of a link.
#[test]
fn modes_and_links_stay() {
    let host = Host::new("man-recode-mode");
    host.file("p.1", LATIN);
    fs::set_permissions(host.path("p.1"), fs::Permissions::from_mode(0o644)).unwrap();
    symlink("p.1", host.path("link.1")).unwrap();
    assert_eq!(host.run(BIN, &["-t", "UTF-8", "--in-place", "link.1"]).0, 0);
    assert_eq!(host.read("p.1"), UTF8.as_bytes());
    assert!(fs::symlink_metadata(host.path("link.1"))
        .unwrap()
        .is_symlink());
    let mode = fs::metadata(host.path("p.1")).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o644);
}

fn gzip(mut text: &[u8]) -> Vec<u8> {
    let mut packed = Vec::new();
    let format = bu_flate::Format::Gzip;
    bu_flate::encode(&mut text, &mut packed, format, 6, None, 0).unwrap();
    packed
}

#[test]
fn compressed_pages() {
    let host = Host::new("man-recode-gzip");
    host.file("p.1.gz", gzip(LATIN));
    assert_eq!(host.run(BIN, &["-t", "UTF-8", "--in-place", "p.1.gz"]).0, 0);
    assert_eq!(host.read("p.1"), UTF8.as_bytes());
    assert!(!host.exists("p.1.gz"));
    // A link need not say that its target is compressed.
    host.file("q.1.gz", gzip(LATIN));
    symlink("q.1.gz", host.path("link.1")).unwrap();
    let suffix = ["-t", "UTF-8", "--suffix=.new", "link.1"];
    assert_eq!(host.run(BIN, &suffix).0, 0);
    assert_eq!(host.read("link.1.new"), UTF8.as_bytes());
    assert_eq!(host.run(BIN, &["-t", "UTF-8", "--in-place", "link.1"]).0, 0);
    assert_eq!(host.read("q.1"), UTF8.as_bytes());
}

#[test]
fn an_unknown_set_changes_nothing() {
    let host = Host::new("man-recode-unknown");
    host.file("p.1", LATIN);
    let (status, _, err) = host.run(BIN, &["-t", "nosuch", "--in-place", "p.1"]);
    assert_eq!(status, 1);
    assert!(err.starts_with("man-recode: iconv_open (\"nosuch"), "{err}");
    assert_eq!(host.read("p.1"), LATIN);
}

/// The reference replaces the other file.
#[test]
fn another_file_is_never_replaced() {
    let host = Host::new("man-recode-collision");
    let packed = gzip(LATIN);
    host.file("p.1", "other").file("p.1.gz", &packed);
    for (how, taken) in [("--in-place", "p.1"), ("--suffix=.new", "p.1.new")] {
        host.file(taken, "other");
        let (status, _, err) = host.run(BIN, &["-t", "UTF-8", how, "p.1.gz"]);
        assert_eq!(status, 1);
        assert!(err.ends_with(&format!("{taken}: File exists\n")), "{err}");
        assert_eq!(host.read(taken), b"other");
        assert_eq!(host.read("p.1.gz"), packed);
    }
}

/// The reference leaves such text out without a word.
#[test]
fn text_is_lost_only_on_request() {
    let host = Host::new("man-recode-lossy");
    let wide = "news \u{6771} caf\u{e9}\n".as_bytes();
    host.file("wide", wide).file("latin", b"caf\xe9\n");
    for how in ["--in-place", "--suffix=.new"] {
        assert_eq!(
            host.run(BIN, &["-t", "ASCII", how, "wide", "latin"]),
            (
                1,
                String::new(),
                "man-recode: wide: character U+6771 is not in ASCII\n\
                 man-recode: latin: byte 3: iconv: Invalid or incomplete multibyte or wide \
                 character\n"
                    .to_owned()
            )
        );
        assert_eq!(host.run(BIN, &["-qt", "ASCII", how, "wide"]).2, "");
        assert_eq!(host.read("wide"), wide);
        assert_eq!(host.read("latin"), b"caf\xe9\n");
        assert!(!host.exists("wide.new") && !host.exists("latin.new"));
    }
    let lossy = ["-t", "ASCII//IGNORE", "--suffix=.new", "wide", "latin"];
    assert_eq!(host.run(BIN, &lossy).0, 0);
    assert_eq!(host.read("wide.new"), b"news  caf\n");
    assert_eq!(host.read("latin.new"), b"caf\n");
    let similar = ["-t", "ASCII//TRANSLIT", "--suffix=.like", "wide"];
    assert_eq!(host.run(BIN, &similar).0, 0);
    assert_eq!(host.read("wide.like"), b"news ? cafe\n");
}
