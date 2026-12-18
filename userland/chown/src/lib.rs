mod mode;
use bu_diag::{file_error, Diagnostics};
use bu_opt::{Arg, Spec};
use bu_sys::identity::parse::id;
use bu_walk::{Event, Follow};
pub use mode::mode;
use std::{
    ffi::{OsStr, OsString},
    os::unix::ffi::OsStrExt,
};
use std::{
    fs,
    io::{self, Write},
    os::unix::fs::{self as unix, MetadataExt, PermissionsExt},
    path::Path,
    process::ExitCode,
};

const OPTIONS: &[Spec] = &[
    Spec::new("from", None, Arg::Required),
    Spec::new("reference", None, Arg::Required),
    Spec::new("recursive", Some('R'), Arg::Flag),
    Spec::new("changes", Some('c'), Arg::Flag),
    Spec::new("verbose", Some('v'), Arg::Flag),
    Spec::new("silent", Some('f'), Arg::Flag),
    Spec::new("quiet", None, Arg::Flag),
    Spec::new("preserve-root", None, Arg::Flag),
    Spec::new("no-preserve-root", None, Arg::Flag),
    Spec::new("no-dereference", Some('h'), Arg::Flag),
    Spec::new("dereference", None, Arg::Flag),
    Spec::short_only("H", 'H'),
    Spec::short_only("L", 'L'),
    Spec::short_only("P", 'P'),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];

pub fn user(name: impl AsRef<OsStr>) -> Option<(u32, Option<u32>)> {
    let name = name.as_ref().as_bytes();
    let number = id(name.strip_prefix(b"+").unwrap_or(name));
    if let Ok(bytes) = fs::read("/etc/passwd") {
        for line in bytes.split(|&b| b == b'\n') {
            let mut f = line.split(|&b| b == b':');
            let Some(login) = f.next() else { continue };
            let Some(uid) = f.nth(1).and_then(id) else {
                continue;
            };
            let Some(gid) = f.next().and_then(id) else {
                continue;
            };
            if !login.is_empty() && (login == name || Some(uid) == number) && f.count() == 3 {
                return Some((uid, Some(gid)));
            }
        }
    }
    Some((number?, None))
}
pub fn group(name: impl AsRef<OsStr>) -> Option<u32> {
    let name = name.as_ref().as_bytes();
    id(name.strip_prefix(b"+").unwrap_or(name)).or_else(|| {
        fs::read("/etc/group")
            .ok()?
            .split(|&b| b == b'\n')
            .find_map(|line| {
                let mut f = line.split(|&b| b == b':');
                if name.is_empty() || f.next()? != name {
                    return None;
                }
                let gid = id(f.nth(1)?)?;
                (f.count() == 1).then_some(gid)
            })
    })
}

#[derive(Default, Clone, Copy)]
struct Owner {
    uid: Option<u32>,
    gid: Option<u32>,
}
impl Owner {
    fn parse(spec: &OsStr, group_only: bool) -> Result<Self, String> {
        let s = spec.as_bytes();
        let (u, g) = if group_only {
            (&b""[..], Some(s))
        } else {
            let mut fields = s.splitn(2, |&b| b == b':');
            let u = fields.next().unwrap();
            if let Some(g) = fields.next() {
                (u, Some(g))
            } else if let Some(i) = s
                .iter()
                .position(|&b| b == b'.')
                .filter(|_| user(spec).is_none())
            {
                Diagnostics("chown").error(
                    format!("warning: {} should be ':'", bu_quote::diagnostic(spec)),
                    0,
                );
                (&s[..i], Some(&s[i + 1..]))
            } else {
                (s, None)
            }
        };
        let invalid = |what: &str| format!("invalid {what}: {}", bu_quote::diagnostic(spec));
        let mut out = Self::default();
        if !u.is_empty() {
            let trailing = g == Some(&b""[..]);
            let (uid, primary) = user(OsStr::from_bytes(u))
                .ok_or_else(|| invalid(if trailing { "spec" } else { "user" }))?;
            out.uid = Some(uid);
            if trailing {
                if id(u.strip_prefix(b"+").unwrap_or(u)).is_some() {
                    return Err(invalid("spec"));
                }
                out.gid = Some(primary.ok_or_else(|| invalid("spec"))?);
            }
        }
        if let Some(g) = g.filter(|g| !g.is_empty()) {
            out.gid = Some(group(OsStr::from_bytes(g)).ok_or_else(|| invalid("group"))?)
        }
        Ok(out)
    }
    fn matches(self, m: &fs::Metadata) -> bool {
        self.uid.is_none_or(|n| n == m.uid()) && self.gid.is_none_or(|n| n == m.gid())
    }
    fn describe(self, group_only: bool) -> OsString {
        let mut label = OsString::new();
        if let Some(uid) = self.uid {
            label.push(bu_sys::owner_name(uid).unwrap_or_else(|| uid.to_string().into()))
        }
        if let Some(gid) = self.gid {
            if !group_only {
                label.push(":")
            }
            label.push(bu_sys::group_name(gid).unwrap_or_else(|| gid.to_string().into()))
        }
        label
    }
}

enum Change<'a> {
    Mode(&'a str, u32),
    Reference(u32),
    Owner(Owner, Owner, bool, Option<&'a OsStr>),
}
impl Change<'_> {
    fn apply(
        &self,
        path: &Path,
        deref: bool,
        verbose: bool,
        changes: bool,
        out: &mut impl Write,
    ) -> Result<(), String> {
        let q = bu_quote::diagnostic(path);
        let m = if deref {
            fs::metadata(path)
        } else {
            fs::symlink_metadata(path)
        }
        .map_err(|e| format!("cannot access {q}: {}", file_error(&e)))?;
        if let Self::Owner(to, from, group_only, spec) = self {
            let what = if *group_only { "group" } else { "ownership" };
            let old = Owner {
                uid: (!group_only).then(|| m.uid()),
                gid: to.gid.map(|_| m.gid()),
            };
            if !from.matches(&m) {
                if verbose {
                    let mut line = OsString::from(format!("{what} of {q} retained as "));
                    line.push(old.describe(*group_only));
                    line.push("\n");
                    out.write_all(line.as_bytes()).map_err(|e| file_error(&e))?;
                }
                return Ok(());
            }
            let result = if to.uid.is_none() && to.gid.is_none() {
                Ok(())
            } else if deref {
                unix::chown(path, to.uid, to.gid)
            } else {
                unix::lchown(path, to.uid, to.gid)
            };
            let same = to.matches(&m);
            if verbose || changes && !same && result.is_ok() {
                let old = old.describe(*group_only);
                let new = spec.map_or_else(|| to.describe(*group_only), OsStr::to_owned);
                let mut line = if same {
                    OsString::from(format!("{what} of {q} retained as "))
                } else {
                    let verb = if result.is_err() {
                        "failed to change"
                    } else {
                        "changed"
                    };
                    OsString::from(format!("{verb} {what} of {q} from "))
                };
                line.push(old);
                if !same {
                    line.push(" to ");
                    line.push(new)
                }
                line.push("\n");
                out.write_all(line.as_bytes()).map_err(|e| file_error(&e))?;
            }
            result.map_err(|e| format!("changing {what} of {q}: {}", file_error(&e)))?;
        } else {
            if m.is_symlink() {
                if verbose {
                    writeln!(
                        out,
                        "neither symbolic link {q} nor referent has been changed"
                    )
                    .map_err(|e| file_error(&e))?
                }
                return Ok(());
            }
            let old = m.mode() & 0o7777;
            let new = match self {
                Self::Mode(text, mask) => mode(text, old, m.is_dir(), *mask).unwrap(),
                Self::Reference(bits) => *bits,
                _ => unreachable!(),
            };
            let changed = fs::set_permissions(path, fs::Permissions::from_mode(new));
            if verbose || changes && old != new {
                let show = |n| format!("{n:04o} ({})", &bu_sys::mode_string(n)[1..]);
                let msg = if changed.is_err() {
                    format!("failed to change from {} to {}", show(old), show(new))
                } else if old == new {
                    format!("retained as {}", show(old))
                } else {
                    format!("changed from {} to {}", show(old), show(new))
                };
                writeln!(out, "mode of {q} {msg}").map_err(|e| file_error(&e))?;
            }
            changed.map_err(|e| format!("changing permissions of {q}: {}", file_error(&e)))?;
            if let Self::Mode(text, mask) = self {
                if text.starts_with('-') && *mask != 0 {
                    let expected = mode(text, old, m.is_dir(), 0).unwrap();
                    if new & !expected != 0 {
                        return Err(format!(
                            "{q}: new permissions are {}, not {}",
                            &bu_sys::mode_string(new)[1..],
                            &bu_sys::mode_string(expected)[1..]
                        ));
                    }
                }
            }
        }
        Ok(())
    }
}

pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    run_with_args("chown", env!("CARGO_PKG_VERSION"), argv)
}

pub fn run_with_args(
    name: &str,
    version: &str,
    argv: impl Iterator<Item = std::ffi::OsString>,
) -> ExitCode {
    let d = Diagnostics(name);
    if let Err(e) = bu_sys::default_sigpipe() {
        return d.error(e, 1);
    }
    let chmod = name == "chmod";
    let grp = name == "chgrp";
    let mut minus_modes = Vec::new();
    let mut args: Vec<_> = argv.skip(1).collect();
    // Minus can start a symbolic or numeric mode, even after a flag.
    if chmod {
        let mut scanning = true;
        let mut reference = false;
        args.retain(|word| {
            if !scanning || std::mem::take(&mut reference) {
                return true;
            }
            if word == "--" {
                scanning = false;
                return true;
            }
            reference = word == "--reference";
            if let Some(s) = word
                .to_str()
                .filter(|s| s.starts_with('-') && mode(s, 0, false, 0).is_some())
            {
                minus_modes.push(s.to_owned());
                return false;
            }
            true
        });
    }
    let minus_mode = minus_modes.join(",");
    let parsed = match bu_opt::getopt_native(if !chmod { OPTIONS } else { &OPTIONS[1..] }, &args) {
        Ok(p) => p,
        Err(e) => return d.usage_os(&e, 1),
    };
    let (mut recursive, mut verbose, mut changes, mut quiet) = (false, false, false, false);
    let mut walk = bu_walk::Options {
        follow: if chmod {
            Follow::Arguments
        } else {
            Follow::Physical
        },
        ..Default::default()
    };
    let mut reference = None;
    let mut from = Owner::default();
    let mut deref = None;
    for o in parsed.options {
        match o.name {
            "help" => {
                let spec = match name {
                    "chmod" => "MODE",
                    "chgrp" => "GROUP",
                    _ => "OWNER[:GROUP]",
                };
                let extra = if grp {
                    "  --from=[[OWNER]:]GROUP  Only change matching files\n"
                } else if name == "chown" {
                    "  --from=OWNER[:GROUP]  Only change matching files\n"
                } else {
                    ""
                };
                return d.help(&format!("Usage: {name} [OPTION]... {spec} FILE...\n  --reference=FILE  Use this file instead of {spec}\n  -R, --recursive  Visit directory contents\n  -H -L -P  Follow argument links, all links or no links when walking\n  -h, --no-dereference  Leave link targets alone\n  --dereference  Act on link targets\n  --[no-]preserve-root  Protect or allow recursive changes to /\n  -v, --verbose  Report each change or retention\n  -c, --changes  Report changes only\n  -f, --quiet, --silent  Suppress file errors\n{extra}  --help  Show usage\n  --version  Show release\n"),0);
            }
            "version" => return d.version(version, 0),
            "recursive" => recursive = true,
            "verbose" => {
                verbose = true;
                changes = false
            }
            "changes" => {
                changes = true;
                verbose = false
            }
            "silent" | "quiet" => quiet = true,
            "reference" => reference = o.value,
            "from" => {
                let value = o.value.unwrap();
                // A bare chgrp value names a group here. With a colon it is
                // the documented OWNER:GROUP, where either may be omitted.
                let bare = grp && !value.as_bytes().contains(&b':');
                from = match Owner::parse(value, bare) {
                    Ok(v) => v,
                    Err(e) => return d.error(e, 1),
                }
            }
            "H" => walk.follow = Follow::Arguments,
            "L" => walk.follow = Follow::Logical,
            "P" => walk.follow = Follow::Physical,
            "preserve-root" | "no-preserve-root" => walk.preserve_root = o.name == "preserve-root",
            "dereference" | "no-dereference" => deref = Some(o.name == "dereference"),
            _ => unreachable!(),
        }
    }
    if recursive && walk.follow == Follow::Physical && deref == Some(true) {
        return d.error("-R --dereference requires either -H or -L", 1);
    }
    if reference.is_some() && !minus_modes.is_empty() {
        return d.usage("cannot combine mode and --reference options", 1);
    }
    let mut files = parsed.operands.as_slice();
    let change = if let Some(path) = reference {
        let m = match fs::metadata(path) {
            Ok(m) => m,
            Err(e) => {
                return d.error(
                    format!(
                        "failed to get attributes of {}: {}",
                        bu_quote::diagnostic(path),
                        file_error(&e)
                    ),
                    1,
                )
            }
        };
        if chmod {
            Change::Reference(m.mode() & 0o7777)
        } else {
            Change::Owner(
                Owner {
                    uid: (!grp).then(|| m.uid()),
                    gid: Some(m.gid()),
                },
                from,
                grp,
                None,
            )
        }
    } else {
        let spec = if minus_mode.is_empty() {
            let Some((spec, rest)) = files.split_first() else {
                return d.usage("missing operand", 1);
            };
            files = rest;
            *spec
        } else {
            OsStr::new(&minus_mode)
        };
        if chmod {
            let Some(s) = spec.to_str() else {
                return d.usage(format!("invalid mode: {}", bu_quote::diagnostic(spec)), 1);
            };
            let mask = bu_sys::replace_umask(0);
            if mode(s, 0, false, mask).is_none() {
                return d.usage(format!("invalid mode: '{s}'"), 1);
            }
            Change::Mode(s, mask)
        } else {
            match Owner::parse(spec, grp) {
                Ok(v) => Change::Owner(v, from, grp, Some(spec)),
                Err(e) => return d.error(e, 1),
            }
        }
    };
    if files.is_empty() {
        return d.usage("missing file operand", 1);
    }
    let mut status = 0;
    let result = bu_io::stdout(|out| {
        for file in files {
            let root = Path::new(file);
            let mut visit = |path: &Path, event: io::Result<Event>| {
                let follow = deref.unwrap_or(
                    !recursive
                        || walk.follow == Follow::Logical
                        || walk.follow == Follow::Arguments && (!chmod || root == path),
                );
                let r = match event {
                    // chmod may grant the access needed to read the children.
                    // Ownership changes still finish directories last.
                    Ok(Event::Enter) if !chmod => return,
                    Ok(Event::Leave) if recursive && chmod => return,
                    Ok(Event::Protected) => {
                        Err("it is dangerous to operate recursively on '/'".into())
                    }
                    Ok(Event::Cycle | Event::Boundary) => {
                        Err(format!("cannot traverse {}", bu_quote::diagnostic(path)))
                    }
                    Err(e) => Err(format!(
                        "cannot access {}: {}",
                        bu_quote::diagnostic(path),
                        file_error(&e)
                    )),
                    _ => change.apply(path, follow, verbose, changes, out),
                };
                if let Err(e) = r {
                    status = 1;
                    if !quiet {
                        d.error(e, 1);
                    }
                }
            };
            if recursive {
                bu_walk::walk(&bu_walk::Disk, root, walk, visit)
            } else {
                visit(root, Ok(Event::Leave))
            }
        }
        Ok(())
    });
    d.finish(result, status)
}
