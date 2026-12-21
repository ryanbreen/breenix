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
    Spec::new("preen", Some('p'), Arg::Flag),
    Spec::new("auto", Some('a'), Arg::Flag),
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];
const HELP:&str="Usage: fsck [-A] [-ny] [-t TYPES] [-NTVRsp] [IMAGE...] [-- HELPER_OPTIONS]\n  -A        Walk the filesystem table in pass order\n  -t TYPES  Select comma-separated types, or prefix with no to exclude\n  -n, -y    Decline repairs or accept automatic repairs\n  -p        Preen automatically\n  -f, -a    Force inspection or use automatic repair\n  -N, -V    Preview the invocation or show it while running\n  -T, -R    Omit the heading or skip the root entry with -A\n  -s        Check one image at a time\n  -h, --help     Show this guide\n      --version  Show the version\n";
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let diag = Diagnostics("fsck");
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let args: Vec<_> = argv.skip(1).collect();
    let split = args.iter().position(|a| a == "--").unwrap_or(args.len());
    let extra = args.get(split + 1..).unwrap_or_default();
    let parsed = match bu_opt::getopt_native(OPTIONS, &args[..split]) {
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
    match run(&parsed, extra, &mut out).and_then(|code| {
        out.flush()?;
        Ok(code)
    }) {
        Ok(code) => ExitCode::from(code),
        Err(e) => diag.error(e, 1),
    }
}

use std::{ffi::OsStr, os::unix::ffi::OsStrExt, path::Path, process::Command};
/// The filesystem types with a checker in Wonderland.
fn checked(kind: &[u8]) -> bool {
    matches!(
        kind,
        b"minix" | b"ext2" | b"ext3" | b"ext4" | b"vfat" | b"fat"
    )
}
fn run(p: &Parsed<'_>, extra: &[OsString], out: &mut impl Write) -> io::Result<u8> {
    let has = |n| p.options.iter().any(|o| o.name == n);
    if has("no") && (has("yes") || has("auto") || has("preen")) {
        return Ok(16);
    }
    // Do not let a helper interpret a second, unchecked operand as the image.
    let mut tail = extra;
    while let [flag, rest @ ..] = tail {
        tail = match (flag.as_bytes(), rest) {
            (b"-b" | b"-B", [n, more @ ..])
                if !n.is_empty() && n.as_bytes().iter().all(u8::is_ascii_digit) =>
            {
                more
            }
            (b"-f" | b"-v" | b"-c", _) => rest,
            _ => return Ok(16),
        };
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
    let table = std::env::var_os("FSTAB_FILE").unwrap_or_else(|| "/etc/fstab".into());
    // A missing table lists nothing, as for the reference (case no-table).
    let rows = match bu_mount::read(&table, false) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        rows => rows,
    };
    if all {
        let mut rows = rows?;
        rows.sort_by_key(|r| (r.target != "/", r.pass));
        for row in rows {
            if row.pass == 0
                || row.target == "/" && has("skip-root")
                || row.kind == "swap"
                || row.kind == "ignore"
                || types.is_some_and(|t| !bu_mount::matches(t, &row.kind))
                // The walk passes over a type with no checker here (case
                // unknown-type).
                || !checked(row.kind.as_bytes())
            {
                continue;
            }
            if row
                .options
                .as_bytes()
                .split(|&b| b == b',')
                .any(|s| s == b"nofail")
                && matches!(std::fs::metadata(&row.source), Err(e) if e.kind() == io::ErrorKind::NotFound)
            {
                continue;
            }
            jobs.push((row.source, row.target, row.kind));
        }
    } else {
        // An operand the table lists takes its type and mount point from
        // there (case bad-magic). An unreadable table lists nothing here.
        let rows = rows.unwrap_or_default();
        for path in &p.operands {
            let listed = rows
                .iter()
                .find(|r| r.source.as_os_str() == *path || r.target.as_os_str() == *path);
            let hint = types
                .filter(|s| {
                    !s.as_bytes().contains(&b',')
                        && !s.as_bytes().starts_with(b"no")
                        && !s.as_bytes().starts_with(b"!")
                })
                .or(listed.map(|r| r.kind.as_os_str()))
                .unwrap_or(OsStr::new("auto"));
            let mount = listed.map_or(*path, |r| r.target.as_os_str());
            jobs.push((path.to_os_string(), mount.to_os_string(), hint.to_owned()))
        }
    }
    let flags: Vec<_> = p
        .options
        .iter()
        .filter_map(|o| match o.name {
            "no" => Some("-n"),
            "yes" => Some("-y"),
            "force" => Some("-f"),
            "preen" => Some("-p"),
            "auto" => Some("-a"),
            _ => None,
        })
        .collect();
    let mut status = 0;
    for (i, (path, mount, mut kind)) in jobs.into_iter().enumerate() {
        // Only an image of unknown type is opened here, to probe it. With a
        // known type the checker opens the image and reports a failure
        // itself (cases missing and missing-bytes).
        if kind == "auto" {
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
            let sig = bu_probe::probe(&mut file)?;
            let Some(fs) = sig.iter().find(|s| !s.partition) else {
                status |= 8;
                continue;
            };
            kind = fs.kind.into();
        }
        if !checked(kind.as_bytes()) {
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
            for flag in extra {
                out.write_all(b" ")?;
                out.write_all(flag.as_bytes())?;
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
            if has("yes") || has("auto") || has("preen") {
                args.push("-a".into())
            }
            if has("force") {
                args.push("-f".into())
            }
            args.extend_from_slice(extra);
            args.push("--".into());
            args.push(path);
            status |= fsck_minix::execute(args.into_iter());
        } else {
            status |= Command::new(tool)
                .args(&flags)
                .args(extra)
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
