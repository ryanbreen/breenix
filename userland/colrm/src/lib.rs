//! colrm(1) — remove a range of text columns.
#![forbid(unsafe_code)]
use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use std::process::ExitCode;
const HELP: &str = r#"Usage: colrm [FIRST [LAST]]
Copy standard input, omitting columns FIRST through LAST inclusive.
Number columns from one. With FIRST alone discard the rest of each line.
Without arguments copy the entire input. Tabs advance to eight-column stops.
  --help  Show usage    --version  Show release
"#;
const OPTIONS: &[Spec] = &[
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
];
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    let diag = Diagnostics("colrm");
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let args: Vec<_> = argv.skip(1).collect();
    let parsed = match bu_opt::getopt_native(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => return diag.usage_os(&e, 1),
    };
    for o in &parsed.options {
        match o.name {
            "help" => return diag.help(HELP, 0),
            "version" => return diag.version(env!("CARGO_PKG_VERSION"), 0),
            _ => {}
        }
    }

    let mut bounds = [usize::MAX; 2];
    if parsed.operands.len() > 2 {
        return diag.usage("too many arguments", 1);
    }
    for (n, arg) in parsed.operands.iter().enumerate() {
        let Some(i) = arg
            .to_str()
            .and_then(|s| s.parse().ok())
            .filter(|&v: &usize| v != 0)
        else {
            return diag.error("invalid column number", 1);
        };
        bounds[n] = i;
    }
    let [first, last] = bounds;
    if last < first {
        return diag.error("first column is larger than last column", 1);
    }
    diag.finish(
        bu_io::stdout(|out| {
            if parsed.operands.is_empty() {
                return bu_io::copy_stdin(out);
            }
            let mut input = bu_io::stdin()?;
            let mut buf = [0; 8192];
            let mut carried = 0;
            let mut pos = 0usize;
            loop {
                let n = input.read(&mut buf[carried..])?;
                let len = carried + n;
                carried = 0;
                for (i, u) in buf[..len].unit_indices() {
                    // An incomplete UTF-8 scalar can span two reads.
                    if n != 0
                        && u.scalar().is_none()
                        && len - i < 4
                        && std::str::from_utf8(&buf[i..len]).is_err_and(|e| e.error_len().is_none())
                    {
                        carried = len - i;
                        break;
                    }
                    let bytes = &buf[i..i + u.width()];
                    match u.scalar() {
                        Some('\n') => {
                            out.write_all(bytes)?;
                            pos = 0;
                        }
                        Some('\x08') => {
                            if !(first..=last).contains(&pos) {
                                out.write_all(bytes)?;
                            }
                            pos = pos.saturating_sub(1);
                        }
                        ch => {
                            let tab = ch == Some('\t');
                            let width = if tab {
                                8 - pos % 8
                            } else {
                                bu_screen::columns(bytes)
                            };
                            let next = pos + width;
                            let cut = next.min(last).saturating_sub(pos.max(first - 1));
                            if tab && next >= first {
                                bu_io::pad(out, b' ', width - cut)?;
                            } else if cut == 0 && (width != 0 || !(first..=last).contains(&pos)) {
                                out.write_all(bytes)?;
                            } else if cut < width {
                                bu_io::pad(out, b' ', width - cut)?;
                            }
                            pos = next;
                        }
                    }
                }
                if n == 0 {
                    break;
                }
                buf.copy_within(len - carried..len, 0);
            }
            Ok(())
        }),
        0,
    )
}
use bu_bytes::ByteSlice;
use std::io::{Read, Write};
