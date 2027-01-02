//! What user_namespaces(7) says, asked of the kernel, as text (`ns_cases`). `user_ns_cases.txt` holds what Linux
//! answered to the same code.
use super::ns::{*, Who::*};

pub const CASES: &[Case] = &[
    ("new", Both, new),
    ("refusals", Both, refusals),
    ("own-map", Both, own_map),
    ("map-text", Root, map_text),
    ("map-writers", Both, map_writers),
    ("gid-map", Both, gid_map),
    ("setgroups-file", Both, setgroups_file),
    ("projid-map", Both, projid_map),
    ("map-views", Root, map_views),
    ("ids", Root, ids_inside),
    ("ids-of-user", User, ids_of_user),
    ("files", Both, files),
    ("file-rights", User, file_rights),
    ("scope", Both, scope),
    ("scope-of-kinds", Both, scope_of_kinds),
    ("processes", Both, processes),
    ("ends-of-sockets", Root, sockets),
    ("credentials", Root, credentials),
    ("signals", Root, signals),
    ("sets-before", Root, sets_before),
    ("rights-over-ids", Root, rights_over_ids),
    ("exec", Root, exec),
    ("exec-of-user", User, exec_of_user),
    ("mounts", Both, mounts),
    ("read-only-metadata", Root, read_only_metadata),
    ("sandbox", Both, sandbox),
    ("nested", Both, nested),
    ("depth", Both, depth),
    ("limit", Both, limit),
    ("join", Both, join),
    ("ioctls", Both, ioctls),
    ("kinds-together", Both, kinds_together),
    ("owners", Root, owners),
    ("ipc", Root, ipc),
];

const CAPS: [&str; 5] = ["CapInh", "CapPrm", "CapEff", "CapBnd", "CapAmb"];

/// `f` in a new user namespace of a child, once the caller has written `uid_map` and `gid_map` for it.
fn mapped(uid_map: &str, gid_map: &str, f: impl FnOnce() -> i32) {
    let (go, up) = (Pipe::new(), Pipe::new());
    let pid = child(|| {
        up.put(unshare(NEWUSER));
        go.get();
        f()
    });
    let made = up.get();
    if made != 0 {
        say!("unshare {}", r(made));
    }
    for (file, map) in [("uid_map", uid_map), ("gid_map", gid_map)] {
        let wrote = write(&format!("/proc/{pid}/{file}"), map);
        if wrote != "ok" {
            say!("{file} {wrote}");
        }
    }
    go.put(1);
    let end = wait(pid);
    if end != "exited 0" {
        say!("{end}");
    }
}

/// `f` in a new user namespace where the caller's own IDs are user and group 0, as an ordinary user can have it.
fn as_root(f: impl FnOnce() -> i32) {
    let [uid, ..] = three(nr::GETRESUID);
    let [gid, ..] = three(nr::GETRESGID);
    let pid = child(|| {
        let made = unshare(NEWUSER);
        if made != 0 {
            say!("unshare {}", r(made));
            return 1;
        }
        write("/proc/self/setgroups", "deny");
        write("/proc/self/uid_map", &format!("0 {uid} 1"));
        write("/proc/self/gid_map", &format!("0 {gid} 1"));
        f()
    });
    let end = wait(pid);
    if end != "exited 0" {
        say!("{end}");
    }
}

fn new() {
    say!("before: {}", ids());
    let before = link("/proc/self/ns/user");
    let [uts, mnt] = ["uts", "mnt"].map(|name| link(&format!("/proc/self/ns/{name}")));
    say!("unshare {}", r(unshare(NEWUSER)));
    say!("another namespace {}", link("/proc/self/ns/user") != before && link("/proc/self/ns/user").starts_with("user:["));
    say!("the others stay {}", link("/proc/self/ns/uts") == uts && link("/proc/self/ns/mnt") == mnt);
    say!("{} groups {}", ids(), groups());
    say!("{}", status("self", &["Uid", "Gid", "Groups"]));
    say!("{}", status("self", &CAPS));
    say!("{}", status("self", &["NoNewPrivs"]));
    say!("securebits {}", r(sc(nr::PRCTL, &[27])));
    for file in ["uid_map", "gid_map", "projid_map", "setgroups"] {
        say!("{file} {:?}", read(&format!("/proc/self/{file}")));
    }
    say!("again {}", r(unshare(NEWUSER)));
    let pid = child_with(SIGCHLD, || {
        say!("a child: {}", ids());
        say!("{}", status("self", &CAPS));
        0
    });
    say!("{}", wait(pid));
}

fn refusals() {
    let thread = |flags: u64| r(fork_with(flags));
    say!("CLONE_FS {}", thread(NEWUSER | CLONE_FS | SIGCHLD));
    say!("CLONE_THREAD {}", thread(NEWUSER | CLONE_THREAD | CLONE_SIGHAND | CLONE_VM));
    say!("CLONE_PARENT {}", {
        let pid = fork_with(NEWUSER | CLONE_PARENT | SIGCHLD);
        if pid == 0 { exit(0) }
        ok(pid)
    });
    second_thread();
    say!("unshare with a second thread {}", r(unshare(NEWUSER)));
    // A caller in a chroot may make none.
    let pid = child(|| {
        if sc(nr::CHROOT, &[c("/proc").as_ptr() as u64]) == 0 {
            say!("in a chroot {}", r(unshare(NEWUSER)));
        } else {
            say!("no chroot");
        }
        0
    });
    wait(pid);
    let pid = child_with(NEWUSER | SIGCHLD, || {
        say!("clone: {} groups {}", ids(), groups());
        0
    });
    say!("{}", wait(pid));
}

/// A process maps itself.
fn own_map() {
    let [uid, ..] = three(nr::GETRESUID);
    let [gid, ..] = three(nr::GETRESGID);
    say!("before unshare: uid_map {}", write("/proc/self/uid_map", "0 0 1"));
    unshare(NEWUSER);
    for (what, map) in [
        ("an ID of another", format!("0 {} 1", uid + 1)),
        ("two IDs", format!("0 {uid} 2")),
        ("two lines", format!("0 {uid} 1\n1 {} 1", uid + 1)),
    ] {
        say!("{what}: {}", write("/proc/self/uid_map", &map));
    }
    say!("its own as 7: {}", write("/proc/self/uid_map", &format!("7 {uid} 1\n")));
    say!("again: {}", write("/proc/self/uid_map", &format!("7 {uid} 1\n")));
    say!("{:?} {}", read("/proc/self/uid_map"), ids());
    say!("gid_map {}", write("/proc/self/gid_map", &format!("8 {gid} 1")));
    say!("setgroups {}", write("/proc/self/setgroups", "deny"));
    say!("gid_map {}", write("/proc/self/gid_map", &format!("8 {gid} 1")));
    say!("{:?} {} groups {}", read("/proc/self/gid_map"), ids(), groups());
    say!("{}", status("self", &["Uid", "Gid", "Groups"]));
    say!("{}", status("self", &CAPS));
}

fn map_text() {
    let long: String = (0..400).map(|n| format!("{n} {n} 1\n")).collect();
    let most: String = (0..340).map(|n| format!("{n} {n} 1\n")).collect();
    let over: String = (0..341).map(|n| format!("{n} {n} 1\n")).collect();
    let page: String = format!("0 0 1\n{}", " ".repeat(4096));
    for (what, map) in [
        ("empty", ""),
        ("a word", "x"),
        ("two fields", "0 0"),
        ("four fields", "0 0 1 1"),
        ("count 0", "0 0 0"),
        ("signed", "-1 0 1"),
        ("hexadecimal", "0x10 0 1"),
        ("octal", "010 0 1"),
        ("wide space", "  0 \t 0     1  \n"),
        ("no newline", "0 0 1"),
        ("an empty line after", "0 0 1\n\n"),
        ("an empty line before", "\n0 0 1\n"),
        ("the same inside", "0 0 1\n0 5 1\n"),
        ("overlapping inside", "0 0 10\n5 100 1\n"),
        ("overlapping outside", "0 0 10\n100 5 1\n"),
        ("side by side", "0 0 10\n10 10 5\n"),
        ("out of order", "10 10 5\n0 0 10\n"),
        ("everything", "0 0 4294967295"),
        ("one more", "0 0 4294967296"),
        ("the last ID", "0 4294967295 1"),
        ("the last ID inside", "4294967295 0 1"),
        ("wraps", "1 0 4294967295"),
        ("340 lines", &most),
        ("341 lines", &over),
        ("400 lines", &long),
        ("over a page", &page),
    ] {
        let (go, up) = (Pipe::new(), Pipe::new());
        let pid = child(|| {
            up.put(unshare(NEWUSER));
            go.get();
            0
        });
        up.get();
        let wrote = write(&format!("/proc/{pid}/uid_map"), map);
        let shown = read(&format!("/proc/{pid}/uid_map"));
        if shown.len() > 200 {
            say!("{what}: {wrote}, {} lines", shown.lines().count());
        } else {
            say!("{what}: {wrote}, {shown:?}");
        }
        go.put(1);
        wait(pid);
    }
}

/// Who may write the map of whom.
fn map_writers() {
    let [uid, ..] = three(nr::GETRESUID);
    let other = |what: &str, map: String, f: &dyn Fn(i64, &str) -> String| {
        let (go, up) = (Pipe::new(), Pipe::new());
        let pid = child(|| {
            up.put(unshare(NEWUSER));
            go.get();
            say!("{what}: inside {}", ids());
            0
        });
        up.get();
        say!("{what}: {}", f(pid, &map));
        go.put(1);
        wait(pid);
    };
    let plain = |pid: i64, map: &str| write(&format!("/proc/{pid}/uid_map"), map);
    other("the parent, its own ID", format!("0 {uid} 1"), &plain);
    other("the parent, many IDs", "0 0 65536".into(), &plain);
    other("the parent, two of its own", format!("0 {uid} 1\n1 {uid} 1"), &plain);
    other("the parent, no root", "0 100 1".into(), &plain);
    if uid == 0 {
        // CAP_SETUID and CAP_SETFCAP of the writer.
        for (what, drop) in [("without CAP_SETUID", 7u32), ("without CAP_SETFCAP", 31), ("without CAP_SYS_ADMIN", 21)] {
            let without = |pid: i64, map: &str| {
                let answer = Pipe::new();
                let map = map.to_string();
                let writer = child(|| {
                    drop_cap(drop);
                    let wrote = write(&format!("/proc/{pid}/uid_map"), &map);
                    say!("{what}, {map:?}: {wrote}");
                    0
                });
                wait(writer);
                answer.only_read();
                String::from("written")
            };
            other(what, "0 0 1".into(), &without);
            other(what, "0 100 1".into(), &without);
            other(what, "0 100 5".into(), &without);
        }
        other("another user", "0 1000 1".into(), &|pid, map| {
            let map = map.to_string();
            let writer = child(|| {
                become_user(1000, 1000, &[]);
                say!("another user: {}", write(&format!("/proc/{pid}/uid_map"), &map));
                0
            });
            wait(writer);
            "written".into()
        });
        // The one who opened the file and the one who writes both count.
        other("opened by a user, written by root", "0 0 1".into(), &|pid, map| {
            let _ = pid;
            let writer = child(|| {
                // Its real user is 0 throughout.
                sc(nr::SETRESUID, &[KEEP, 1000, KEEP]);
                sc(nr::PRCTL, &[4, 1]);
                let (go, up) = (Pipe::new(), Pipe::new());
                let made = child(|| {
                    up.put(unshare(NEWUSER));
                    go.get();
                    0
                });
                up.get();
                let fd = open(&format!("/proc/{made}/uid_map"), O_WRONLY);
                sc(nr::SETRESUID, &[KEEP, 0, KEEP]);
                for map in [map, "0 0 10", "0 1000 1"] {
                    let wrote = if fd < 0 { fd } else { sc(nr::WRITE, &[fd as u64, map.as_ptr() as u64, map.len() as u64]) };
                    say!("write of {map:?} {}", ok(wrote));
                }
                go.put(0);
                wait(made);
                0
            });
            wait(writer);
            "written".into()
        });
    }
    // A sibling in the same new namespace.
    let (go, up) = (Pipe::new(), Pipe::new());
    let pid = child(|| {
        unshare(NEWUSER);
        let first = getpid();
        let second = child(|| {
            say!("a child inside: {}", write(&format!("/proc/{first}/uid_map"), &format!("0 {uid} 1")));
            0
        });
        wait(second);
        say!("{}", ids());
        up.put(0);
        go.get();
        0
    });
    up.get();
    go.put(0);
    wait(pid);
    // A read of another's map is in the reader's own IDs.
    let maps = ["uid_map", "gid_map"].map(|file| read(&format!("/proc/self/{file}")).split_whitespace().collect::<Vec<_>>().join(" "));
    say!("the first namespace's {maps:?}");
}

const KEEP: u64 = u32::MAX as u64;

/// Take `cap` out of the effective and the permitted set.
fn drop_cap(cap: u32) {
    keep_caps(&|sets| {
        let bit = !(1u32 << (cap % 32));
        sets[(cap / 32) as usize * 3] &= bit;
        sets[(cap / 32) as usize * 3 + 1] &= bit;
    });
}

fn keep_caps(change: &dyn Fn(&mut [u32; 6])) -> i64 {
    let header = [0x2008_0522u32, 0];
    let mut sets = [0u32; 6];
    sc(nr::CAPGET, &[header.as_ptr() as u64, sets.as_mut_ptr() as u64]);
    change(&mut sets);
    sc(nr::CAPSET, &[header.as_ptr() as u64, sets.as_ptr() as u64])
}

fn gid_map() {
    let [gid, ..] = three(nr::GETRESGID);
    let one = |what: &str, deny: bool, map: String, parent: bool| {
        let (go, up) = (Pipe::new(), Pipe::new());
        let pid = child(|| {
            unshare(NEWUSER);
            if deny {
                write("/proc/self/setgroups", "deny");
            }
            if !parent {
                say!("{what}: {}", write("/proc/self/gid_map", &map));
            }
            up.put(0);
            go.get();
            say!("{} groups {}, setgroups {:?}", ids(), groups(), read("/proc/self/setgroups"));
            let list = [0u32];
            say!("setgroups(0) {}, setgroups(3) {}, none {}", r(sc(nr::SETGROUPS, &[1, list.as_ptr() as u64])),
                r(sc(nr::SETGROUPS, &[1, [3u32].as_ptr() as u64])), r(sc(nr::SETGROUPS, &[0, 0])));
            0
        });
        up.get();
        if parent {
            say!("{what}: {}", write(&format!("/proc/{pid}/gid_map"), &map));
        }
        go.put(1);
        wait(pid);
    };
    one("itself", false, format!("0 {gid} 1"), false);
    one("itself, denied", true, format!("0 {gid} 1"), false);
    one("the parent", false, format!("0 {gid} 1"), true);
    one("the parent, denied", true, format!("0 {gid} 1"), true);
    one("the parent, a supplementary group", true, "0 10 1".into(), true);
    one("the parent, many", false, "0 0 100".into(), true);
}

fn setgroups_file() {
    let [gid, ..] = three(nr::GETRESGID);
    say!("the first namespace: {:?}, deny {}", read("/proc/self/setgroups"), {
        let pid = child(|| {
            become_user(1000, 1000, &[]);
            say!("as a user: {}", write("/proc/self/setgroups", "deny"));
            0
        });
        wait(pid)
    });
    unshare(NEWUSER);
    let set = |text: &str| write("/proc/self/setgroups", text);
    say!("x {}, Deny {}, empty {}, denyx {}", set("x"), set("Deny"), set(""), set("denyx"));
    say!("allow {} {:?}", set("allow"), read("/proc/self/setgroups"));
    say!("deny with space {} {:?}", set("deny \n"), read("/proc/self/setgroups"));
    say!("deny again {}, allow {} {:?}", set("deny\n"), set("allow"), read("/proc/self/setgroups"));
    say!("gid_map {}, deny {}, allow {}", write("/proc/self/gid_map", &format!("0 {gid} 1")), set("deny"), set("allow"));
    // A new namespace inside takes the denial with it.
    let pid = child(|| {
        unshare(NEWUSER);
        say!("inside: {:?}, allow {}", read("/proc/self/setgroups"), set("allow"));
        0
    });
    wait(pid);
}

fn projid_map() {
    unshare(NEWUSER);
    let set = |text: &str| write("/proc/self/projid_map", text);
    say!("{:?}, {}, {:?}, again {}", read("/proc/self/projid_map"), set("5 6 2\n"), read("/proc/self/projid_map"), set("5 6 2"));
}

/// The same map as each side reads it, and IDs that are in no map.
fn map_views() {
    let (go, up) = (Pipe::new(), Pipe::new());
    let pid = child(|| {
        unshare(NEWUSER);
        up.put(0);
        go.get();
        sc(nr::SETRESGID, &[0, 0, 0]);
        sc(nr::SETRESUID, &[2, 2, 2]);
        sc(nr::PRCTL, &[4, 1]);
        let show = |file: &str| read(file).split_whitespace().collect::<Vec<_>>().join(" ");
        say!("outer reads its own: {}", show("/proc/self/uid_map"));
        let outer = getpid();
        let (down, back) = (Pipe::new(), Pipe::new());
        let inner = child(|| {
            unshare(NEWUSER);
            back.put(0);
            down.get();
            say!("inner reads its own: {}", show("/proc/self/uid_map"));
            say!("inner reads outer's: {}", show(&format!("/proc/{outer}/uid_map")));
            say!("inner: {}", ids());
            0
        });
        back.get();
        say!("an ID that the outer has not: {}", write(&format!("/proc/{inner}/uid_map"), "0 5 1\n1 5000 1"));
        say!("a range that ends outside: {}", write(&format!("/proc/{inner}/uid_map"), "0 5 6"));
        say!("a range over two: {}", write(&format!("/proc/{inner}/uid_map"), "0 0 101"));
        say!("inner's: {}", write(&format!("/proc/{inner}/uid_map"), "0 1 3\n10 102 1"));
        say!("outer reads inner's: {}", show(&format!("/proc/{inner}/uid_map")));
        up.put(inner);
        go.get();
        down.put(0);
        say!("{}", wait(inner));
        0
    });
    up.get();
    say!("outer's: {}", write(&format!("/proc/{pid}/uid_map"), "0 1000 10\n100 5000 10"));
    write(&format!("/proc/{pid}/gid_map"), "0 0 5");
    go.put(0);
    let inner = up.get();
    let show = |file: String| read(&file).split_whitespace().collect::<Vec<_>>().join(" ");
    say!("the first reads outer's: {}", show(format!("/proc/{pid}/uid_map")));
    say!("the first reads inner's: {}", show(format!("/proc/{inner}/uid_map")));
    say!("the first sees inner: {}", status(&inner.to_string(), &["Uid", "Gid"]));
    go.put(0);
    say!("{}", wait(pid));
}

/// The set-ID calls with a map of 10 users.
fn ids_inside() {
    mapped("0 1000 10", "0 2000 10", || {
        say!("unmapped: {} groups {}", ids(), groups());
        say!("setuid(20) {}, setresuid(20) {}, setgid(20) {}", r(sc(nr::SETUID, &[20])),
            r(sc(nr::SETRESUID, &[20, 20, 20])), r(sc(nr::SETGID, &[20])));
        say!("setuid(-1) {}, setuid(65534) {}", r(sc(nr::SETUID, &[KEEP])), r(sc(nr::SETUID, &[65534])));
        say!("setgid(3) {}, setgroups {}", r(sc(nr::SETGID, &[3])), {
            let list = [4u32, 5];
            r(sc(nr::SETGROUPS, &[2, list.as_ptr() as u64]))
        });
        say!("setgroups of an unmapped {}", r(sc(nr::SETGROUPS, &[1, [50u32].as_ptr() as u64])));
        say!("setresuid(5, 6, 7) {}", r(sc(nr::SETRESUID, &[5, 6, 7])));
        say!("{} groups {}", ids(), groups());
        say!("{}", status("self", &["Uid", "Gid", "Groups"]));
        say!("{}", status("self", &CAPS));
        say!("setfsuid(5) {}, then {}", r(sc(nr::SETFSUID, &[5])), r(sc(nr::SETFSUID, &[50])));
        say!("setresuid(0) {}, setuid(5) {}", r(sc(nr::SETRESUID, &[KEEP, 0, KEEP])), r(sc(nr::SETUID, &[5])));
        0
    });
    // From outside, the same process has the IDs of the kernel.
    let (go, up) = (Pipe::new(), Pipe::new());
    let pid = child(|| {
        unshare(NEWUSER);
        up.put(0);
        go.get();
        sc(nr::SETGROUPS, &[1, [4u32].as_ptr() as u64]);
        sc(nr::SETRESGID, &[3, 3, 3]);
        sc(nr::SETRESUID, &[1, 2, 2]);
        up.put(0);
        go.get();
        0
    });
    up.get();
    write(&format!("/proc/{pid}/uid_map"), "0 1000 10");
    write(&format!("/proc/{pid}/gid_map"), "0 2000 10");
    go.put(0);
    up.get();
    say!("from outside: {}", status(&pid.to_string(), &["Uid", "Gid", "Groups"]));
    go.put(0);
    wait(pid);
}

fn ids_of_user() {
    as_root(|| {
        say!("{} groups {}", ids(), groups());
        say!("setuid(0) {}, setuid(1) {}, setuid(1000) {}", r(sc(nr::SETUID, &[0])), r(sc(nr::SETUID, &[1])),
            r(sc(nr::SETUID, &[1000])));
        say!("setgroups {}", r(sc(nr::SETGROUPS, &[0, 0])));
        say!("setgid(0) {}, setgid(10) {}", r(sc(nr::SETGID, &[0])), r(sc(nr::SETGID, &[10])));
        say!("{}", status("self", &CAPS));
        0
    });
}

/// st_uid and st_gid of the file at `path`.
fn owner(path: &str) -> String {
    use std::os::unix::fs::MetadataExt;
    match std::fs::symlink_metadata(path) {
        Ok(found) => format!("{}:{}", found.uid(), found.gid()),
        Err(error) => r(-i64::from(error.raw_os_error().unwrap_or(0))),
    }
}

fn chown(path: &str, uid: u32, gid: u32) -> String {
    r(sc(nr::FCHOWNAT, &[AT_FDCWD, c(path).as_ptr() as u64, uid.into(), gid.into(), 0x100]))
}

fn chmod(path: &str, mode: u32) -> String {
    r(sc(nr::FCHMODAT, &[AT_FDCWD, c(path).as_ptr() as u64, mode.into()]))
}

/// A folder of the case's own in /tmp, which the case empties.
struct Folder(String);

impl Folder {
    fn new(name: &str) -> Self {
        let path = format!("/tmp/ns-cases-{name}-{}", getpid());
        std::fs::create_dir(&path).unwrap();
        chmod(&path, 0o777);
        Self(path)
    }
    fn at(&self, name: &str) -> String {
        format!("{}/{name}", self.0)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Whose files are whose, and who may change that.
fn files() {
    let folder = Folder::new("files");
    let own = folder.at("own");
    std::fs::write(&own, "x").unwrap();
    say!("outside: {}", owner(&own));
    as_root(|| {
        say!("own {}, /proc {}, / {}", owner(&own), owner("/proc"), owner("/"));
        say!("chown to 0 {}, to 1 {}, to 65534 {}, to -1 {}", chown(&own, 0, 0), chown(&own, 1, u32::MAX), chown(&own, 65534, u32::MAX),
            chown(&own, u32::MAX, u32::MAX));
        let made = folder.at("made");
        std::fs::write(&made, "x").unwrap();
        say!("made {}", owner(&made));
        say!("chmod of / {}", chmod("/", 0o755));
        0
    });
    say!("outside: made {}", owner(&folder.at("made")));
    let pid = child_with(NEWUSER | SIGCHLD, || {
        // IDs that are not mapped own nothing new.
        say!("unmapped: create {}", ok(open(&folder.at("none"), O_WRONLY | O_CREAT)));
        say!("read own {}", read(&own));
        0
    });
    wait(pid);
    say!("outside: none {}", owner(&folder.at("none")));
}

/// Capabilities over files of a user that is mapped and of one that is not.
fn file_rights() {
    let folder = Folder::new("rights");
    let own = folder.at("own");
    std::fs::write(&own, "x").unwrap();
    chmod(&own, 0);
    say!("outside: read {}", read(&own));
    as_root(|| {
        say!("a file of mode 0 of its own: read {}", read(&own));
        say!("root's: /etc/shadow {}", if read("/etc/shadow") == "EACCES" { "EACCES" } else { "read" });
        say!("write to /etc/passwd {}", ok(open("/etc/passwd", O_WRONLY)));
        say!("create in /etc {}", ok(open("/etc/ns-cases", O_WRONLY | O_CREAT)));
        say!("chmod /etc {}, chown /etc {}", chmod("/etc", 0o755), chown("/etc", 0, 0));
        say!("set-user-ID on its own {}", chmod(&own, 0o4755));
        0
    });
}

/// What the capabilities inside do to what the first namespace owns.
fn scope() {
    let machine = read("/proc/sys/kernel/hostname");
    as_root(|| {
        let text = c("inner");
        let at = text.as_ptr() as u64;
        say!("caps {}", status("self", &["CapEff"]));
        say!("sethostname {}", r(sc(nr::SETHOSTNAME, &[at, 5])));
        let mut now = [0u64; 2];
        sc(nr::CLOCK_GETTIME, &[0, now.as_mut_ptr() as u64]);
        say!("clock_settime {}", r(sc(nr::CLOCK_SETTIME, &[0, now.as_ptr() as u64])));
        say!("swapon {}", r(sc(nr::SWAPON, &[c("/none").as_ptr() as u64, 0])));
        say!("mknod of a device {}", r(sc(nr::MKNODAT, &[AT_FDCWD, c("/tmp/ns-device").as_ptr() as u64, 0o020600, 0x103])));
        say!("mount {}", r(sc(nr::MOUNT, &[c("none").as_ptr() as u64, c("/tmp").as_ptr() as u64, c("tmpfs").as_ptr() as u64, 0, 0])));
        say!("umount {}", r(sc(nr::UMOUNT2, &[c("/proc").as_ptr() as u64, 0])));
        say!("a hard limit up {}", raise_limit());
        say!("priority -5 {}", r(sc(nr::SETPRIORITY, &[0, 0, (-5i64) as u64])));
        say!("real time {}", r(sc(nr::SCHED_SETSCHEDULER, &[0, 1, [1u32].as_ptr() as u64])));
        say!("port 80 {}", port_80());
        say!("a raw socket {}", ok(sc(nr::SOCKET, &[2, 3, 1])));
        say!("the kernel's log is refused {}", open("/proc/kmsg", O_RDONLY) < 0);
        say!("oom_score_adj -100 {}", write("/proc/self/oom_score_adj", "-100"));
        say!("a sysctl {}", write("/proc/sys/kernel/hostname", &read("/proc/sys/kernel/hostname")));
        say!("unshare of a UTS namespace {}", r(unshare(NEWUTS)));
        say!("chroot {}", r(sc(nr::CHROOT, &[c("/").as_ptr() as u64])));
        0
    });
    say!("the name of the machine is still its own {}", read("/proc/sys/kernel/hostname") == machine);
}

fn raise_limit() -> String {
    // RLIMIT_NOFILE to 100, and its hard limit up again.
    let (low, high) = ([100u64, 100], [100u64, 200]);
    let lowered = r(sc(nr::PRLIMIT64, &[0, 7, low.as_ptr() as u64, 0]));
    format!("{lowered} {}", r(sc(nr::PRLIMIT64, &[0, 7, high.as_ptr() as u64, 0])))
}

fn port_80() -> String {
    let fd = sc(nr::SOCKET, &[2, 1, 0]);
    // struct sockaddr_in: 127.0.0.1, port 80.
    let address = [2u8, 0, 0, 80, 127, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0];
    let bound = r(sc(nr::BIND, &[fd as u64, address.as_ptr() as u64, 16]));
    close(fd);
    bound
}

/// The same capabilities over namespaces that the new one owns.
fn scope_of_kinds() {
    let machine = read("/proc/sys/kernel/hostname");
    as_root(|| {
        say!("unshare {}", r(unshare(NEWUTS | NEWNS | NEWIPC)));
        say!("sethostname {}", r(sc(nr::SETHOSTNAME, &[c("inner").as_ptr() as u64, 5])));
        say!("the file {:?}, written {}", read("/proc/sys/kernel/hostname"), write("/proc/sys/kernel/hostname", "second"));
        say!("{:?}", read("/proc/sys/kernel/hostname"));
        say!("tmpfs on /tmp {}", mount("none", "/tmp", "tmpfs", 0, ""));
        say!("a file there {}", {
            std::fs::write("/tmp/x", "x").unwrap();
            owner("/tmp/x")
        });
        say!("a device there {}", r(sc(nr::MKNODAT, &[AT_FDCWD, c("/tmp/null").as_ptr() as u64, 0o020600, 0x103])));
        say!("a fifo there {}", r(sc(nr::MKNODAT, &[AT_FDCWD, c("/tmp/fifo").as_ptr() as u64, 0o010600, 0])));
        say!("umount {}", r(sc(nr::UMOUNT2, &[c("/tmp").as_ptr() as u64, 0])));
        0
    });
    say!("the machine's name is its own {}", read("/proc/sys/kernel/hostname") == machine);
}

fn mount(source: &str, target: &str, kind: &str, flags: u64, data: &str) -> String {
    let [source, target, kind, data] = [source, target, kind, data].map(c);
    r(sc(nr::MOUNT, &[source.as_ptr() as u64, target.as_ptr() as u64, kind.as_ptr() as u64, flags, data.as_ptr() as u64]))
}

/// Signals, tracing, and looking at processes outside and inside.
fn processes() {
    let stay = Pipe::new();
    let peer = child(|| {
        sc(nr::PRCTL, &[4, 1]);
        stay.get();
        0
    });
    let (go, up) = (Pipe::new(), Pipe::new());
    let pid = child(|| {
        unshare(NEWUSER);
        write("/proc/self/setgroups", "deny");
        up.put(0);
        go.get();
        say!("signal 0 to a peer outside {}, to init {}", r(sc(nr::KILL, &[peer as u64, 0])), r(sc(nr::KILL, &[1, 0])));
        say!("a peer's ns is seen {}", link(&format!("/proc/{peer}/ns/user")).starts_with("user"));
        say!("a peer's environ {}", ok(open(&format!("/proc/{peer}/environ"), O_RDONLY)));
        say!("PTRACE_SEIZE of a peer {}", r(sc(nr::PTRACE, &[0x4206, peer as u64, 0, 0])));
        say!("priority of a peer {}", r(sc(nr::SETPRIORITY, &[0, peer as u64, 5])));
        let own = child(|| {
            sleep_ms(10_000);
            0
        });
        say!("PTRACE_SEIZE of a child {}", r(sc(nr::PTRACE, &[0x4206, own as u64, 0, 0])));
        say!("kill a child {}, {}", r(sc(nr::KILL, &[own as u64, SIGKILL])), wait(own));
        up.put(0);
        go.get();
        0
    });
    up.get();
    let [uid, ..] = three(nr::GETRESUID);
    write(&format!("/proc/{pid}/uid_map"), &format!("0 {uid} 1"));
    go.put(0);
    up.get();
    // The one who made it is its owner, and has every capability in it.
    say!("from outside: ns {}", link(&format!("/proc/{pid}/ns/user")).starts_with("user"));
    say!("PTRACE_SEIZE from outside {}", r(sc(nr::PTRACE, &[0x4206, pid as u64, 0, 0])));
    say!("{}", status(&pid.to_string(), &["Uid", "CapEff"]));
    sc(nr::KILL, &[pid as u64, SIGKILL]);
    say!("{}", wait(pid));
    stay.put(0);
    say!("{}", wait(peer));
}

/// The IDs that a socket's other end, a message, and a signal bring, as each side sees them.
fn sockets() {
    let mut pair = [0i32; 2];
    sc(nr::SOCKETPAIR, &[1, 2, 0, pair.as_mut_ptr() as u64]);
    let one = 1u32;
    for fd in pair {
        // SO_PASSCRED
        sc(nr::SETSOCKOPT, &[fd as u64, 1, 16, &raw const one as u64, 4]);
    }
    let peer = |fd: i32| {
        let (mut found, mut len) = ([0u32; 3], 12u32);
        sc(nr::GETSOCKOPT, &[fd as u64, 1, 17, found.as_mut_ptr() as u64, &raw mut len as u64]);
        format!("{}:{}", found[1], found[2])
    };
    say!("outside: peer {}", peer(pair[0]));
    send(pair[0], None);
    send(pair[0], Some([getpid() as u32, 500, 500]));
    mapped("0 1000 10\n10 0 1", "0 2000 10\n10 0 1", || {
        say!("inside: peer {}", peer(pair[0]));
        say!("from outside {}", receive(pair[1]).1);
        say!("and {}", receive(pair[1]).1);
        sc(nr::SETRESGID, &[3, 3, 3]);
        sc(nr::SETRESUID, &[KEEP, 4, 10]);
        say!("{}", ids());
        say!("as itself {}", send(pair[1], Some([getpid() as u32, 4, 3])));
        say!("as 10 {}, as 20 {}", send(pair[1], Some([getpid() as u32, 10, 3])), send(pair[1], Some([getpid() as u32, 20, 3])));
        sc(nr::SETRESUID, &[KEEP, 10, KEEP]);
        say!("as 1 with every capability inside {}", send(pair[1], Some([getpid() as u32, 1, 1])));
        send(pair[1], None);
        0
    });
    for _ in 0..4 {
        let (len, from) = receive(pair[0]);
        say!("outside: {} {from}", r(len));
    }
    let own = getpid() as u32;
    say!("a process that does not exist {}", send(pair[0], Some([0x3fff_ffff, 0, 0])));
    wait(child(|| {
        become_user(1000, 1000, &[]);
        let me = getpid() as u32;
        say!("a user as itself {}", send(pair[0], Some([me, 1000, 1000])));
        say!("as its parent {}", send(pair[0], Some([own, 1000, 1000])));
        say!("as no process {}", send(pair[0], Some([0x3fff_ffff, 1000, 1000])));
        say!("as another user {}, of another group {}", send(pair[0], Some([me, 0, 1000])), send(pair[0], Some([me, 1000, 0])));
        say!("as no user {}", send(pair[0], Some([me, u32::MAX, 1000])));
        0
    }));
}

/// SO_PASSCRED: the messages that come with one byte, by the room there is for them.
fn credentials() {
    let pair = |kind: u64| {
        let mut pair = [0i32; 2];
        sc(nr::SOCKETPAIR, &[1, kind, 0, pair.as_mut_ptr() as u64]);
        pair
    };
    let option = |fd: i32, value: Option<i32>| {
        let (mut value, set, mut len) = (value.unwrap_or(9), value.is_some(), 4u32);
        let at = &raw mut value as u64;
        let done = if set { sc(nr::SETSOCKOPT, &[fd as u64, 1, 16, at, 4]) } else { sc(nr::GETSOCKOPT, &[fd as u64, 1, 16, at, &raw mut len as u64]) };
        format!("{}:{value}", r(done))
    };
    let control = |fd: i32, room: u64| {
        let mut bytes = [0u8; 16];
        let iov = [bytes.as_mut_ptr() as u64, 16];
        let mut words = [0u64; 16];
        let mut message =
            Message { name: 0, name_len: 0, iov: &iov, iov_len: 1, control: words.as_mut_ptr(), control_len: room, flags: 0 };
        let len = sc(nr::RECVMSG, &[fd as u64, &raw mut message as u64, 0x40]);
        let mut line = format!("{} bytes, flags {:#x}, {} of control", r(len), message.flags, message.control_len);
        let mut at = 0;
        while at + 16 <= message.control_len as usize && words[at / 8] >= 16 {
            let (len, kind) = (words[at / 8] as usize, words[at / 8 + 1]);
            line += &format!("; {} {} long {len}", kind as u32, kind >> 32);
            if kind >> 32 == 1 {
                sc(nr::CLOSE, &[words[at / 8 + 2] as u32 as u64]);
            } else if len == 28 {
                line += &format!(" {} {}:{}", words[at / 8 + 2] as u32 == getpid() as u32, words[at / 8 + 2] >> 32, words[at / 8 + 3] as u32);
            }
            at += len.div_ceil(8) * 8;
        }
        line
    };
    // One byte with SCM_RIGHTS of standard input, and with SCM_CREDENTIALS of `len` bytes after it.
    let both = |fd: i32, len: u64| {
        let me = u64::from(getpid() as u32);
        let mut words = [20, 1 | 1 << 32, 0, len, 1 | 2 << 32, me | 3 << 32, 4, 0];
        let iov = [b"b".as_ptr() as u64, 1];
        let message = Message { name: 0, name_len: 0, iov: &iov, iov_len: 1, control: words.as_mut_ptr(), control_len: 24 + len.div_ceil(8) * 8, flags: 0 };
        r(sc(nr::SENDMSG, &[fd as u64, &raw const message as u64, 0]))
    };
    for kind in [1, 2, 5] {
        let [one, two] = pair(kind);
        say!("type {kind}: at first {}", option(two, None));
        both(one, 28);
        say!("without the option: {}", control(two, 128));
        say!("set {}, then {}", option(two, Some(7)), option(two, None));
        for room in [128, 48, 40, 32, 24, 16, 8, 0] {
            both(one, 28);
            say!("{room}: {}", control(two, room));
        }
        say!("lengths {}, {}, {}", both(one, 27), both(one, 32), both(one, 16));
        // Two senders of a stream.
        for on in [1, 0] {
            option(two, Some(on));
            send(one, None);
            send(one, Some([getpid() as u32, 3, 4]));
            send(one, Some([getpid() as u32, 3, 4]));
            say!("three sends of two users: {}", control(two, 128));
            while !control(two, 128).starts_with('E') {}
        }
    }
    // More than goes at once: each part has the sender that the call named.
    let [one, two] = pair(1);
    option(two, Some(1));
    const LONG: usize = 700_000;
    let sender = child(|| {
        let bytes = vec![b'b'; LONG];
        let iov = [bytes.as_ptr() as u64, LONG as u64];
        let mut words = [28, 1 | 2 << 32, u64::from(getpid() as u32) | 3 << 32, 4];
        let message = Message { name: 0, name_len: 0, iov: &iov, iov_len: 1, control: words.as_mut_ptr(), control_len: 32, flags: 0 };
        i32::from(sc(nr::SENDMSG, &[one as u64, &raw const message as u64, 0]) != LONG as i64)
    });
    let (mut got, mut bytes, mut senders) = (0, vec![0u8; 65536], Vec::new());
    while got < LONG {
        let (iov, mut words) = ([bytes.as_mut_ptr() as u64, bytes.len() as u64], [0u64; 8]);
        let mut message = Message { name: 0, name_len: 0, iov: &iov, iov_len: 1, control: words.as_mut_ptr(), control_len: 64, flags: 0 };
        let len = sc(nr::RECVMSG, &[two as u64, &raw mut message as u64, 0]);
        if len <= 0 {
            break;
        }
        got += len as usize;
        senders.push(format!("{} {}:{}", words[2] as u32 == sender as u32, words[2] >> 32, words[3] as u32));
    }
    senders.dedup();
    say!("a long send: {}, all {}, from {senders:?}", wait(sender), got == LONG);
    // No room that can be written: the descriptor that came is closed, and its pipe has no writer.
    let mut ends = [0i32; 2];
    sc(nr::PIPE2, &[ends.as_mut_ptr() as u64, 0o4000]);
    let iov = [bytes.as_mut_ptr() as u64, 1];
    let mut words = [20, 1 | 1 << 32, ends[1] as u64];
    let message = Message { name: 0, name_len: 0, iov: &iov, iov_len: 1, control: words.as_mut_ptr(), control_len: 24, flags: 0 };
    sc(nr::SENDMSG, &[one as u64, &raw const message as u64, 0]);
    sc(nr::CLOSE, &[ends[1] as u64]);
    let nowhere = |iov: &[u64; 2]| {
        let mut message = Message { name: 0, name_len: 0, iov, iov_len: 1, control: 8 as *mut u64, control_len: 128, flags: 0 };
        let got = sc(nr::RECVMSG, &[two as u64, &raw mut message as u64, 0]);
        format!("{}, flags {:#x}, {} of control", r(got), message.flags, message.control_len)
    };
    let told = nowhere(&iov);
    let left = sc(nr::READ, &[ends[0] as u64, bytes.as_mut_ptr() as u64, 1]);
    send(one, None);
    say!("a control buffer that is not there: {told}, and the pipe reads {}; without a descriptor {}", r(left), nowhere(&iov));
    // The address family, a zero, and a name: an abstract one, which lasts as long as the socket.
    let name = |text: &str| {
        let mut bytes = [0u8; 32];
        bytes[0] = 1;
        bytes[3..3 + text.len()].copy_from_slice(text.as_bytes());
        (bytes, 3 + text.len() as u64)
    };
    let named = |fd: i32| {
        let (mut bytes, mut len) = ([0u8; 32], 32u32);
        sc(nr::GETSOCKNAME, &[fd as u64, bytes.as_mut_ptr() as u64, &raw mut len as u64]);
        format!("a name of {len}, abstract {}", len > 2 && bytes[2] == 0)
    };
    for kind in [1, 2] {
        let server = sc(nr::SOCKET, &[1, kind, 0]) as i32;
        let (at, len) = name("ns-credentials");
        sc(nr::BIND, &[server as u64, at.as_ptr() as u64, len]);
        sc(nr::LISTEN, &[server as u64, 1]);
        option(server, Some(1));
        let client = sc(nr::SOCKET, &[1, kind, 0]) as i32;
        option(client, Some(1));
        say!("type {kind}: {}, connect {}, {}", named(client), sc(nr::CONNECT, &[client as u64, at.as_ptr() as u64, len]), named(client));
        let other = sc(nr::SOCKET, &[1, kind, 0]) as i32;
        say!("without the option: connect {}, {}", sc(nr::CONNECT, &[other as u64, at.as_ptr() as u64, len]), named(other));
        if kind == 1 {
            let taken = sc(nr::ACCEPT, &[server as u64, 0, 0]) as i32;
            say!("the accepted one's {}", option(taken, None));
        }
        for fd in [server, client, other] {
            sc(nr::CLOSE, &[fd as u64]);
        }
    }
    let internet = sc(nr::SOCKET, &[2, 2, 0]) as i32;
    say!("of another family {}, {}", option(internet, None), option(internet, Some(1)));
}

/// Block SIGUSR1, and wait for it: si_code and si_uid.
fn signal_uid(f: impl FnOnce()) -> String {
    let set = 1u64 << (SIGUSR1 - 1);
    sc(nr::RT_SIGPROCMASK, &[0, &raw const set as u64, 0, 8]);
    f();
    let (mut info, time) = ([0u32; 32], [5u64, 0]);
    let got = sc(nr::RT_SIGTIMEDWAIT, &[&raw const set as u64, info.as_mut_ptr() as u64, time.as_ptr() as u64, 8]);
    format!("{} code {} uid {}", r(got), info[2] as i32, info[5])
}

fn signals() {
    let main = getpid();
    let set = 1u64 << (SIGUSR1 - 1);
    sc(nr::RT_SIGPROCMASK, &[0, &raw const set as u64, 0, 8]);
    mapped("0 1000 10", "0 2000 10", || {
        let own = getpid();
        // From one of its own, and from a user that it has no ID for.
        say!("inside: {}", signal_uid(|| {
            wait(child(|| {
                sc(nr::SETRESUID, &[3, 3, 3]);
                sc(nr::KILL, &[own as u64, SIGUSR1]) as i32
            }));
        }));
        // Its real user is still the outer one's, so it may.
        let set = sc(nr::SETRESUID, &[KEEP, 4, 4]);
        say!("out of the namespace: {} {}", r(set), r(sc(nr::KILL, &[main as u64, SIGUSR1])));
        0
    });
    say!("outside: {}", signal_uid(|| ()));
    mapped("0 1000 10", "0 2000 10", || {
        sc(nr::SETRESUID, &[4, 4, 4]);
        say!("as another user, out of the namespace: {}", r(sc(nr::KILL, &[main as u64, SIGUSR1])));
        0
    });
    let (go, up) = (Pipe::new(), Pipe::new());
    let pid = child(|| {
        unshare(NEWUSER);
        say!("an unmapped sender: {}", signal_uid(|| {
            up.put(0);
        }));
        go.get();
        // The first namespace's process has user 0 as the ID of this one.
        0
    });
    up.get();
    sc(nr::KILL, &[pid as u64, SIGUSR1]);
    go.put(0);
    wait(pid);
}

/// The sets, the securebits, and the bounding set that a caller had before.
fn sets_before() {
    keep_caps(&|sets| sets[2] = 1 << 10);
    say!("ambient {}", r(sc(nr::PRCTL, &[47, 2, 10, 0, 0])));
    say!("bounding {}", r(sc(nr::PRCTL, &[24, 21])));
    say!("securebits {}", r(sc(nr::PRCTL, &[28, 0x11])));
    say!("before: {}", status("self", &CAPS));
    say!("unshare {}", r(unshare(NEWUSER)));
    say!("after: {}, securebits {}", status("self", &CAPS), r(sc(nr::PRCTL, &[27])));
}

/// Capabilities over files whose user, or whose group, or both have an ID inside.
fn rights_over_ids() {
    let folder = Folder::new("over");
    let names = [("both", 1005, 2005), ("user", 1005, 0), ("group", 0, 2005), ("neither", 0, 0)];
    for (name, uid, gid) in names {
        std::fs::write(folder.at(name), "x").unwrap();
        chown(&folder.at(name), uid, gid);
        chmod(&folder.at(name), 0o2070);
    }
    mapped("0 1000 10", "0 2000 10", || {
        sc(nr::SETGROUPS, &[0, 0]);
        sc(nr::SETRESGID, &[1, 1, 1]);
        sc(nr::SETRESUID, &[0, 0, 0]);
        for (name, ..) in names {
            let path = folder.at(name);
            say!("{name} {}: read {}, chmod {}, chown to 3:3 {}, to itself {}", owner(&path), read(&path), chmod(&path, 0o2071), chown(&path, 3, 3),
                chown(&path, u32::MAX, u32::MAX));
            use std::os::unix::fs::MetadataExt;
            say!("mode {:o}", std::fs::metadata(&path).unwrap().mode());
            say!("removed {}", std::fs::remove_file(&path).is_ok());
        }
        0
    });
}

#[repr(C)]
struct Message {
    name: u64,
    name_len: u32,
    iov: *const [u64; 2],
    iov_len: u64,
    control: *mut u64,
    control_len: u64,
    flags: u32,
}

/// Send one byte, with SCM_CREDENTIALS of `ids` ([pid, uid, gid]) if there are any.
pub fn send(fd: i32, ids: Option<[u32; 3]>) -> String {
    let byte = *b"b";
    let iov = [byte.as_ptr() as u64, 1];
    let mut control = [0u64; 4];
    if let Some([pid, uid, gid]) = ids {
        control = [28, 1 | 2 << 32, u64::from(pid) | u64::from(uid) << 32, u64::from(gid)];
    }
    let message = Message {
        name: 0,
        name_len: 0,
        iov: &iov,
        iov_len: 1,
        control: if ids.is_some() { control.as_mut_ptr() } else { std::ptr::null_mut() },
        control_len: if ids.is_some() { 32 } else { 0 },
        flags: 0,
    };
    r(sc(nr::SENDMSG, &[fd as u64, &raw const message as u64, 0]))
}

/// Receive one: its length, and the user and group of its SCM_CREDENTIALS. It does not wait.
pub fn receive(fd: i32) -> (i64, String) {
    let mut bytes = [0u8; 16];
    let iov = [bytes.as_mut_ptr() as u64, 16];
    let mut control = [0u64; 8];
    let mut message =
        Message { name: 0, name_len: 0, iov: &iov, iov_len: 1, control: control.as_mut_ptr(), control_len: 64, flags: 0 };
    let mut len = -11;
    for _ in 0..200 {
        len = sc(nr::RECVMSG, &[fd as u64, &raw mut message as u64, 0x40]);
        if len != -11 {
            break;
        }
        sleep_ms(10);
    }
    if control[1] != 1 | 2 << 32 {
        return (len, "no credentials".into());
    }
    (len, format!("{}:{}", control[2] >> 32, control[3] as u32))
}

/// A program at `path` that is a copy of this one, whose first argument tells it to show its IDs.
fn copy_of_program(path: &str, mode: u32, uid: u32, gid: u32) {
    std::fs::copy("/proc/self/exe", path).unwrap();
    chown(path, uid, gid);
    chmod(path, mode);
}

/// Run `path --show-ids` in a child.
fn show(path: &str) {
    let pid = child(|| {
        let (path, word) = (c(path), c(SHOW));
        let argv = [path.as_ptr() as u64, word.as_ptr() as u64, 0];
        let failed = sc(nr::EXECVE, &[path.as_ptr() as u64, argv.as_ptr() as u64, [0u64].as_ptr() as u64]);
        say!("execve {}", r(failed));
        0
    });
    let end = wait(pid);
    if end != "exited 0" {
        say!("{end}");
    }
}

pub const SHOW: &str = "--show-ids";

/// What a program that `show` runs prints. It is one line, on standard error's place: the case's descriptor.
pub fn shown() -> String {
    let secure = read_auxv(23);
    let [uid, euid] = [read_auxv(11), read_auxv(12)];
    format!("{}, {}, auxv {uid} {euid} secure {secure}", ids(), status("self", &["CapPrm", "CapEff"]))
}

fn read_auxv(kind: u64) -> String {
    // They follow the environment on the stack that the program was started with.
    unsafe extern "C" {
        static environ: *const *const u8;
    }
    unsafe {
        let mut at = environ;
        while !(*at).is_null() {
            at = at.add(1);
        }
        let mut pair = at.add(1).cast::<[u64; 2]>();
        while (*pair)[0] != 0 {
            if (*pair)[0] == kind {
                return (*pair)[1].to_string();
            }
            pair = pair.add(1);
        }
    }
    "none".into()
}

/// Programs with a set-user-ID bit under a map.
fn exec() {
    let folder = Folder::new("exec");
    let paths = ["plain", "of-mapped", "of-unmapped", "group-of-unmapped", "of-mapped-root"].map(|name| folder.at(name));
    copy_of_program(&paths[0], 0o755, 0, 0);
    copy_of_program(&paths[1], 0o4755, 1005, 2000);
    copy_of_program(&paths[2], 0o4755, 0, 2000);
    copy_of_program(&paths[3], 0o6755, 1005, 0);
    copy_of_program(&paths[4], 0o4755, 1000, 2000);
    mapped("0 1000 10", "0 2000 10", || {
        for path in &paths {
            say!("unmapped IDs run {}", path.rsplit('/').next().unwrap());
            show(path);
        }
        sc(nr::SETRESGID, &[3, 3, 3]);
        sc(nr::SETRESUID, &[0, 0, 0]);
        for path in &paths {
            say!("user 0 runs {}", path.rsplit('/').next().unwrap());
            show(path);
        }
        sc(nr::SETRESUID, &[4, 4, 4]);
        for path in &paths {
            say!("user 4 runs {}", path.rsplit('/').next().unwrap());
            show(path);
        }
        0
    });
    // The map makes user 0 of the kernel an ordinary one inside.
    mapped("7 0 1", "7 0 1", || {
        say!("user 0 of the machine is 7 inside");
        show(&paths[0]);
        0
    });
}

fn exec_of_user() {
    let folder = Folder::new("exec-user");
    let plain = folder.at("plain");
    copy_of_program(&plain, 0o755, 1000, 1000);
    as_root(|| {
        show(&plain);
        0
    });
    let pid = child_with(NEWUSER | SIGCHLD, || {
        show(&plain);
        0
    });
    wait(pid);
}

/// The mounts that a mount namespace of an ordinary user's may have.
fn mounts() {
    as_root(|| {
        say!("unshare {}", r(unshare(NEWNS)));
        say!("tmpfs {}", mount("none", "/tmp", "tmpfs", 0, "mode=755"));
        std::fs::create_dir("/tmp/a").unwrap();
        std::fs::create_dir("/tmp/b").unwrap();
        std::fs::write("/tmp/file", "x").unwrap();
        say!("tmpfs of uid 0 {}, of uid 5 {}", mount("none", "/tmp/a", "tmpfs", 0, "uid=0"), mount("none", "/tmp/b", "tmpfs", 0, "uid=5"));
        say!("a bind {}", mount("/tmp/a", "/tmp/b", "", 0x1000, ""));
        say!("the bind read-only {}, and writable {}", mount("", "/tmp/b", "", 0x1021, ""), mount("", "/tmp/b", "", 0x1020, ""));
        say!("ext4 {}, vfat {}", mount("/dev/none", "/tmp/a", "ext4", 0, ""), mount("/dev/none", "/tmp/a", "vfat", 0, ""));
        say!("private {}", mount("", "/", "", 0x4_4000, ""));
        // What came with the copy of the outer mounts stays as it is there.
        say!("umount of an inherited one {}", r(sc(nr::UMOUNT2, &[c("/proc").as_ptr() as u64, 0])));
        say!("umount of its own {}", r(sc(nr::UMOUNT2, &[c("/tmp/a").as_ptr() as u64, 2])));
        let here = |path: &str| std::env::set_current_dir(path).map(|()| link("/proc/self/cwd"));
        say!("one on another {}, {}", mount("none", "/tmp/a", "tmpfs", 0, ""), mount("none", "/tmp/a", "tmpfs", 0, ""));
        std::fs::create_dir("/tmp/a/in").unwrap();
        say!("there {:?}, in it {:?}, and above {:?}", here("/tmp/a"), here("in"), here("../.."));
        let of_tmp = std::fs::read_to_string("/proc/self/mountinfo").unwrap();
        say!("/tmp is a mount {}", of_tmp.lines().any(|line| line.split(' ').nth(4) == Some("/tmp")));
        0
    });
}

/// Every call that changes the mode, the owner, the times, an extended attribute, or the flags of something, in every
/// way of naming it: what each says that is not EROFS. `early` is a descriptor from before the mount became read-only.
fn not_read_only(path: &str, early: Option<i64>, flags: u64) -> Vec<String> {
    use std::os::unix::fs::MetadataExt;
    const O_PATH: u64 = 0o1000_0000;
    const EMPTY: u64 = 0x1000;
    let mode = std::fs::metadata(path).map_or(0o644, |data| data.mode() & 0o7777).into();
    let (times, name) = ([1u64, 0, 1, 0], c("user.test"));
    let (times, name) = (times.as_ptr() as u64, name.as_ptr() as u64);
    let mut others = Vec::new();
    let mut tell = |way: &str, answers: &[(&str, i64)]| {
        others.extend(answers.iter().filter(|(_, got)| *got != -30).map(|(call, got)| format!("{way} {call} {}", r(*got))));
    };
    let by_path = |path: &str| {
        let path = c(path);
        let path = path.as_ptr() as u64;
        [
            ("chmod", sc(nr::FCHMODAT, &[AT_FDCWD, path, mode])),
            ("chown", sc(nr::FCHOWNAT, &[AT_FDCWD, path, 0, 0, 0])),
            ("touch", sc(nr::UTIMENSAT, &[AT_FDCWD, path, 0, 0])),
            ("times", sc(nr::UTIMENSAT, &[AT_FDCWD, path, times, 0])),
            ("setxattr", sc(nr::SETXATTR, &[path, name, name, 1, 0])),
            ("removexattr", sc(nr::REMOVEXATTR, &[path, name])),
        ]
    };
    let by_handle = |fd: u64| {
        let empty = c("");
        let empty = empty.as_ptr() as u64;
        [
            ("chmod", sc(FCHMODAT2, &[fd, empty, mode, EMPTY])),
            ("chown", sc(nr::FCHOWNAT, &[fd, empty, 0, 0, EMPTY])),
            ("touch", sc(nr::UTIMENSAT, &[fd, empty, 0, EMPTY])),
            ("times", sc(nr::UTIMENSAT, &[fd, empty, times, EMPTY])),
        ]
    };
    let by_descriptor = |fd: u64| {
        let mut flags = 0u64;
        sc(nr::IOCTL, &[fd, 0x8008_6601, &raw mut flags as u64]); // FS_IOC_GETFLAGS
        [
            ("fchmod", sc(nr::FCHMOD, &[fd, mode])),
            ("fchown", sc(nr::FCHOWN, &[fd, 0, 0])),
            ("touch", sc(nr::UTIMENSAT, &[fd, 0, 0, 0])),
            ("times", sc(nr::UTIMENSAT, &[fd, 0, times, 0])),
            ("fsetxattr", sc(nr::FSETXATTR, &[fd, name, name, 1, 0])),
            ("fremovexattr", sc(nr::FREMOVEXATTR, &[fd, name])),
            ("flags", sc(nr::IOCTL, &[fd, 0x4008_6602, &raw const flags as u64])), // FS_IOC_SETFLAGS
        ]
    };
    tell("path", &by_path(path));
    let handle = open(path, O_PATH);
    tell("O_PATH", &by_handle(handle as u64));
    tell("its link", &by_path(&format!("/proc/self/fd/{handle}")));
    close(handle);
    let late = open(path, flags);
    tell("descriptor", &[("open", late.min(0))].map(|(call, got)| (call, if got == 0 { -30 } else { got })));
    for (way, fd) in [("descriptor", late), ("earlier", early.unwrap_or(-1))] {
        if fd >= 0 {
            tell(way, &by_descriptor(fd as u64));
            tell(way, &by_handle(fd as u64));
            tell(&format!("{way}'s link"), &by_path(&format!("/proc/self/fd/{fd}")));
        }
    }
    close(late);
    if std::path::Path::new(path).is_dir() && std::env::set_current_dir(path).is_ok() {
        tell("working directory", &by_path("."));
        tell("working directory", &by_handle(AT_FDCWD));
        std::env::set_current_dir("/").unwrap();
    }
    others
}

/// Mode, owner, times, attributes, and flags of what the kernel's own filesystems show, through read-only mounts of
/// them. Writing to a device stays allowed.
fn read_only_metadata() {
    const RDWR: u64 = O_RDWR | 0o400; // O_NOCTTY
    const READ_ONLY: u64 = 0x1021; // MS_REMOUNT, MS_BIND, and MS_RDONLY
    const SHM: &str = "/dev/shm/ns-metadata";
    let say_all = |what: &str, others: Vec<String>| {
        say!("{what}: {}", if others.is_empty() { "EROFS".into() } else { others.join(", ") });
    };
    std::fs::write(SHM, "x").unwrap();
    // A terminal of its own, which is also /dev/tty.
    let terminal = || {
        sc(nr::SETSID, &[]);
        let master = open("/dev/ptmx", RDWR);
        let (mut number, unlock) = (0u32, 0u32);
        sc(nr::IOCTL, &[master as u64, 0x4004_5431, &raw const unlock as u64]); // TIOCSPTLCK
        sc(nr::IOCTL, &[master as u64, 0x8004_5430, &raw mut number as u64]); // TIOCGPTN
        let path = format!("/dev/pts/{number}");
        say!("a terminal {}", ok(open(&path, O_RDWR)));
        (master, path)
    };
    let own_mounts = || say!("unshare {}, private {}", r(unshare(NEWNS)), mount("", "/", "", 0x4_4000, ""));
    let pid = child(|| {
        own_mounts();
        let (master, tty) = terminal();
        let all = [
            ("/dev", "/dev", 0),
            ("a device", "/dev/null", RDWR),
            ("the terminal", &*tty, RDWR),
            ("/dev/tty", "/dev/tty", RDWR),
            ("/dev/ptmx", "/dev/ptmx", RDWR),
            ("/dev/pts", "/dev/pts", 0),
            ("/dev/shm", "/dev/shm", 0),
            ("a file there", SHM, 0),
            ("/proc", "/proc", 0),
            ("a file of /proc", "/proc/version", 0),
            ("a process", "/proc/self", 0),
            ("its file", "/proc/self/status", 0),
            ("/proc/sys", "/proc/sys/kernel", 0),
            ("a setting", "/proc/sys/kernel/hostname", 0),
            ("/sys", "/sys", 0),
            ("a directory of it", "/sys/devices/system/cpu", 0),
            ("a file of it", "/sys/devices/system/cpu/online", 0),
        ];
        let early = all.map(|(_, path, flags)| open(path, flags));
        let mut failed = Vec::new();
        for line in read("/proc/self/mountinfo").lines() {
            let at = line.split(' ').nth(4).unwrap();
            if ["/dev", "/proc", "/sys"].iter().any(|top| at.strip_prefix(top).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))) {
                let done = mount("", at, "", READ_ONLY, "");
                if done != "0" {
                    failed.push(format!("{at} {done}"));
                }
            }
        }
        say!("not read-only {failed:?}");
        for ((what, path, flags), early) in all.into_iter().zip(early) {
            say_all(what, not_read_only(path, (early >= 0).then_some(early), flags));
        }
        say_all("the master's side", {
            let fd = master as u64;
            let answers = [sc(nr::FCHMOD, &[fd, 0o666]), sc(nr::FCHOWN, &[fd, 0, 0]), sc(nr::UTIMENSAT, &[fd, 0, 0, 0])];
            answers.into_iter().filter(|got| *got != -30).map(r).collect()
        });
        // The other devices, by name. Few are opened, since opening one can already do something.
        let mut others = Vec::new();
        for entry in std::fs::read_dir("/dev").unwrap().flatten() {
            let (name, kind) = (entry.file_name().into_string().unwrap(), entry.file_type().unwrap());
            if kind.is_dir() || kind.is_symlink() {
                continue;
            }
            let opened = ["console", "tty", "vcs", "seat", "zero", "full", "random", "urandom"];
            let path = format!("/dev/{name}");
            let answers = if opened.iter().any(|start| name.starts_with(start)) {
                not_read_only(&path, None, 0o4400) // O_NONBLOCK and O_NOCTTY
            } else {
                not_read_only(&path, None, 0o1000_0000).into_iter().filter(|other| !other.starts_with("descriptor ")).collect()
            };
            others.extend(answers.into_iter().filter(|other| !other.starts_with("descriptor open")).map(|other| format!("{name} {other}")));
        }
        say_all("the other devices", others);
        say!("write to a device {}, to the terminal {}", write("/dev/null", "x"), write(&tty, "x"));
        say!("write to the file {}, a new one {}", write(SHM, "x"), r(open("/dev/shm/ns-new", O_CREAT | O_WRONLY)));
        0
    });
    say!("{}", wait(pid));
    // Opening a terminal that had no screen gave it one. It goes back (ioctl_vt(2), VT_DISALLOCATE).
    let console = open("/dev/tty0", RDWR);
    for spare in [7, 8] {
        sc(nr::IOCTL, &[console as u64, 0x5608, spare]);
    }
    close(console);
    // One of them alone.
    let pid = child(|| {
        own_mounts();
        let (_master, tty) = terminal();
        // Whether the mount refuses a change. Breenix keeps no times of a device, and says ENOENT where Linux sets them.
        let touch = |path: &str| {
            let refused = sc(nr::UTIMENSAT, &[AT_FDCWD, c(path).as_ptr() as u64, 0, 0]) == -30;
            if refused { "read-only" } else { "not read-only" }
        };
        say!("/dev/pts read-only {}", mount("", "/dev/pts", "", READ_ONLY, ""));
        say_all("the terminal", not_read_only(&tty, None, RDWR));
        say!("/dev/pts {}, a device {}, /dev {}", touch("/dev/pts"), touch("/dev/null"), touch("/dev"));
        say!("tmpfs {}", mount("none", "/tmp", "tmpfs", 0, ""));
        std::fs::create_dir("/tmp/dev").unwrap();
        say!("a bind of /dev {}", mount("/dev", "/tmp/dev", "", 0x5000, ""));
        say!("there: the terminal {}, a device {}", touch(&format!("/tmp{tty}")), touch("/tmp/dev/null"));
        say!("/dev/pts writable {}", mount("", "/dev/pts", "", 0x1020, ""));
        say!("the terminal {}, and there {}", touch(&tty), touch(&format!("/tmp{tty}")));
        say!("a bind of a device {}", mount("/dev/null", "/dev/null", "", 0x1000, ""));
        say!("read-only {}", mount("", "/dev/null", "", READ_ONLY, ""));
        say_all("that device", not_read_only("/dev/null", None, RDWR));
        say!("another device {}, write {}", touch("/dev/zero"), write("/dev/null", "x"));
        0
    });
    say!("{}", wait(pid));
    std::fs::remove_file(SHM).unwrap();
}

/// A root directory of its own for a process: the mounts of the machine again, read-only and seen
/// through descriptors, with others on top of them, and then nothing else.
fn sandbox() {
    let (o_path, silent, bind, rec) = (0o1000_0000, 0x8000, 0x1000, 0x4000);
    let pivot = |new: &str, old: &str| r(sc(nr::PIVOT_ROOT, &[c(new).as_ptr() as u64, c(old).as_ptr() as u64]));
    let gone = |path: &str| r(sc(nr::UMOUNT2, &[c(path).as_ptr() as u64, 2]));
    let there = |path: &str| std::path::Path::new(path).exists();
    let make = |path: &str| std::fs::create_dir(path).map_or_else(|error| error.to_string(), |()| "made".into());
    as_root(|| {
        let pid = child_with(NEWNS | NEWPID | SIGCHLD, || {
            say!("slave {}", mount("", "/", "", 0x8_0000 | rec | silent, ""));
            say!("tmpfs {}", mount("tmpfs", "/tmp", "tmpfs", 6, ""));
            std::env::set_current_dir("/tmp").unwrap();
            say!("newroot {}", make("newroot"));
            say!("on itself {}", mount("newroot", "newroot", "", 0xc0ed_0000 | bind | rec | silent, ""));
            say!("oldroot {}, pivot_root {}", make("oldroot"), pivot("/tmp", "oldroot"));
            std::env::set_current_dir("/").unwrap();
            say!("proc {}, {}", make("proc"), mount("oldroot/proc", "proc", "", bind | rec | silent, ""));
            let [old, new] = ["/oldroot", "/newroot"].map(|path| open(path, o_path));
            let [from, to] = [old, new].map(|fd| format!("/proc/self/fd/{fd}"));
            say!("the machine's {}", mount(&from, &to, "", bind | rec | silent, ""));
            // Each mount below it read-only, with the flags that it has.
            let mounts = std::fs::read_to_string("/proc/self/mountinfo").unwrap();
            let (mut refused, mut proc) = (Vec::new(), false);
            for line in mounts.lines() {
                let words: Vec<_> = line.split(' ').collect();
                if words[4] != "/newroot" && !words[4].starts_with("/newroot/") {
                    continue;
                }
                proc |= words[4] == "/newroot/proc";
                let flag = |word: &str| match word {
                    "nosuid" => 2,
                    "nodev" => 4,
                    "noexec" => 8,
                    "noatime" => 0x400,
                    "nodiratime" => 0x800,
                    "relatime" => 0x20_0000,
                    _ => 0,
                };
                let flags = words[5].split(',').map(flag).fold(0x20 | bind | silent | 7, |all, one| all | one);
                let done = mount("none", words[4], "", flags, "");
                if done != "0" {
                    refused.push(format!("{} {done}", words[4]));
                }
            }
            say!("its /proc too {proc}, not read-only {refused:?}");
            say!("a new file {}", r(open("/newroot/etc/none", O_CREAT | O_WRONLY)));
            say!("a new /proc on it {}", mount("proc", "/newroot/proc", "proc", 14, ""));
            say!("a tmpfs on its /dev {}, {}", mount("tmpfs", "/newroot/dev", "tmpfs", 6, "mode=0755"), make("/newroot/dev/shm"));
            say!("one on its /tmp {}, {}", mount("tmpfs", "/newroot/tmp", "tmpfs", 6, ""), make("/newroot/tmp/own"));
            say!("one on that {}, and own is there {}", mount("tmpfs", "/newroot/tmp", "tmpfs", 6, ""), there("/newroot/tmp/own"));
            say!("without it {}, and own is there {}", gone("/newroot/tmp"), there("/newroot/tmp/own"));
            say!("private {}, and gone {}", mount("oldroot", "oldroot", "", 0x4_0000 | rec | silent, ""), gone("oldroot"));
            let up = open("/", O_RDONLY);
            std::env::set_current_dir("/newroot").unwrap();
            say!("pivot_root to itself {}", pivot(".", "."));
            say!("the one under it {}, {}", ok(sc(nr::FCHDIR, &[up as u64])), gone("."));
            std::env::set_current_dir("/").unwrap();
            let seen = ["/etc", "/oldroot", "/newroot", "/tmp/own", "/dev/null", "/dev/shm"].map(|path| there(path));
            say!("in {:?}: {seen:?}", std::env::current_dir().unwrap());
            let shown = std::fs::read_dir("/proc").unwrap().flatten();
            let numbers: Vec<_> = shown.filter_map(|entry| entry.file_name().to_str()?.parse::<u32>().ok()).collect();
            say!("process {} of {numbers:?}", getpid());
            say!("a user namespace of its own {}, {}", r(unshare(NEWUSER)), mount("tmpfs", "/tmp", "tmpfs", 0, ""));
            0
        });
        say!("{}", wait(pid));
        0
    });
}

/// User namespaces in one another.
fn nested() {
    let [uid, ..] = three(nr::GETRESUID);
    as_root(|| {
        let outer = link("/proc/self/ns/user");
        let pid = child(|| {
            say!("unshare {}", r(unshare(NEWUSER)));
            say!("another {}", link("/proc/self/ns/user") != outer);
            say!("{}", ids());
            say!("the machine's ID {}", write("/proc/self/uid_map", &format!("0 {} 1", if uid == 0 { 5 } else { uid })));
            say!("0 of the outer {}", write("/proc/self/uid_map", "3 0 1"));
            say!("{} {:?}", ids(), read("/proc/self/uid_map"));
            0
        });
        say!("{}", wait(pid));
        0
    });
}

/// How many namespaces can be in one another.
fn depth() {
    let pid = child(|| {
        let mut made = 0;
        let mut own = [three(nr::GETRESUID)[0], three(nr::GETRESGID)[0]];
        let last = loop {
            match unshare(NEWUSER) {
                0 => made += 1,
                other => break other,
            }
            write("/proc/self/setgroups", "deny");
            write("/proc/self/uid_map", &format!("0 {} 1", own[0]));
            write("/proc/self/gid_map", &format!("0 {} 1", own[1]));
            own = [0, 0];
        };
        say!("{made} levels, then {}", r(last));
        say!("clone {}", {
            let pid = fork_with(NEWUSER | SIGCHLD);
            if pid == 0 { exit(0) }
            ok(pid)
        });
        0
    });
    say!("{}", wait(pid));
    let pid = child(|| {
        let mut made = 0;
        let last = loop {
            match unshare(NEWPID | if made == 0 { NEWUSER } else { 0 }) {
                0 => made += 1,
                other => break other,
            }
            let next = fork_with(SIGCHLD);
            if next != 0 {
                wait(next);
                exit(0);
            }
        };
        // The container that Linux was asked in is a level of its own.
        say!("about 30 PID levels {}, then {}", (28..=32).contains(&made), r(last));
        0
    });
    say!("{}", wait(pid));
}

/// /proc/sys/user/max_user_namespaces.
fn limit() {
    const FILE: &str = "/proc/sys/user/max_user_namespaces";
    let first: i64 = read(FILE).trim().parse().unwrap_or(-1);
    say!("the first namespace's is above 1000 {}", first > 1000);
    if three(nr::GETRESUID)[0] != 0 {
        say!("a user writes it {}", write(FILE, "5"));
    }
    as_root(|| {
        say!("inside {:?}", read(FILE));
        say!("set to 1 {} {:?}", write(FILE, "1"), read(FILE));
        say!("to -1 {}, to a word {}", write(FILE, "-1"), write(FILE, "x"));
        let (go, up) = (Pipe::new(), Pipe::new());
        let one = child(|| {
            up.put(unshare(NEWUSER));
            go.get();
            0
        });
        say!("the first {}", r(up.get()));
        let two = child(|| {
            say!("the second {}", r(unshare(NEWUSER)));
            0
        });
        wait(two);
        go.put(0);
        wait(one);
        // Linux ends it a little after the wait, and Breenix with the wait.
        if !cfg!(target_os = "breenix") {
            sleep_ms(50);
        }
        let three = child(|| {
            say!("after the first's end {}", r(unshare(NEWUSER)));
            0
        });
        wait(three);
        0
    });
    say!("outside it is as it was {}", read(FILE).trim().parse() == Ok(first));
}

fn join() {
    let (go, up) = (Pipe::new(), Pipe::new());
    let [uid, ..] = three(nr::GETRESUID);
    let pid = child(|| {
        unshare(NEWUSER);
        write("/proc/self/uid_map", &format!("3 {uid} 1"));
        unshare(NEWUTS);
        up.put(0);
        go.get();
        0
    });
    up.get();
    let own = open("/proc/self/ns/user", O_RDONLY);
    let theirs = open(&format!("/proc/{pid}/ns/user"), O_RDONLY);
    let uts = open(&format!("/proc/{pid}/ns/uts"), O_RDONLY);
    let path = format!("/proc/{pid}/ns/user");
    let set = |fd: i64, kind: u64| r(sc(nr::SETNS, &[fd as u64, kind]));
    say!("its own {}", set(own, 0));
    let joiner = child(|| {
        say!("their UTS namespace first {}", set(uts, 0));
        say!("theirs with another type {}", set(theirs, NEWUTS));
        say!("theirs {}", set(theirs, NEWUSER));
        say!("{} groups {}", ids(), groups());
        say!("{}", status("self", &CAPS));
        say!("their UTS namespace {}", set(uts, 0));
        say!("back {}, theirs again {}", set(own, 0), set(theirs, 0));
        say!("the same namespace {}", link("/proc/self/ns/user") == link(&path));
        0
    });
    say!("{}", wait(joiner));
    let threads = child(|| {
        second_thread();
        say!("with a second thread {}", set(theirs, 0));
        0
    });
    wait(threads);
    let pidfd = sc(PIDFD_OPEN, &[pid as u64, 0]);
    let joiner = child(|| {
        say!("both by a pidfd {}", set(pidfd, NEWUSER | NEWUTS));
        say!("{}", ids());
        0
    });
    wait(joiner);
    if uid == 0 {
        // A user who is not the owner.
        let joiner = child(|| {
            become_user(1000, 1000, &[]);
            say!("another user {}", set(theirs, 0));
            0
        });
        wait(joiner);
    }
    go.put(0);
    wait(pid);
}

fn ioctls() {
    let ask = |fd: i64, request: u64| sc(nr::IOCTL, &[fd as u64, request, 0]);
    let [own, machine] = ["user", "uts"].map(|name| open(&format!("/proc/self/ns/{name}"), O_RDONLY));
    let first = link("/proc/self/ns/user");
    let (go, up) = (Pipe::new(), Pipe::new());
    let pid = child(|| {
        unshare(NEWUSER);
        up.put(0);
        go.get();
        unshare(NEWUTS);
        let [user, uts] = ["user", "uts"].map(|name| open(&format!("/proc/self/ns/{name}"), O_RDONLY));
        say!("the parent of its own {}, the owner of its UTS namespace is its own {}", ok(ask(user, PARENT)), {
            let fd = ask(uts, USERNS);
            link(&format!("/proc/self/fd/{fd}")) == link("/proc/self/ns/user")
        });
        say!("the owner of the machine's {}", ok(ask(machine, USERNS)));
        let mut id = 77u32;
        say!("its owner's ID {} {id}", r(sc(nr::IOCTL, &[user as u64, OWNER, &raw mut id as u64])));
        let inner = child(|| {
            unshare(NEWUSER);
            let fd = open("/proc/self/ns/user", O_RDONLY);
            let mut id = 77u32;
            say!("an inner one: parent {}, owner {} {id}", ok(ask(fd, PARENT)), r(sc(nr::IOCTL, &[fd as u64, OWNER, &raw mut id as u64])));
            0
        });
        wait(inner);
        0
    });
    up.get();
    let [uid, ..] = three(nr::GETRESUID);
    let theirs = open(&format!("/proc/{pid}/ns/user"), O_RDONLY);
    write(&format!("/proc/{pid}/uid_map"), &format!("5 {uid} 1"));
    let [gid, ..] = three(nr::GETRESGID);
    write(&format!("/proc/{pid}/setgroups"), "deny");
    write(&format!("/proc/{pid}/gid_map"), &format!("5 {gid} 1"));
    let parent = ask(theirs, PARENT);
    say!("its parent is this one {}", link(&format!("/proc/self/fd/{parent}")) == first);
    say!("its owner is this one {}", {
        let fd = ask(theirs, USERNS);
        link(&format!("/proc/self/fd/{fd}")) == first
    });
    let mut id = 77u32;
    say!("its owner's ID {} {id}", r(sc(nr::IOCTL, &[theirs as u64, OWNER, &raw mut id as u64])));
    say!("its type {:x}", ask(theirs, 0xb703));
    say!("the first one: parent {}, owner {}", r(ask(own, PARENT)), r(ask(own, USERNS)));
    go.put(0);
    wait(pid);
}

const USERNS: u64 = 0xb701;
const PARENT: u64 = 0xb702;
const OWNER: u64 = 0xb704;

/// clone and unshare with a user namespace and others in one call.
fn kinds_together() {
    let pid = child_with(NEWUSER | NEWUTS | NEWNS | NEWIPC | NEWPID | SIGCHLD, || {
        say!("clone: PID {}, sethostname {}", getpid(), r(sc(nr::SETHOSTNAME, &[c("x").as_ptr() as u64, 1])));
        0
    });
    say!("{}", wait(pid));
    let pid = child(|| {
        say!("unshare {}", r(unshare(NEWUTS | NEWUSER)));
        say!("sethostname {}", r(sc(nr::SETHOSTNAME, &[c("x").as_ptr() as u64, 1])));
        0
    });
    say!("{}", wait(pid));
    let pid = child(|| {
        say!("without a user namespace {}", r(unshare(NEWUTS)));
        0
    });
    say!("{}", wait(pid));
}

/// Capabilities of the one who made a namespace, and of others with and without its ID.
fn owners() {
    let (go, up) = (Pipe::new(), Pipe::new());
    // User 1000 makes a namespace, and one inside it.
    let pid = child(|| {
        become_user(1000, 1000, &[]);
        unshare(NEWUSER | NEWUTS);
        write("/proc/self/uid_map", "0 1000 1");
        let inner = child(|| {
            unshare(NEWUSER | NEWUTS);
            up.put(0);
            go.get();
            0
        });
        up.put(inner);
        wait(inner);
        0
    });
    let (a, b) = (up.get(), up.get());
    let inner = a.max(b);
    let try_from = |what: &str, uid: u32| {
        let joiner = child(|| {
            if uid != 0 {
                become_user(uid, uid, &[]);
            }
            for (name, pid) in [("outer", pid), ("inner", inner)] {
                let once = child(|| {
                    let fd = open(&format!("/proc/{pid}/ns/user"), O_RDONLY);
                    say!("{what}: {name} {}", if fd < 0 { format!("open {}", r(fd)) } else { r(sc(nr::SETNS, &[fd as u64, 0])) });
                    0
                });
                wait(once);
            }
            0
        });
        wait(joiner);
    };
    try_from("user 0", 0);
    try_from("user 1000", 1000);
    try_from("user 1001", 1001);
    go.put(0);
    wait(pid);
}

/// The owner of a System V queue under a map.
fn ipc() {
    let id = sc(nr::MSGGET, &[0, 0o1600]);
    let ds = |id: i64| {
        let mut ds = [0u32; 64];
        let got = sc(nr::MSGCTL, &[id as u64, 2, ds.as_mut_ptr() as u64]);
        if got < 0 { r(got) } else { format!("{}:{} by {}:{}", ds[1], ds[2], ds[3], ds[4]) }
    };
    say!("outside {}", ds(id));
    mapped("0 1000 10\n10 0 1", "0 2000 10\n10 0 1", || {
        say!("inside {}", ds(id));
        sc(nr::SETRESGID, &[3, 3, 3]);
        sc(nr::SETRESUID, &[4, 4, 4]);
        let own = sc(nr::MSGGET, &[0, 0o1600]);
        say!("one of its own {}", ds(own));
        say!("the outer one {}, removed {}", ds(id), r(sc(nr::MSGCTL, &[id as u64, 0, 0])));
        sc(nr::MSGCTL, &[own as u64, 0, 0]);
        0
    });
    say!("removed {}", r(sc(nr::MSGCTL, &[id as u64, 0, 0])));
}
