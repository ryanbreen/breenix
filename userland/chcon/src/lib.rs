//! chcon(1): change the SELinux security context of files.
//!
//! A file's context is its `security.selinux` extended attribute (xattr(7)),
//! `USER:ROLE:TYPE[:RANGE]` with a terminating NUL. Without SELinux, the
//! kernel stores that attribute like any other in the security namespace,
//! and writing it needs CAP_SYS_ADMIN, so an unprivileged caller is refused
//! with EPERM. Breenix has no SELinux and keeps the same rule. Hosts other
//! than Linux and Breenix have no such attribute: files there read as
//! unlabeled, and setting a context is not supported.
#![forbid(unsafe_code)]
use bu_opt::{Arg::*, Spec};
use bu_quote::{diagnostic, locale};
use std::{
    ffi::{OsStr, OsString},
    fs,
    io::{self, Write},
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
    process::ExitCode,
};

const NAME: &str = "chcon";
const HELP: &str = "Usage: chcon [OPTION]... CONTEXT FILE...
  or:  chcon [OPTION]... [-u USER] [-r ROLE] [-l RANGE] [-t TYPE] FILE...
  or:  chcon [OPTION]... --reference=RFILE FILE...
Change the SELinux security context of each FILE to CONTEXT, or change the
parts of it that -u, -r, -t, and -l name, or copy RFILE's context.

      --dereference      affect the file a symbolic link names (the default)
  -h, --no-dereference   affect symbolic links themselves
  -u, --user=USER        set the user part of the context
  -r, --role=ROLE        set the role part
  -t, --type=TYPE        set the type part
  -l, --range=RANGE      set the range part
      --reference=RFILE  use RFILE's context
      --no-preserve-root  do not treat '/' specially (the default)
      --preserve-root    refuse to operate recursively on '/'
  -R, --recursive        operate on directories and their contents
  -v, --verbose          name each file processed
      --help             show this help and exit
      --version          show the version and exit

With -R, -H follows a symbolic link to a directory given on the command line,
-L follows every one, and -P (the default) follows none.
";
/// The attribute that holds a file's context.
#[cfg(any(target_os = "linux", target_os = "breenix"))]
const ATTRIBUTE: &[u8] = b"security.selinux";

/// Where contexts are read and written.
pub trait Labels {
    /// The context of `path`, without its NUL, or None if it has none.
    fn get(&mut self, path: &Path, follow: bool) -> io::Result<Option<Vec<u8>>>;
    /// Give `path` this context.
    fn set(&mut self, path: &Path, follow: bool, context: &[u8]) -> io::Result<()>;
}

struct Attributes;
#[cfg(any(target_os = "linux", target_os = "breenix"))]
impl Labels for Attributes {
    fn get(&mut self, path: &Path, follow: bool) -> io::Result<Option<Vec<u8>>> {
        const ENODATA: i32 = 61; // Linux and Breenix
        const ENOTSUP: i32 = 95; // EOPNOTSUPP on Linux and Breenix
        let mut buf = vec![0; 4096];
        let n = match bu_xattr::native::get(path, !follow, ATTRIBUTE, &mut buf) {
            Ok(n) => n,
            Err(e) if matches!(e.raw_os_error(), Some(ENODATA | ENOTSUP)) => {
                return Ok(None);
            }
            Err(e) => return Err(e),
        };
        buf.truncate(n);
        if buf.last() == Some(&0) {
            buf.pop();
        }
        Ok(Some(buf))
    }
    fn set(&mut self, path: &Path, follow: bool, context: &[u8]) -> io::Result<()> {
        let value = [context, b"\0"].concat();
        bu_xattr::native::set(path, !follow, ATTRIBUTE, &value)
    }
}
#[cfg(not(any(target_os = "linux", target_os = "breenix")))]
impl Labels for Attributes {
    fn get(&mut self, path: &Path, follow: bool) -> io::Result<Option<Vec<u8>>> {
        // A file that exists has no context; one that does not is an error.
        if follow { fs::metadata(path) } else { fs::symlink_metadata(path) }.map(|_| None)
    }
    fn set(&mut self, _: &Path, _: bool, _: &[u8]) -> io::Result<()> {
        Err(io::Error::from_raw_os_error(45)) // ENOTSUP on macOS and FreeBSD
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Traverse {
    /// -H: follow symbolic links on the command line.
    Command,
    /// -L: follow every symbolic link.
    All,
    /// -P: follow none.
    None,
}

/// What to give each file.
enum Change<'a> {
    Whole(Vec<u8>),
    Parts { user: Option<&'a [u8]>, role: Option<&'a [u8]>, kind: Option<&'a [u8]>, range: Option<&'a [u8]> },
}

struct Job<'a> {
    change: Change<'a>,
    verbose: bool,
    traverse: Traverse,
    /// Without -R: whether to affect what a symbolic link names.
    follow: bool,
    recursive: bool,
    /// With --preserve-root, the device and inode of '/'.
    root: Option<(u64, u64)>,
    /// The directories the walk is inside, so that a link back to one
    /// is not entered again.
    ancestors: Vec<(u64, u64)>,
    labels: &'a mut dyn Labels,
    failed: bool,
}

fn usage(err: &mut dyn Write, reason: impl std::fmt::Display) -> u8 {
    let _ = writeln!(err, "{NAME}: {reason}\nTry '{NAME} --help' for more information.");
    1
}

fn shown(path: &Path) -> String {
    diagnostic(path.as_os_str())
}

/// The context with the named parts replaced, or the message that refuses it.
fn combine(current: &[u8], parts: [(&str, Option<&[u8]>); 4]) -> Result<Vec<u8>, String> {
    let text = OsStr::from_bytes(current);
    let mut fields: Vec<&[u8]> = current.splitn(4, |&b| b == b':').collect();
    if fields.len() < 3 {
        return Err(format!("failed to create security context: {}: Invalid argument", locale(text)));
    }
    for (i, (part, value)) in parts.into_iter().enumerate() {
        let Some(value) = value else { continue };
        // The range may hold colons of its own; the other parts may not.
        if i < 3 && value.contains(&b':') {
            return Err(format!(
                "failed to set {part} security context component to {}: Invalid argument",
                locale(OsStr::from_bytes(value))
            ));
        }
        if i < fields.len() {
            fields[i] = value;
        } else {
            fields.push(value);
        }
    }
    Ok(fields.join(&b':'))
}

impl Job<'_> {
    fn fail(&mut self, err: &mut dyn Write, text: impl std::fmt::Display) {
        let _ = writeln!(err, "{NAME}: {text}");
        self.failed = true;
    }

    /// Change one file. `named` is the path shown by -v; `access` is the
    /// one diagnostics name.
    fn change(&mut self, path: &Path, access: &Path, follow: bool, out: &mut dyn Write, err: &mut dyn Write) {
        if self.verbose {
            let _ = writeln!(out, "changing security context of {}", shown(path));
        }
        let context = match &self.change {
            Change::Whole(context) => context.clone(),
            Change::Parts { user, role, kind, range } => {
                let parts = [("user", *user), ("role", *role), ("type", *kind), ("range", *range)];
                match self.labels.get(path, follow) {
                    Ok(Some(current)) => match combine(&current, parts) {
                        Ok(context) => context,
                        Err(text) => return self.fail(err, text),
                    },
                    Ok(None) | Err(_) => {
                        return self.fail(err, format_args!("can't apply partial context to unlabeled file {}", shown(access)))
                    }
                }
            }
        };
        if let Err(e) = self.labels.set(path, follow, &context) {
            let text = locale(OsStr::from_bytes(&context));
            self.fail(err, format_args!("failed to change context of {} to {text}: {}", shown(access), bu_diag::file_error(&e)));
        }
    }

    /// Change a tree, its contents first, as fts(3) visits it after its
    /// children.
    fn walk(&mut self, path: &Path, access: &Path, top: bool, out: &mut dyn Write, err: &mut dyn Write) {
        let follow = self.traverse == Traverse::All || (top && self.traverse == Traverse::Command);
        let meta = if follow { fs::metadata(path) } else { fs::symlink_metadata(path) };
        let meta = match meta {
            Ok(meta) => meta,
            Err(e) => return self.fail(err, format_args!("cannot access {}: {}", shown(access), bu_diag::file_error(&e))),
        };
        let id = (meta.dev(), meta.ino());
        if meta.is_dir() && self.root == Some(id) {
            // Below the operands, a link with -L or a mount can reach '/'.
            return self.refuse_root(path, access, err);
        }
        // A directory the walk is already inside is changed but not
        // entered again.
        if meta.is_dir() && !self.ancestors.contains(&id) {
            self.ancestors.push(id);
            match fs::read_dir(path) {
                Ok(entries) => {
                    for entry in entries {
                        match entry {
                            Ok(entry) => {
                                let child = path.join(entry.file_name());
                                // fts(3) enters each directory unless it follows
                                // every link, so diagnostics name the entry alone.
                                let child_access =
                                    if self.traverse == Traverse::All { child.clone() } else { PathBuf::from(entry.file_name()) };
                                self.walk(&child, &child_access, false, out, err);
                            }
                            Err(e) => self.fail(err, format_args!("cannot read directory {}: {}", shown(access), bu_diag::file_error(&e))),
                        }
                    }
                }
                Err(e) => self.fail(err, format_args!("cannot read directory {}: {}", shown(access), bu_diag::file_error(&e))),
            }
            self.ancestors.pop();
        }
        // -H and -L affect what a link names; -P affects the link.
        let follow_change = self.traverse != Traverse::None;
        if follow_change && !follow && meta.file_type().is_symlink() && self.root.is_some() {
            // Under -H the walk saw the link below the operands, but the
            // change reaches what it names, which can be '/'.
            if fs::metadata(path).is_ok_and(|target| target.is_dir() && self.root == Some((target.dev(), target.ino()))) {
                return self.refuse_root(path, access, err);
            }
        }
        self.change(path, access, follow_change, out, err);
    }

    /// Refuse '/' under --preserve-root: it is neither entered nor changed.
    fn refuse_root(&mut self, path: &Path, access: &Path, err: &mut dyn Write) {
        let same = if path == Path::new("/") { String::new() } else { " (same as '/')".into() };
        self.fail(err, format_args!("it is dangerous to operate recursively on {}{same}", shown(access)));
        self.fail(err, "use --no-preserve-root to override this failsafe");
    }

    fn file(&mut self, path: &Path, preserve_root: bool, out: &mut dyn Write, err: &mut dyn Write) {
        if self.recursive {
            if preserve_root && fs::canonicalize(path).is_ok_and(|p| p == Path::new("/")) {
                return self.refuse_root(path, path, err);
            }
            return self.walk(path, path, true, out, err);
        }
        let meta = if self.follow { fs::metadata(path) } else { fs::symlink_metadata(path) };
        if let Err(e) = meta {
            return self.fail(err, format_args!("cannot access {}: {}", shown(path), bu_diag::file_error(&e)));
        }
        self.change(path, path, self.follow, out, err);
    }
}

pub fn run(args: &[OsString], labels: &mut dyn Labels, out: &mut dyn Write, err: &mut dyn Write) -> u8 {
    let table = [
        Spec::new("dereference", None, Flag),
        Spec::new("no-dereference", Some('h'), Flag),
        Spec::new("user", Some('u'), Required),
        Spec::new("role", Some('r'), Required),
        Spec::new("type", Some('t'), Required),
        Spec::new("range", Some('l'), Required),
        Spec::new("reference", None, Required),
        Spec::new("no-preserve-root", None, Flag),
        Spec::new("preserve-root", None, Flag),
        Spec::new("recursive", Some('R'), Flag),
        Spec::short_only("H", 'H'),
        Spec::short_only("L", 'L'),
        Spec::short_only("P", 'P'),
        Spec::new("verbose", Some('v'), Flag),
        Spec::new("help", None, Flag),
        Spec::new("version", None, Flag),
    ];
    let (parsed, result) = bu_opt::getopt_partial(&table, args);
    let (mut user, mut role, mut kind, mut range, mut reference) = (None, None, None, None, None);
    let (mut dereference, mut preserve_root, mut recursive, mut verbose) = (None, false, false, false);
    let mut traverse = Traverse::None;
    for option in &parsed.options {
        let value = option.value.map(OsStr::as_bytes);
        match option.name {
            "help" => {
                let _ = out.write_all(HELP.as_bytes());
                return 0;
            }
            "version" => {
                let _ = writeln!(out, "{}", bu_diag::version_line(NAME, env!("CARGO_PKG_VERSION")));
                return 0;
            }
            "dereference" => dereference = Some(true),
            "no-dereference" => dereference = Some(false),
            "user" => user = value,
            "role" => role = value,
            "type" => kind = value,
            "range" => range = value,
            "reference" => reference = option.value,
            "no-preserve-root" => preserve_root = false,
            "preserve-root" => preserve_root = true,
            "recursive" => recursive = true,
            "H" => traverse = Traverse::Command,
            "L" => traverse = Traverse::All,
            "P" => traverse = Traverse::None,
            _ => verbose = true,
        }
    }
    if let Err(reason) = result {
        return usage(err, reason.to_string_lossy());
    }
    if recursive && traverse == Traverse::None && dereference == Some(true) {
        let _ = writeln!(err, "{NAME}: -R --dereference requires either -H or -L");
        return 1;
    }
    // -h with -H or -L would change links that the walk follows.
    if recursive && traverse != Traverse::None && dereference == Some(false) {
        let _ = writeln!(err, "{NAME}: -R -h requires -P");
        return 1;
    }
    let parts = user.is_some() || role.is_some() || kind.is_some() || range.is_some();
    if parts && reference.is_some() {
        return usage(err, "conflicting security context specifiers given");
    }
    let mut operands = parsed.operands.iter().copied();
    let whole = if parts || reference.is_some() { None } else { operands.next() };
    let files: Vec<&OsStr> = operands.collect();
    if files.is_empty() {
        return match whole {
            Some(context) => usage(err, format_args!("missing operand after {}", locale(context))),
            None => usage(err, "missing operand"),
        };
    }
    let change = if let Some(reference) = reference {
        match labels.get(Path::new(reference), true) {
            Ok(Some(context)) => Change::Whole(context),
            Ok(None) => {
                // ENODATA's text on Linux and Breenix.
                let _ = writeln!(err, "{NAME}: failed to get security context of {}: No data available", diagnostic(reference));
                return 1;
            }
            Err(e) => {
                let _ = writeln!(err, "{NAME}: failed to get security context of {}: {}", diagnostic(reference), bu_diag::file_error(&e));
                return 1;
            }
        }
    } else if let Some(context) = whole {
        Change::Whole(context.as_bytes().to_vec())
    } else {
        Change::Parts { user, role, kind, range }
    };
    let root = if preserve_root { fs::metadata("/").ok().map(|m| (m.dev(), m.ino())) } else { None };
    let mut job = Job {
        change,
        verbose,
        traverse,
        follow: dereference.unwrap_or(true),
        recursive,
        root,
        ancestors: Vec::new(),
        labels,
        failed: false,
    };
    for file in files {
        job.file(Path::new(file), preserve_root, out, err);
    }
    u8::from(job.failed)
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    bu_sys::restore_sigpipe();
    let args: Vec<_> = argv.skip(1).collect();
    let status = run(&args, &mut Attributes, &mut io::stdout().lock(), &mut io::stderr().lock());
    if io::stdout().flush().is_err() {
        return ExitCode::FAILURE;
    }
    status.into()
}

#[cfg(test)]
mod tests;
