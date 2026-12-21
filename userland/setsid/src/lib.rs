//! setsid(1), setsid(2), TIOCSCTTY(2const).
#![forbid(unsafe_code)]
use bu_run::*;
use std::process::ExitCode;
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    bu_sys::restore_sigpipe();
    let args: Vec<_> = argv.skip(1).collect();
    const HELP:&str="[-cfw] COMMAND [ARG]...\nStart a session. -c claims stdin as controlling terminal, -f always forks, -w waits for the command.";
    let p = options(
        "setsid",
        env!("CARGO_PKG_VERSION"),
        &args,
        [
            Spec::new("ctty", Some('c'), Flag),
            Spec::new("fork", Some('f'), Flag),
            Spec::new("wait", Some('w'), Flag),
        ],
        HELP,
    );
    let has = |s| p.options.iter().any(|o| o.name == s);
    if p.operands.is_empty() {
        usage("setsid", "no command specified")
    }
    let mut cmd = command("setsid", &p.operands);

    if has("fork")
        || bu_sys::launch::group_leader().unwrap_or_else(|e| fail("setsid", file_error(&e), 1))
    {
        bu_sys::preserve_sigpipe(&mut cmd);
        bu_sys::launch::new_session(&mut cmd, has("ctty"));
        if has("wait") {
            return ExitCode::from(status(
                cmd.status()
                    .unwrap_or_else(|e| launch_error("setsid", &cmd, e)),
            ) as u8);
        }
        // setsid(1) without -w returns once the new session has exec'd.
        cmd.spawn()
            .map(drop)
            .unwrap_or_else(|e| launch_error("setsid", &cmd, e));
        ExitCode::SUCCESS
    } else {
        bu_sys::launch::session(has("ctty")).unwrap_or_else(|e| fail("setsid", file_error(&e), 1));
        exec("setsid", cmd)
    }
}
