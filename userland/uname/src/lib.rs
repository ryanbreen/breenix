#![forbid(unsafe_code)]
use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use bu_quote::Style;
use std::io::Write;
use std::process::ExitCode;

const HELP: &str = "Usage: uname [OPTION]...
Print selected system fields in the order below.
  -a, --all                All known fields
  -A, --all-labeled        One labeled field per line
  -s, --kernel-name        Kernel name (default)
  -n, --nodename           Network name
  -r, --kernel-release     Release number
  -v, --kernel-version     Version string
  -m, --machine            Machine class
  -p, --processor          Processor type
  -i, --hardware-platform  Hardware platform
  -o, --operating-system   OS name
      --help       Show usage
      --version    Show the release
";

const OPTIONS: &[Spec] = &[
    Spec::new("all", Some('a'), Arg::Flag),
    Spec::new("all-labeled", Some('A'), Arg::Flag),
    Spec::new("kernel-name", Some('s'), Arg::Flag),
    Spec::new("nodename", Some('n'), Arg::Flag),
    Spec::new("kernel-release", Some('r'), Arg::Flag),
    Spec::new("kernel-version", Some('v'), Arg::Flag),
    Spec::new("machine", Some('m'), Arg::Flag),
    Spec::new("processor", Some('p'), Arg::Flag),
    Spec::new("hardware-platform", Some('i'), Arg::Flag),
    Spec::new("operating-system", Some('o'), Arg::Flag),
    Spec::new("sysname", None, Arg::Flag),
    Spec::new("release", None, Arg::Flag),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];

pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    run_with_args("uname", env!("CARGO_PKG_VERSION"), argv)
}

pub fn run_with_args(
    name: &str,
    version: &str,
    argv: impl Iterator<Item = std::ffi::OsString>,
) -> ExitCode {
    let diag = Diagnostics(name);
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let args: Vec<_> = argv.skip(1).collect();
    let arch = name == "arch";
    let table = if arch { &OPTIONS[12..] } else { OPTIONS };
    let parsed = match bu_opt::getopt_long(table, &args) {
        Ok(parsed) => parsed,
        Err(e) => return diag.usage(e, 1),
    };
    for option in &parsed.options {
        match option.name {
            "help" => {
                return diag.help(
                    if arch {
                        "Usage: arch [--help] [--version]\nPrint the machine class.\n"
                    } else {
                        HELP
                    },
                    0,
                )
            }
            "version" => return diag.version(version, 0),
            _ => {}
        }
    }
    let operands = parsed.operands;
    if let Some(arg) = operands.first() {
        return diag.usage(
            format!(
                "extra operand {}",
                String::from_utf8(Style::Locale.quote_bytes(arg.as_encoded_bytes()))
                    .expect("locale quoting escapes invalid bytes")
            ),
            1,
        );
    }
    let fields = match bu_sys::system_fields() {
        Ok(fields) => fields,
        Err(e) => return diag.error(format!("cannot get system name: {}", bu_diag::file_error(&e)), 1),
    };
    let mut selected: Vec<_> = parsed
        .options
        .iter()
        .map(|o| match o.name {
            "sysname" => "kernel-name",
            "release" => "kernel-release",
            n => n,
        })
        .collect();
    if selected.is_empty() {
        selected.push(if arch { "machine" } else { "kernel-name" });
    }
    let output = render(&fields, &selected);
    diag.finish(
        bu_io::stdout(|out| {
            out.write_all(&output)?;
            out.write_all(b"\n")
        }),
        0,
    )
}

fn render(fields: &[std::ffi::OsString; 6], selected: &[&str]) -> Vec<u8> {
    let [kernel, node, release, version, machine, _] = fields;
    let os = if kernel == "Linux" {
        std::ffi::OsStr::new("GNU/Linux")
    } else {
        kernel.as_os_str()
    };
    let labeled = selected.contains(&"all-labeled");
    let all = labeled || selected.contains(&"all");
    let mut result = Vec::new();
    for (option, label, value) in [
        ("kernel-name", "Kernel name", Some(kernel.as_os_str())),
        ("nodename", "Node name", Some(node)),
        ("kernel-release", "Kernel release", Some(release)),
        ("kernel-version", "Kernel version", Some(version)),
        ("machine", "Machine", Some(machine)),
        ("processor", "Processor", None),
        ("hardware-platform", "Hardware platform", None),
        ("operating-system", "Operating system", Some(os)),
    ] {
        if if all {
            value.is_some()
        } else {
            selected.contains(&option)
        } {
            if !result.is_empty() {
                result.push(if labeled { b'\n' } else { b' ' });
            }
            if labeled {
                let _ = write!(result, "{label}: ");
            }
            result.extend_from_slice(value.map_or(b"unknown".as_slice(), |s| s.as_encoded_bytes()));
        }
    }
    result
}

#[cfg(test)]
mod tests {
    #[test]
    fn all_preserves_version_and_skips_unknown_fields() {
        let fields = ["K", "N", "R", "V 1", "M", "domain"].map(std::ffi::OsString::from);
        assert_eq!(super::render(&fields, &["all"]), b"K N R V 1 M K");
        assert_eq!(
            super::render(&fields, &["processor", "machine"]),
            b"M unknown"
        );
    }
}

#[test]
fn labeled_node() {
    let fields = ["K", "N", "R", "V", "M", "D"].map(Into::into);
    assert!(render(&fields, &["all-labeled"])
        .windows(12)
        .any(|w| w == b"Node name: N"));
}
