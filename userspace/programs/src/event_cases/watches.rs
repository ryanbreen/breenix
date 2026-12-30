//! inotify(7). The cases work below `ROOT`, so the same text is wanted of each file system.
use super::*;
use std::sync::OnceLock;

pub const CASES: &[Case] = &[
    ("watch-refusals", refusals),
    ("watch-numbers", numbers),
    ("watch-reads", reads),
    ("watch-writes", writes),
    ("watch-facts", facts),
    ("extended-watch", extended),
    ("watch-names", names),
    ("watch-renames", renames),
    ("watch-ends", ends),
    ("watch-flags", flags),
    ("watch-folders", folders),
    ("watch-queue", queue),
    ("watch-overflow", overflow),
    ("watch-waits", waits),
    ("watch-unmount", unmount),
    ("watch-other-files", other_files),
    ("watch-info", info),
    ("watch-replaced", replaced),
    ("shared-watch", shared),
    ("shared-names", shared_names),
    ("shared-memory", shared_memory),
    ("watch-rights", rights),
    ("shared-rights", shared_rights),
];

/// The folder that the cases make theirs in: /tmp when nothing else was set.
pub static ROOT: OnceLock<String> = OnceLock::new();

const ACCESS: u32 = 1;
const MODIFY: u32 = 2;
const ATTRIB: u32 = 4;
const OPEN: u32 = 0x20;
const MOVED: u32 = 0xc0;
const CREATE: u32 = 0x100;
const DELETE: u32 = 0x200;
const ALL: u32 = 0xfff;
const ONLYDIR: u32 = 0x100_0000;
const DONT_FOLLOW: u32 = 0x200_0000;
const EXCL_UNLINK: u32 = 0x400_0000;
const MASK_CREATE: u32 = 0x1000_0000;
const MASK_ADD: u32 = 0x2000_0000;
const ISDIR: u32 = 0x4000_0000;
const ONESHOT: u32 = 0x8000_0000;

fn mask_text(mask: u32) -> String {
    const NAMES: &[(u32, &str)] = &[
        (1, "ACCESS"), (2, "MODIFY"), (4, "ATTRIB"), (8, "CLOSE_WRITE"), (0x10, "CLOSE_NOWRITE"), (0x20, "OPEN"),
        (0x40, "MOVED_FROM"), (0x80, "MOVED_TO"), (0x100, "CREATE"), (0x200, "DELETE"), (0x400, "DELETE_SELF"),
        (0x800, "MOVE_SELF"), (0x2000, "UNMOUNT"), (0x4000, "Q_OVERFLOW"), (0x8000, "IGNORED"), (0x4000_0000, "ISDIR"),
    ];
    let named: u32 = NAMES.iter().map(|&(bit, _)| bit).sum();
    let mut text: Vec<String> = NAMES.iter().filter(|(bit, _)| mask & bit != 0).map(|&(_, name)| name.into()).collect();
    if mask & !named != 0 { text.push(format!("{:#x}", mask & !named)); }
    text.join("|")
}

/// An instance that does not wait, and what its watches are called here.
struct Watcher {
    fd: i64,
    called: Vec<(i32, String)>,
    cookies: Vec<u32>,
    /// Where the watched folders are everybody's: the files that the case opens in them. What another process does
    /// with a file of another name, or with such a folder itself, is not told.
    opens: Option<&'static [&'static str]>,
}

impl Watcher {
    fn new() -> Watcher {
        let fd = sc(nr::INOTIFY_INIT1, &[NONBLOCK]);
        assert!(fd >= 0, "inotify_init1: {fd}");
        Watcher { fd, called: Vec::new(), cookies: Vec::new(), opens: None }
    }
    fn add(&mut self, name: &str, file: &str, mask: u32) -> i64 {
        let got = add(self.fd, file, mask);
        if got > 0 { self.called.push((got as i32, name.into())); }
        got
    }
    /// The events that wait, each as `watch: MASK [name] [cookie] (length)`.
    fn events(&mut self) -> Vec<String> {
        let mut texts = Vec::new();
        loop {
            let mut room = [0u8; 4096];
            let got = read(self.fd, &mut room);
            if got <= 0 {
                if got != -11 { texts.push(errno(got)); }
                return texts;
            }
            let mut at = 0;
            while at < got as usize {
                let word = |offset: usize| u32::from_ne_bytes(room[at + offset..at + offset + 4].try_into().unwrap());
                let (wd, mask, cookie, length) = (word(0) as i32, word(4), word(8), word(12) as usize);
                let name = &room[at + 16..at + 16 + length];
                let end = name.iter().position(|&byte| byte == 0).unwrap_or(length);
                let zeros = name[end..].iter().all(|&byte| byte == 0);
                let named = String::from_utf8_lossy(&name[..end]);
                if self.opens.is_some_and(|opens| mask & ISDIR != 0 || length > 0 && !opens.contains(&&*named)) {
                    at += 16 + length;
                    continue;
                }
                let mut text = match self.called.iter().rev().find(|(known, _)| *known == wd) {
                    Some((_, called)) => called.clone(),
                    None => format!("{wd}"),
                };
                let _ = write!(text, ": {}", mask_text(mask));
                if length > 0 { let _ = write!(text, " {named} ({length}{})", if zeros { "" } else { " dirty" }); }
                if cookie != 0 {
                    let index = self.cookies.iter().position(|&known| known == cookie).unwrap_or_else(|| {
                        self.cookies.push(cookie);
                        self.cookies.len() - 1
                    });
                    let _ = write!(text, " cookie {index}");
                }
                texts.push(text);
                at += 16 + length;
            }
        }
    }
    /// What `act` gave, and the events that it made.
    fn during(&mut self, log: &mut String, name: &str, act: impl FnOnce() -> i64) {
        let got = act();
        let events = self.events();
        say!(log, "{name}: {}", if got < 0 { errno(got) } else { "ok".into() });
        for event in events { say!(log, "  {event}"); }
    }
}
impl Drop for Watcher {
    fn drop(&mut self) { close(self.fd); }
}
fn add(fd: i64, file: &str, mask: u32) -> i64 {
    sc(nr::INOTIFY_ADD_WATCH, &[fd as u64, path(file).as_ptr() as u64, u64::from(mask)])
}
fn remove(fd: i64, wd: i64) -> i64 { sc(nr::INOTIFY_RM_WATCH, &[fd as u64, wd as u64]) }

/// A folder of the case's own, which goes when the case ends.
struct Folder(String);
impl Folder {
    fn new() -> Folder {
        let root = ROOT.get().map_or("/tmp", |root| root.as_str());
        let name = format!("{root}/event-cases-{}", getpid());
        std::fs::create_dir(&name).unwrap();
        Folder(name)
    }
    fn at(&self, name: &str) -> String { format!("{}/{name}", self.0) }
    fn file(&self, name: &str) -> String {
        let name = self.at(name);
        std::fs::write(&name, b"0123456789").unwrap();
        name
    }
    fn folder(&self, name: &str) -> String {
        let name = self.at(name);
        std::fs::create_dir(&name).unwrap();
        name
    }
}
impl Drop for Folder {
    fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.0); }
}
/// A case with a folder, in a process of its own.
fn inside(body: impl FnOnce(&mut String, &Folder)) -> String {
    apart(|log| {
        let folder = Folder::new();
        body(log, &folder);
    })
}

fn unlink(name: &str) -> i64 { sc(nr::UNLINKAT, &[AT_FDCWD, path(name).as_ptr() as u64, 0]) }
fn rmdir(name: &str) -> i64 { sc(nr::UNLINKAT, &[AT_FDCWD, path(name).as_ptr() as u64, 0x200]) }
fn mkdir(name: &str) -> i64 { sc(nr::MKDIRAT, &[AT_FDCWD, path(name).as_ptr() as u64, 0o755]) }
fn chmod(name: &str, mode: u64) -> i64 { sc(nr::FCHMODAT, &[AT_FDCWD, path(name).as_ptr() as u64, mode]) }
fn link(old: &str, new: &str) -> i64 {
    sc(nr::LINKAT, &[AT_FDCWD, path(old).as_ptr() as u64, AT_FDCWD, path(new).as_ptr() as u64, 0])
}
fn rename(old: &str, new: &str, flags: u64) -> i64 {
    sc(nr::RENAMEAT2, &[AT_FDCWD, path(old).as_ptr() as u64, AT_FDCWD, path(new).as_ptr() as u64, flags])
}
fn open_and_close(name: &str, flags: u64) -> i64 {
    let fd = open(name, flags, 0o644);
    if fd >= 0 { close(fd); }
    fd
}
const O_PATH: u64 = 0x20_0000;

fn refusals() -> String {
    inside(|log, folder| {
        for flags in [0, CLOEXEC, NONBLOCK, 1, 2, 0x1000] {
            say!(log, "flags {flags:#x}: {}", errno(sc(nr::INOTIFY_INIT1, &[flags]).min(1)));
        }
        let fd = sc(nr::INOTIFY_INIT1, &[CLOEXEC | NONBLOCK]);
        say!(log, "F_GETFD {}, F_GETFL {:#x}", fcntl(fd, 1, 0), fcntl(fd, F_GETFL, 0) & 0xfff);
        let file = folder.file("file");
        std::os::unix::fs::symlink("file", folder.at("link")).unwrap();
        std::os::unix::fs::symlink("nowhere", folder.at("broken")).unwrap();
        let null = open("/dev/null", 0, 0);
        say!(log, "in no descriptor {}, in a file {}", errno(add(-1, &file, ALL)), errno(add(null, &file, ALL)));
        for mask in [0, 0x1000, 0x2000, 0x4000, 0x8000, 0x4000_0000, ONLYDIR, EXCL_UNLINK, ONESHOT, 0x10_0000, ALL | 0x10_0000, MASK_ADD | MASK_CREATE | ALL] {
            say!(log, "mask {mask:#x}: {}", errno(add(fd, &file, mask).min(1)));
        }
        remove(fd, 1);
        say!(log, "no file {}, an empty path {}, a path at 1 {}", errno(add(fd, &folder.at("none"), ALL)), errno(add(fd, "", ALL)),
            errno(sc(nr::INOTIFY_ADD_WATCH, &[fd as u64, 1, u64::from(ALL)])));
        say!(log, "a file for ONLYDIR {}, below a file {}", errno(add(fd, &file, ALL | ONLYDIR)), errno(add(fd, &folder.at("file/x"), ALL)));
        say!(log, "a broken link {}, not followed {}", errno(add(fd, &folder.at("broken"), ALL)), errno(add(fd, &folder.at("broken"), ALL | DONT_FOLLOW).min(1)));
        say!(log, "remove 0 {}, -1 {}, 99 {}, in no descriptor {}, in a file {}", errno(remove(fd, 0)), errno(remove(fd, -1)), errno(remove(fd, 99)), errno(remove(-1, 1)), errno(remove(null, 1)));
        chmod(&file, 0o200);
        let pid = child(|| {
            sc(nr::SETRESUID, &[1000, 1000, 1000]);
            (-add(fd, &file, ALL)) as u64
        });
        say!(log, "a file that the caller may not read: {}", wait(pid));
        say!(log, "write {}, lseek {}, pread {}", errno(write(fd, b"x")), errno(sc(nr::LSEEK, &[fd as u64, 0, 0])),
            errno(sc(nr::PREAD64, &[fd as u64, [0u8; 64].as_mut_ptr() as u64, 64, 0])));
    })
}

fn numbers() -> String {
    inside(|log, folder| {
        let fd = sc(nr::INOTIFY_INIT1, &[NONBLOCK]);
        let (one, two) = (folder.file("one"), folder.file("two"));
        say!(log, "one {}, two {}, one again {}", add(fd, &one, ALL), add(fd, &two, ALL), add(fd, &one, MODIFY));
        link(&one, &folder.at("other name"));
        std::os::unix::fs::symlink("one", folder.at("link")).unwrap();
        say!(log, "by another name {}, by a link {}, the link itself {}", add(fd, &folder.at("other name"), ALL), add(fd, &folder.at("link"), ALL), add(fd, &folder.at("link"), ALL | DONT_FOLLOW));
        say!(log, "remove {}, twice {}, add {}", errno(remove(fd, 1)), errno(remove(fd, 1)), add(fd, &one, ALL));
        say!(log, "MASK_CREATE of a watched one {}, of another {}", errno(add(fd, &one, ALL | MASK_CREATE)), add(fd, &folder.0, ALL | MASK_CREATE));
        let mut watcher = Watcher::new();
        watcher.add("one", &one, ACCESS);
        watcher.add("one", &one, OPEN | MASK_ADD);
        watcher.during(log, "two masks as one", || {
            let fd = open(&one, 0, 0);
            read(fd, &mut [0; 4]);
            close(fd)
        });
        watcher.add("one", &one, ATTRIB);
        watcher.during(log, "a mask for another", || {
            open_and_close(&one, 0);
            chmod(&one, 0o600)
        });
    })
}

/// A folder and a file in it, both watched for `mask`.
fn both(folder: &Folder, mask: u32) -> (Watcher, String) {
    let file = folder.file("file");
    let mut watcher = Watcher::new();
    watcher.add("dir", &folder.0, mask);
    watcher.add("file", &file, mask);
    (watcher, file)
}

fn reads() -> String {
    inside(|log, folder| {
        let (mut watcher, file) = both(folder, ALL);
        watcher.during(log, "open and close", || open_and_close(&file, 0));
        watcher.during(log, "O_PATH", || open_and_close(&file, O_PATH));
        watcher.during(log, "stat and readlink", || std::fs::metadata(&file).map_or(-1, |_| 0));
        let fd = open(&file, 0, 0);
        watcher.events();
        let mut room = [0u8; 4];
        watcher.during(log, "read", || read(fd, &mut room));
        watcher.during(log, "read of 0", || read(fd, &mut []));
        watcher.during(log, "pread", || sc(nr::PREAD64, &[fd as u64, room.as_mut_ptr() as u64, 4, 0]));
        watcher.during(log, "read at the end", || sc(nr::PREAD64, &[fd as u64, room.as_mut_ptr() as u64, 4, 100]));
        let vector = [room.as_mut_ptr() as u64, 2, room.as_mut_ptr() as u64, 2];
        watcher.during(log, "readv", || sc(nr::READV, &[fd as u64, vector.as_ptr() as u64, 2]));
        let mut ends = [0u32; 2];
        sc(nr::PIPE2, &[ends.as_mut_ptr() as u64, 0]);
        let zero = 0u64;
        watcher.during(log, "sendfile from it", || sc(nr::SENDFILE, &[u64::from(ends[1]), fd as u64, &raw const zero as u64, 4]));

        watcher.during(log, "a private map of it", || {
            let at = sc(nr::MMAP, &[0, 4096, 1, 2, fd as u64, 0]);
            // SAFETY: the mapping is there and readable.
            unsafe { (at as *const u8).read_volatile() };
            sc(nr::MUNMAP, &[at as u64, 4096])
        });
        let twin = sc(nr::DUP, &[fd as u64]);
        watcher.during(log, "one of two closed", || close(twin));
        watcher.during(log, "closed by a child's end", || {
            wait(child(|| 0));
            0
        });
        watcher.during(log, "the last closed", || close(fd));
    })
}

fn writes() -> String {
    inside(|log, folder| {
        let (mut watcher, file) = both(folder, ALL);
        watcher.during(log, "open to write and close", || open_and_close(&file, WRONLY));
        watcher.during(log, "O_TRUNC", || open_and_close(&file, WRONLY | TRUNC));
        watcher.during(log, "O_TRUNC of an empty one", || open_and_close(&file, WRONLY | TRUNC));
        let fd = open(&file, RDWR, 0);
        watcher.events();
        watcher.during(log, "write", || write(fd, b"abc"));
        watcher.during(log, "write of nothing", || write(fd, b""));
        watcher.during(log, "pwrite", || sc(nr::PWRITE64, &[fd as u64, b"abc".as_ptr() as u64, 3, 100]));
        let vector = [b"ab".as_ptr() as u64, 2, b"cd".as_ptr() as u64, 2];
        watcher.during(log, "writev", || sc(nr::WRITEV, &[fd as u64, vector.as_ptr() as u64, 2]));
        watcher.during(log, "ftruncate", || sc(nr::FTRUNCATE, &[fd as u64, 50]));
        watcher.during(log, "ftruncate to the same", || sc(nr::FTRUNCATE, &[fd as u64, 50]));
        watcher.during(log, "truncate", || sc(nr::TRUNCATE, &[path(&file).as_ptr() as u64, 20]));
        let other = folder.file("other");
        let source = open(&other, 0, 0);
        watcher.events();
        let zero = 0u64;
        watcher.during(log, "sendfile to it", || sc(nr::SENDFILE, &[fd as u64, source as u64, &raw const zero as u64, 4]));

        watcher.during(log, "a shared map that writes", || {
            let at = sc(nr::MMAP, &[0, 4096, 3, 1, fd as u64, 0]);
            // SAFETY: the mapping is there and writable, and the file has the byte.
            unsafe { (at as *mut u8).write_volatile(b'z') };
            sc(nr::MUNMAP, &[at as u64, 4096])
        });
        watcher.during(log, "a refused write", || {
            let reader = open(&file, 0, 0);
            let got = write(reader, b"x");
            close(reader);
            got
        });
        watcher.during(log, "the last closed", || close(fd));
        close(source);
        let mut other_one = Watcher::new();
        other_one.add("file", &file, MODIFY);
        other_one.during(log, "fallocate, for MODIFY alone", || {
            let fd = open(&file, RDWR, 0);
            let got = sc(nr::FALLOCATE, &[fd as u64, 0, 0, 5000]);
            close(fd);
            got
        });
    })
}

fn facts() -> String {
    inside(|log, folder| {
        let (mut watcher, file) = both(folder, ALL);
        let name = path(&file);
        watcher.during(log, "chmod", || chmod(&file, 0o600));
        watcher.during(log, "chmod to the same", || chmod(&file, 0o600));
        watcher.during(log, "chown", || sc(nr::FCHOWNAT, &[AT_FDCWD, name.as_ptr() as u64, 0, 0, 0]));
        watcher.during(log, "chown of nothing", || sc(nr::FCHOWNAT, &[AT_FDCWD, name.as_ptr() as u64, NONE, NONE, 0]));
        watcher.during(log, "utimensat now", || sc(nr::UTIMENSAT, &[AT_FDCWD, name.as_ptr() as u64, 0, 0]));
        let access = [1u64, 0, 0, 0x3fff_fffe];
        watcher.during(log, "utimensat, the access time", || sc(nr::UTIMENSAT, &[AT_FDCWD, name.as_ptr() as u64, access.as_ptr() as u64, 0]));
        let modified = [0u64, 0x3fff_fffe, 1, 0];
        watcher.during(log, "utimensat, the other time", || sc(nr::UTIMENSAT, &[AT_FDCWD, name.as_ptr() as u64, modified.as_ptr() as u64, 0]));
        let neither = [0u64, 0x3fff_fffe, 0, 0x3fff_fffe];
        watcher.during(log, "utimensat, neither", || sc(nr::UTIMENSAT, &[AT_FDCWD, name.as_ptr() as u64, neither.as_ptr() as u64, 0]));
        let fd = open(&file, RDWR, 0);
        watcher.events();
        watcher.during(log, "fchmod", || sc(nr::FCHMOD, &[fd as u64, 0o640]));

        close(fd);
        watcher.events();
        watcher.during(log, "a folder's chmod", || chmod(&folder.0, 0o700));
        let inner = folder.folder("inner");
        watcher.events();
        watcher.during(log, "an inner folder's chmod", || chmod(&inner, 0o700));
    })
}

/// On a file system that has extended attributes.
fn extended() -> String {
    inside(|log, folder| {
        let (mut watcher, file) = both(folder, ALL);
        let fd = open(&file, RDWR, 0);
        watcher.events();
        watcher.during(log, "fsetxattr", || sc(nr::FSETXATTR, &[fd as u64, c"user.case".as_ptr() as u64, b"v".as_ptr() as u64, 1, 0]));
        close(fd);
    })
}

fn names() -> String {
    inside(|log, folder| {
        let mut watcher = Watcher::new();
        watcher.add("dir", &folder.0, ALL);
        watcher.during(log, "O_CREAT", || open_and_close(&folder.at("new"), CREAT | WRONLY));
        watcher.during(log, "O_CREAT of one that is there", || open_and_close(&folder.at("new"), CREAT | WRONLY));
        watcher.during(log, "mkdir", || mkdir(&folder.at("folder")));
        watcher.during(log, "mkdir of one that is there", || mkdir(&folder.at("folder")));
        watcher.during(log, "symlink", || sc(nr::SYMLINKAT, &[c"new".as_ptr() as u64, AT_FDCWD, path(&folder.at("link")).as_ptr() as u64]));
        watcher.during(log, "mknod of a fifo", || sc(nr::MKNODAT, &[AT_FDCWD, path(&folder.at("fifo")).as_ptr() as u64, 0o10644, 0]));
        watcher.during(log, "link", || link(&folder.at("new"), &folder.at("second")));
        watcher.during(log, "a socket", || std::os::unix::net::UnixListener::bind(folder.at("socket")).map_or(-1, |_| 0));
        watcher.during(log, "a file through a link", || open_and_close(&folder.at("link"), 0));
        for name in ["new", "second", "link", "fifo", "socket"] { watcher.during(log, &format!("unlink {name}"), || unlink(&folder.at(name))); }
        watcher.during(log, "rmdir", || rmdir(&folder.at("folder")));
        watcher.during(log, "rmdir of none", || rmdir(&folder.at("folder")));
        for length in [1, 15, 16, 17, 31, 32, 255] {
            let name = folder.at(&"n".repeat(length));
            watcher.during(log, &format!("a name of {length}"), || mkdir(&name));
            rmdir(&name);
            watcher.events();
        }
        watcher.during(log, "a file below a folder within", || {
            mkdir(&folder.at("folder"));
            let got = open_and_close(&folder.at("folder/deep"), CREAT | WRONLY);
            unlink(&folder.at("folder/deep"));
            rmdir(&folder.at("folder"));
            got
        });
    })
}

fn renames() -> String {
    inside(|log, folder| {
        let (from, to) = (folder.folder("from"), folder.folder("to"));
        let at = |name: &str| folder.at(name);
        std::fs::write(at("from/file"), b"x").unwrap();
        std::fs::write(at("to/old"), b"x").unwrap();
        std::fs::create_dir(at("from/folder")).unwrap();
        let mut watcher = Watcher::new();
        watcher.add("from", &from, ALL);
        watcher.add("to", &to, ALL);
        watcher.add("file", &at("from/file"), ALL);
        watcher.add("folder", &at("from/folder"), ALL);
        watcher.add("old", &at("to/old"), ALL);
        watcher.during(log, "in its folder", || rename(&at("from/file"), &at("from/other"), 0));
        watcher.during(log, "to itself", || rename(&at("from/other"), &at("from/other"), 0));
        watcher.during(log, "to another folder", || rename(&at("from/other"), &at("to/file"), 0));
        watcher.during(log, "a write after it", || {
            let fd = open(&at("to/file"), WRONLY, 0);
            write(fd, b"x");
            close(fd)
        });
        watcher.during(log, "over another", || rename(&at("to/file"), &at("to/old"), 0));
        watcher.during(log, "a folder", || rename(&at("from/folder"), &at("to/moved"), 0));
        watcher.during(log, "a file in it", || open_and_close(&at("to/moved/inner"), CREAT | WRONLY));
        watcher.during(log, "exchanged", || rename(&at("to/moved"), &at("to/old"), 2));
        watcher.during(log, "NOREPLACE", || rename(&at("to/moved"), &at("to/old"), 1));
        watcher.during(log, "out of sight", || rename(&at("to/moved"), &at("away"), 0));
        watcher.during(log, "back in sight", || rename(&at("away"), &at("from/file"), 0));
        watcher.during(log, "one with another name", || {
            link(&at("from/file"), &at("from/twin"));
            rename(&at("from/file"), &at("from/twin"), 0)
        });
        let held = open(&at("from/file"), WRONLY, 0);
        watcher.events();
        watcher.during(log, "a write to one renamed while it was open", || {
            rename(&at("from/file"), &at("to/held"), 0);
            write(held, b"x")
        });
        watcher.during(log, "its close", || close(held));
    })
}

fn ends() -> String {
    inside(|log, folder| {
        let (mut watcher, file) = both(folder, ALL);
        link(&file, &folder.at("twin"));
        watcher.events();
        watcher.during(log, "one of two names", || unlink(&folder.at("twin")));
        let fd = open(&file, RDWR, 0);
        watcher.events();
        watcher.during(log, "the last name, while it is open", || unlink(&file));
        watcher.during(log, "a write without a name", || write(fd, b"x"));
        watcher.during(log, "its close", || close(fd));
        let file = folder.file("file");
        watcher.events();
        let wd = watcher.add("file", &file, ALL);
        watcher.during(log, "a name and the file at once", || unlink(&file));
        say!(log, "remove a watch that is over: {}", errno(remove(watcher.fd, wd)));
        let inner = folder.folder("inner");
        watcher.events();
        watcher.add("inner", &inner, ALL);
        watcher.during(log, "a folder", || rmdir(&inner));
        let inner = folder.folder("inner");
        watcher.add("inner", &inner, ALL);
        let fd = open(&inner, 0, 0);
        watcher.events();
        watcher.during(log, "an open folder", || rmdir(&inner));
        watcher.during(log, "its close", || close(fd));
        let file = folder.file("file");
        let wd = watcher.add("file", &file, ALL);
        watcher.events();
        watcher.during(log, "inotify_rm_watch", || remove(watcher_fd(&file, wd).0, 1));
        let fd = watcher.fd;
        watcher.during(log, "inotify_rm_watch of its own", || remove(fd, wd));
        watcher.during(log, "a use after it", || open_and_close(&file, 0));
        let name = folder.at("run");
        std::fs::write(&name, b"#!/bin/sh\nexit 3\n").unwrap();
        chmod(&name, 0o755);
        watcher.events();
        watcher.add("run", &name, OPEN | ACCESS);
        let pid = child(|| {
            let arguments = [c"run".as_ptr() as u64, 0];
            sc(nr::EXECVE, &[path(&name).as_ptr() as u64, arguments.as_ptr() as u64, arguments[1..].as_ptr() as u64]) as u64
        });
        say!(log, "a program that runs: {}", wait(pid));
        let events = watcher.events();
        say!(log, "opened {}, read {}", events.contains(&"run: OPEN".to_string()), events.contains(&"run: ACCESS".to_string()));
    })
}
/// Another instance with a watch of the same file.
fn watcher_fd(file: &str, _wd: i64) -> (i64, i64) {
    let fd = sc(nr::INOTIFY_INIT1, &[NONBLOCK]);
    (fd, add(fd, file, ALL))
}

fn flags() -> String {
    inside(|log, folder| {
        let file = folder.file("file");
        let mut watcher = Watcher::new();
        watcher.add("file", &file, OPEN | ONESHOT);
        watcher.during(log, "ONESHOT", || open_and_close(&file, 0));
        watcher.during(log, "again", || open_and_close(&file, 0));
        for exclude in [0, EXCL_UNLINK] {
            let mut watcher = Watcher::new();
            watcher.add("dir", &folder.0, ALL | exclude);
            let name = folder.file("held");
            let fd = open(&name, RDWR, 0);
            watcher.events();
            unlink(&name);
            watcher.during(log, if exclude == 0 { "a write without a name" } else { "with EXCL_UNLINK" }, || write(fd, b"x"));
            watcher.during(log, "its close", || close(fd));
        }
        let inner = folder.folder("inner");
        let mut watcher = Watcher::new();
        say!(log, "ONLYDIR of a folder {}", watcher.add("inner", &inner, ONLYDIR | CREATE));
        watcher.during(log, "for CREATE alone", || {
            let got = open_and_close(&folder.at("inner/x"), CREAT | WRONLY);
            unlink(&folder.at("inner/x"));
            got
        });
        let mut watcher = Watcher::new();
        watcher.add("dir", &folder.0, MOVED | DELETE);
        watcher.during(log, "for moves and deletions", || {
            open_and_close(&file, WRONLY);
            rename(&file, &folder.at("other"), 0);
            unlink(&folder.at("other"))
        });
        let mut first = Watcher::new();
        let mut second = Watcher::new();
        first.add("dir", &folder.0, OPEN);
        second.add("dir", &folder.0, CREATE);
        open_and_close(&folder.at("last"), CREAT | WRONLY);
        say!(log, "two instances: {:?} {:?}", first.events(), second.events());
    })
}

fn folders() -> String {
    inside(|log, folder| {
        let inner = folder.folder("inner");
        std::fs::write(folder.at("inner/file"), b"x").unwrap();
        let mut watcher = Watcher::new();
        watcher.add("dir", &folder.0, ALL);
        watcher.add("inner", &inner, ALL);
        watcher.during(log, "open and close", || open_and_close(&inner, 0));
        let fd = open(&inner, 0, 0);
        watcher.events();
        let mut room = [0u8; 1024];
        watcher.during(log, "getdents64", || sc(nr::GETDENTS64, &[fd as u64, room.as_mut_ptr() as u64, 1024]));
        watcher.during(log, "at its end", || sc(nr::GETDENTS64, &[fd as u64, room.as_mut_ptr() as u64, 1024]));
        close(fd);
        watcher.events();
        watcher.during(log, "a file in it", || open_and_close(&folder.at("inner/file"), 0));
        watcher.during(log, "a file in it is linked and unlinked", || {
            link(&folder.at("inner/file"), &folder.at("inner/twin"));
            unlink(&folder.at("inner/twin"))
        });
        watcher.during(log, "a stat below it", || std::fs::metadata(folder.at("inner/file")).map_or(-1, |_| 0));
    })
}

fn queue() -> String {
    inside(|log, folder| {
        let (mut watcher, file) = both(folder, MODIFY | ATTRIB);
        let fd = open(&file, RDWR, 0);
        let count = |fd: i64| {
            let mut ready = 0i32;
            let got = sc(nr::IOCTL, &[fd as u64, 0x541b, &raw mut ready as u64]);
            if got < 0 { errno(got) } else { ready.to_string() }
        };
        say!(log, "empty: read {}, FIONREAD {}, poll {}", errno(read(watcher.fd, &mut [0; 100])), count(watcher.fd), poll(watcher.fd, POLLIN, 0));
        for _ in 0..3 { write(fd, b"x"); }
        say!(log, "three writes, FIONREAD {}, poll {}", count(watcher.fd), poll(watcher.fd, POLLIN | 4, 0));
        for event in watcher.events() { say!(log, "  {event}"); }
        for _ in 0..2 {
            write(fd, b"x");
            chmod(&file, 0o600);
        }
        say!(log, "two of each in turn");
        for event in watcher.events() { say!(log, "  {event}"); }
        let mut alone = Watcher::new();
        alone.add("file", &file, MODIFY | ATTRIB);
        for _ in 0..3 { write(fd, b"x"); }
        say!(log, "alone, three writes: {}", count(alone.fd));
        let mut room = [0u8; 64];
        say!(log, "a buffer of 15: {}, of 0: {}", errno(read(alone.fd, &mut room[..15])), errno(read(alone.fd, &mut room[..0])));
        say!(log, "of 16: {}", number(read(alone.fd, &mut room[..16])));
        write(fd, b"x");
        say!(log, "a buffer of 31 for one with a name: {}", errno(read(watcher.fd, &mut room[..31])));
        say!(log, "of 32: {}", number(read(watcher.fd, &mut room[..32])));
        say!(log, "of 60, for the rest: {}, left {}", number(read(watcher.fd, &mut room[..60])), count(watcher.fd));
        watcher.events();
        write(fd, b"x");
        say!(log, "read at 1: {}, left {}", errno(sc(nr::READ, &[watcher.fd as u64, 1, 100])), count(watcher.fd));
        close(fd);
    })
}

fn overflow() -> String {
    inside(|log, folder| {
        let limit: usize = std::fs::read_to_string("/proc/sys/fs/inotify/max_queued_events").ok().and_then(|text| text.trim().parse().ok()).unwrap_or(0);
        say!(log, "the limit {limit}");
        let (one, two) = (folder.file("one"), folder.file("two"));
        let mut watcher = Watcher::new();
        watcher.add("one", &one, ATTRIB);
        watcher.add("two", &two, ATTRIB);
        for _ in 0..limit / 2 + 10 {
            chmod(&one, 0o600);
            chmod(&two, 0o600);
        }
        let mut events = watcher.events();
        say!(log, "{} events, the last {:?}", events.len(), events.split_off(events.len().saturating_sub(2)));
        watcher.during(log, "after it", || chmod(&one, 0o600));
        for name in ["max_user_instances", "max_user_watches"] {
            let text = std::fs::read_to_string(format!("/proc/sys/fs/inotify/{name}")).unwrap_or_default();
            say!(log, "{name} is a number: {}", text.trim().parse::<u64>().is_ok_and(|limit| limit >= 128));
        }
    })
}

fn waits() -> String {
    inside(|log, folder| {
        let file = folder.file("file");
        let fd = sc(nr::INOTIFY_INIT1, &[0]);
        add(fd, &file, ATTRIB);
        let later = || {
            let file = file.clone();
            std::thread::spawn(move || {
                sleep_ms(30);
                chmod(&file, 0o600)
            })
        };
        let mut room = [0u8; 100];
        let thread = later();
        say!(log, "a read that waits: {}", number(read(fd, &mut room)));
        let _ = thread.join();
        let thread = later();
        say!(log, "a poll that waits: {}", poll(fd, POLLIN, 2000));
        let _ = thread.join();
        read(fd, &mut room);
        let level = Epoll::of(fd, EPOLLIN);
        let thread = later();
        say!(log, "level: {}, {}, {}", level.wait(0), level.wait(2000), level.wait(0));
        let _ = thread.join();
        read(fd, &mut room);
        say!(log, "read: {}", level.wait(0));
        let edge = Epoll::of(fd, EPOLLIN | EPOLLET);
        let thread = later();
        say!(log, "edge: {}, {}, {}", edge.wait(0), edge.wait(2000), edge.wait(0));
        let _ = thread.join();
        chmod(&file, 0o600);
        say!(log, "edge, one that folds: {}", edge.wait(0));
        add(fd, &file, ATTRIB | OPEN);
        open_and_close(&file, 0);
        say!(log, "edge, another: {}, {}", edge.wait(0), edge.wait(0));
        read(fd, &mut room[..16]);
        say!(log, "edge, a part read: {}", edge.wait(0));
        read(fd, &mut room);
        handle(SIGALRM, 0);
        let alarm = [0u64, 0, 0, 20_000];
        sc(nr::SETITIMER, &[0, alarm.as_ptr() as u64, 0]);
        say!(log, "a signal with a handler: {}", number(read(fd, &mut room)));
        let pid = child(|| u64::from(poll(fd, POLLIN, 2000) == 1 && read(fd, &mut [0u8; 100]) == 16));
        sleep_ms(20);
        chmod(&file, 0o600);
        say!(log, "read by a child: {}, left {}", wait(pid), poll(fd, POLLIN, 0));
    })
}

fn unmount() -> String {
    inside(|log, folder| {
        let place = folder.folder("place");
        let mount = |name: &str| {
            sc(nr::MOUNT, &[c"case".as_ptr() as u64, path(name).as_ptr() as u64, c"tmpfs".as_ptr() as u64, 0, 0])
        };
        let mut watcher = Watcher::new();
        watcher.add("below", &place, ALL);
        say!(log, "mount {}", errno(mount(&place)));
        std::fs::write(folder.at("place/file"), b"x").unwrap();
        for event in watcher.events() { say!(log, "  {event}"); }
        watcher.add("root", &place, ALL);
        watcher.add("file", &folder.at("place/file"), ALL);
        watcher.during(log, "in the mount", || open_and_close(&folder.at("place/file"), 0));
        let got = sc(nr::UMOUNT2, &[path(&place).as_ptr() as u64, 0]);
        let mut events = watcher.events();
        events.sort();
        say!(log, "umount {}", errno(got));
        for event in events { say!(log, "  {event}"); }
        watcher.during(log, "the folder below", || open_and_close(&folder.at("place/x"), CREAT | WRONLY));
    })
}

fn other_files() -> String {
    inside(|log, folder| {
        let mut watcher = Watcher::new();
        watcher.opens = Some(&["ostype", "null", "event-case-1", "fifo"]);
        for (name, file) in [("status", "/proc/self/status"), ("proc", "/proc"), ("sysctl", "/proc/sys/kernel"), ("sys", "/sys"), ("null", "/dev/null"), ("dev", "/dev"), ("shm", "/dev/shm")] {
            say!(log, "{name}: {}", errno(watcher.add(name, file, ALL).min(1)));
        }
        watcher.during(log, "a file of /proc", || {
            let fd = open("/proc/self/status", 0, 0);
            read(fd, &mut [0u8; 64]);
            close(fd)
        });
        watcher.during(log, "a file of /proc/sys", || {
            let fd = open("/proc/sys/kernel/ostype", 0, 0);
            read(fd, &mut [0u8; 64]);
            close(fd)
        });
        watcher.during(log, "/dev/null", || {
            let fd = open("/dev/null", RDWR, 0);
            read(fd, &mut [0u8; 64]);
            write(fd, b"x");
            close(fd)
        });
        let shared = format!("/dev/shm/event-case-{}", 1);
        watcher.during(log, "a file of /dev/shm", || {
            let fd = open(&shared, CREAT | RDWR, 0o600);
            write(fd, b"x");
            close(fd);
            unlink(&shared)
        });
        let fifo = folder.at("fifo");
        sc(nr::MKNODAT, &[AT_FDCWD, path(&fifo).as_ptr() as u64, 0o10644, 0]);
        watcher.add("fifo", &fifo, ALL);
        watcher.add("dir", &folder.0, ALL);
        watcher.during(log, "a fifo", || {
            let fd = open(&fifo, RDWR, 0);
            write(fd, b"x");
            read(fd, &mut [0u8; 4]);
            close(fd)
        });
        let program = std::fs::read_link("/proc/self/exe").unwrap();
        say!(log, "a program that runs {}", errno(watcher.add("exe", &program.display().to_string(), ALL).min(1)));
        for _ in 0..1 { watcher.during(log, "read through /proc/self/exe", || open_and_close("/proc/self/exe", 0)); }
    })
}

/// A call tells of the file that it read, not of the one that its number stands for when it is done.
fn replaced() -> String {
    inside(|log, folder| {
        let mut watcher = Watcher::new();
        let other = folder.file("other");
        watcher.add("other", &other, ACCESS | MODIFY);
        let mut wait_and_replace = |name: &str, file: &str, reads: i64, feed: i64, bytes: &[u8]| {
            watcher.add(name, file, ACCESS);
            let reader = std::thread::spawn(move || read(reads, &mut [0u8; 8]));
            sleep_ms(50);
            let new = open(&other, RDWR, 0);
            say!(log, "{name}: dup3 {}", if sc(nr::DUP3, &[new as u64, reads as u64, 0]) == reads { "ok" } else { "failed" });
            close(new);
            write(feed, bytes);
            say!(log, "read {}", number(reader.join().unwrap_or(-1)));
            for event in watcher.events() { say!(log, "  {event}"); }
        };
        let fifo = folder.at("fifo");
        sc(nr::MKNODAT, &[AT_FDCWD, path(&fifo).as_ptr() as u64, 0o10644, 0]);
        wait_and_replace("fifo", &fifo, open(&fifo, RDWR, 0), open(&fifo, RDWR, 0), b"x");
        let master = open("/dev/ptmx", RDWR, 0);
        let (unlocked, mut number) = (0i32, 0u32);
        sc(nr::IOCTL, &[master as u64, 0x4004_5431, &raw const unlocked as u64]);
        sc(nr::IOCTL, &[master as u64, 0x8004_5430, &raw mut number as u64]);
        let terminal = format!("/dev/pts/{number}");
        wait_and_replace("terminal", &terminal, open(&terminal, RDWR | 0x100, 0), master, b"x\n");
    })
}

/// The files of shared memory, whose folder has no folders.
fn shared() -> String {
    apart(|log| {
        let at = |name: &str| format!("/dev/shm/case-{name}");
        let clear = || for name in ["one", "two", "three", "four"] { unlink(&at(name)); };
        let put = |name: &str| {
            let fd = open(&at(name), WRONLY | CREAT, 0o600);
            write(fd, b"x");
            close(fd)
        };
        clear();
        put("one");
        let mut watcher = Watcher::new();
        watcher.add("shm", "/dev/shm", ALL);
        watcher.add("file", &at("one"), ALL);
        watcher.during(log, "to itself", || rename(&at("one"), &at("one"), 0));
        watcher.during(log, "a write after it", || put("one"));
        watcher.during(log, "renamed", || rename(&at("one"), &at("two"), 0));
        watcher.during(log, "a write by its new name", || put("two"));
        watcher.during(log, "its old name, for another", || put("one"));
        watcher.during(log, "a link", || link(&at("two"), &at("three")));
        watcher.during(log, "one of its names over the other", || rename(&at("two"), &at("three"), 0));
        watcher.during(log, "a write by the link", || put("three"));
        watcher.during(log, "one of two names", || unlink(&at("two")));
        put("four");
        watcher.add("four", &at("four"), ALL);
        watcher.events();
        watcher.during(log, "over another", || rename(&at("one"), &at("four"), 0));
        let fd = open(&at("three"), RDWR, 0);
        watcher.events();
        watcher.during(log, "fchmod", || sc(nr::FCHMOD, &[fd as u64, 0o640]));
        watcher.during(log, "ftruncate", || sc(nr::FTRUNCATE, &[fd as u64, 100]));
        watcher.during(log, "the last name, while it is open", || unlink(&at("three")));
        watcher.during(log, "a write without a name", || write(fd, b"x"));
        watcher.during(log, "its close", || close(fd));
        watcher.during(log, "a new file of that name", || put("three"));
        say!(log, "a watch of a name that is not there: {}", errno(add(watcher.fd, &at("two"), ALL)));
        clear();
    })
}

/// What an open file of /dev/shm tells is told by the name that it has now.
fn shared_names() -> String {
    apart(|log| {
        let at = |name: &str| format!("/dev/shm/case-{name}");
        let clear = || for name in ["one", "two", "three"] { unlink(&at(name)); };
        let make = |name: &str| open(&at(name), RDWR | CREAT, 0o600);
        let shm = |mask: u32| {
            let mut watcher = Watcher::new();
            watcher.add("shm", "/dev/shm", mask);
            watcher
        };
        clear();
        let fd = make("one");
        let mut watcher = shm(ALL);
        watcher.add("file", &at("one"), ALL);
        watcher.during(log, "watched after its open: a write", || write(fd, b"x"));
        watcher.during(log, "and its close", || close(fd));
        let fd = make("one");
        rename(&at("one"), &at("two"), 0);
        watcher.events();
        watcher.during(log, "renamed while it is open: a write", || write(fd, b"x"));
        watcher.during(log, "fchmod", || sc(nr::FCHMOD, &[fd as u64, 0o640]));
        watcher.during(log, "ftruncate", || sc(nr::FTRUNCATE, &[fd as u64, 100]));
        let again = open(&format!("/proc/self/fd/{fd}"), 0, 0);
        watcher.events();
        watcher.during(log, "opened by its link, and closed", || close(again));
        watcher.during(log, "its close", || close(fd));
        let (two, second) = (open(&at("two"), RDWR, 0), make("one"));
        rename(&at("two"), &at("one"), 0);
        watcher.events();
        watcher.during(log, "one whose name another took: a write", || write(second, b"x"));
        watcher.during(log, "its close", || close(second));
        watcher.during(log, "the one that took it: a write", || write(two, b"x"));
        link(&at("one"), &at("three"));
        unlink(&at("one"));
        watcher.events();
        watcher.during(log, "its name gone, and another left: a write", || write(two, b"x"));
        watcher.during(log, "its close", || close(two));
        let mut excluding = shm(ALL | EXCL_UNLINK);
        let fd = open(&at("three"), RDWR, 0);
        unlink(&at("three"));
        excluding.events();
        excluding.during(log, "EXCL_UNLINK, without a name: a write", || write(fd, b"x"));
        excluding.during(log, "its close", || close(fd));
        watcher.events();
        let fd = make("one");
        watcher.events();
        watcher.during(log, "a handle closed", || close(open(&at("one"), O_PATH, 0)));
        let twin = sc(nr::DUP, &[fd as u64]);
        watcher.during(log, "one of two closed", || close(twin));
        watcher.during(log, "the last closed", || close(fd));
        clear();
    })
}

/// A memfd is watched by its link in /proc.
fn shared_memory() -> String {
    apart(|log| {
        let fd = sc(nr::MEMFD_CREATE, &[c"case".as_ptr() as u64, 0]);
        let name = format!("/proc/self/fd/{fd}");
        let mut watcher = Watcher::new();
        watcher.add("shm", "/dev/shm", ALL);
        say!(log, "a watch: {}", errno(watcher.add("memory", &name, ALL).min(1)));
        watcher.during(log, "a write", || write(fd, b"x"));
        watcher.during(log, "a read", || sc(nr::PREAD64, &[fd as u64, [0u8; 4].as_mut_ptr() as u64, 1, 0]));
        watcher.during(log, "ftruncate", || sc(nr::FTRUNCATE, &[fd as u64, 100]));
        watcher.during(log, "truncate by its link", || sc(nr::TRUNCATE, &[path(&name).as_ptr() as u64, 50]));
        watcher.during(log, "fallocate", || sc(nr::FALLOCATE, &[fd as u64, 0, 0, 200]));
        watcher.during(log, "fchmod", || sc(nr::FCHMOD, &[fd as u64, 0o600]));
        watcher.during(log, "opened by its link", || open_and_close(&name, 0));
        watcher.during(log, "a write to that", || {
            let fd = open(&name, WRONLY, 0);
            write(fd, b"x");
            sc(nr::FALLOCATE, &[fd as u64, 0, 0, 200]);
            close(fd)
        });
        let other = open(&name, RDWR, 0);
        watcher.events();
        watcher.during(log, "one open of two closed", || close(other));
        watcher.during(log, "the last closed", || close(fd));
    })
}

/// A name that goes to and fro between a file that anybody may read and one that nobody else may: another user gets a
/// watch of the first alone.
fn guarded(log: &mut String, at: impl Fn(&str) -> String) {
    let names = ["open", "guarded", "name", "next"].map(at);
    let [open_one, guarded, name, next] = &names;
    for (file, mode) in [(open_one, 0o644), (guarded, 0o600)] {
        close(open(file, WRONLY | CREAT, mode));
        chmod(file, mode);
    }
    link(open_one, name);
    let watcher = child(|| {
        sc(nr::SETRESUID, &[1000, 1000, 1000]);
        let fd = sc(nr::INOTIFY_INIT1, &[NONBLOCK]);
        let own = add(fd, open_one, MODIFY);
        let start = clock(1);
        let (mut both, mut other) = (0u64, false);
        while clock(1) - start < 1_000_000_000 {
            match add(fd, name, MODIFY) {
                got if got == own => both |= 1,
                -13 => both |= 2,
                -2 => {}
                _ => other = true,
            }
        }
        both | u64::from(other) << 2
    });
    let mut status = 0i32;
    while sc(nr::WAIT4, &[watcher as u64, &raw mut status as u64, 1, 0]) == 0 {
        for file in [guarded, open_one] {
            link(file, next);
            rename(next, name, 0);
        }
    }
    say!(log, "a watch of the open file 1, a refusal 2, a watch of the other 4: {}", status_text(status));
    for file in &names { unlink(file); }
}
fn rights() -> String {
    inside(|log, folder| {
        chmod(&folder.0, 0o755);
        guarded(log, |name| folder.at(name));
    })
}
fn shared_rights() -> String { apart(|log| guarded(log, |name| format!("/dev/shm/case-{name}"))) }

fn info() -> String {
    inside(|log, folder| {
        use std::os::unix::fs::MetadataExt;
        let watcher = Watcher::new();
        say!(log, "link {}, lines {}", link_of(watcher.fd), fdinfo(watcher.fd).len());
        let (one, two) = (folder.file("one"), folder.folder("two"));
        add(watcher.fd, &one, MODIFY);
        add(watcher.fd, &two, ALL | ONLYDIR | EXCL_UNLINK | ONESHOT);
        for (line, file) in fdinfo(watcher.fd).iter().zip([&two, &one]) {
            let facts = std::fs::metadata(file).unwrap();
            let field = |name: &str| line.split(' ').find_map(|part| part.strip_prefix(name)).unwrap_or("none").to_string();
            say!(log, "{} wd {} the inode {} mask {} ignored {}", line.split(' ').next().unwrap_or(""), field("wd:"),
                field("ino:") == format!("{:x}", facts.ino()), field("mask:"), field("ignored_mask:"));
        }
        say!(log, "stat {}", std::fs::metadata(format!("/proc/self/fd/{}", watcher.fd)).map_or(0, |data| data.mode()));
    })
}
