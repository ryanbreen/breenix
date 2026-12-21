//! Shared command-prefix handling. Stop parsing at the first operand.
#![forbid(unsafe_code)]
pub use bu_diag::file_error;
pub use bu_opt::{Arg::*, Parsed, Spec};
use std::{
    ffi::{OsStr, OsString},
    io::{self, Write},
    os::unix::process::{CommandExt, ExitStatusExt},
    process::{exit, Command, ExitStatus},
};
pub fn fail(name: &str, message: impl AsRef<OsStr>, code: u8) -> ! {
    let _ = io::stderr().lock().write_all(
        &[
            name.as_bytes(),
            b": ",
            message.as_ref().as_encoded_bytes(),
            b"\n",
        ]
        .concat(),
    );
    exit(code.into())
}
pub fn usage(name: &str, reason: impl Into<OsString>) -> ! {
    let mut msg = reason.into();
    msg.push(format!("\nTry '{name} --help' for more information."));
    fail(
        name,
        msg,
        match name {
            "flock" => 64,
            "setsid" => 1,
            _ => 125,
        },
    )
}
pub fn options<'a, const N: usize>(
    name: &str,
    version: &str,
    args: &'a [OsString],
    specs: [Spec; N],
    help: &str,
) -> Parsed<'a> {
    let util = matches!(name, "setsid" | "flock");
    let mut table = vec![
        Spec::new("help", util.then_some('h'), Flag),
        Spec::new("version", util.then_some('V'), Flag),
    ];
    table.extend(specs);
    let parsed =
        bu_opt::parse_native(&table, args, true, |_| false).unwrap_or_else(|e| usage(name, e));
    for o in &parsed.options {
        let result = match o.name {
            "help" => bu_diag::stdout(|out| writeln!(out, "Usage: {name} {help}")),
            "version" => {
                bu_diag::stdout(|out| writeln!(out, "{}", bu_diag::version_line(name, version)))
            }
            _ => continue,
        };
        result.unwrap_or_else(|e| fail(name, e.to_string(), 1));
        exit(0)
    }
    parsed
}
pub fn command(name: &str, words: &[&OsStr]) -> Command {
    let Some((prog, args)) = words.split_first() else {
        usage(name, "missing operand")
    };
    let mut cmd = Command::new(prog);
    cmd.args(args);
    cmd
}
// flock uses sysexits (EX_UNAVAILABLE) for an unsuccessful exec.
pub fn launch_error(name: &str, cmd: &Command, error: io::Error) -> ! {
    let mut msg = OsString::from("failed to run command ‘");
    msg.push(cmd.get_program());
    msg.push(format!("’: {}", file_error(&error)));
    fail(
        name,
        msg,
        if name == "flock" {
            69
        } else if error.kind() == io::ErrorKind::NotFound {
            127
        } else {
            126
        },
    )
}
pub fn exec(name: &str, mut cmd: Command) -> ! {
    let e = bu_sys::preserve_sigpipe(&mut cmd).exec();
    launch_error(name, &cmd, e)
}
pub fn status(s: ExitStatus) -> i32 {
    s.code()
        .unwrap_or_else(|| 128 + s.signal().unwrap_or_default())
}
pub fn seconds(arg: &OsStr) -> Option<std::time::Duration> {
    let n = arg.to_str()?.parse::<f64>().ok()?;
    std::time::Duration::try_from_secs_f64(n).ok()
}
