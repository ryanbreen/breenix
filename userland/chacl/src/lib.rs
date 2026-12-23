//! chacl(1): set, remove, or list the access and default ACLs of files, in
//! the IRIX command's form.
//!
//! Unlike setfacl, chacl always writes the ACL attribute, so a filesystem
//! or host that keeps no ACL refuses every change and every listing, as
//! acl_get_file(3) and acl_set_file(3) report it. Each failure adds one to
//! the exit status.
#![forbid(unsafe_code)]
use bu_acl::{from_text, short_text, Acl};
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io::{self, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const NAME: &str = "chacl";
const USAGE: &str = "Usage:
\tchacl acl pathname...
\tchacl -b acl dacl pathname...
\tchacl -d dacl pathname...
\tchacl -R pathname...
\tchacl -D pathname...
\tchacl -B pathname...
\tchacl -l pathname...\t[not IRIX compatible]
\tchacl -r pathname...\t[not IRIX compatible]
";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Set,
    Both,
    Default,
    RemoveAccess,
    RemoveDefault,
    RemoveBoth,
    List,
}

struct Run<'a> {
    out: &'a mut dyn Write,
    err: &'a mut dyn Write,
    failures: u32,
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let args: Vec<OsString> = argv.skip(1).collect();
    let stdout = io::stdout();
    let mut out = io::BufWriter::new(stdout.lock());
    let status = run(&args, &mut out, &mut io::stderr());
    let _ = out.flush();
    ExitCode::from(status)
}

fn usage(err: &mut dyn Write) -> u8 {
    let _ = err.write_all(USAGE.as_bytes());
    1
}

pub fn run(args: &[OsString], out: &mut dyn Write, err: &mut dyn Write) -> u8 {
    // The IRIX command has no long options; these two are Wonderland's.
    match args.first().map(|a| a.as_bytes()) {
        Some(b"--help") => {
            let _ = write!(out, "{}\n{USAGE}\nSee chacl(1).\n", bu_diag::version_line(NAME, env!("CARGO_PKG_VERSION")));
            return 0;
        }
        Some(b"--version") => {
            let _ = writeln!(out, "{}", bu_diag::version_line(NAME, env!("CARGO_PKG_VERSION")));
            return 0;
        }
        _ => {}
    }
    let mut mode: Option<Mode> = None;
    let mut recursive = false;
    let mut operands: Vec<&OsStr> = Vec::new();
    let mut words = args.iter();
    while let Some(word) = words.next() {
        let bytes = word.as_bytes();
        if bytes == b"--" {
            operands.extend(words.by_ref().map(OsString::as_os_str));
            break;
        }
        if bytes.len() < 2 || bytes[0] != b'-' {
            operands.push(word);
            continue;
        }
        for &flag in &bytes[1..] {
            let this = match flag {
                b'b' => Mode::Both,
                b'd' => Mode::Default,
                b'R' => Mode::RemoveAccess,
                b'D' => Mode::RemoveDefault,
                b'B' => Mode::RemoveBoth,
                b'l' => Mode::List,
                b'r' => {
                    recursive = true;
                    continue;
                }
                _ => {
                    let _ = err.write_all(format!("{NAME}: invalid option -- '").as_bytes());
                    let _ = err.write_all(&[flag]);
                    let _ = err.write_all(b"'\n");
                    return usage(err);
                }
            };
            if mode.is_some_and(|m| m != this) {
                return usage(err);
            }
            mode = Some(this);
        }
    }
    let mode = mode.unwrap_or(Mode::Set);
    let texts = match mode {
        Mode::Both => 2,
        Mode::Set | Mode::Default => 1,
        _ => 0,
    };
    // -r reads its ACL before it looks for a path.
    let least = if recursive { texts } else { texts + 1 };
    if operands.len() < least.max(1) || (recursive && !matches!(mode, Mode::Set | Mode::Both | Mode::Default)) {
        return usage(err);
    }
    let (texts, paths) = operands.split_at(texts);
    let mut acls = Vec::new();
    for text in texts {
        let Some(mut acl) = from_text(text.as_bytes()) else {
            let _ = err.write_all(format!("{NAME}: ").as_bytes());
            let _ = err.write_all(text.as_bytes());
            let _ = err.write_all(b" - Invalid argument\n");
            return 1;
        };
        acl.sort();
        if let Err((problem, at)) = acl.check() {
            // The reference names every list it refuses an access ACL.
            let _ = err.write_all(format!("{NAME}: access ACL '").as_bytes());
            let _ = err.write_all(text.as_bytes());
            let _ = writeln!(err, "': {} at entry {at}", problem.text());
            return 1;
        }
        acls.push(acl);
    }
    let (access, default) = match mode {
        Mode::Set => (acls.first(), None),
        Mode::Both => (acls.first(), acls.get(1)),
        Mode::Default => (None, acls.first()),
        _ => (None, None),
    };
    let mut run = Run { out, err, failures: 0 };
    for path in paths {
        let path = Path::new(path);
        match mode {
            Mode::List => run.list(path),
            Mode::RemoveAccess => run.remove(path, false),
            Mode::RemoveDefault => run.remove(path, true),
            Mode::RemoveBoth => {
                run.remove(path, false);
                run.remove(path, true);
            }
            _ if recursive => run.recurse(path, access, default),
            _ => run.set(path, access, default),
        }
    }
    run.failures.min(255) as u8
}

impl Run<'_> {
    fn fail(&mut self, before: &str, path: &Path, after: &str, e: &io::Error) {
        let _ = self.err.write_all(format!("{NAME}: {before}").as_bytes());
        let _ = self.err.write_all(path.as_os_str().as_bytes());
        let _ = writeln!(self.err, "{after}: {}", bu_diag::file_error(e));
        self.failures += 1;
    }

    fn set(&mut self, path: &Path, access: Option<&Acl>, default: Option<&Acl>) {
        if let Some(acl) = access {
            if let Err(e) = bu_sys::acl::set(path, false, true, &acl.encode()) {
                self.fail("cannot set access acl on \"", path, "\"", &e);
            }
        }
        if let Some(acl) = default {
            if let Err(e) = bu_sys::acl::set(path, true, true, &acl.encode()) {
                self.fail("cannot set default acl on \"", path, "\"", &e);
            }
        }
    }

    /// Write the ACLs through a file the walk opened.
    fn set_open(&mut self, file: &File, path: &Path, access: Option<&Acl>, default: Option<&Acl>) {
        if let Some(acl) = access {
            if let Err(e) = bu_sys::acl::set_open(file, false, &acl.encode()) {
                self.fail("cannot set access acl on \"", path, "\"", &e);
            }
        }
        if let Some(acl) = default {
            if let Err(e) = bu_sys::acl::set_open(file, true, &acl.encode()) {
                self.fail("cannot set default acl on \"", path, "\"", &e);
            }
        }
    }

    /// -r: the entries of a directory first, depth first, then the file
    /// itself. The named file is followed if it is a link. Below it, each
    /// entry is looked up in the directory the walk opened and opened
    /// without following a link, and every write goes to the file opened,
    /// so a link, even one put in the place of a directory during the walk,
    /// is neither entered nor written through, and the walk never changes a
    /// file outside the tree. A directory that cannot be read is reported and
    /// left as it is.
    fn recurse(&mut self, path: &Path, access: Option<&Acl>, default: Option<&Acl>) {
        let top = bu_sys::Entry { parent: None, name: path };
        match top.open_component(true) {
            Ok(dir) => {
                if self.walk(&dir, path, access, default) {
                    self.set_open(&dir, path, access, default);
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotADirectory => self.set(path, access, default),
            Err(e) => {
                self.opendir_failed(&e);
                // A missing file also fails each ACL, as the reference
                // reports it.
                if e.kind() == io::ErrorKind::NotFound {
                    self.set(path, access, default);
                }
            }
        }
    }

    /// False when the directory could not be read.
    fn walk(&mut self, dir: &File, path: &Path, access: Option<&Acl>, default: Option<&Acl>) -> bool {
        let names = match bu_sys::directory_names(dir) {
            Ok(names) => names,
            Err(e) => {
                self.opendir_failed(&e);
                return false;
            }
        };
        for name in names {
            let shown = child(path, &name);
            let entry = bu_sys::Entry { parent: Some(dir), name: Path::new(&name) };
            let opened = match entry.status() {
                Ok(status) if status.is_symlink() => continue,
                Ok(status) if status.is_dir() => match entry.open_directory() {
                    Ok(sub) => {
                        if !self.walk(&sub, &shown, access, default) {
                            continue;
                        }
                        Ok(sub)
                    }
                    Err(e) => {
                        self.opendir_failed(&e);
                        continue;
                    }
                },
                Ok(_) => entry.open_read_nofollow(),
                Err(e) => Err(e),
            };
            match opened {
                Ok(file) => self.set_open(&file, &shown, access, default),
                Err(e) if access.is_some() => self.fail("cannot set access acl on \"", &shown, "\"", &e),
                Err(e) => self.fail("cannot set default acl on \"", &shown, "\"", &e),
            }
        }
        true
    }

    fn opendir_failed(&mut self, e: &io::Error) {
        let _ = writeln!(self.err, "{NAME}: opendir failed: {}", bu_diag::file_error(e));
        self.failures += 1;
    }

    fn remove(&mut self, path: &Path, default: bool) {
        if let Err(e) = bu_sys::acl::remove(path, default, true) {
            let what = if default { "default" } else { "access" };
            self.fail(&format!("error removing {what} acl on \""), path, "\"", &e);
        }
    }

    fn list(&mut self, path: &Path) {
        let access = match bu_sys::acl::get(path, false, true) {
            Ok(Some(bytes)) => Acl::decode(&bytes).ok_or_else(|| io::Error::from_raw_os_error(22)),
            Ok(None) => fs::metadata(path).map(|m| Acl::from_mode(m.mode())),
            Err(e) => Err(e),
        };
        let access = match access {
            Ok(acl) => acl,
            Err(e) => return self.fail("cannot get access ACL on '", path, "'", &e),
        };
        let default = if fs::metadata(path).is_ok_and(|m| m.is_dir()) {
            match bu_sys::acl::get(path, true, true) {
                Ok(Some(bytes)) => Acl::decode(&bytes).unwrap_or_default(),
                Ok(None) => Acl::default(),
                Err(e) => return self.fail("cannot get default ACL on '", path, "'", &e),
            }
        } else {
            Acl::default()
        };
        let mut line = path.as_os_str().as_bytes().to_vec();
        line.extend_from_slice(listing(&access, &default).as_bytes());
        let _ = self.out.write_all(&line);
    }
}

/// -l's form after the name: ` [access]`, or ` [access/default]` for a
/// directory with a default ACL.
fn listing(access: &Acl, default: &Acl) -> String {
    if default.0.is_empty() {
        format!(" [{}]\n", short_text(access, "", false))
    } else {
        format!(" [{}/{}]\n", short_text(access, "", false), short_text(default, "", false))
    }
}

fn child(dir: &Path, name: &OsStr) -> PathBuf {
    let mut bytes = dir.as_os_str().as_bytes().to_vec();
    if bytes.last() != Some(&b'/') {
        bytes.push(b'/');
    }
    bytes.extend_from_slice(name.as_bytes());
    PathBuf::from(OsString::from_vec(bytes))
}

#[cfg(test)]
mod tests;
