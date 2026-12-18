//! A small ls-shaped probe for the parser. All fixture operands are directories.
#![forbid(unsafe_code)]
use bu_opt::{getopt_long, Arg::*, Spec};
use std::io::Write;
use std::process::ExitCode;
const OPTIONS: &[Spec] = &[
    Spec::new("all", Some('a'), Flag),
    Spec::new("almost-all", Some('A'), Flag),
    Spec::new("directory", Some('d'), Flag),
    Spec::new("classify", None, Optional),
    Spec::new("indicator", Some('F'), Flag),
    Spec::new("ignore", Some('I'), Required),
    Spec::new("context", Some('Z'), Flag),
    Spec::new("optional", Some('o'), Optional),
];
fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let parsed = match getopt_long(OPTIONS, &args) {
        Ok(value) => value,
        Err(error) => {
            eprintln!("bu-opt: {error}\nTry 'bu-opt --help' for more information.");
            return ExitCode::from(2);
        }
    };
    let mut out = std::io::stdout().lock();
    let mut directory = false;
    let mut slash = false;
    for opt in &parsed.options {
        match opt.name {
            "directory" => directory = true,
            "indicator" => slash = true,
            "classify" => slash |= opt.value != Some("never".as_ref()),
            "optional" => {
                out.write_all(opt.value.unwrap_or("none".as_ref()).as_encoded_bytes())
                    .unwrap();
                writeln!(out).unwrap();
            }
            _ => (),
        }
    }
    // Without -d these empty directories contribute no entries.
    if !directory && !parsed.options.iter().any(|o| o.name == "optional") {
        return ExitCode::SUCCESS;
    }
    let mut operands = parsed.operands;
    operands.sort_unstable();
    for arg in operands {
        if directory {
            assert!(std::path::Path::new(arg).is_dir())
        }
        out.write_all(arg.as_encoded_bytes()).unwrap();
        writeln!(out, "{}", if slash { "/" } else { "" }).unwrap();
    }
    ExitCode::SUCCESS
}
