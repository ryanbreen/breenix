#![forbid(unsafe_code)]
use bu_diag::Diagnostics;
use bu_opt::{Arg, Parsed, Spec};
use std::{
    ffi::OsString,
    io::{self, Write},
    process::ExitCode,
};
const OPTIONS: &[Spec] = &[
    Spec::new("all", Some('A'), Arg::Flag),
    Spec::new("yes", Some('y'), Arg::Flag),
    Spec::new("no", Some('n'), Arg::Flag),
    Spec::new("types", Some('t'), Arg::Required),
    Spec::new("dry-run", Some('N'), Arg::Flag),
    Spec::new("no-title", Some('T'), Arg::Flag),
    Spec::new("skip-root", Some('R'), Arg::Flag),
    Spec::new("serialize", Some('s'), Arg::Flag),
    Spec::new("verbose", Some('V'), Arg::Flag),
    Spec::new("force", Some('f'), Arg::Flag),
    Spec::new("auto", Some('a'), Arg::Flag),
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];
const HELP:&str="Usage: fsck [-A] [-ny] [-t TYPES] [-NTVRs] [IMAGE...]\n  -A        Walk the filesystem table in pass order\n  -t TYPES  Select comma-separated types, or prefix with no to exclude\n  -n, -y    Decline repairs or accept automatic repairs\n  -f, -a    Force inspection or use automatic repair\n  -N, -V    Preview the invocation or show it while running\n  -T, -R    Omit the heading or skip the root entry with -A\n  -s        Check one image at a time\n  -h, --help     Show this guide\n      --version  Show the version\n";
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let diag = Diagnostics("fsck");
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let args: Vec<_> = argv.skip(1).collect();
    let parsed = match bu_opt::getopt_native(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => return diag.usage_os(&e, 1),
    };
    for opt in &parsed.options {
        match opt.name {
            "help" => return diag.help(HELP, 0),
            "version" => return diag.version(env!("CARGO_PKG_VERSION"), 0),
            _ => {}
        }
    }
    let mut out = io::stdout().lock();
    match run(&parsed, &mut out).and_then(|code| {
        out.flush()?;
        Ok(code)
    }) {
        Ok(code) => ExitCode::from(code),
        Err(e) => diag.error(e, 1),
    }
}

use std::{ffi::OsStr, os::unix::ffi::OsStrExt, path::Path, process::Command};
fn run(p: &Parsed<'_>, out: &mut impl Write) -> io::Result<u8> {
    let has = |n| p.options.iter().any(|o| o.name == n);
    if has("no") && (has("yes") || has("auto")) {
        return Ok(16);
    }
    let types = p
        .options
        .iter()
        .rev()
        .find(|o| o.name == "types")
        .and_then(|o| o.value);
    let all = has("all") || p.operands.is_empty();
    if all && !p.operands.is_empty() {
        return Ok(16);
    }
    if !has("no-title") {
        writeln!(out, "fsck from Wonderland {}", env!("CARGO_PKG_VERSION"))?
    }
    let mut jobs = Vec::new();
    if all {
        let table = std::env::var_os("FSTAB_FILE").unwrap_or_else(|| "/etc/fstab".into());
        let mut rows = bu_mount::read(&table, false)?;
        rows.sort_by_key(|r| (r.target != "/", r.pass));
        for row in rows {
            if row.pass == 0
                || row.target == "/" && has("skip-root")
                || row.kind == "swap"
                || row.kind == "ignore"
                || types.is_some_and(|t| !bu_mount::matches(t, &row.kind))
            {
                continue;
            }
            jobs.push((row.source, row.target, row.kind));
        }
    } else {
        for path in &p.operands {
            let hint = types
                .filter(|s| {
                    !s.as_bytes().contains(&b',')
                        && !s.as_bytes().starts_with(b"no")
                        && !s.as_bytes().starts_with(b"!")
                })
                .unwrap_or(OsStr::new("auto"));
            jobs.push((path.to_os_string(), path.to_os_string(), hint.to_owned()))
        }
    }
    let flags: Vec<_> = p
        .options
        .iter()
        .filter_map(|o| match o.name {
            "no" => Some("-n"),
            "yes" => Some("-y"),
            "force" => Some("-f"),
            "auto" => Some("-a"),
            _ => None,
        })
        .collect();
    let mut status = 0;
    for (i, (path, mount, mut kind)) in jobs.into_iter().enumerate() {
        let mut file = match bu_probe::image(Path::new(&path), false) {
            Ok(f) => f,
            Err(e) => {
                io::stderr().write_all(
                    &[
                        b"fsck: " as &[u8],
                        path.as_bytes(),
                        b": ",
                        e.to_string().as_bytes(),
                        b"\n",
                    ]
                    .concat(),
                )?;
                status |= 8;
                continue;
            }
        };
        if kind == "auto" {
            let sig = bu_probe::probe(&mut file)?;
            let Some(fs) = sig.iter().find(|s| !s.partition) else {
                status |= 8;
                continue;
            };
            kind = fs.kind.into();
        }
        if !matches!(
            kind.as_bytes(),
            b"minix" | b"ext2" | b"ext3" | b"ext4" | b"vfat" | b"fat"
        ) {
            status |= 8;
            continue;
        }
        let mut tool = OsString::from("fsck.");
        tool.push(&kind);
        if has("dry-run") || has("verbose") {
            out.write_all(b"[/usr/sbin/")?;
            out.write_all(tool.as_bytes())?;
            write!(out, " ({}) -- ", i + 1)?;
            out.write_all(mount.as_bytes())?;
            out.write_all(b"] ")?;
            out.write_all(tool.as_bytes())?;
            for flag in &flags {
                write!(out, " {flag}")?
            }
            out.write_all(b" ")?;
            out.write_all(path.as_bytes())?;
            writeln!(out, " ")?;
            out.flush()?;
            if has("dry-run") {
                continue;
            }
        }
        if kind == "minix" {
            let mut args = vec![tool];
            if has("yes") || has("auto") {
                args.push("-a".into())
            }
            if has("force") {
                args.push("-f".into())
            }
            args.push("--".into());
            args.push(path);
            status |= fsck_minix::execute(args.into_iter());
        } else {
            status |= Command::new(tool)
                .args(&flags)
                .arg("--")
                .arg(path)
                .status()
                .ok()
                .and_then(|s| s.code())
                .unwrap_or(8) as u8;
        }
    }
    Ok(status)
}
