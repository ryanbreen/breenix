//! Extended attribute commands. Interfaces follow getfattr(1), setfattr(1), and attr(1).
#![forbid(unsafe_code)]
mod codec;
pub mod native;
#[cfg(test)]
mod tests;
use bu_opt::{
    Arg::{Flag, Required},
    Parsed, Spec,
};
use bu_walk::{Event, Follow};
use codec::{decode, encode, unescape, Encoding};
use native::physical_set;
use std::{
    ffi::{OsStr, OsString},
    io::{self, BufRead, Read, Write},
    os::unix::ffi::OsStrExt,
    path::Path,
    process::ExitCode,
};

const LIMIT: usize = 65_536;
const NOFOLLOW: Spec = Spec::new("no-dereference", Some('h'), Flag);
const PHYSICAL: Spec = Spec::new("physical", Some('P'), Flag);
const NAME: Spec = Spec::new("name", Some('n'), Required);
const HELP: Spec = Spec::new("help", None, Flag);
const VERSION: Spec = Spec::new("version", None, Flag);

fn command(
    program: &str,
    version: &str,
    options: &[Spec],
    help: &str,
    argv: impl Iterator<Item = OsString>,
    run: fn(Parsed<'_>) -> io::Result<bool>,
) -> ExitCode {
    let diag = bu_diag::Diagnostics(program);
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let args: Vec<_> = argv.skip(1).collect();
    let parsed = match bu_opt::getopt_native(options, &args) {
        Ok(p) => p,
        Err(e) => return diag.usage_os(&e, 1),
    };
    for opt in &parsed.options {
        match opt.name {
            "help" => return diag.help(help, 0),
            "version" => return diag.version(version, 0),
            _ => (),
        }
    }
    match run(parsed) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => diag.error(bu_diag::file_error(&e), 1),
    }
}

fn absent(err: &io::Error) -> bool {
    #[cfg(any(target_os = "breenix", target_os = "linux"))]
    const MISSING: i32 = 61; // ENODATA
    #[cfg(target_os = "macos")]
    const MISSING: i32 = 93; // ENOATTR
    #[cfg(target_os = "freebsd")]
    const MISSING: i32 = 87;
    err.raw_os_error() == Some(MISSING)
}

fn report(program: &[u8], path: &Path, key: Option<&[u8]>, err: io::Error) {
    if let Ok(mut stderr) = bu_sys::stderr() {
        let reason = if absent(&err) {
            "No such attribute".into()
        } else {
            bu_diag::file_error(&err)
        };
        let p = path.as_os_str().as_bytes();
        let msg = if let Some(key) = key.filter(|_| absent(&err)) {
            [p, b": ", key, b": ", reason.as_bytes(), b"\n"].concat()
        } else {
            [program, b": ", p, b": ", reason.as_bytes(), b"\n"].concat()
        };
        let _ = stderr.write_all(&msg);
    }
}

fn keys(path: &Path, no_follow: bool) -> io::Result<Vec<Vec<u8>>> {
    let mut buf = vec![0; LIMIT];
    let len = native::list(path, no_follow, &mut buf)?;
    Ok(buf[..len]
        .split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .map(<[u8]>::to_vec)
        .collect())
}

pub fn getfattr(argv: impl Iterator<Item = OsString>, version: &str) -> ExitCode {
    command(
        "getfattr",
        version,
        &[
            NOFOLLOW,
            NAME,
            PHYSICAL,
            HELP,
            VERSION,
            Spec::new("encoding", Some('e'), Required),
            Spec::new("dump", Some('d'), Flag),
            Spec::new("match", Some('m'), Required),
            Spec::new("only-values", None, Flag),
            Spec::new("absolute-names", None, Flag),
            Spec::new("recursive", Some('R'), Flag),
            Spec::new("logical", Some('L'), Flag),
        ],
        "Usage: getfattr [OPTION]... PATH...
List extended attribute names, normally from the user namespace.
  -d, --dump               Include values.
  -n, --name NAME          Read one attribute.
  -e, --encoding FORMAT    Use text, hex, or base64.
  -m, --match ERE          Filter names by expression, or use - for all.
  -h, --no-dereference     Read a symbolic link itself.
  -R, --recursive          Visit directory contents.
  -L, --logical            Descend into linked directories.
  -P, --physical           Never descend through a link.
      --absolute-names     Keep leading slashes.
      --only-values        Write the original bytes without separators.
      --help               Print this guide.
      --version            Print the release.
",
        argv,
        get,
    )
}

#[derive(Default)]
struct Dump<'a> {
    key: Option<&'a [u8]>,
    pattern: Option<bu_regex::Regex>,
    no_follow: bool,
    values: bool,
    only: bool,
    absolute: bool,
    warned: bool,
    encoding: Encoding,
}

impl Dump<'_> {
    fn show(&mut self, path: &Path, out: &mut impl Write) -> io::Result<()> {
        let mut names = match self.key {
            Some(key) => vec![key.to_vec()],
            None => keys(path, self.no_follow)?,
        };
        names.sort_unstable();
        let mut header = false;
        let mut buf = vec![0; LIMIT];
        for key in names {
            if self.key.is_none() {
                let keep = match &self.pattern {
                    None => key.starts_with(b"user."),
                    Some(re) => re.is_match_bytes(&key).map_err(io::Error::other)?,
                };
                if !keep {
                    continue;
                }
            }
            let value = if self.values || self.only {
                let n = native::get(path, self.no_follow, &key, &mut buf)?;
                Some(&buf[..n])
            } else {
                None
            };
            if self.only {
                out.write_all(value.unwrap_or_default())?;
                continue;
            }
            if !header {
                let mut p = path.as_os_str().as_bytes();
                if !self.absolute && p.starts_with(b"/") {
                    if !self.warned {
                        writeln!(
                            bu_sys::stderr()?,
                            "getfattr: Removing leading '/' from absolute path names"
                        )?;
                        self.warned = true;
                    }
                    while p.starts_with(b"/") {
                        p = &p[1..]
                    }
                }
                while let Some(rest) = p.strip_prefix(b"./") {
                    p = rest;
                    while let Some(rest) = p.strip_prefix(b"/") {
                        p = rest;
                    }
                    if p.is_empty() {
                        p = b".";
                    }
                }
                out.write_all(b"# file: ")?;
                codec::name(p, out)?;
                out.write_all(b"\n")?;
                header = true;
            }
            codec::name(&key, out)?;
            if let Some(value) = value {
                out.write_all(b"=")?;
                encode(value, self.encoding, out)?;
            }
            out.write_all(b"\n")?;
        }
        if header {
            out.write_all(b"\n")?
        }
        Ok(())
    }
}

fn get(args: Parsed<'_>) -> io::Result<bool> {
    let mut d = Dump::default();
    let mut recursive = false;
    let mut follow = Follow::Arguments;
    for opt in args.options {
        let value = opt.value.map(OsStr::as_bytes).unwrap_or_default();
        match opt.name {
            "name" => {
                d.key = Some(value);
                d.values = true
            }
            "dump" => d.values = true,
            "only-values" => d.only = true,
            "absolute-names" => d.absolute = true,
            "no-dereference" => d.no_follow = true,
            "match" => {
                d.pattern = Some(
                    bu_regex::Regex::new_bytes(
                        if value == b"-" { b".*" } else { value },
                        Default::default(),
                    )
                    .map_err(io::Error::other)?,
                )
            }
            "encoding" => {
                d.encoding = match value {
                    b"text" => Encoding::Text,
                    b"hex" => Encoding::Hex,
                    b"base64" => Encoding::Base64,
                    _ => return Err(io::Error::other("unknown encoding")),
                }
            }
            "recursive" => recursive = true,
            "logical" => follow = Follow::Logical,
            "physical" => follow = Follow::Physical,
            _ => unreachable!(),
        }
    }
    if args.operands.is_empty() {
        return Err(io::Error::other("missing file operand"));
    }
    let mut success = true;
    let mut out = io::BufWriter::new(bu_sys::Stdout);
    let mut visit = |path: &Path, event: io::Result<Event>| {
        if matches!(event, Ok(Event::Leave | Event::Cycle)) {
            return;
        }
        if let Err(e) = event.and_then(|_| d.show(path, &mut out)) {
            report(b"getfattr", path, d.key, e);
            success = false;
        }
    };
    for path in args.operands {
        if recursive {
            bu_walk::walk(
                &bu_walk::Disk,
                Path::new(path),
                bu_walk::Options {
                    follow,
                    ..Default::default()
                },
                &mut visit,
            );
        } else {
            visit(Path::new(path), Ok(Event::Enter));
        }
    }
    out.flush()?;
    Ok(success)
}

pub fn setfattr(argv: impl Iterator<Item = OsString>, version: &str) -> ExitCode {
    command(
        "setfattr",
        version,
        &[
            NAME,
            NOFOLLOW,
            PHYSICAL,
            HELP,
            VERSION,
            Spec::new("value", Some('v'), Required),
            Spec::new("remove", Some('x'), Required),
            Spec::new("restore", None, Required),
            Spec::new("raw", None, Flag),
        ],
        "Usage: setfattr [-h] {-n NAME [-v VALUE] | -x NAME} PATH...
       setfattr [-hP] --restore=FILE
  -n, --name NAME          Set this attribute.
  -v, --value VALUE        Supply text, 0x hex, or 0s base64.
  -x, --remove NAME        Delete this attribute.
  -h, --no-dereference     Change the link itself.
  -P, --physical           Reject links in restore paths.
      --restore FILE       Apply a dump, reading stdin for -.
      --raw                Use the value literally.
      --help               Print this guide.
      --version            Print the release.
",
        argv,
        set,
    )
}

fn set(args: Parsed<'_>) -> io::Result<bool> {
    let mut action = None;
    let mut value = None;
    let mut raw = false;
    let mut no_follow = false;
    let mut physical = false;
    let invalid = || io::Error::other("invalid combination of options");
    for o in args.options {
        match o.name {
            "value" => value = o.value.map(OsStr::as_bytes),
            "name" | "remove" | "restore" => {
                if action.replace((o.name, o.value.unwrap())).is_some() {
                    return Err(invalid());
                }
            }
            "raw" => raw = true,
            "physical" => physical = true,
            "no-dereference" => no_follow = true,
            _ => unreachable!(),
        }
    }
    let (action, key) = action.ok_or_else(invalid)?;
    if action != "name" && (value.is_some() || raw) {
        return Err(invalid());
    }
    if action == "restore" {
        if !args.operands.is_empty() {
            return Err(invalid());
        }
        return if key == "-" {
            restore(bu_sys::stdin()?, no_follow, physical)
        } else {
            restore(
                io::BufReader::new(std::fs::File::open(key)?),
                no_follow,
                physical,
            )
        };
    }
    if physical || args.operands.is_empty() {
        return Err(invalid());
    }
    let value = value.unwrap_or_default();
    let decoded = if raw { value.to_vec() } else { decode(value)? };
    let mut success = true;
    for operand in args.operands {
        let path = Path::new(operand);
        let result = if action == "remove" {
            native::remove(path, no_follow, key.as_bytes())
        } else {
            native::set(path, no_follow, key.as_bytes(), &decoded)
        };
        if let Err(e) = result {
            report(b"setfattr", path, None, e);
            success = false
        }
    }
    Ok(success)
}

fn restore(mut input: impl BufRead, no_follow: bool, physical: bool) -> io::Result<bool> {
    let mut path = None;
    let mut success = true;
    // Allow four-byte octal escapes for every value byte plus the key.
    const MAX_LINE: usize = 4 * LIMIT + 4096;
    let mut line = Vec::new();
    for i in 0usize.. {
        line.clear();
        if input
            .by_ref()
            .take(MAX_LINE as u64 + 1)
            .read_until(b'\n', &mut line)?
            == 0
        {
            break;
        }
        if line.len() > MAX_LINE {
            return Err(io::Error::other("attribute dump line too long"));
        }
        let line = line.strip_suffix(b"\n").unwrap_or(&line);
        let invalid = || io::Error::other(format!("invalid dump at line {}", i + 1));
        if let Some(p) = line.strip_prefix(b"# file: ") {
            path = Some(unescape(p));
        } else if line.is_empty() {
            path = None;
        } else if !line.starts_with(b"#") {
            let path = Path::new(OsStr::from_bytes(path.as_deref().ok_or_else(invalid)?));
            let split = line.iter().position(|&b| b == b'=').ok_or_else(invalid)?;
            let key = unescape(&line[..split]);
            let value = decode(&line[split + 1..])?;
            let result = if physical {
                physical_set(path, &key, &value)
            } else {
                native::set(path, no_follow, &key, &value)
            };
            if let Err(e) = result {
                report(b"setfattr", path, None, e);
                success = false
            }
        }
    }
    Ok(success)
}

pub fn attr(argv: impl Iterator<Item = OsString>, version: &str) -> ExitCode {
    command(
        "attr",
        version,
        &[
            Spec::new("set", Some('s'), Required),
            Spec::new("get", Some('g'), Required),
            Spec::new("remove", Some('r'), Required),
            Spec::new("value", Some('V'), Required),
            Spec::short_only("list", 'l'),
            Spec::short_only("root", 'R'),
            Spec::short_only("security", 'S'),
            Spec::short_only("follow", 'L'),
            Spec::short_only("quiet", 'q'),
            HELP,
            VERSION,
        ],
        "Usage: attr [-LRSq] {-s NAME [-V VALUE] | -g NAME | -r NAME | -l} PATH
  -s   Set from standard input or the literal -V argument.
  -g   Print the value.
  -r   Remove the attribute.
  -l   List names and sizes.
  -L   Follow a symbolic link.
  -R   Use the root namespace.
  -S   Use the security namespace.
  -q   Omit status messages and sizes.
",
        argv,
        xfs,
    )
}

fn xfs(args: Parsed<'_>) -> io::Result<bool> {
    let mut action = None;
    let mut value = None;
    let mut quiet = false;
    let mut no_follow = true;
    let mut prefix: &[u8] = b"user.";
    let invalid = || io::Error::other("invalid combination of options");
    for o in args.options {
        match o.name {
            "value" => value = o.value.map(OsStr::as_bytes),
            "quiet" => quiet = true,
            "follow" => no_follow = false,
            "security" | "root" => {
                if prefix != b"user." {
                    return Err(invalid());
                }
                prefix = if o.name == "root" {
                    b"trusted."
                } else {
                    b"security."
                };
            }
            _ => {
                if action
                    .replace((o.name, o.value.map(OsStr::as_bytes).unwrap_or_default()))
                    .is_some()
                {
                    return Err(invalid());
                }
            }
        }
    }
    let (op, name) = action.ok_or_else(invalid)?;
    if args.operands.len() != 1 || (value.is_some() && op != "set") {
        return Err(invalid());
    }
    let path = Path::new(args.operands[0]);
    let p = path.as_os_str().as_bytes();
    let mut out = bu_sys::Stdout;
    let mut data = vec![0; LIMIT];
    let key = [prefix, name].concat();
    let result = match op {
        "remove" => native::remove(path, no_follow, &key),
        "list" => keys(path, no_follow).and_then(|names| {
            for key in names {
                let Some(short) = key.strip_prefix(prefix) else {
                    continue;
                };
                if quiet {
                    out.write_all(short)?;
                    out.write_all(b"\n")?
                } else {
                    let n = native::get(path, no_follow, &key, &mut data)?;
                    out.write_all(b"Attribute \"")?;
                    out.write_all(short)?;
                    write!(out, "\" has a {n} byte value for ")?;
                    out.write_all(p)?;
                    out.write_all(b"\n")?;
                }
            }
            Ok(())
        }),
        "get" | "set" => {
            let result = if op == "set" {
                data.clear();
                if let Some(bytes) = value {
                    data.extend_from_slice(bytes)
                } else {
                    bu_sys::stdin()?
                        .take(LIMIT as u64 + 1)
                        .read_to_end(&mut data)?;
                }
                if data.len() > LIMIT {
                    return Err(io::Error::other("value too large"));
                }
                native::set(path, no_follow, &key, &data).map(|_| data.len())
            } else {
                native::get(path, no_follow, &key, &mut data)
            };
            result.and_then(|n| {
                if quiet && op == "set" {
                    return Ok(());
                }
                if !quiet {
                    out.write_all(b"Attribute \"")?;
                    out.write_all(name)?;
                    let verb = if op == "set" { "set to" } else { "had" };
                    write!(out, "\" {verb} a {n} byte value for ")?;
                    out.write_all(p)?;
                    out.write_all(b":\n")?;
                }
                out.write_all(&data[..n])?;
                if !quiet {
                    out.write_all(b"\n")?
                }
                Ok(())
            })
        }
        _ => unreachable!(),
    };
    if let Err(e) = result {
        let mut err = bu_sys::stderr()?;
        let reason = if absent(&e) {
            "No data available".to_owned()
        } else {
            bu_diag::file_error(&e)
        };
        writeln!(err, "attr_{op}: {reason}")?;
        write!(err, "Could not {op} ")?;
        if op != "list" {
            err.write_all(b"\"")?;
            err.write_all(name)?;
            err.write_all(b"\" ")?;
        }
        err.write_all(b"for ")?;
        err.write_all(p)?;
        err.write_all(b"\n")?;
        return Ok(false);
    }
    Ok(true)
}
