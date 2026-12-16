// Stage 2 removes this boundary when the command's formatter accepts bytes.
fn legacy_text(value: std::ffi::OsString) -> String {
    value
        .into_string()
        .unwrap_or_else(|s| s.to_string_lossy().into_owned())
}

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
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];

pub fn run(name: &str) -> ExitCode {
    let diag = Diagnostics(name);
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let arch = name == "arch";
    let table = if arch { &OPTIONS[10..] } else { OPTIONS };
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
            "version" => return diag.version(env!("CARGO_PKG_VERSION"), 0),
            _ => {}
        }
    }
    let operands = parsed.operands;
    if let Some(arg) = operands.first() {
        return diag.usage(
            format!(
                "extra operand {}",
                Style::Locale.quote(&arg.to_string_lossy())
            ),
            1,
        );
    }
    let fields = match bu_sys::system_fields() {
        Ok(fields) => fields.map(legacy_text),
        Err(e) => return diag.error(e, 1),
    };
    let mut selected: Vec<_> = parsed.options.iter().map(|o| o.name).collect();
    if selected.is_empty() {
        selected.push(if arch { "machine" } else { "kernel-name" });
    }
    let output = render(&fields, &selected);
    diag.finish(bu_io::stdout(|out| writeln!(out, "{output}")), 0)
}

fn render(fields: &[String; 6], selected: &[&str]) -> String {
    let [kernel, node, release, version, machine, _] = fields;
    let labeled = selected.contains(&"all-labeled");
    let all = labeled || selected.contains(&"all");
    let mut result = Vec::new();
    for (option, label, value) in [
        ("kernel-name", "Kernel name", Some(kernel)),
        ("nodename", "Nodename", Some(node)),
        ("kernel-release", "Kernel release", Some(release)),
        ("kernel-version", "Kernel version", Some(version)),
        ("machine", "Machine", Some(machine)),
        ("processor", "Processor", None),
        ("hardware-platform", "Hardware platform", None),
        ("operating-system", "Operating system", Some(kernel)),
    ] {
        if if all {
            value.is_some()
        } else {
            selected.contains(&option)
        } {
            let text = value.map_or("unknown", String::as_str);
            result.push(if labeled {
                format!("{label}: {text}")
            } else {
                text.to_owned()
            });
        }
    }
    result.join(if labeled { "\n" } else { " " })
}

#[cfg(test)]
mod tests {
    #[test]
    fn all_preserves_version_and_skips_unknown_fields() {
        let fields = ["K", "N", "R", "V 1", "M", "domain"].map(String::from);
        assert_eq!(super::render(&fields, &["all"]), "K N R V 1 M K");
        assert_eq!(
            super::render(&fields, &["processor", "machine"]),
            "M unknown"
        );
    }
}
