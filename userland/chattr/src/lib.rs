//! chattr(1): change inode flags (FS_IOC_GETFLAGS and FS_IOC_SETFLAGS,
//! Breenix need K35). Breenix keeps immutable (i), append-only (a), and
//! no-dump (d), and refuses the others with EOPNOTSUPP; only root changes i
//! and a (ioctl_iflags(2)). -v and -p use FS_IOC_SETVERSION and
//! FS_IOC_FSSETXATTR, which Breenix does not provide yet, so there they
//! report the kernel's refusal. Diagnostics follow e2fsprogs 1.47.2's chattr
//! as observed in the pinned capture image.
#![forbid(unsafe_code)]
use bu_sys::storage::{self, flag};
use std::{
    ffi::{OsStr, OsString},
    fs::File,
    io::{self, Write},
    os::unix::ffi::{OsStrExt, OsStringExt},
    path::Path,
    process::ExitCode,
};

/// The letters chattr(1) may set or clear.
const SETTABLE: &str = "aAcCdDeFijmPsStTux";
/// Flags chattr(1) lists as read-only, which `=` keeps as they are; the
/// extent flag (e) "may not be removed" either.
const KEPT: u32 = flag::ENCRYPT | flag::INDEX | flag::INLINE_DATA | flag::VERITY | flag::EXTENTS;

const USAGE: &str =
    "Usage: chattr [-RVf] [-v VERSION] [-p PROJECT] [+-=FLAGS]... FILE...\n";

const HELP: &str = "Usage: chattr [-RVf] [-v VERSION] [-p PROJECT] [+-=FLAGS]... FILE...
Change the inode flags of each FILE. +LETTERS adds flags, -LETTERS removes
them, and =LETTERS makes them the only flags. Letters: a append only,
A no atime updates, c compressed, C no copy on write, d no dump,
D synchronous directory updates, e extents, F casefold, i immutable,
j data journaling, m don't compress, P project hierarchy, s secure deletion,
S synchronous updates, t no tail merging, T top of directory hierarchy,
u undeletable, x direct access.
  -R          change directories and their contents recursively
  -V          be verbose and print the program version
  -f          suppress most error messages
  -v VERSION  set the version (generation) number
  -p PROJECT  set the project number
      --help     display this help
      --version  display the version
";

#[derive(Default, Debug, PartialEq, Eq)]
pub struct Request {
    pub add: u32,
    pub remove: u32,
    pub set: Option<u32>,
    pub recursive: bool,
    pub verbose: bool,
    pub quiet: bool,
    pub version: Option<u32>,
    pub project: Option<u32>,
    pub files: Vec<OsString>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Refusal {
    /// Print the usage line.
    Usage,
    /// Print the message alone.
    Message(String),
    /// Print the message with the program name, then the usage line.
    Number(String),
}

fn letters(word: &[u8]) -> Option<u32> {
    word.iter().try_fold(0, |acc, &b| {
        if !SETTABLE.contains(b as char) {
            return None;
        }
        lsattr::FLAGS
            .iter()
            .find(|&&(c, _, _)| c == b as char)
            .map(|&(_, bit, _)| acc | bit)
    })
}

fn number(text: Option<&OsString>, what: &str) -> Result<u32, Refusal> {
    let text = text.ok_or(Refusal::Usage)?;
    let s = text.to_str().unwrap_or("");
    let parsed = if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        u32::from_str_radix(hex, 16).ok()
    } else if s.len() > 1 && s.starts_with('0') {
        u32::from_str_radix(&s[1..], 8).ok()
    } else {
        s.parse().ok()
    };
    parsed.ok_or_else(|| Refusal::Number(format!("bad {what} - {}", text.to_string_lossy())))
}

/// Read the options, modes, and files. Modes and options may mix before the
/// first file, as the synopsis shows.
pub fn parse(args: &[OsString]) -> Result<Request, Refusal> {
    let mut r = Request::default();
    let mut i = 0;
    while let Some(arg) = args.get(i) {
        let word = arg.as_bytes();
        match word.first() {
            Some(b'-') if word == b"--" => {
                i += 1;
                break;
            }
            Some(b'-') if word.len() > 1 => {
                let rest = &word[1..];
                if rest == b"v" || rest == b"p" {
                    i += 1;
                    let value = number(args.get(i), if rest == b"v" { "version" } else { "project" })?;
                    if rest == b"v" {
                        r.version = Some(value);
                    } else {
                        r.project = Some(value);
                    }
                } else if rest.iter().all(|b| b"RVf".contains(b)) {
                    for b in rest {
                        match b {
                            b'R' => r.recursive = true,
                            b'V' => r.verbose = true,
                            _ => r.quiet = true,
                        }
                    }
                } else {
                    r.remove |= letters(rest).ok_or(Refusal::Usage)?;
                }
            }
            Some(b'+') if word.len() > 1 => r.add |= letters(&word[1..]).ok_or(Refusal::Usage)?,
            Some(b'=') => {
                let bits = letters(&word[1..]).ok_or(Refusal::Usage)?;
                r.set = Some(r.set.unwrap_or(0) | bits);
            }
            _ => break,
        }
        i += 1;
    }
    r.files = args[i..].to_vec();
    if r.set.is_some() && (r.add | r.remove) != 0 {
        return Err(Refusal::Message("= is incompatible with - and +".into()));
    }
    if r.add & r.remove != 0 {
        return Err(Refusal::Message("Can't both set and unset same flag.".into()));
    }
    if r.files.is_empty() {
        return Err(Refusal::Usage);
    }
    if r.set.is_none() && r.add | r.remove == 0 && r.version.is_none() && r.project.is_none() {
        return Err(Refusal::Message("Must use '-v', =, - or +".into()));
    }
    Ok(r)
}

/// The flags a file gets.
pub fn apply(r: &Request, old: u32) -> u32 {
    match r.set {
        Some(set) => set | (old & KEPT),
        None => (old & !r.remove) | r.add,
    }
}

/// The host this build runs on, as host_keeps names it.
const HOST: &str = if cfg!(target_os = "macos") {
    "macos"
} else if cfg!(target_os = "freebsd") {
    "freebsd"
} else if cfg!(target_os = "breenix") {
    "breenix"
} else {
    "linux"
};

/// Refuse a request naming a letter the host cannot keep, whether it adds,
/// removes, or sets it: macOS and FreeBSD map only d, i, and a to st_flags,
/// and Breenix keeps only those three (chattr(1), HOSTS). A removal reaches
/// no kernel check on its own: `-A +d` on a file without A asks for the
/// same flags as `+d`, so it would otherwise succeed. Linux takes any
/// letter and leaves the refusal to the filesystem. EOPNOTSUPP is 102 on
/// macOS, 45 on FreeBSD (the libc crate's apple and freebsdlike bindings),
/// and 95 on Breenix, which uses Linux's numbers.
fn host_keeps(r: &Request, host: &str) -> io::Result<()> {
    const KEPT_BY_HOST: u32 = flag::NODUMP | flag::IMMUTABLE | flag::APPEND;
    let unsupported = match host {
        "macos" => 102,
        "freebsd" => 45,
        "breenix" => 95,
        _ => return Ok(()),
    };
    if (r.add | r.remove | r.set.unwrap_or(0)) & !KEPT_BY_HOST != 0 {
        return Err(io::Error::from_raw_os_error(unsupported));
    }
    Ok(())
}

struct Changer {
    request: Request,
    failed: bool,
}

impl Changer {
    fn fail(&mut self, error: &io::Error, doing: &str, path: &OsStr) {
        self.failed = true;
        if !self.request.quiet {
            lsattr::report("chattr", error, doing, path);
        }
    }

    fn operand(&mut self, path: &OsStr) -> io::Result<()> {
        let meta = match std::fs::symlink_metadata(path) {
            Ok(m) => m,
            Err(e) => {
                self.fail(&e, "while trying to stat", path);
                return Ok(());
            }
        };
        if meta.file_type().is_symlink() {
            // A link has no flags; the reference leaves named links alone.
            return Ok(());
        }
        let top = bu_sys::Entry { parent: None, name: Path::new(path) };
        self.entry(&top, path)
    }

    /// Change one entry, opened without following a link, and with -R the
    /// entries under it. -R walks by open directory, never by path, so a
    /// directory swapped for a link mid-walk cannot lead it out of the tree.
    fn entry(&mut self, entry: &bu_sys::Entry<'_>, shown: &OsStr) -> io::Result<()> {
        let file = match entry.open_read_nofollow() {
            Ok(f) => f,
            // An entry that is (or has become) a link is left alone.
            Err(_) if entry.status().is_ok_and(|s| s.st_mode & 0o170000 == 0o120000) => {
                return Ok(());
            }
            Err(e) => {
                self.fail(&e, "while trying to open", shown);
                return Ok(());
            }
        };
        self.change(&file, shown)?;
        if self.request.recursive && file.metadata().is_ok_and(|m| m.is_dir()) {
            self.directory(&file, shown)?;
        }
        Ok(())
    }

    fn directory(&mut self, dir: &File, shown: &OsStr) -> io::Result<()> {
        let names = match bu_sys::directory_names(dir) {
            Ok(n) => n,
            Err(e) => {
                self.fail(&e, "while reading directory", shown);
                return Ok(());
            }
        };
        for name in names {
            let mut path = shown.as_bytes().to_vec();
            path.push(b'/');
            path.extend_from_slice(name.as_bytes());
            let child = bu_sys::Entry { parent: Some(dir), name: Path::new(&name) };
            self.entry(&child, &OsString::from_vec(path))?;
        }
        Ok(())
    }

    fn change(&mut self, file: &File, path: &OsStr) -> io::Result<()> {
        let r = &self.request;
        if r.set.is_some() || r.add | r.remove != 0 {
            if let Err(e) = host_keeps(r, HOST) {
                self.fail(&e, "while setting flags on", path);
                return Ok(());
            }
            let old = match storage::flags(file) {
                Ok(f) => f,
                Err(e) => {
                    self.fail(&e, "while reading flags on", path);
                    return Ok(());
                }
            };
            let new = apply(r, old);
            if let Err(e) = storage::set_flags(file, new) {
                self.fail(&e, "while setting flags on", path);
                return Ok(());
            }
            if self.request.verbose {
                let mut out = bu_sys::Stdout;
                out.write_all(b"Flags of ")?;
                out.write_all(path.as_bytes())?;
                writeln!(out, " set as {}", lsattr::short(new))?;
            }
        }
        if let Some(version) = self.request.version {
            if let Err(e) = storage::set_version(file, version) {
                self.fail(&e, "while setting version on", path);
                return Ok(());
            }
            if self.request.verbose {
                let mut out = bu_sys::Stdout;
                out.write_all(b"Version of ")?;
                out.write_all(path.as_bytes())?;
                writeln!(out, " set as {version}")?;
            }
        }
        if let Some(project) = self.request.project {
            if let Err(e) = storage::set_project(file, project) {
                self.fail(&e, "while setting project on", path);
                return Ok(());
            }
            if self.request.verbose {
                let mut out = bu_sys::Stdout;
                out.write_all(b"Project of ")?;
                out.write_all(path.as_bytes())?;
                writeln!(out, " set as {project}")?;
            }
        }
        Ok(())
    }
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let diag = bu_diag::Diagnostics("chattr");
    let args: Vec<_> = argv.skip(1).collect();
    match args.first().map(|a| a.as_bytes()) {
        Some(b"--help") => return diag.help(HELP, 0),
        Some(b"--version") => return diag.version(env!("CARGO_PKG_VERSION"), 0),
        _ => {}
    }
    let request = match parse(&args) {
        Ok(r) => r,
        Err(Refusal::Usage) => {
            let _ = io::stderr().write_all(USAGE.as_bytes());
            return ExitCode::FAILURE;
        }
        Err(Refusal::Message(m)) => {
            let _ = writeln!(io::stderr(), "{m}");
            return ExitCode::FAILURE;
        }
        Err(Refusal::Number(m)) => {
            let _ = write!(io::stderr(), "chattr: {m}\n\n{USAGE}");
            return ExitCode::FAILURE;
        }
    };
    if request.verbose {
        let _ = writeln!(
            io::stderr(),
            "{}",
            bu_diag::version_line("chattr", env!("CARGO_PKG_VERSION"))
        );
    }
    let files = request.files.clone();
    let mut changer = Changer {
        request,
        failed: false,
    };
    for file in &files {
        if let Err(e) = changer.operand(file) {
            return diag.finish(Err(e), 1);
        }
    }
    ExitCode::from(u8::from(changer.failed))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(words: &[&str]) -> Vec<OsString> {
        words.iter().map(OsString::from).collect()
    }

    #[test]
    fn modes_and_options_mix_before_the_files() {
        let r = parse(&args(&["-V", "+d", "-A", "-R", "f", "+i"])).unwrap();
        assert_eq!(r.add, flag::NODUMP);
        assert_eq!(r.remove, flag::NOATIME);
        assert!(r.verbose && r.recursive && !r.quiet);
        assert_eq!(r.files, args(&["f", "+i"]));
        let r = parse(&args(&["-v", "0x10", "-p", "017", "f"])).unwrap();
        assert_eq!((r.version, r.project), (Some(16), Some(15)));
    }

    #[test]
    fn refusals() {
        assert_eq!(parse(&args(&["+q", "f"])), Err(Refusal::Usage));
        assert_eq!(parse(&args(&["+d"])), Err(Refusal::Usage));
        assert_eq!(
            parse(&args(&["f"])),
            Err(Refusal::Message("Must use '-v', =, - or +".into()))
        );
        assert_eq!(
            parse(&args(&["=d", "+i", "f"])),
            Err(Refusal::Message("= is incompatible with - and +".into()))
        );
        assert_eq!(
            parse(&args(&["-p", "x", "f"])),
            Err(Refusal::Number("bad project - x".into()))
        );
        assert_eq!(parse(&args(&["-v", "1"])), Err(Refusal::Usage));
    }

    #[test]
    fn equals_keeps_the_read_only_flags() {
        let r = parse(&args(&["=i", "f"])).unwrap();
        assert_eq!(
            apply(&r, flag::EXTENTS | flag::NODUMP),
            flag::EXTENTS | flag::IMMUTABLE
        );
        let r = parse(&args(&["+a", "-d", "f"])).unwrap();
        assert_eq!(apply(&r, flag::NODUMP), flag::APPEND);
    }

    // Breenix keeps only d, i, and a. A removal of another letter, even
    // beside a kept one, leaves the kernel nothing to refuse (-A on a file
    // without A sets the flags +d alone would), so chattr refuses it first.
    #[test]
    fn hosts_refuse_letters_they_cannot_keep() {
        let refused = |words: &[&str], host| {
            host_keeps(&parse(&args(words)).unwrap(), host).map_err(|e| e.raw_os_error())
        };
        assert_eq!(refused(&["-A", "+d", "f"], "breenix"), Err(Some(95)));
        assert_eq!(refused(&["-A", "f"], "breenix"), Err(Some(95)));
        assert_eq!(refused(&["=dA", "f"], "breenix"), Err(Some(95)));
        assert_eq!(refused(&["-a", "+d", "f"], "breenix"), Ok(()));
        assert_eq!(refused(&["=di", "f"], "breenix"), Ok(()));
        assert_eq!(refused(&["-A", "f"], "macos"), Err(Some(102)));
        assert_eq!(refused(&["-A", "f"], "freebsd"), Err(Some(45)));
        assert_eq!(refused(&["-A", "f"], "linux"), Ok(()));
    }
}
