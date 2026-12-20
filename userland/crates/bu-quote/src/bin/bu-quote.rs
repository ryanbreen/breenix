//! ls -1 probe with stdout redirected to a pipe.
#![forbid(unsafe_code)]
use bu_quote::Style;
use std::io::Write;
fn main() {
    let style = Style::for_ls(
        None,
        std::env::var_os("QUOTING_STYLE")
            .as_deref()
            .and_then(|s| s.to_str()),
        false,
    )
    .unwrap();
    assert_eq!(
        Style::for_ls(Some("c"), Some("shell"), true),
        Some(Style::C)
    );
    assert_eq!(Style::ShellEscape.quote("a\n\tb"), r"'a'$'\n\t''b'");
    assert_eq!(Style::Shell.quote(""), "''");
    let mut out = std::io::stdout().lock();
    for name in bu_bytes::args().skip(2) {
        out.write_all(&style.quote_bytes(&name)).unwrap();
        writeln!(out).unwrap();
    }
}
