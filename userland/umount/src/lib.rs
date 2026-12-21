#![forbid(unsafe_code)]
use bu_diag::Diagnostics;
use bu_opt::{Arg, Parsed, Spec};
use std::{
    ffi::OsString,
    io::{self, Write},
    process::ExitCode,
};
const OPTIONS: &[Spec] = &[
    Spec::new("all", Some('a'), Arg::Flag),
    Spec::new("lazy", Some('l'), Arg::Flag),
    Spec::new("force", Some('f'), Arg::Flag),
    Spec::new("recursive", Some('R'), Arg::Flag),
    Spec::new("types", Some('t'), Arg::Required),
    Spec::new("quiet", Some('q'), Arg::Flag),
    Spec::new("verbose", Some('v'), Arg::Flag),
    Spec::new("no-canonicalize", Some('c'), Arg::Flag),
    Spec::new("fake", None, Arg::Flag),
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
];
const HELP:&str="Usage: umount [-flRqv] TARGET... | -a [-t TYPES]\n  -l, --lazy        Detach now and release held resources later\n  -f, --force       Ask the kernel to force removal\n  -R, --recursive   Remove children before their parent\n  -a, --all         Process the mount table in reverse\n  -t, --types LIST  Filter by comma-separated types, with no for exclusions\n  -q, --quiet       Omit missing mount diagnostics\n  -v, --verbose     Report successful detachments\n  -c, --no-canonicalize  Use literal target paths\n  --fake            Resolve targets without detaching\n  -h, --help     Show this guide\n  -V, --version  Show the version\n";
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let diag = Diagnostics("umount");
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

use std::{ffi::OsStr, os::unix::ffi::OsStrExt, path::Path};
fn run(p: &Parsed<'_>, out: &mut impl Write) -> io::Result<u8> {
    dispatch(p, out, &bu_mount::mounts()?, bu_sys::unmount)
}

fn dispatch(
    p: &Parsed<'_>,
    out: &mut impl Write,
    rows: &[bu_mount::Mount],
    mut unmount: impl FnMut(&OsStr, u32) -> io::Result<()>,
) -> io::Result<u8> {
    let has = |n| p.options.iter().any(|o| o.name == n);
    let flags = u32::from(has("force")) | (u32::from(has("lazy")) * 2);
    let types = p
        .options
        .iter()
        .rev()
        .find(|o| o.name == "types")
        .and_then(|o| o.value);
    let all = has("all");
    let recursive = has("recursive");
    if all != p.operands.is_empty() || all && recursive {
        return Err(io::Error::other("specify targets or --all"));
    }
    let mut ok = false;
    let mut failed = false;
    let mut done = vec![false; rows.len()];
    let mut detach = |i: usize| -> io::Result<bool> {
        let row = &rows[i];
        if done[i] {
            return Ok(true);
        }
        if let Some(t) = types {
            if !bu_mount::matches(t, &row.kind) {
                return Ok(true);
            }
        } else if all
            && matches!(
                row.kind.as_bytes(),
                b"proc" | b"procfs" | b"devfs" | b"devpts" | b"sysfs" | b"rpc_pipefs" | b"nfsd"
            )
        {
            return Ok(true);
        }
        if !has("fake") {
            if let Err(e) = unmount(&row.target, flags) {
                io::stderr().write_all(
                    &[
                        b"umount: " as &[u8],
                        row.target.as_bytes(),
                        b": ",
                        bu_diag::file_error(&e).as_bytes(),
                        b".\n",
                    ]
                    .concat(),
                )?;
                return Ok(false);
            }
        }
        done[i] = true;
        ok = true;
        if has("verbose") {
            out.write_all(b"umount: ")?;
            out.write_all(row.target.as_bytes())?;
            writeln!(out, " unmounted")?
        }
        Ok(true)
    };
    if all {
        for i in (0..rows.len()).rev() {
            failed |= !detach(i)?
        }
    }
    for &arg in &p.operands {
        let (full, unresolved) = if has("no-canonicalize") {
            (None, None)
        } else {
            match std::fs::canonicalize(arg) {
                Ok(full) => (Some(full), None),
                Err(e) => (None, Some(e)),
            }
        };
        let target = full.as_deref().map(Path::as_os_str).unwrap_or(arg);
        let Some(i) = rows
            .iter()
            .rposition(|m| m.target == target || !recursive && m.source == arg)
        else {
            // A network source such as //server/share names no local file,
            // so an unresolved operand is an error only when no table row
            // carries it. The reference then stops with status 1, even under
            // --quiet.
            if let Some(e) = unresolved {
                io::stderr().write_all(
                    &[
                        b"umount: " as &[u8],
                        arg.as_bytes(),
                        b": ",
                        bu_diag::file_error(&e).as_bytes(),
                        b"\n",
                    ]
                    .concat(),
                )?;
                return Ok(1);
            }
            if !has("quiet") {
                missing(arg)?
            }
            failed = true;
            continue;
        };
        let order = if recursive {
            bu_mount::descendants(rows, i)
        } else {
            vec![i]
        };
        for index in order {
            if !detach(index)? {
                failed = true;
                break;
            }
        }
    }
    Ok(if !failed {
        0
    } else if ok {
        64
    } else {
        32
    })
}
fn missing(path: &OsStr) -> io::Result<()> {
    io::stderr().write_all(&[b"umount: " as &[u8], path.as_bytes(), b": not mounted.\n"].concat())
}

#[test]
fn bulk_and_recursive_only_detach_selected_mounts() {
    let rows = bu_mount::parse(
        b"1 0 0:1 / /a rw - ufs x rw\n2 1 0:2 / /a/b rw - ufs y rw\n3 0 0:3 / /ab rw - proc z rw\n",
        true,
    )
    .unwrap();
    for (args, flags) in [(["-alf", "-t", "ufs"], 3), (["-Rc", "-l", "/a"], 2)] {
        let args = args.map(OsString::from);
        let p = bu_opt::getopt_native(OPTIONS, &args).unwrap();
        let mut calls = Vec::new();
        assert_eq!(
            dispatch(&p, &mut io::sink(), &rows, |target, mask| {
                calls.push((target.to_owned(), mask));
                Ok(())
            })
            .unwrap(),
            0
        );
        assert_eq!(
            calls,
            [
                (OsString::from("/a/b"), flags),
                (OsString::from("/a"), flags)
            ]
        );
    }
}

#[test]
fn network_source_detaches_although_it_names_no_file() {
    let rows =
        bu_mount::parse(b"1 0 0:1 / /mnt/share rw - smbfs //server/share rw\n", true).unwrap();
    let args = [OsString::from("//server/share")];
    let p = bu_opt::getopt_native(OPTIONS, &args).unwrap();
    let mut calls = Vec::new();
    let status = dispatch(&p, &mut io::sink(), &rows, |target, mask| {
        calls.push((target.to_owned(), mask));
        Ok(())
    })
    .unwrap();
    assert_eq!(
        (status, calls),
        (0, vec![(OsString::from("/mnt/share"), 0)])
    );
}
