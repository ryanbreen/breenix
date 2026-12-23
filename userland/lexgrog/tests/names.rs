#[path = "../../crates/bu-man/tests/host/mod.rs"]
mod host;
use host::Host;

const BIN: &str = env!("CARGO_BIN_EXE_lexgrog");

#[test]
fn conventions() {
    let host = Host::new("lexgrog");
    host.conventions(BIN, "lexgrog");
    assert_eq!(host.run(BIN, &[]).0, 1);
}

/// Where a better answer than the reference's was worth having.
#[test]
fn summaries() {
    let host = Host::new("lexgrog-summaries");
    let pages: [(&[u8], &str); 4] = [
        (b"foo \\- caf\xe9", "caf\u{e9}"),
        (b"foo \\- caf\\[u00E9]", "caf\u{e9}"),
        (b"foo \\- a \\f[B]bold\\f[] word", "a bold word"),
        (b"foo,, bar \\- text", "text"),
    ];
    for (line, summary) in pages {
        host.file("p.1", [b".TH X 1\n.SH NAME\n", line, b"\n"].concat());
        let (status, out, _) = host.run(BIN, &["p.1"]);
        assert_eq!(status, 0);
        for line in out.lines() {
            assert!(line.ends_with(&format!(" - {summary}\"")), "{line}");
        }
    }
}
