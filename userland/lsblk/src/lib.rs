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
    Spec::new("fs", Some('f'), Arg::Flag),
    Spec::new("output", Some('o'), Arg::Required),
    Spec::new("paths", Some('p'), Arg::Flag),
    Spec::new("noheadings", Some('n'), Arg::Flag),
    Spec::new("list", Some('l'), Arg::Flag),
    Spec::new("bytes", Some('b'), Arg::Flag),
    Spec::new("raw", Some('r'), Arg::Flag),
    Spec::new("nodeps", Some('d'), Arg::Flag),
    Spec::new("ascii", Some('i'), Arg::Flag),
    Spec::new("sysroot", None, Arg::Required),
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
];
const HELP: &str = "Usage: lsblk [OPTIONS] [DEVICE ...]
List disks and partitions.
  -f, --fs          Show filesystem identity, usage, and mount points
  -o, --output LIST  Select NAME,MAJ:MIN,RM,SIZE,RO,TYPE,MOUNTPOINT,MOUNTPOINTS,FSTYPE,FSVER,LABEL,UUID,FSAVAIL,FSUSE%,PATH,KNAME,PKNAME
  -p, --paths       Prefix names with /dev/
  -n, --noheadings  Hide the column labels
  -l, --list        Print a flat list
  -b, --bytes       Show sizes in bytes
  -r, --raw         Escape separators and omit alignment
  -d, --nodeps      Omit dependent devices
  -i, --ascii       Use ASCII tree branches
  --sysroot DIR     Read an alternate system tree
  -h, --help       Show this guide
  -V, --version    Show the version
";

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let diag = Diagnostics("lsblk");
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
        Err(e) => match bu_mount::columns::unknown_column("lsblk", &e) {
            Some(line) => {
                let _ = io::stderr().write_all(&line);
                ExitCode::from(1)
            }
            None => diag.error(e, 1),
        },
    }
}

use bu_mount::columns;
use bu_probe::devices::{self, Device};
use std::{fs::File, path::PathBuf};

fn size(n: u64, bytes: bool) -> Vec<u8> {
    if bytes {
        return n.to_string().into_bytes();
    }
    let mut val = n as f64;
    let mut unit = 0;
    while val >= 1024.0 {
        val /= 1024.;
        unit += 1;
    }
    format!(
        "{}{}",
        (val * 10.).round() / 10.,
        "BKMGTPE".as_bytes()[unit] as char
    )
    .into_bytes()
}

#[derive(Default)]
struct Identity {
    kind: Vec<u8>,
    version: Vec<u8>,
    label: Vec<u8>,
    uuid: Vec<u8>,
}
fn decode(s: &[u8]) -> Vec<u8> {
    let mut rest = s;
    let mut v = Vec::new();
    while let Some((&c, t)) = rest.split_first() {
        if let [b'\\', b'x', a, b, tail @ ..] = rest {
            if let (Some(x), Some(y)) = ((*a as char).to_digit(16), (*b as char).to_digit(16)) {
                v.push((x * 16 + y) as u8);
                rest = tail;
                continue;
            }
        }
        v.push(c);
        rest = t;
    }
    v
}
fn identity(path: &Path, alternate: bool) -> Identity {
    let mut id = Identity::default();
    if alternate {
        if let Ok(data) = devices::read(path, 65536) {
            for line in data.split(|&b| b == b'\n') {
                let Some(pos) = line.iter().position(|&b| b == b'=') else {
                    continue;
                };
                let value = &line[pos + 1..];
                match &line[..pos] {
                    b"ID_FS_TYPE" => id.kind = value.to_vec(),
                    b"ID_FS_VERSION" => id.version = value.to_vec(),
                    b"ID_FS_LABEL_ENC" | b"ID_FS_LABEL" => id.label = decode(value),
                    b"ID_FS_UUID_ENC" | b"ID_FS_UUID" => id.uuid = decode(value),
                    _ => {}
                }
            }
            if !id.kind.is_empty() {
                return id;
            }
        }
    }
    if let Some(s) = File::open(path)
        .and_then(|mut f| bu_probe::probe(&mut f))
        .ok()
        .and_then(|s| s.into_iter().find(|s| !s.partition))
    {
        id = Identity {
            kind: s.kind.as_bytes().to_vec(),
            version: s.version.into_bytes(),
            label: s.label,
            uuid: s.uuid.into_bytes(),
        };
    }
    id
}

fn attr(dir: &Path, key: &str) -> Option<u64> {
    devices::read(&dir.join(key), 64)
        .and_then(|v| devices::number(&v))
        .ok()
}
fn sysdir(root: &Path, d: &Device) -> PathBuf {
    root.join("sys/dev/block")
        .join(format!("{}:{}", d.major, d.minor))
}
fn parent(devs: &[Device], i: usize, dir: &Path) -> Option<usize> {
    let name = devs[i].name.as_bytes();
    if dir.exists() && !dir.join("partition").exists() {
        return None;
    }
    // Without sysfs, accept a numeric suffix (or pN after a numbered disk).
    devs.iter()
        .enumerate()
        .filter(|(j, d)| {
            if *j == i {
                return false;
            }
            let base = d.name.as_bytes();
            let Some(mut s) = name.strip_prefix(base) else {
                return false;
            };
            if base.last().is_some_and(u8::is_ascii_digit) {
                let Some(t) = s.strip_prefix(b"p") else {
                    return false;
                };
                s = t;
            }
            !s.is_empty() && s.iter().all(u8::is_ascii_digit)
        })
        .max_by_key(|(_, d)| d.name.len())
        .map(|(j, _)| j)
}

fn run(p: &Parsed<'_>, out: &mut impl Write) -> io::Result<u8> {
    let has = |key: &str| p.options.iter().any(|o| o.name == key);
    let val = |key: &str| {
        p.options
            .iter()
            .rev()
            .find(|o| o.name == key)
            .and_then(|o| o.value)
    };
    let root = Path::new(val("sysroot").unwrap_or(OsStr::new("/")));
    let alt = has("sysroot");
    let devs = devices::list(root)?;
    let mounts = if alt {
        match bu_mount::read(root.join("proc/self/mountinfo").as_os_str(), true) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
            v => v?,
        }
    } else {
        bu_mount::mounts()?
    };
    let default = if has("fs") {
        "NAME,FSTYPE,FSVER,LABEL,UUID,FSAVAIL,FSUSE%,MOUNTPOINTS"
    } else {
        "NAME,MAJ:MIN,RM,SIZE,RO,TYPE,MOUNTPOINTS"
    };
    let cols=columns::names(val("output").unwrap_or(OsStr::new(default)).as_bytes(),default,
 "NAME KNAME PATH PKNAME MAJ:MIN RM SIZE RO TYPE MOUNTPOINT MOUNTPOINTS FSTYPE FSVER LABEL UUID FSAVAIL FSUSE%")?;
    let raw = has("raw");
    let tree = !has("list") && !raw && cols.iter().any(|s| s == "NAME");
    let parents: Vec<_> = devs
        .iter()
        .enumerate()
        .map(|(i, d)| parent(&devs, i, &sysdir(root, d)))
        .collect();
    let mut chosen = vec![false; devs.len()];
    let mut failed = false;
    for path in &p.operands {
        let input = Path::new(path);
        let resolved = if alt {
            input
                .strip_prefix("/")
                .ok()
                .and_then(|rel| std::fs::canonicalize(root.join(rel)).ok())
                .and_then(|p| {
                    Some(
                        Path::new("/")
                            .join(p.strip_prefix(std::fs::canonicalize(root).ok()?).ok()?),
                    )
                })
        } else {
            std::fs::canonicalize(input).ok()
        };
        let Some(i) = devs
            .iter()
            .position(|d| d.path(Path::new("/")) == resolved.as_deref().unwrap_or(input))
        else {
            Diagnostics("lsblk").operand(path, "not a block device");
            failed = true;
            continue;
        };
        chosen[i] = true;
    }
    if failed && !chosen.contains(&true) {
        return Ok(32);
    }
    let mut table = columns::Table::default();
    let mut links = parents.clone();
    for (i, link) in links.iter_mut().enumerate() {
        if !tree || chosen[i] {
            *link = None;
        }
    }
    for (i, prefix) in columns::order(&links, has("ascii"))? {
        let d = &devs[i];
        let parent = parents[i];
        if !chosen[i]
            && (has("nodeps") && parent.is_some()
                || !p.operands.is_empty() && !parent.is_some_and(|j| chosen[j]))
        {
            continue;
        }
        let dir = sysdir(root, d);
        let prop = |key: &str| {
            attr(&dir, key)
                .or_else(|| parent.and_then(|j| attr(&sysdir(root, &devs[j]), key)))
                .unwrap_or(0)
        };
        let n = attr(&dir, "size")
            .and_then(|v| v.checked_mul(512))
            .unwrap_or(d.bytes);
        let path = d.path(Path::new("/"));
        let name = if has("paths") {
            path.as_os_str()
        } else {
            &d.name
        };
        let targets: Vec<_> = mounts
            .iter()
            .rev()
            .filter(|m| {
                m.device == Some((d.major.into(), d.minor.into())) || m.source == path.as_os_str()
            })
            .map(|m| m.target.as_bytes())
            .collect();
        let target = targets.first().copied().unwrap_or_default();
        let stat = if !alt
            && !target.is_empty()
            && cols
                .iter()
                .any(|c| matches!(c.as_str(), "FSAVAIL" | "FSUSE%"))
        {
            bu_sys::statfs(Path::new(OsStr::from_bytes(target))).ok()
        } else {
            None
        };
        let id = if cols
            .iter()
            .any(|c| matches!(c.as_str(), "FSTYPE" | "FSVER" | "LABEL" | "UUID"))
        {
            identity(&d.path(root), alt)
        } else {
            Identity::default()
        };
        let mut row = Vec::new();
        for col in &cols {
            row.push(match col.as_str() {
                "NAME" => [prefix.as_bytes(), name.as_bytes()].concat(),
                "KNAME" => name.as_bytes().to_vec(),
                "PKNAME" => parent
                    .map(|j| devs[j].name.as_bytes().to_vec())
                    .unwrap_or_default(),
                "PATH" => path.as_os_str().as_bytes().to_vec(),
                "MAJ:MIN" => format!("{:>3}:{:<3}", d.major, d.minor).into_bytes(),
                "SIZE" => size(n, has("bytes")),
                "TYPE" => {
                    if parent.is_some() {
                        b"part".to_vec()
                    } else if d.name.as_bytes().starts_with(b"loop") {
                        b"loop".to_vec()
                    } else {
                        b"disk".to_vec()
                    }
                }
                "RO" => prop("ro").to_string().into_bytes(),
                "RM" => prop("removable").to_string().into_bytes(),
                "MOUNTPOINT" => target.to_vec(),
                "MOUNTPOINTS" if !raw => target.to_vec(),
                "MOUNTPOINTS" => targets.join(&b'\n'),
                "FSTYPE" => id.kind.clone(),
                "FSVER" => id.version.clone(),
                "LABEL" => id.label.clone(),
                "UUID" => id.uuid.clone(),
                "FSAVAIL" => stat
                    .as_ref()
                    .map(|s| size(s.f_bavail.saturating_mul(s.f_bsize as u64), has("bytes")))
                    .unwrap_or_default(),
                "FSUSE%" => stat
                    .as_ref()
                    .and_then(|s| {
                        let used = s.f_blocks.saturating_sub(s.f_bfree) as u128;
                        let total = used + u128::from(s.f_bavail);
                        (total > 0)
                            .then(|| format!("{}%", (used * 100).div_ceil(total)).into_bytes())
                    })
                    .unwrap_or_default(),
                _ => unreachable!(),
            });
        }
        table.push(row)?;
        if !raw && cols.iter().any(|c| c == "MOUNTPOINTS") {
            for t in targets.iter().skip(1) {
                table.push(
                    cols.iter()
                        .map(|c| {
                            if c == "MOUNTPOINTS" {
                                t.to_vec()
                            } else {
                                Vec::new()
                            }
                        })
                        .collect(),
                )?;
            }
        }
    }
    table.print(out, &cols, !has("noheadings"), raw)?;
    Ok(if failed { 64 } else { 0 })
}
