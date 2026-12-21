//! ipcrm(1)
#![forbid(unsafe_code)]
use bu_sys::sysinfo::{ipc_ctl, ipc_entries, Ipc, Query};
fn kind(tag: &str) -> Ipc {
    match tag {
        "msg" => Ipc::Queue,
        "shm" => Ipc::Memory,
        "sem" => Ipc::Semaphore,
        _ => unreachable!(),
    }
}
use bu_opt::{Arg::*, Spec};
use std::{ffi::OsString, io::Write};
pub fn main(argv: impl Iterator<Item = OsString>) -> std::process::ExitCode {
    bu_sys::restore_sigpipe();
    let mut out = bu_diag::Reports::default();
    let status = if let Err(e) = run(argv, &mut out) {
        let _ = std::io::stderr()
            .lock()
            .write_all(&[b"ipcrm: " as &[u8], e.as_encoded_bytes(), b"\n"].concat());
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
            Spec::new("shmem-id", Some('m'), Required),
            Spec::new("queue-id", Some('q'), Required),
            Spec::new("semaphore-id", Some('s'), Required),
            Spec::new("shmem-key", Some('M'), Required),
            Spec::new("queue-key", Some('Q'), Required),
            Spec::new("semaphore-key", Some('S'), Required),
            Spec::new("all", Some('a'), Optional),
            Spec::new("verbose", Some('v'), Flag),
            Spec::new("help", Some('h'), Flag),
            Spec::new("version", Some('V'), Flag),
        ],
        &args,
        false,
        |_| false,
    )?;
    for opt in &parsed.options {
        match opt.name {
            "help" => {
                out.line(format_args!("Usage: ipcrm [-v] [-m ID] [-q ID] [-s ID] [-M KEY] [-Q KEY] [-S KEY] [-a[=shm|msg|sem]]\nRemove System V shared memory, queues or semaphore sets."));
                return Ok(());
            }
            "version" => {
                out.line(format_args!(
                    "{}",
                    bu_diag::version_line("ipcrm", env!("CARGO_PKG_VERSION"))
                ));
                return Ok(());
            }
            _ => {}
        }
    }
    let verbose = parsed.options.iter().any(|o| o.name == "verbose");
    if args.is_empty() {
        return Err("bad usage\nTry 'ipcrm --help' for more information.".into());
    }
    let mut failed = false;
    if !parsed.operands.is_empty() {
        let tag = parsed.operands[0].to_str().ok_or("invalid resource")?;
        if !matches!(tag, "msg" | "shm" | "sem")
            || parsed.operands.len() < 2
            || !parsed.options.is_empty()
        {
            return Err("invalid arguments".into());
        }
        for arg in &parsed.operands[1..] {
            failed |= !remove(out, verbose, tag, parse(arg, false)?);
        }
    }
    for o in parsed.options {
        match o.name {
            "verbose" => (),
            "all" => {
                let tags = if let Some(v) = o.value {
                    match v.to_str() {
                        Some(t @ ("msg" | "shm" | "sem")) => vec![t],
                        _ => return Err("invalid resource for --all".into()),
                    }
                } else {
                    vec!["shm", "msg", "sem"]
                };
                for t in tags {
                    for (id, _) in ipc_entries(kind(t)).map_err(|e| e.to_string())? {
                        failed |= !remove(out, verbose, t, id);
                    }
                }
            }
            s => {
                let tag = match s.split_once('-').unwrap().0 {
                    "queue" => "msg",
                    "shmem" => "shm",
                    _ => "sem",
                };
                let key = s.ends_with("-key");
                let n = parse(o.value.unwrap(), key)?;
                let id = if key {
                    if n == 0 {
                        return Err("illegal key (0)".into());
                    }
                    let Some((id, _)) = ipc_entries(kind(tag))
                        .map_err(|e| e.to_string())?
                        .into_iter()
                        .find(|(_, r)| r[0] as i32 == n)
                    else {
                        eprintln!("ipcrm: invalid key ({n})");
                        failed = true;
                        continue;
                    };
                    id
                } else {
                    n
                };
                failed |= !remove(out, verbose, tag, id);
            }
        }
    }
    if failed {
        std::process::exit(1)
    }
    Ok(())
}
fn remove(out: &mut bu_diag::Reports, verbose: bool, tag: &str, id: i32) -> bool {
    if verbose {
        out.line(format_args!("removing {tag} id `{id}'"))
    }
    if let Err(e) = ipc_ctl(kind(tag), id, Query::Remove) {
        if bu_sys::sysinfo::ipc_missing(&e) {
            eprintln!("ipcrm: invalid id ({id})")
        } else {
            eprintln!("ipcrm: {id}: {e}")
        }
        false
    } else {
        true
    }
}
fn parse(arg: &std::ffi::OsStr, key: bool) -> Result<i32, OsString> {
    let n = arg.to_str().and_then(|s| {
        if key {
            if let Some(h) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
                return u32::from_str_radix(h, 16).ok().map(|v| v as i32);
            }
            if s.starts_with('0') {
                return u32::from_str_radix(s, 8).ok().map(|v| v as i32);
            }
        }
        s.parse().ok()
    });
    n.ok_or_else(|| {
        let mut m = OsString::from("failed to parse argument: '");
        m.push(arg);
        m.push("'");
        m
    })
}
