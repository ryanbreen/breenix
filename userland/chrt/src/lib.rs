//! chrt(1)
#![forbid(unsafe_code)]
use bu_sched::{execute, number, threads};
use bu_sys::klog::*;
// sched_setscheduler(2), libc crate SCHED_* and SCHED_RESET_ON_FORK.
const POLICIES: [(&str, u32, &str); 5] = [
    ("other", 0, "OTHER"),
    ("fifo", 1, "FIFO"),
    ("rr", 2, "RR"),
    ("batch", 3, "BATCH"),
    ("idle", 5, "IDLE"),
];
const RESET: u32 = 0x40000000;
use bu_opt::{Arg::*, Spec};
use std::{ffi::OsString, io::Write};
pub fn main(argv: impl Iterator<Item = OsString>) -> std::process::ExitCode {
    bu_sys::restore_sigpipe();
    let mut out = bu_diag::Reports::default();
    let status = if let Err(e) = run(argv, &mut out) {
        let _ = std::io::stderr()
            .lock()
            .write_all(&[b"chrt: " as &[u8], e.as_encoded_bytes(), b"\n"].concat());
        std::process::ExitCode::FAILURE
    } else {
        std::process::ExitCode::SUCCESS
    };
    out.finish(&bu_diag::Diagnostics(env!("CARGO_PKG_NAME")), status)
}
fn run(argv: impl Iterator<Item = OsString>, out: &mut bu_diag::Reports) -> Result<(), OsString> {
    let args: Vec<_> = argv.skip(1).collect();
    let parsed = bu_opt::parse_native(
        &[
            Spec::new("fifo", Some('f'), Flag),
            Spec::new("rr", Some('r'), Flag),
            Spec::new("other", Some('o'), Flag),
            Spec::new("batch", Some('b'), Flag),
            Spec::new("idle", Some('i'), Flag),
            Spec::new("reset-on-fork", Some('R'), Flag),
            Spec::new("all-tasks", Some('a'), Flag),
            Spec::new("max", Some('m'), Flag),
            Spec::new("pid", Some('p'), Flag),
            Spec::new("verbose", Some('v'), Flag),
            Spec::new("deadline", Some('d'), Flag),
            Spec::new("ext", Some('e'), Flag),
            Spec::new("sched-runtime", Some('T'), Required),
            Spec::new("sched-deadline", Some('D'), Required),
            Spec::new("sched-period", Some('P'), Required),
            Spec::new("clamp-min", Some('U'), Required),
            Spec::new("clamp-max", Some('X'), Required),
            Spec::new("reclaim-grub", Some('G'), Flag),
            Spec::new("deadline-overrun", Some('O'), Flag),
            Spec::new("help", Some('h'), Flag),
            Spec::new("version", Some('V'), Flag),
        ],
        &args,
        true,
        |_| false,
    )?;
    for opt in &parsed.options {
        match opt.name {
            "help" => {
                out.line(format_args!("Usage: chrt [-frobi] [-Rav] PRIORITY COMMAND [ARG...]\n       chrt -p [PRIORITY] PID\nSelect FIFO, round robin, normal, batch or idle. Use -m for priority ranges."));
                return Ok(());
            }
            "version" => {
                out.line(format_args!(
                    "{}",
                    bu_diag::version_line("chrt", env!("CARGO_PKG_VERSION"))
                ));
                return Ok(());
            }
            _ => {}
        }
    }
    let has = |s| parsed.options.iter().any(|o| o.name == s);
    let mut policy = None;
    for opt in &parsed.options {
        if let Some((_, p, _)) = POLICIES.iter().find(|v| v.0 == opt.name) {
            if policy.replace(*p).is_some() {
                return Err("conflicting policies".into());
            }
        } else {
            match opt.name {
                "deadline" => return Err("-d requires sched_setattr".into()),
                "ext" => return Err("-e requires sched_setattr".into()),
                "max" | "verbose" | "all-tasks" | "pid" | "reset-on-fork" => (),
                s => return Err(format!("--{s} requires sched_setattr").into()),
            }
        }
    }
    if has("max") {
        for (_, p, name) in POLICIES {
            let (lo, hi) = sched_priority_range(p).map_err(|e| e.to_string())?;
            out.line(format_args!("SCHED_{name} min/max priority : {lo}/{hi}"))
        }
        return Ok(());
    }
    let args = parsed.operands;
    let pid_mode = has("pid");
    let all = has("all-tasks");
    let verbose = has("verbose");
    if args.is_empty() || pid_mode && args.len() > 2 {
        return Err("invalid arguments".into());
    }
    let pid = if pid_mode {
        number(args[args.len() - 1])?
    } else {
        0
    };
    let query = pid_mode && args.len() == 1;
    let p = policy.unwrap_or(2);
    let implicit = !pid_mode
        && matches!(p, 0 | 3 | 5)
        && args[0]
            .to_str()
            .and_then(|v| v.parse::<i32>().ok())
            .is_none();
    let priority = if query || implicit {
        0
    } else {
        number(args[0])?
    };
    if !pid_mode && !implicit && args.len() < 2 {
        return Err("missing command".into());
    }
    for tid in threads(pid, all)? {
        let id = if all { tid } else { pid };
        if query || verbose {
            report(out, id, tid, "current")?
        }
        if !query {
            sched_setscheduler(
                tid,
                p | if has("reset-on-fork") { RESET } else { 0 },
                priority,
            )
            .map_err(|e| {
                format!(
                    "failed to set pid {id}'s policy: {}",
                    bu_diag::file_error(&e)
                )
            })?;
            if verbose {
                report(out, id, tid, "new")?
            }
        }
    }
    if pid_mode {
        Ok(())
    } else {
        execute(env!("CARGO_PKG_NAME"), &args[usize::from(!implicit)..])
    }
}
fn report(out: &mut bu_diag::Reports, id: u32, tid: u32, when: &str) -> Result<(), OsString> {
    let p = sched_getscheduler(tid).map_err(|e| e.to_string())?;
    let priority = sched_getparam(tid).map_err(|e| e.to_string())?;
    let name = POLICIES
        .iter()
        .find(|v| v.1 == p & !RESET)
        .ok_or("unknown scheduling policy")?
        .2;
    let reset = if p & RESET == 0 {
        ""
    } else {
        "|SCHED_RESET_ON_FORK"
    };
    out.line(format_args!("pid {id}'s {when} scheduling policy: SCHED_{name}{reset}\npid {id}'s {when} scheduling priority: {priority}"));
    Ok(())
}
