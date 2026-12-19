//! chroot(1), passwd(5), group(5). Resolve identities again inside the root.
#![forbid(unsafe_code)]
use bu_run::*;
#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "freebsd")))]
use bu_sys::identity::parse::{Group, Passwd};
use bu_sys::process;
use std::{
    ffi::{CString, OsStr, OsString},
    fs, io,
    os::unix::ffi::OsStrExt,
    path::Path,
    process::Command,
};
struct Identity {
    uid: Option<u32>,
    gid: Option<u32>,
    groups: Option<Vec<u32>>,
}
fn id(s: &[u8]) -> Option<u32> {
    std::str::from_utf8(s)
        .ok()?
        .parse::<u32>()
        .ok()
        .filter(|&n| n != u32::MAX)
}
fn resolve(spec: &[u8], list: Option<&[u8]>) -> Result<Identity, OsString> {
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "freebsd")))]
    let passwd = fs::read("/etc/passwd").unwrap_or_default();
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "freebsd")))]
    let group = fs::read("/etc/group").unwrap_or_default();
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "freebsd")))]
    let groups = || group.split(|&c| c == b'\n').filter_map(Group::parse);
    let unknown = |what: &str, raw: &[u8]| {
        let mut msg = OsString::from(what);
        msg.push(OsStr::from_bytes(raw));
        msg.push("’");
        msg
    };
    let gid_for = |s: &[u8]| {
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "freebsd"))]
        let number = bu_sys::identity::group_id(s);
        #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "freebsd")))]
        let number = groups().find(|g| g.fields[0] == s).map(|g| g.gid);
        number
            .or_else(|| id(s))
            .ok_or_else(|| unknown("invalid group ‘", s))
    };
    let mut parts = spec.splitn(2, |&c| c == b':');
    let user = parts.next().unwrap();
    let group_name = parts.next().unwrap_or_default();
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "freebsd"))]
    let entry =
        bu_sys::identity::user_by_name(user).or_else(|| bu_sys::identity::user_by_uid(id(user)?));
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "freebsd")))]
    let entry = passwd
        .split(|&c| c == b'\n')
        .filter_map(Passwd::parse)
        .find(|p| p.fields[0] == user || Some(p.uid) == id(user));
    let uid = if user.is_empty() {
        None
    } else {
        Some(
            entry
                .as_ref()
                .map(|p| p.uid)
                .or_else(|| id(user))
                .ok_or_else(|| unknown("invalid user ‘", user))?,
        )
    };
    let gid = if !group_name.is_empty() {
        Some(gid_for(group_name)?)
    } else if uid.is_some() {
        Some(
            entry
                .as_ref()
                .ok_or_else(|| unknown("no group specified for unknown uid ‘", user))?
                .gid,
        )
    } else {
        None
    };
    let groups = match list {
        Some([]) => Some(vec![]),
        Some(raw) => Some(
            raw.split(|&c| c == b',')
                .map(gid_for)
                .collect::<Result<_, _>>()?,
        ),
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "freebsd"))]
        None if uid.is_some() => Some(match &entry {
            Some(account) => {
                let groups = account.group_list();
                #[cfg(target_os = "macos")]
                let groups = groups.and_then(bu_sys::identity::limit_credential_groups);
                groups.map_err(|_| OsString::from("cannot determine group list"))?
            }
            None => Vec::new(),
        }),
        #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "freebsd")))]
        None if uid.is_some() => Some(
            groups()
                .filter(|g| {
                    entry.as_ref().is_some_and(|p| {
                        g.fields[3].split(|&c| c == b',').any(|n| n == p.fields[0])
                    })
                })
                .map(|g| g.gid)
                .collect(),
        ),
        None => None,
    };
    Ok(Identity { uid, gid, groups })
}

#[cfg(target_os = "macos")]
#[test]
fn userspec_respects_group_limit() {
    let output = Command::new("/usr/bin/getconf")
        .arg("NGROUPS_MAX")
        .output()
        .unwrap();
    assert!(output.status.success());
    let limit: usize = std::str::from_utf8(&output.stdout)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let account = bu_sys::identity::user_by_uid(bu_sys::user_ids().0).unwrap();
    let spec = account.name.as_bytes();
    let groups = account.group_list().unwrap();
    let automatic = resolve(spec, None).unwrap().groups.unwrap();
    assert_eq!(automatic, &groups[..groups.len().min(limit)]);

    let explicit = (0..=limit)
        .map(|n| n.to_string())
        .collect::<Vec<_>>()
        .join(",");
    let requested = resolve(spec, Some(explicit.as_bytes()))
        .unwrap()
        .groups
        .unwrap();
    assert_eq!(requested.len(), limit + 1);
}

fn run(argv: impl Iterator<Item = std::ffi::OsString>) -> io::Result<()> {
    let args: Vec<_> = argv.skip(1).collect();
    const HELP:&str="[--userspec=USER[:GROUP]] [--groups=G1,G2,...] [--skip-chdir] ROOT [COMMAND [ARG]...]\nRun under ROOT with the selected identity, defaulting to an interactive shell. Keep the current directory only when ROOT is /.";
    let p = options(
        "chroot",
        env!("CARGO_PKG_VERSION"),
        &args,
        [
            Spec::new("userspec", None, Required),
            Spec::new("groups", None, Required),
            Spec::new("skip-chdir", None, Flag),
        ],
        HELP,
    );
    let Some((root, words)) = p.operands.split_first() else {
        usage("chroot", "missing operand")
    };
    let (mut spec, mut list, mut skip) = (&b""[..], None, false);
    for o in p.options {
        match o.name {
            "userspec" => spec = o.value.unwrap().as_bytes(),
            "groups" => list = Some(o.value.unwrap().as_bytes()),
            _ => skip = true,
        }
    }
    if skip && fs::canonicalize(root).as_deref().ok() != Some(Path::new("/")) {
        usage(
            "chroot",
            "option --skip-chdir only permitted if NEWROOT is old '/'",
        )
    }
    let before = resolve(spec, list);
    if let Err(e) = process::chroot(&CString::new(root.as_bytes())?) {
        let mut msg = OsString::from("cannot change root directory to ‘");
        msg.push(root);
        msg.push(format!("’: {}", file_error(&e)));
        fail("chroot", msg, 125)
    }
    if !skip {
        std::env::set_current_dir("/")?;
    }
    let identity = resolve(spec, list)
        .or(before)
        .unwrap_or_else(|msg| fail("chroot", msg, 125));
    if let Some(groups) = identity.groups {
        process::setgroups(&groups)?;
    }
    if let Some(gid) = identity.gid {
        process::setgid(gid)?;
    }
    if let Some(uid) = identity.uid {
        process::setuid(uid)?;
    }
    let cmd = if words.is_empty() {
        let mut c = Command::new(std::env::var_os("SHELL").unwrap_or_else(|| "/bin/sh".into()));
        c.arg("-i");
        c
    } else {
        command("chroot", words)
    };
    exec("chroot", cmd)
}
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> std::process::ExitCode {
    bu_sys::restore_sigpipe();
    run(argv).unwrap_or_else(|e| fail("chroot", file_error(&e), 125));
    std::process::ExitCode::SUCCESS
}
