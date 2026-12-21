#![forbid(unsafe_code)]
use bu_diag::Diagnostics;
use bu_opt::{Arg, Parsed, Spec};
use std::{
    ffi::{OsStr, OsString},
    io::{self, Write},
    os::unix::ffi::OsStrExt,
    path::Path,
    process::ExitCode,
};
const OPTIONS: &[Spec] = &[
    Spec::new("types", Some('t'), Arg::Required),
    Spec::new("target", Some('T'), Arg::Required),
    Spec::new("output", Some('o'), Arg::Required),
    Spec::new("list", Some('l'), Arg::Flag),
    Spec::new("noheadings", Some('n'), Arg::Flag),
    Spec::new("tab-file", Some('F'), Arg::Required),
    Spec::new("ascii", Some('a'), Arg::Flag),
    Spec::new("raw", Some('r'), Arg::Flag),
    Spec::new("first-only", Some('f'), Arg::Flag),
    Spec::new("source", Some('S'), Arg::Required),
    Spec::new("mountpoint", Some('M'), Arg::Required),
    Spec::new("fstab", Some('s'), Arg::Flag),
    Spec::new("kernel", Some('k'), Arg::Flag),
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
];
const HELP: &str = "Usage: findmnt [OPTIONS] [SOURCE | TARGET]
Display the mount tree or selected records.
  -t, --types LIST    Include types, or exclude with a leading no
  -T, --target PATH   Find the filesystem containing PATH
  -M, --mountpoint DIR  Match a mount point exactly
  -S, --source NAME   Match the mount source
  -F, --tab-file FILE  Read a mount table from FILE
  -s, --fstab         Read the filesystem configuration
  -k, --kernel        Read kernel mount records
  -o, --output LIST   Choose TARGET,SOURCE,FSTYPE,OPTIONS,ID,PARENT,MAJ:MIN,FSROOT,PROPAGATION,VFS-OPTIONS,FS-OPTIONS
  -l, --list          Omit tree branches
  -a, --ascii         Draw branches in ASCII
  -n, --noheadings    Omit the heading row
  -r, --raw           Escape field separators
  -f, --first-only    Stop at the first match
  -h, --help       Show this guide
  -V, --version    Show the version
";

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let diag = Diagnostics("findmnt");
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let args: Vec<_> = argv.skip(1).collect();
    let p = match bu_opt::getopt_native(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => return diag.usage_os(&e, 1),
    };
    for o in &p.options {
        match o.name {
            "help" => return diag.help(HELP, 0),
            "version" => return diag.version(env!("CARGO_PKG_VERSION"), 0),
            _ => {}
        }
    }
    let mut out = io::stdout().lock();
    match run(&p, &mut out).and_then(|code| {
        out.flush()?;
        Ok(code)
    }) {
        Ok(code) => ExitCode::from(code),
        Err(e) => match bu_mount::columns::unknown_column("findmnt", &e) {
            Some(line) => {
                let _ = io::stderr().write_all(&line);
                ExitCode::from(1)
            }
            None => diag.error(e, 1),
        },
    }
}

use bu_mount::{columns, Mount};
use std::collections::HashMap;

fn cell(col: &str, m: &Mount, prefix: &str) -> Vec<u8> {
    let bytes = match col {
        "TARGET" => return [prefix.as_bytes(), m.target.as_bytes()].concat(),
        "SOURCE" if !m.root.is_empty() && m.root != "/" => {
            return [m.source.as_bytes(), b"[", m.root.as_bytes(), b"]"].concat()
        }
        "SOURCE" => m.source.as_bytes(),
        "FSTYPE" => m.kind.as_bytes(),
        "OPTIONS" => m.options.as_bytes(),
        "VFS-OPTIONS" => m.vfs.as_bytes(),
        "FS-OPTIONS" => m.super_options.as_bytes(),
        "FSROOT" => m.root.as_bytes(),
        "PROPAGATION" => m.propagation.as_bytes(),
        "ID" | "PARENT" => {
            return (if col == "ID" { m.id } else { m.parent })
                .map(|v| v.to_string().into_bytes())
                .unwrap_or_default()
        }
        "MAJ:MIN" => {
            return m
                .device
                .map(|(a, b)| format!("{a:>3}:{b:<3}").into_bytes())
                .unwrap_or_default()
        }
        _ => unreachable!(),
    };
    bytes.to_vec()
}
fn run(p: &Parsed<'_>, out: &mut impl Write) -> io::Result<u8> {
    let has = |name: &str| p.options.iter().any(|o| o.name == name);
    let val = |name: &str| {
        p.options
            .iter()
            .rev()
            .find(|o| o.name == name)
            .and_then(|o| o.value)
    };
    if p.operands.len() > 1 {
        return Err(io::Error::other("too many operands"));
    }
    let fstab = has("fstab");
    let table = val("tab-file").or(fstab.then_some(OsStr::new("/etc/fstab")));
    let mounts = if let Some(file) = table {
        match bu_mount::read(file, val("tab-file").is_some() && !fstab) {
            Ok(rows) => rows,
            Err(e) => {
                let reason = bu_diag::file_error(&e);
                io::stderr().write_all(
                    &[
                        b"findmnt: can't read " as &[u8],
                        file.as_bytes(),
                        b": ",
                        reason.as_bytes(),
                        b"\n",
                    ]
                    .concat(),
                )?;
                return Ok(1);
            }
        }
    } else {
        bu_mount::mounts()?
    };
    let default = "TARGET,SOURCE,FSTYPE,OPTIONS";
    let cols = columns::names(
        val("output").unwrap_or(OsStr::new(default)).as_bytes(),
        default,
        "TARGET SOURCE FSTYPE OPTIONS VFS-OPTIONS FS-OPTIONS ID PARENT MAJ:MIN FSROOT PROPAGATION",
    )?;
    let raw = has("raw");
    let target = val("target").map(Path::new);
    let selected = if let Some(path) = target {
        let full = if val("tab-file").is_some() {
            std::path::absolute(path)?
        } else {
            match std::fs::canonicalize(path) {
                Ok(path) => path,
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(1),
                Err(e) => return Err(e),
            }
        };
        let hit = mounts
            .iter()
            .enumerate()
            .filter(|(_, r)| {
                if fstab {
                    full == Path::new(&r.target)
                } else {
                    full.starts_with(&r.target)
                }
            })
            .max_by_key(|(_, r)| r.target.len())
            .map(|(i, _)| i);
        if hit.is_none() {
            return Ok(1);
        }
        hit
    } else {
        None
    };
    let point = val("mountpoint").or_else(|| p.operands.first().copied());
    let full = point.and_then(|s| {
        if val("tab-file").is_some() {
            std::path::absolute(s).ok()
        } else {
            std::fs::canonicalize(s).ok()
        }
    });
    let at = |s: &OsStr, m: &OsStr| {
        Path::new(s) == Path::new(m) || full.as_deref() == Some(Path::new(m))
    };
    let mut rows = Vec::new();
    for (i, m) in mounts.iter().enumerate() {
        if selected.is_some_and(|n| i != n)
            || val("types").is_some_and(|t| !bu_mount::matches(t, &m.kind))
            || val("source").is_some_and(|s| s != m.source)
            || val("mountpoint").is_some_and(|t| !at(t, &m.target))
            || p.operands
                .first()
                .is_some_and(|&s| s != m.source && !at(s, &m.target))
        {
            continue;
        }
        rows.push(m);
        if has("first-only") {
            break;
        }
    }
    if rows.is_empty() {
        // The pinned util-linux table listing succeeds with an empty type filter
        // result. A lookup without a matching mount is a failed search.
        let listing = val("tab-file").is_some()
            && val("types").is_some()
            && p.operands.is_empty()
            && target.is_none()
            && !has("source")
            && !has("mountpoint");
        return Ok(u8::from(!listing));
    }
    let tree = !has("list") && !raw && cols.iter().any(|s| s == "TARGET");
    let ids: HashMap<_, _> = rows
        .iter()
        .enumerate()
        .filter_map(|(i, r)| r.id.map(|id| (id, i)))
        .collect();
    let ancestry: HashMap<_, _> = mounts
        .iter()
        .filter_map(|m| Some((m.id?, m.parent?)))
        .collect();
    let parents: Vec<_> = rows
        .iter()
        .map(|r| {
            let mut id = r.parent.filter(|_| tree)?;
            // Bound the walk on cyclic mountinfo input.
            for _ in 0..mounts.len() {
                if let Some(&index) = ids.get(&id) {
                    return Some(index);
                }
                id = *ancestry.get(&id)?;
            }
            None
        })
        .collect();
    let mut table = columns::Table::default();
    for (i, prefix) in columns::order(&parents, has("ascii"))? {
        table.push(cols.iter().map(|c| cell(c, rows[i], &prefix)).collect())?;
    }
    table.print(out, &cols, !has("noheadings"), raw)?;
    Ok(0)
}

#[test]
fn unknown_root_stays_empty_and_leaves_the_source_bare() {
    let mut rows = bu_mount::parse(b"1 0 0:1 /sub /mnt rw - apfs /dev/disk3s1 rw\n", true).unwrap();
    let mut m = rows.remove(0);
    assert_eq!(cell("SOURCE", &m, ""), b"/dev/disk3s1[/sub]");
    m.root = std::ffi::OsString::new();
    assert_eq!(cell("SOURCE", &m, ""), b"/dev/disk3s1");
    assert_eq!(cell("FSROOT", &m, ""), b"");
}
