//! getfacl(1): show the owner, group, and access control lists of files.
//!
//! A file whose filesystem keeps no ACL, or a host without them, shows the
//! three entries its permission bits give, as getfacl(1) documents.
#![forbid(unsafe_code)]
use bu_acl::{long_entry, perm_text, qualifier, Acl, GROUP, GROUP_OBJ, MASK, OTHER, USER, USER_OBJ};
use bu_opt::{Arg, Spec};
use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fs::{self, Metadata};
use std::io::{self, BufRead, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const NAME: &str = "getfacl";
const USAGE: &str = "Usage: getfacl [-aceEsRLPtpndvh] file ...";

#[derive(Default)]
struct Options {
    access: bool,
    default: bool,
    omit_header: bool,
    all_effective: bool,
    no_effective: bool,
    skip_base: bool,
    recursive: bool,
    logical: bool,
    physical: bool,
    tabular: bool,
    absolute: bool,
    numeric: bool,
    one_file_system: bool,
    /// Whether the terminal alignment of the effective rights applies.
    terminal: bool,
}

struct Run<'a> {
    o: Options,
    out: &'a mut dyn Write,
    err: &'a mut dyn Write,
    status: u8,
    warned_absolute: bool,
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let args: Vec<OsString> = argv.skip(1).collect();
    let terminal = bu_sys::isatty(std::os::fd::AsFd::as_fd(&io::stdout()));
    let stdout = io::stdout();
    let mut out = io::BufWriter::new(stdout.lock());
    let status = run(&args, terminal, &mut io::stdin().lock(), &mut out, &mut io::stderr());
    let _ = out.flush();
    ExitCode::from(status)
}

fn usage(err: &mut dyn Write, reason: Option<&OsStr>) -> u8 {
    if let Some(reason) = reason {
        let _ = err.write_all(format!("{NAME}: ").as_bytes());
        let _ = err.write_all(reason.as_bytes());
        let _ = err.write_all(b"\n");
    }
    let _ = writeln!(err, "{USAGE}\nTry `{NAME} --help' for more information.");
    2
}

fn help(out: &mut dyn Write) -> io::Result<()> {
    write!(
        out,
        "{} -- get file access control lists
{USAGE}
  -a, --access            display the file access control list only
  -d, --default           display the default access control list only
  -c, --omit-header       do not display the comment header
  -e, --all-effective     print all effective rights
  -E, --no-effective      print no effective rights
  -s, --skip-base         skip files that only have the base entries
  -R, --recursive         recurse into subdirectories
  -L, --logical           logical walk, follow symbolic links
  -P, --physical          physical walk, do not follow symbolic links
  -t, --tabular           use tabular output format
  -n, --numeric           print numeric user/group identifiers
      --one-file-system   skip files on different filesystems
  -p, --absolute-names    don't strip leading '/' in pathnames
  -v, --version           print version and exit
  -h, --help              this help text

See getfacl(1).
",
        bu_diag::version_line(NAME, env!("CARGO_PKG_VERSION"))
    )
}

pub fn run(args: &[OsString], terminal: bool, input: &mut dyn BufRead, out: &mut dyn Write, err: &mut dyn Write) -> u8 {
    let table = [
        Spec::new("access", Some('a'), Arg::Flag),
        Spec::new("default", Some('d'), Arg::Flag),
        Spec::new("omit-header", Some('c'), Arg::Flag),
        Spec::new("all-effective", Some('e'), Arg::Flag),
        Spec::new("no-effective", Some('E'), Arg::Flag),
        Spec::new("skip-base", Some('s'), Arg::Flag),
        Spec::new("recursive", Some('R'), Arg::Flag),
        Spec::new("logical", Some('L'), Arg::Flag),
        Spec::new("physical", Some('P'), Arg::Flag),
        Spec::new("tabular", Some('t'), Arg::Flag),
        Spec::new("absolute-names", Some('p'), Arg::Flag),
        Spec::new("numeric", Some('n'), Arg::Flag),
        Spec::new("one-file-system", None, Arg::Flag),
        Spec::new("version", Some('v'), Arg::Flag),
        Spec::new("help", Some('h'), Arg::Flag),
    ];
    let parsed = match bu_opt::parse_native(&table, args, false, |_| false) {
        Ok(parsed) => parsed,
        Err(reason) => return usage(err, Some(&reason)),
    };
    let mut o = Options { terminal, ..Options::default() };
    for option in &parsed.options {
        match option.name {
            "access" => o.access = true,
            "default" => o.default = true,
            "omit-header" => o.omit_header = true,
            "all-effective" => o.all_effective = true,
            "no-effective" => o.no_effective = true,
            "skip-base" => o.skip_base = true,
            "recursive" => o.recursive = true,
            "logical" => (o.logical, o.physical) = (true, false),
            "physical" => (o.logical, o.physical) = (false, true),
            "tabular" => o.tabular = true,
            "absolute-names" => o.absolute = true,
            "numeric" => o.numeric = true,
            "one-file-system" => o.one_file_system = true,
            "version" => {
                let _ = writeln!(out, "{}", bu_diag::version_line(NAME, env!("CARGO_PKG_VERSION")));
                return 0;
            }
            _ => {
                let _ = help(out);
                return 0;
            }
        }
    }
    if parsed.operands.is_empty() {
        return usage(err, None);
    }
    let mut run = Run { o, out, err, status: 0, warned_absolute: false };
    for operand in parsed.operands {
        if operand == "-" {
            let mut line = Vec::new();
            loop {
                line.clear();
                match input.read_until(b'\n', &mut line) {
                    Ok(0) => break,
                    Ok(_) => {
                        if line.last() == Some(&b'\n') {
                            line.pop();
                        }
                        run.operand(Path::new(OsStr::from_bytes(&line)));
                    }
                    Err(e) => {
                        run.fail(Path::new("-"), &e);
                        break;
                    }
                }
            }
        } else {
            run.operand(Path::new(operand));
        }
    }
    run.status
}

impl Run<'_> {
    fn fail(&mut self, path: &Path, e: &io::Error) {
        let _ = self.err.write_all(format!("{NAME}: ").as_bytes());
        let _ = self.err.write_all(path.as_os_str().as_bytes());
        let _ = writeln!(self.err, ": {}", bu_diag::file_error(e));
        self.status = 1;
    }

    /// A command-line file: its links are followed unless -P is given, when
    /// a link is passed over.
    fn operand(&mut self, path: &Path) {
        let meta = match fs::symlink_metadata(path) {
            Ok(meta) if meta.file_type().is_symlink() => {
                if self.o.physical {
                    return;
                }
                match fs::metadata(path) {
                    Ok(meta) => meta,
                    Err(e) => return self.fail(path, &e),
                }
            }
            Ok(meta) => meta,
            Err(e) => return self.fail(path, &e),
        };
        self.show(path, &meta);
        let link = fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink());
        if self.o.recursive && meta.is_dir() && (!link || self.o.logical) {
            let mut seen = HashSet::from([(meta.dev(), meta.ino())]);
            self.walk(path, meta.dev(), &mut seen);
        }
    }

    /// The entries of a directory in the order it gives them. Links are passed
    /// over unless -L is given.
    fn walk(&mut self, dir: &Path, device: u64, seen: &mut HashSet<(u64, u64)>) {
        let entries = match fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(e) => return self.fail(dir, &e),
        };
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(e) => {
                    self.fail(dir, &e);
                    continue;
                }
            };
            let path = child(dir, &entry.file_name());
            let meta = match fs::symlink_metadata(&path) {
                Ok(meta) if meta.file_type().is_symlink() => {
                    if !self.o.logical {
                        continue;
                    }
                    match fs::metadata(&path) {
                        Ok(meta) => meta,
                        Err(e) => {
                            self.fail(&path, &e);
                            continue;
                        }
                    }
                }
                Ok(meta) => meta,
                Err(e) => {
                    self.fail(&path, &e);
                    continue;
                }
            };
            if self.o.one_file_system && meta.dev() != device {
                continue;
            }
            self.show(&path, &meta);
            if meta.is_dir() && seen.insert((meta.dev(), meta.ino())) {
                self.walk(&path, device, seen);
            }
        }
    }

    fn read(&mut self, path: &Path, default: bool, meta: &Metadata) -> Result<Acl, ()> {
        match bu_sys::acl::get(path, default, true) {
            Ok(Some(bytes)) => Acl::decode(&bytes).ok_or_else(|| {
                self.fail(path, &io::Error::from_raw_os_error(22));
            }),
            Ok(None) => Ok(if default { Acl::default() } else { Acl::from_mode(meta.mode()) }),
            Err(e) if unsupported(&e) => Ok(if default { Acl::default() } else { Acl::from_mode(meta.mode()) }),
            Err(e) => {
                self.fail(path, &e);
                Err(())
            }
        }
    }

    fn show(&mut self, path: &Path, meta: &Metadata) {
        let Ok(access) = self.read(path, false, meta) else { return };
        let default = if meta.is_dir() {
            match self.read(path, true, meta) {
                Ok(acl) => acl,
                Err(()) => return,
            }
        } else {
            Acl::default()
        };
        if self.o.skip_base && access.is_minimal() && default.0.is_empty() {
            return;
        }
        let name = self.display_name(path);
        let o = &self.o;
        let show_access = o.access || !o.default;
        let show_default = o.default || !o.access;
        let mut text = Vec::new();
        if o.tabular {
            text.extend_from_slice(b"# file: ");
            text.extend_from_slice(&name);
            text.push(b'\n');
            let owner = qualifier(USER, meta.uid(), o.numeric);
            let group = qualifier(GROUP, meta.gid(), o.numeric);
            let none = Acl::default();
            let rows = table(
                if show_access { &access } else { &none },
                if show_default { &default } else { &none },
                &owner,
                &group,
                o.numeric,
            );
            text.extend_from_slice(rows.as_bytes());
        } else {
            if !o.omit_header {
                text.extend_from_slice(b"# file: ");
                text.extend_from_slice(&name);
                text.extend_from_slice(format!("\n# owner: {}\n# group: {}\n", qualifier(USER, meta.uid(), o.numeric), qualifier(GROUP, meta.gid(), o.numeric)).as_bytes());
                let mode = meta.mode();
                if mode & 0o7000 != 0 {
                    let flag = |bit, ch| if mode & bit != 0 { ch } else { '-' };
                    text.extend_from_slice(format!("# flags: {}{}{}\n", flag(0o4000, 's'), flag(0o2000, 's'), flag(0o1000, 't')).as_bytes());
                }
            }
            if show_access {
                entries(&mut text, &access, "", &self.o);
            }
            if show_default {
                let prefix = if self.o.default && !self.o.access { "" } else { "default:" };
                entries(&mut text, &default, prefix, &self.o);
            }
        }
        if !text.is_empty() {
            text.push(b'\n');
            if let Err(e) = self.out.write_all(&text) {
                let _ = writeln!(self.err, "{NAME}: {}", bu_diag::file_error(&e));
                self.status = 1;
            }
        }
    }

    /// The name the header shows: leading `./` dropped, and leading slashes
    /// too unless -p is given, with a warning the first time.
    fn display_name(&mut self, path: &Path) -> Vec<u8> {
        let mut name = path.as_os_str().as_bytes();
        while name.len() > 2 && name.starts_with(b"./") {
            name = &name[2..];
            while name.len() > 1 && name[0] == b'/' {
                name = &name[1..];
            }
        }
        if !self.o.absolute && name.first() == Some(&b'/') {
            if !self.warned_absolute {
                let _ = writeln!(self.err, "{NAME}: Removing leading '/' from absolute path names");
                self.warned_absolute = true;
            }
            let rest = name.iter().position(|&b| b != b'/').map_or(&b""[..], |at| &name[at..]);
            name = if rest.is_empty() { b"." } else { rest };
        }
        escape(name)
    }
}

/// A name as the header writes it, so `setfacl --restore` reads back the
/// same bytes: a backslash, a space, and every other control or blank
/// byte become `\` and three octal digits, which setfacl decodes. Unescaped,
/// a trailing space would be trimmed and a newline would end the line.
fn escape(name: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(name.len());
    for &b in name {
        if b == b'\\' || b <= b' ' || b == 0x7f {
            out.extend_from_slice(format!("\\{b:03o}").as_bytes());
        } else {
            out.push(b);
        }
    }
    out
}

/// The long text form, one entry a line, with the effective rights of the
/// entries the mask limits: after a tab, or on a terminal after the tabs
/// that bring them near column 40.
fn entries(text: &mut Vec<u8>, acl: &Acl, prefix: &str, o: &Options) {
    let mask = acl.mask();
    for e in &acl.0 {
        let line = format!("{prefix}{}", long_entry(e, o.numeric));
        text.extend_from_slice(line.as_bytes());
        if let Some(mask) = mask.filter(|_| e.masked()) {
            let effective = e.perm & mask;
            if o.all_effective || (!o.no_effective && effective != e.perm) {
                let tabs = if o.terminal { (40usize.saturating_sub(line.len()) / 8).max(1) } else { 1 };
                text.extend(std::iter::repeat_n(b'\t', tabs));
                text.extend_from_slice(format!("#effective:{}", perm_text(effective)).as_bytes());
            }
        }
        text.push(b'\n');
    }
}

fn unsupported(e: &io::Error) -> bool {
    // EOPNOTSUPP is 95 on Linux and Breenix, and 45 (ENOTSUP or EOPNOTSUPP)
    // on macOS and FreeBSD.
    let code = if cfg!(any(target_os = "linux", target_os = "breenix")) { 95 } else { 45 };
    e.raw_os_error() == Some(code)
}

fn child(dir: &Path, name: &OsStr) -> PathBuf {
    let mut bytes = dir.as_os_str().as_bytes().to_vec();
    if bytes.last() != Some(&b'/') {
        bytes.push(b'/');
    }
    bytes.extend_from_slice(name.as_bytes());
    PathBuf::from(OsString::from_vec(bytes))
}

/// The -t form: the access and default ACLs side by side, one row per tag and
/// qualifier, with each permission the mask takes away in capitals.
fn table(access: &Acl, default: &Acl, owner: &str, group: &str, numeric: bool) -> String {
    let mut keys: Vec<(u16, u32)> = access.0.iter().chain(&default.0).map(|e| (e.tag, e.id)).collect();
    keys.sort_by_key(|&(tag, id)| (tag, if matches!(tag, USER | GROUP) { id } else { 0 }));
    keys.dedup();
    let cell = |acl: &Acl, tag, id| -> String {
        let Some(e) = acl.get(tag, id) else { return "   ".into() };
        let mask = acl.mask().filter(|_| e.masked());
        let mut text = String::new();
        for (bit, ch) in [(4, 'r'), (2, 'w'), (1, 'x')] {
            text.push(match (e.perm & bit != 0, mask) {
                (false, _) => '-',
                (true, Some(m)) if m & bit == 0 => ch.to_ascii_uppercase(),
                (true, _) => ch,
            });
        }
        text
    };
    let mut rows = String::new();
    for (tag, id) in keys {
        let (label, name) = match tag {
            USER_OBJ => ("USER", owner.to_owned()),
            USER => ("user", qualifier(USER, id, numeric)),
            GROUP_OBJ => ("GROUP", group.to_owned()),
            GROUP => ("group", qualifier(GROUP, id, numeric)),
            MASK => ("mask", String::new()),
            OTHER => ("other", String::new()),
            _ => continue,
        };
        rows.push_str(&format!("{label:<6} {name:<9} {}  {}\n", cell(access, tag, id), cell(default, tag, id)));
    }
    rows
}
#[cfg(test)]
mod tests;
