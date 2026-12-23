#[path = "../../crates/bu-man/tests/host/mod.rs"]
mod host;
use host::Host;

const BIN: &str = env!("CARGO_BIN_EXE_manconv");

#[test]
fn conventions() {
    let host = Host::new("manconv");
    host.conventions(BIN, "manconv");
    assert_eq!(host.run(BIN, &[]).0, 1);
    assert_eq!(host.run(BIN, &["-t", "UTF-8", "a", "b"]).0, 1);
}

#[test]
fn an_unknown_set_writes_nothing() {
    let host = Host::new("manconv-unknown");
    for args in [
        ["-f", "UTF-8", "-t", "nosuch"],
        ["-f", "nosuch", "-t", "UTF-8"],
    ] {
        let (status, out, err) = host.with(BIN, &args, &[], b"text\n");
        assert_eq!((status, out.as_str()), (2, ""));
        assert!(err.starts_with("manconv: iconv_open ("), "{err}");
    }
}

/// The set is chosen for the whole page, however far in the other one shows.
#[test]
fn a_long_page() {
    let host = Host::new("manconv-long");
    let mut text = b"some text with ascii only\n".repeat(8000);
    text.extend_from_slice(b"caf\xe9\n");
    let args = ["-f", "UTF-8:ISO-8859-1", "-t", "UTF-8"];
    let (status, out, _) = host.with(BIN, &args, &[], &text);
    assert_eq!((status, out.len()), (0, text.len() + 1));
    assert!(out.ends_with("only\ncaf\u{e9}\n"));
}
