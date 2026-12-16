//! POSIX.1-2024 ex, invocation and standard input. This entry point is
//! for command files and pipes. Screen mode and recovery come separately.
use bu_diag::Diagnostics;
use bu_lines::{Editor, Options};
use bu_opt::{Arg, Spec};
use std::{
    env,
    io::{self, IsTerminal},
    os::unix::ffi::OsStrExt,
    process::ExitCode,
};

const HELP: &str = "Usage: ex [-Rs] [-c COMMAND] [-w ROWS] [FILE]
Read line commands from a script or pipe. Use :w to save and :q to quit.
  -c COMMAND   run COMMAND before reading standard input
  -R           require an explicit override to write the current file
  -s           suppress prompts and notices
  -w ROWS      set the scrolling window
  --help       show this guide
  --version    identify this build
";
const OPTIONS: &[Spec] = &[
    Spec::short_only("readonly", 'R'),
    Spec::short_only("silent", 's'),
    Spec::new("", Some('c'), Arg::Required),
    Spec::new("window", Some('w'), Arg::Required),
    Spec::short_only("visual", 'v'),
    Spec::short_only("recover", 'r'),
    Spec::new("tag", Some('t'), Arg::Required),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];
fn main() -> ExitCode {
    let diag = Diagnostics("ex");
    let args: Vec<_> = env::args_os().skip(1).collect();
    let parsed = match bu_opt::getopt_native(OPTIONS, &args) {
        Ok(p) => p,
        Err(err) => return diag.usage_os(&err, 1),
    };
    let mut opts = Options {
        ex: true,
        script: !io::stdin().is_terminal(),
        ..Default::default()
    };
    let mut initial = Vec::new();
    for opt in parsed.options {
        match opt.name {
            "help" => return diag.help(HELP, 0),
            "version" => return diag.version(env!("CARGO_PKG_VERSION"), 0),
            "readonly" => opts.readonly = true,
            "silent" => opts.script = true,
            "window" => {
                opts.window = opt
                    .value
                    .and_then(|s| s.to_str()?.parse().ok())
                    .filter(|&n| n > 0);
                if opts.window.is_none() {
                    return diag.error("-w requires a positive window size", 1);
                }
            }
            "" => initial.push(opt.value.unwrap().as_bytes().to_vec()),
            "visual" => return diag.error("-v requires screen mode", 1),
            "recover" => return diag.error("-r requires recovery files", 1),
            "tag" => return diag.error("-t requires tag navigation", 1),
            _ => unreachable!(),
        }
    }
    if !opts.script {
        opts.prompt = Some(b":".to_vec())
    }
    let mut files = parsed.operands.as_slice();
    if let Some(cmd) = files.first().and_then(|s| s.as_bytes().strip_prefix(b"+")) {
        initial.push(cmd.to_vec());
        files = &files[1..]
    }
    if files.len() > 1 {
        return diag.error(
            "Multiple file arguments require the argument list commands",
            1,
        );
    }
    Editor::new(opts)
        .session(files.first().map(|s| s.as_bytes()), &initial, false)
        .into()
}
