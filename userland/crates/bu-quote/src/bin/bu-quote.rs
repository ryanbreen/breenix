//! ls -1 probe. Apply ls control masking after quoting.
use bu_quote::Style;
fn main() {
    let style = Style::for_ls(None, std::env::var("QUOTING_STYLE").ok().as_deref(), false).unwrap();
    assert_eq!(
        Style::for_ls(Some("c"), Some("shell"), true),
        Some(Style::C)
    );
    assert_eq!(Style::ShellEscape.quote("a\n\tb"), r"'a'$'\n\t''b'");
    assert_eq!(Style::Shell.quote(""), "''");
    for name in std::env::args().skip(2) {
        let text = style.quote(&name);
        println!("{}", text.replace(char::is_control, "?"));
    }
}
