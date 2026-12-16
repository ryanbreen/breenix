mod mode;
// Stage 2 removes this boundary when the command's formatter accepts bytes.
fn legacy_text(value: std::ffi::OsString) -> String {
    value
        .into_string()
        .unwrap_or_else(|s| s.to_string_lossy().into_owned())
}

use bu_diag::{file_error, Diagnostics};
use bu_opt::{Arg, Spec};
use bu_quote::Style;
use bu_sys::accounts::parse::{id, Group, Passwd};
use bu_walk::{Event, Follow};
pub use mode::mode;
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
    Spec::new("H", Some('H'), Arg::Flag),
    Spec::new("L", Some('L'), Arg::Flag),
    Spec::new("P", Some('P'), Arg::Flag),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];

pub fn user(s: &str) -> Option<(u32, Option<u32>)> {
    let number = id(s.strip_prefix('+').unwrap_or(s).as_bytes());
    if let Ok(bytes) = fs::read("/etc/passwd") {
        for p in bytes.split(|b| *b == b'\n').filter_map(Passwd::parse) {
            if p.fields[0] == s.as_bytes() || Some(p.uid) == number {
                return Some((p.uid, Some(p.gid)));
            }
        }
    }
    Some((number?, None))
}
pub fn group(s: &str) -> Option<u32> {
    if let Some(n) = id(s.strip_prefix('+').unwrap_or(s).as_bytes()) {
        return Some(n);
    }
    fs::read("/etc/group")
        .ok()?
        .split(|b| *b == b'\n')
        .filter_map(Group::parse)
        .find(|p| p.fields[0] == s.as_bytes())
        .map(|p| p.gid)
}

#[derive(Default, Clone, Copy)]
struct Owner {
    uid: Option<u32>,
    gid: Option<u32>,
}
impl Owner {
    fn parse(s: &str, group_only: bool) -> Result<Self, String> {
        let (u, g) = if group_only {
            ("", Some(s))
        } else {
            s.split_once(':').map_or((s, None), |(a, b)| (a, Some(b)))
        };
        let invalid = |what: &str| format!("invalid {what}: {}", Style::ShellAlways.quote(s));
        let mut out = Self::default();
        if !u.is_empty() {
            let (uid, primary) =
                user(u).ok_or_else(|| invalid(if g == Some("") { "spec" } else { "user" }))?;
            out.uid = Some(uid);
            if g == Some("") {
                out.gid = Some(primary.ok_or_else(|| invalid("spec"))?)
            }
        }
        if let Some(g) = g.filter(|g| !g.is_empty() || group_only) {
            out.gid = Some(group(g).ok_or_else(|| invalid("group"))?)
        }
        if s.is_empty() {
            return Err(invalid("spec"));
        }
        Ok(out)
    }
    fn matches(self, m: &fs::Metadata) -> bool {
        self.uid.is_none_or(|n| n == m.uid()) && self.gid.is_none_or(|n| n == m.gid())
    }
    fn describe(self, m: &fs::Metadata, group_only: bool) -> String {
        let uid = self.uid.unwrap_or(m.uid());
        let gid = self.gid.unwrap_or(m.gid());
        let g = bu_sys::group_name(gid)
            .map(crate::legacy_text)
            .unwrap_or_else(|| gid.to_string());
        if group_only {
            return g;
        }
        let u = bu_sys::owner_name(uid)
            .map(crate::legacy_text)
            .unwrap_or_else(|| uid.to_string());
        if self.gid.is_some() {
            format!("{u}:{g}")
        } else {
            u
        }
    }
}

enum Change<'a> {
    Mode(&'a str, u32),
    Reference(u32),
    Owner(Owner, Owner, bool),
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
        let q = Style::ShellAlways.quote(&path.to_string_lossy());
        let m = if deref {
            fs::metadata(path)
        } else {
            fs::symlink_metadata(path)
        }
        .map_err(|e| format!("cannot access {q}: {}", file_error(&e)))?;
        if let Self::Owner(to, from, group_only) = self {
            if !from.matches(&m) {
                return Ok(());
            }
            let what = if *group_only { "group" } else { "ownership" };
            let result = if deref {
                unix::chown(path, to.uid, to.gid)
            } else {
                unix::lchown(path, to.uid, to.gid)
            };
            result.map_err(|e| format!("changing {what} of {q}: {}", file_error(&e)))?;
            let same = to.matches(&m);
            if verbose || changes && !same {
                let old = Owner {
                    uid: None,
                    gid: to.gid.map(|_| m.gid()),
                }
                .describe(&m, *group_only);
                let new = to.describe(&m, *group_only);
                if same {
                    writeln!(out, "{what} of {q} retained as {old}")
                } else {
                    writeln!(out, "changed {what} of {q} from {old} to {new}")
                }
                .map_err(|e| file_error(&e))?;
            }
        } else {
            if m.is_symlink() {
                return Ok(());
            }
            let old = m.mode() & 0o7777;
            let new = match self {
                Self::Mode(text, mask) => mode(text, old, m.is_dir(), *mask).unwrap(),
                Self::Reference(bits) => *bits,
                _ => unreachable!(),
            };
            fs::set_permissions(path, fs::Permissions::from_mode(new))
                .map_err(|e| format!("changing permissions of {q}: {}", file_error(&e)))?;
            if verbose || changes && old != new {
                let show = |n| format!("{n:04o} ({})", &bu_sys::mode_string(n)[1..]);
                let msg = if old == new {
                    format!("retained as {}", show(old))
                } else {
                    format!("changed from {} to {}", show(old), show(new))
                };
                writeln!(out, "mode of {q} {msg}").map_err(|e| file_error(&e))?;
            }
        }
        Ok(())
    }
}

pub fn run(name: &str) -> ExitCode {
    let d = Diagnostics(name);
    if let Err(e) = bu_sys::default_sigpipe() {
        return d.error(e, 1);
    }
    let chmod = name == "chmod";
    let grp = name == "chgrp";
    let mut minus_mode = None;
    let mut args: Vec<_> = std::env::args_os().skip(1).collect();
    // Minus can start a symbolic or numeric mode, even after a flag.
    if chmod {
        for word in &mut args {
            if word == "--" {
                break;
            }
            if let Some(s) = word.to_str() {
                if s.starts_with('-') && mode(s, 0, false, 0).is_some() {
                    minus_mode = Some(s.to_owned());
                    *word = "".into();
                    break;
                }
            }
        }
    }
    let parsed = match bu_opt::getopt_long(if !chmod { OPTIONS } else { &OPTIONS[1..] }, &args) {
        Ok(p) => p,
        Err(e) => return d.usage(e, 1),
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
                    "  --from=GROUP  Only change files in this group\n"
                } else if name == "chown" {
                    "  --from=OWNER[:GROUP]  Only change matching files\n"
                } else {
                    ""
                };
                return d.help(&format!("Usage: {name} [OPTION]... {spec} FILE...\n  --reference=FILE  Use this file instead of {spec}\n  -R, --recursive  Visit directory contents\n  -H -L -P  Follow argument links, all links or no links when walking\n  -h, --no-dereference  Leave link targets alone\n  --dereference  Act on link targets\n  --[no-]preserve-root  Protect or allow recursive changes to /\n  -v, --verbose  Report each change or retention\n  -c, --changes  Report changes only\n  -f, --quiet, --silent  Suppress file errors\n{extra}  --help  Show usage\n  --version  Show release\n"),0);
            }
            "version" => return d.version(env!("CARGO_PKG_VERSION"), 0),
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
                from = match Owner::parse(&o.value.unwrap().to_string_lossy(), grp) {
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
    let mut files = parsed.operands.as_slice();
    let change = if let Some(path) = reference {
        let m = match fs::metadata(path) {
            Ok(m) => m,
            Err(e) => {
                return d.error(
                    format!(
                        "failed to get attributes of '{}': {}",
                        path.to_string_lossy(),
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
            )
        }
    } else {
        let Some((spec, rest)) = files.split_first() else {
            return d.usage("missing operand", 1);
        };
        files = rest;
        let s = if spec.is_empty() {
            minus_mode.as_deref().unwrap_or("")
        } else {
            spec.to_str().unwrap_or("")
        };
        if chmod {
            let mask = bu_sys::replace_umask(0);
            if mode(s, 0, false, mask).is_none() {
                return d.usage(format!("invalid mode: '{s}'"), 1);
            }
            Change::Mode(s, mask)
        } else {
            match Owner::parse(s, grp) {
                Ok(v) => Change::Owner(v, from, grp),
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
                        || walk.follow == Follow::Arguments && root == path,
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
                        Err(format!("cannot traverse '{}'", path.display()))
                    }
                    Err(e) => Err(format!(
                        "cannot access '{}': {}",
                        path.display(),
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
