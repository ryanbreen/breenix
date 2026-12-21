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
    Spec::new("all", Some('a'), Arg::Flag),
    Spec::new("types", Some('t'), Arg::Required),
    Spec::new("options", Some('o'), Arg::Required),
    Spec::new("bind", Some('B'), Arg::Flag),
    Spec::new("move", Some('M'), Arg::Flag),
    Spec::new("fake", Some('f'), Arg::Flag),
    Spec::new("verbose", Some('v'), Arg::Flag),
    Spec::new("fstab", Some('T'), Arg::Required),
    Spec::new("read-only", Some('r'), Arg::Flag),
    Spec::new("ro", None, Arg::Flag),
    Spec::new("read-write", None, Arg::Flag),
    Spec::new("rw", Some('w'), Arg::Flag),
    Spec::new("no-canonicalize", Some('c'), Arg::Flag),
    Spec::new("no-mtab", Some('n'), Arg::Flag),
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
];
const HELP: &str = "Usage: mount [-t TYPE] [-o OPTIONS] [SOURCE] [TARGET]
With no operands, list mounted filesystems.
  -a, --all          Attach automatic entries from fstab
  -T, --fstab FILE   Read this configuration instead
  -t, --types LIST   Set the type or filter the table
  -o, --options LIST  Set comma-separated flags and filesystem options
  -B, --bind         Attach an existing file or directory elsewhere
  -M, --move         Relocate a mount
  -r, --read-only    Request read-only access
  -w, --rw           Request writable access
  -c, --no-canonicalize  Keep operand paths as given
  -f, --fake         Plan without changing the mount table
  -n, --no-mtab      Leave the userspace mount table alone
  -v, --verbose      Describe each action
  -h, --help       Show this guide
  -V, --version    Show the version
";

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let diag = Diagnostics("mount");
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
        Err(e) => diag.error(e, 1),
    }
}

/// Breenix serves SMB shares through smbfsd, which mount runs as its helper.
#[cfg(target_os = "breenix")]
const SMB_HELPER: &str = "/sbin/smbfsd";

/// The status of a helper that has already reported its own failure.
#[cfg(target_os = "breenix")]
#[derive(Debug)]
struct HelperStatus(u8);
#[cfg(target_os = "breenix")]
impl std::fmt::Display for HelperStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "helper exited with status {}", self.0)
    }
}
#[cfg(target_os = "breenix")]
impl std::error::Error for HelperStatus {}

/// Run the SMB helper with these arguments after flushing our own output, so
/// that its lines follow ours. Its exit status becomes mount's.
#[cfg(target_os = "breenix")]
fn smb_helper(args: &[&OsStr], out: &mut impl Write) -> io::Result<()> {
    out.flush()?;
    let status = std::process::Command::new(SMB_HELPER).args(args).status()?;
    match status.code() {
        Some(0) => Ok(()),
        code => Err(io::Error::other(HelperStatus(
            code.and_then(|c| u8::try_from(c).ok()).unwrap_or(32),
        ))),
    }
}

const REMOUNT: u64 = 32;
const BIND: u64 = 4096;
const REC: u64 = 16384;
const STRICT: u64 = 1 << 24;
const RELATIVE: u64 = 1 << 21;
const MOVE: u64 = 8192;
#[derive(Default)]
struct Options {
    flags: u64,
    data: OsString,
    noauto: bool,
    nofail: bool,
}
impl Options {
    fn add(&mut self, s: &OsStr) {
        for word in s.as_bytes().split(|&b| b == b',') {
            let (mask, set) = match word {
                b"defaults" | b"" | b"none" | b"_netdev" => continue,
                b"user" | b"users" => (2 | 4 | 8, true),
                b"nouser" => continue,
                w if w.starts_with(b"x-") || w.starts_with(b"X-") => continue,
                b"rbind" => (BIND | REC, true),
                b"strictatime" => {
                    self.flags &= !(RELATIVE | 1024);
                    (STRICT, true)
                }
                b"nostrictatime" => (STRICT, false),
                b"fail" | b"nofail" => {
                    self.nofail = word == b"nofail";
                    continue;
                }
                b"auto" | b"noauto" => {
                    self.noauto = word == b"noauto";
                    continue;
                }
                b"ro" | b"rw" => (1, word == b"ro"),
                b"nosuid" | b"suid" => (2, word == b"nosuid"),
                b"nodev" | b"dev" => (4, word == b"nodev"),
                b"noexec" | b"exec" => (8, word == b"noexec"),
                b"sync" | b"async" => (16, word == b"sync"),
                b"remount" => (REMOUNT, true),
                b"dirsync" => (128, true),
                b"noatime" | b"atime" => (1024, word == b"noatime"),
                b"nodiratime" | b"diratime" => (2048, word == b"nodiratime"),
                b"bind" => (BIND, true),
                b"move" => (MOVE, true),
                b"relatime" | b"norelatime" => (RELATIVE, word == b"relatime"),
                _ => {
                    if !self.data.is_empty() {
                        self.data.push(",")
                    }
                    self.data.push(OsStr::from_bytes(word));
                    continue;
                }
            };
            if set {
                if mask == RELATIVE || mask == 1024 {
                    self.flags &= !(STRICT | RELATIVE | 1024);
                }
                self.flags |= mask
            } else {
                self.flags &= !mask
            }
        }
    }
    fn parse(p: &Parsed<'_>, base: &OsStr) -> Self {
        let mut opts = Self::default();
        opts.add(base);
        for o in &p.options {
            match o.name {
                "options" => opts.add(o.value.unwrap()),
                "bind" | "move" => opts.add(OsStr::new(o.name)),
                "read-only" | "ro" => opts.add(OsStr::new("ro")),
                "rw" | "read-write" => opts.add(OsStr::new("rw")),
                _ => {}
            }
        }
        opts
    }
}

fn canonical(path: &OsStr) -> OsString {
    std::fs::canonicalize(path)
        .map(|p| p.into_os_string())
        .unwrap_or_else(|_| path.to_owned())
}
fn already_mounted(active: &[bu_mount::Mount], source: &OsStr, target: &OsStr, flags: u64) -> bool {
    use std::os::unix::fs::MetadataExt;
    let Some(m) = active
        .iter()
        .rev()
        .find(|m| Path::new(&m.target) == Path::new(target))
    else {
        return false;
    };
    if flags & BIND != 0 {
        return match (std::fs::metadata(source), std::fs::metadata(target)) {
            (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
            _ => false,
        };
    }
    if m.source == source {
        return true;
    }
    let device = bu_probe::devices::resolve(Path::new("/"), source)
        .ok()
        .flatten();
    let path = device.as_deref().unwrap_or(Path::new(source));
    path.is_absolute() && canonical(path.as_os_str()) == canonical(&m.source)
}

struct Request<'a> {
    source: &'a OsStr,
    target: &'a OsStr,
    kind: &'a OsStr,
    opts: Options,
}
impl Request<'_> {
    fn perform(&self, p: &Parsed<'_>, out: &mut impl Write) -> io::Result<()> {
        let has = |n: &str| p.options.iter().any(|o| o.name == n);
        let flags = self.opts.flags;
        if self.kind == "smb" && flags != 0 {
            return Err(io::Error::other("unsupported SMB mount flags"));
        }
        if flags & MOVE != 0 && flags != MOVE {
            return Err(io::Error::other("incompatible move flags"));
        }
        let resolve = |path: &OsStr| {
            if has("no-canonicalize") {
                path.to_owned()
            } else {
                canonical(path)
            }
        };
        let target = resolve(self.target);
        let source = if self.source.as_bytes().starts_with(b"UUID=")
            || self.source.as_bytes().starts_with(b"LABEL=")
        {
            bu_probe::devices::resolve(Path::new("/"), self.source)?
                .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "unknown filesystem tag"))?
                .into_os_string()
        } else if flags & (BIND | MOVE) != 0 || Path::new(self.source).is_absolute() {
            resolve(self.source)
        } else {
            self.source.to_owned()
        };
        let kind = if (self.kind.is_empty() || self.kind == "auto")
            && flags & (BIND | MOVE | REMOUNT) == 0
        {
            let mut f = std::fs::File::open(&source)?;
            OsStr::new(
                bu_probe::probe(&mut f)?
                    .into_iter()
                    .find(|s| !s.partition)
                    .ok_or_else(|| io::Error::other("unknown filesystem type"))?
                    .kind,
            )
        } else {
            self.kind
        };
        if !has("fake") {
            #[cfg(target_os = "breenix")]
            if kind == "smb" {
                if [&source, &target, &self.opts.data]
                    .iter()
                    .any(|s| s.to_str().is_none())
                {
                    return Err(io::Error::other("invalid SMB configuration encoding"));
                }
                return smb_helper(
                    &[OsStr::new("--mount"), &source, &target, &self.opts.data],
                    out,
                );
            }
            let attach = |bits| bu_sys::disk::attach(&source, &target, kind, bits, &self.opts.data);
            if flags & BIND != 0 && flags & REMOUNT == 0 && flags & !(BIND | REC) != 0 {
                if flags & REC != 0 {
                    return Err(io::Error::other("unsupported recursive bind flags"));
                }
                attach(BIND)?;
                if let Err(e) = attach(flags | REMOUNT) {
                    bu_sys::unmount(&target, 0)?;
                    return Err(e);
                }
            } else {
                attach(flags)?;
            }
        }
        if has("verbose") && !has("all") {
            let action: &[u8] = if flags & MOVE != 0 {
                b" moved to "
            } else if flags & BIND != 0 {
                b" bound on "
            } else {
                b" mounted on "
            };
            out.write_all(
                &[
                    b"mount: " as &[u8],
                    source.as_bytes(),
                    action,
                    target.as_bytes(),
                    b".\n",
                ]
                .concat(),
            )?;
        }
        Ok(())
    }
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
    let types = val("types");
    let matches = |kind: &OsStr| types.is_none_or(|t| bu_mount::matches(t, kind));
    let all = has("all");
    let status = |result: io::Result<()>| match result {
        Ok(()) => 0,
        Err(e) => {
            #[cfg(target_os = "breenix")]
            if let Some(helper) = e.get_ref().and_then(|e| e.downcast_ref::<HelperStatus>()) {
                return helper.0;
            }
            Diagnostics("mount").error(bu_diag::file_error(&e), 32);
            32
        }
    };
    let listing = || match std::env::var_os("LIBMOUNT_MTAB") {
        Some(path) => bu_mount::read(&path, true),
        None => bu_mount::mounts(),
    };
    if !all {
        match p.operands.as_slice() {
            [] => {
                let rows = listing()?;
                for m in rows {
                    let kind = if m.kind == "ufs" && m.source.as_bytes().starts_with(b"//") {
                        OsStr::new("smb")
                    } else {
                        &m.kind
                    };
                    if matches(kind) {
                        out.write_all(
                            &[
                                m.source.as_bytes(),
                                b" on ",
                                m.target.as_bytes(),
                                b" type ",
                                kind.as_bytes(),
                                b" (",
                                m.options.as_bytes(),
                                b")\n",
                            ]
                            .concat(),
                        )?;
                    }
                }
                return Ok(0);
            }
            [source, target] => {
                return Ok(status(
                    Request {
                        source,
                        target,
                        kind: types.unwrap_or(OsStr::new("")),
                        opts: Options::parse(p, OsStr::new("")),
                    }
                    .perform(p, out),
                ))
            }
            [_] => {}
            _ => return Err(io::Error::other("too many operands")),
        }
    } else if !p.operands.is_empty() {
        return Err(io::Error::other("unexpected operand with --all"));
    }

    let path = val("fstab").unwrap_or(OsStr::new("/etc/fstab"));
    let remount = !all && Options::parse(p, OsStr::new("")).flags & REMOUNT != 0;
    let configured = match bu_mount::read_fstab(path) {
        Err(e)
            if (all || remount)
                && val("fstab").is_none()
                && e.kind() == io::ErrorKind::NotFound =>
        {
            Vec::new()
        }
        value => value?,
    };
    let active = if all && !has("fake") && !configured.is_empty() {
        bu_mount::mounts()?
    } else {
        Vec::new()
    };
    let operand = p.operands.first().map(|s| {
        if has("no-canonicalize") {
            s.to_os_string()
        } else {
            canonical(s)
        }
    });
    let matches_target = |target: &OsStr| {
        operand.as_ref().is_some_and(|s| {
            Path::new(p.operands[0]) == Path::new(target)
                || (!has("no-canonicalize") && *s == canonical(target))
        })
    };
    let mut failed = false;
    let mut done = std::collections::HashSet::new();
    for row in configured {
        if !matches(&row.kind) {
            continue;
        }
        let opts = Options::parse(p, &row.options);
        let req = Request {
            source: &row.source,
            target: &row.target,
            kind: &row.kind,
            opts,
        };
        if !all {
            if p.operands[0] == row.source || matches_target(&row.target) {
                return Ok(status(req.perform(p, out)));
            }
            continue;
        }
        let key = (row.source.clone(), canonical(&row.target));
        let note = if req.opts.noauto || row.kind == "swap" {
            "ignored"
        } else if already_mounted(&active, &key.0, &key.1, req.opts.flags) || done.contains(&key) {
            "already mounted"
        } else if req.opts.nofail
            && ((Path::new(&row.source).starts_with("/dev")
                && !Path::new(&row.source).try_exists()?)
                || ((row.source.as_bytes().starts_with(b"UUID=")
                    || row.source.as_bytes().starts_with(b"LABEL="))
                    && bu_probe::devices::resolve(Path::new("/"), &row.source)?.is_none()))
        {
            continue;
        } else if status(req.perform(p, out)) == 0 {
            done.insert(key);
            "successfully mounted"
        } else {
            failed = true;
            continue;
        };
        if has("verbose") {
            out.write_all(row.target.as_bytes())?;
            writeln!(
                out,
                "{:width$}: {note}",
                "",
                width = 25usize.saturating_sub(row.target.len())
            )?;
        }
    }
    if remount {
        let live = if has("fake") {
            listing()?
        } else {
            bu_mount::mounts()?
        };
        for m in live.iter().rev() {
            if matches(&m.kind) && (matches_target(&m.target) || p.operands[0] == m.source) {
                let req = Request {
                    source: &m.source,
                    target: &m.target,
                    kind: &m.kind,
                    opts: Options::parse(p, &m.vfs),
                };
                return Ok(status(req.perform(p, out)));
            }
        }
    }
    if !all {
        // The reference names /etc/fstab here even when -T chose the table.
        io::stderr().write_all(
            &[
                b"mount: " as &[u8],
                p.operands[0].as_bytes(),
                b": can't find in /etc/fstab.\n",
            ]
            .concat(),
        )?;
        return Ok(1);
    }
    // Breenix's /etc/shares table belongs to the SMB helper, which reports
    // its own lines and failures.
    #[cfg(target_os = "breenix")]
    if val("fstab").is_none()
        && !has("fake")
        && matches(OsStr::new("smb"))
        && match smb_helper(&[OsStr::new("--mount-all")], out) {
            Ok(()) => false,
            // The helper prints its own diagnostics; a helper that could not
            // start has printed nothing.
            Err(e) => {
                if e.raw_os_error().is_some() {
                    let mut err = io::stderr().lock();
                    writeln!(err, "mount: {SMB_HELPER}: {}", bu_diag::file_error(&e))?;
                }
                true
            }
        }
    {
        return Ok(1);
    }
    Ok(if !failed {
        0
    } else if done.is_empty() {
        32
    } else {
        64
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn user_policy_and_atime_are_not_filesystem_data() {
        let mut opts = Options::default();
        opts.add(OsStr::new(
            "user,noauto,exec,relatime,strictatime,x-systemd.automount,size=1m",
        ));
        assert!(opts.noauto);
        assert_eq!(opts.flags, (1 << 24) | 6);
        assert_eq!(opts.data, "size=1m");
    }
    #[test]
    fn remount_and_bind_flags_do_not_leak_into_filesystem_data() {
        let mut opts = Options::default();
        opts.add(OsStr::new("rw,exec,ro,noexec,bind,remount,size=8k"));
        assert_eq!(opts.flags, 4096 + 32 + 8 + 1);
        assert_eq!(opts.data, "size=8k");
    }
}
