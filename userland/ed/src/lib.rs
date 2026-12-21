//! GNU ed(1), POSIX.1-2024 ed and the captured GNU ed command streams.
#![forbid(unsafe_code)]
use bu_diag::Diagnostics;
use bu_lines::{Editor, Options};
use bu_opt::{Arg, Spec};
use std::{env, os::unix::ffi::OsStrExt, process::ExitCode};

const HELP: &str = "Usage: ed [OPTION]... [[+ADDRESS] FILE]
Edit lines using commands on standard input. End inserted text with a lone dot.
  -E, --extended-regexp   use extended expressions in searches
  -G, --traditional       use traditional listing and replacement rules
  -l, --loose-exit-status allow command errors without a failing exit status
  -p, --prompt=TEXT       print TEXT before reading a command
  -q, --quiet, --silent   omit file diagnostics on standard error
  -r, --restricted        forbid shell commands and paths outside this directory
  -s, --script, -         omit byte counts and shell completion markers
  -v, --verbose           explain each command error
      --strip-trailing-cr remove CR before LF while reading files
      --unsafe-names      accept control bytes in file names
  -h, --help              show this guide
  -V, --version           identify this build
";
const OPTIONS: &[Spec] = &[
    Spec::new("extended-regexp", Some('E'), Arg::Flag),
    Spec::new("traditional", Some('G'), Arg::Flag),
    Spec::new("loose-exit-status", Some('l'), Arg::Flag),
    Spec::new("prompt", Some('p'), Arg::Required),
    Spec::new("quiet", Some('q'), Arg::Flag),
    Spec::new("silent", None, Arg::Flag),
    Spec::new("restricted", Some('r'), Arg::Flag),
    Spec::new("script", Some('s'), Arg::Flag),
    Spec::new("verbose", Some('v'), Arg::Flag),
    Spec::new("strip-trailing-cr", None, Arg::Flag),
    Spec::new("unsafe-names", None, Arg::Flag),
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
];
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    run("ed", env!("CARGO_PKG_VERSION"), argv)
}

pub fn run(name: &str, version: &str, argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    let diag = Diagnostics(name);
    let args: Vec<_> = argv.skip(1).collect();
    let parsed = match bu_opt::getopt_native(OPTIONS, &args) {
        Ok(p) => p,
        Err(err) => return diag.usage_os(&err, 1),
    };
    let mut opts = Options {
        ed_compat: true,
        window: env::var_os("LINES")
            .and_then(|s| s.to_str()?.parse::<usize>().ok()?.checked_sub(1)),
        ..Default::default()
    };
    for opt in parsed.options {
        match opt.name {
            "help" => return diag.help(HELP, 0),
            "version" => return diag.version(version, 0),
            "extended-regexp" => opts.extended = true,
            "traditional" => opts.traditional = true,
            "loose-exit-status" => opts.loose = true,
            "prompt" => opts.prompt = opt.value.map(|v| v.as_bytes().to_vec()),
            "quiet" | "silent" => opts.quiet = true,
            "restricted" => opts.restricted = true,
            "script" => opts.script = true,
            "verbose" => opts.verbose = true,
            "strip-trailing-cr" => opts.strip_cr = true,
            "unsafe-names" => opts.unsafe_names = true,
            _ => unreachable!(),
        }
    }
    let mut operands = parsed.operands.as_slice();
    if operands.first().is_some_and(|s| *s == "-") {
        opts.script = true;
        operands = &operands[1..]
    }
    if let [addr, _, ..] = operands {
        if let Some(address) = addr.as_bytes().strip_prefix(b"+") {
            opts.initial_address = Some(address.to_vec());
            operands = &operands[1..]
        }
    }
    Editor::new(opts)
        .session(operands.first().map(|s| s.as_bytes()), &[])
        .into()
}
