//! Suite probe for the ls output stream.
#![forbid(unsafe_code)]
use bu_color::{Colors, When};
use std::io::{self, IsTerminal, Write};
fn main() -> io::Result<()> {
    let mut args = std::env::args().skip(1);
    if args.next().unwrap() == "escapes" {
        let colors = Colors::parse(r"lc=\e[:rc=m:ec=^[:di=\x33\064:*.a\:b=31:ln=target").unwrap();
        assert_eq!(colors.get("di"), Some(&b"34"[..]));
        assert_eq!(colors.for_name("fi", "x.a:b"), Some(&b"31"[..]));
        assert_eq!(colors.get("ec"), Some(&b"\x1b"[..]));
        assert!(colors.link_target());
        assert!(Colors::parse("di=34:bad").is_err());
        assert!(When::Auto.enabled(true) && !When::Never.enabled(true));
        println!("ok");
        return Ok(());
    }
    let when = When::parse(args.next().unwrap().strip_prefix("--color=").unwrap()).unwrap();
    let colors = Colors::parse(&std::env::var("LS_COLORS").unwrap()).unwrap();
    let mut stream = colors.stream(when.enabled(io::stdout().is_terminal()));
    let mut out = io::stdout().lock();
    for name in args {
        let kind = if std::path::Path::new(&name).is_dir() {
            "di"
        } else {
            "fi"
        };
        out.write_all(&stream.paint(kind, &name))?;
        writeln!(out)?;
    }
    Ok(())
}
