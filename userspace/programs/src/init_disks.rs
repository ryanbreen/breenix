//! The disks of /etc/fstab, mounted once, before the services start and without a network. What
//! needs the network waits for the service `shares` (`init network-disks`), which mounts nothing
//! else: a disk that comes later would cover what a service has written in its folder meanwhile.
use std::ffi::{OsStr, OsString};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

const SHARES: [&str; 5] = ["smb", "smb3", "cifs", "nfs", "nfs4"];
const MOUNT: &str = "/sbin/mount";
const TABLE: &str = "/etc/fstab";

/// A line of fstab(5).
struct Row {
    source: PathBuf,
    /// Without links, as far as it is there.
    target: PathBuf,
    kind: Vec<u8>,
    options: Vec<u8>,
}

impl Row {
    fn of(line: &[u8]) -> Option<Self> {
        let mut fields = line.split(u8::is_ascii_whitespace).filter(|field| !field.is_empty());
        let (source, target, kind) = (fields.next()?, fields.next()?, fields.next()?);
        let options = fields.next().unwrap_or_default().to_vec();
        Some(Self { source: name(source), target: real(&name(target)), kind: kind.to_vec(), options })
    }

    fn has(&self, option: &str) -> bool {
        self.options.split(|&b| b == b',').any(|word| word == option.as_bytes())
    }

    /// The one rule for what is no disk of this machine.
    fn needs_network(&self) -> bool {
        self.has("_netdev") || SHARES.iter().any(|kind| kind.as_bytes() == self.kind)
    }

    /// Whether the system has mounted this place itself, and would lose what is there.
    fn is_the_systems(&self) -> bool {
        ["/", "/proc", "/sys", "/run"].iter().any(|place| self.target == Path::new(place)) || self.target.starts_with("/dev")
    }
}

/// A name in a table, where a blank is `\040`.
fn name(mut field: &[u8]) -> PathBuf {
    let mut name = Vec::new();
    while let Some((&first, rest)) = field.split_first() {
        if let [b'\\', a @ b'0'..=b'3', b @ b'0'..=b'7', c @ b'0'..=b'7', rest @ ..] = field {
            name.push((a - b'0') * 64 + (b - b'0') * 8 + (c - b'0'));
            field = rest;
        } else {
            name.push(first);
            field = rest;
        }
    }
    OsString::from_vec(name).into()
}

fn real(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.into())
}

/// The lines of `table` for one of the two passes, each in its place, and the rows of them. A line
/// that is none is for the first pass, where mount(8) says so.
fn part(table: &[u8], network: bool) -> (Vec<u8>, Vec<Row>) {
    let (mut lines, mut rows) = (Vec::new(), Vec::new());
    for line in table.split(|&b| b == b'\n') {
        let row = Row::of(line).filter(|_| !is_comment(line));
        if row.as_ref().map_or(!network, |row| row.needs_network() == network && !row.is_the_systems()) {
            lines.extend(line);
            rows.extend(row);
        }
        lines.push(b'\n');
    }
    (lines, rows)
}

fn is_comment(line: &[u8]) -> bool {
    matches!(line.trim_ascii(), [] | [b'#', ..])
}

/// Only root may read a line's password.
fn write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder)?;
    }
    let _ = fs::remove_file(path);
    OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)?.write_all(bytes)
}

/// `init network-disks`: mount what the first pass left for the network, with the shares of
/// /etc/shares. mount(8) reads those only without -T.
pub fn mount_network() -> i32 {
    let own = Path::new("/run/breenix/fstab.network");
    let table = fs::read(TABLE).unwrap_or_default();
    let error = match write(own, &part(&table, true).0) {
        Ok(()) => Command::new(MOUNT).arg("-a").env("LIBMOUNT_FSTAB", own).exec(),
        Err(error) => error,
    };
    eprintln!("init: network-disks: {error}");
    1
}

/// What the first pass uses.
struct Pass<'a> {
    mount: &'a str,
    findfs: &'a str,
    /// The kernel's list of mounts.
    mounts: &'a Path,
    folder: &'a Path,
    limit: Duration,
}

/// Mount the disks, print what is to say, and return it for the log. A disk that does not answer
/// holds the start up no longer than the limit.
pub fn mount() -> Vec<String> {
    let pass = Pass {
        mount: MOUNT,
        findfs: "/usr/sbin/findfs",
        mounts: Path::new("/proc/self/mountinfo"),
        folder: Path::new("/run/breenix"),
        limit: Duration::from_secs(30),
    };
    let lines = pass.run(&fs::read(TABLE).unwrap_or_default());
    lines.into_iter().map(|(shown, line)| {
        let line = format!("[init] {line}");
        if shown {
            println!("{line}");
        }
        line
    }).collect()
}

impl Pass<'_> {
    /// Each line to say, and whether the console shows it.
    fn run(&self, table: &[u8]) -> Vec<(bool, String)> {
        let mut lines = Vec::new();
        for row in table.split(|&b| b == b'\n').filter(|line| !is_comment(line)).filter_map(Row::of) {
            if row.is_the_systems() {
                lines.push((false, format!("{TABLE}: the line for {} is left out: that place is the system's", row.target.display())));
            }
        }
        let (part, rows) = part(table, false);
        if part.split(|&b| b == b'\n').all(is_comment) {
            return lines;
        }
        let (own, said) = (self.folder.join("fstab.disks"), self.folder.join("disks"));
        let before = self.mounted();
        let done = write(&own, &part).and_then(|()| {
            let args = ["-a", "-v", "-T"].map(OsStr::new);
            run(Command::new(self.mount).args(args).arg(&own), &said, self.limit)
        });
        let text = String::from_utf8_lossy(&fs::read(&said).unwrap_or_default()).replace(&*own.to_string_lossy(), TABLE);
        // Mount names each line that is not for now, too.
        lines.extend(text.lines().filter(|line| !line.ends_with(": ignored")).map(|line| (true, line.into())));
        match &done {
            Ok(Some(_)) => {}
            Ok(None) => lines.push((true, format!("the disks of {TABLE} took more than {} s; going on without the rest", self.limit.as_secs()))),
            Err(e) => lines.push((true, format!("the disks of {TABLE} are not mounted: {}: {e}", self.mount))),
        }
        let after = self.mounted();
        for row in rows.iter().filter(|row| !row.has("noauto") && row.kind != b"swap") {
            if !self.stands(row, &before, &after, matches!(done, Ok(Some(_)))) {
                let text = format!("{} is not mounted ({})", row.target.display(), row.source.display());
                lines.push((!row.has("nofail"), text));
            }
        }
        lines
    }

    /// The mounts: the number of each, its place, and its source.
    fn mounted(&self) -> Vec<(Vec<u8>, PathBuf, PathBuf)> {
        let text = fs::read(self.mounts).unwrap_or_default();
        text.split(|&b| b == b'\n').filter_map(|line| {
            let fields: Vec<_> = line.split(|&b| b == b' ').collect();
            let end = fields.iter().position(|&field| field == b"-")?;
            Some((fields[0].to_vec(), name(fields.get(4)?), name(fields.get(end + 2)?)))
        }).collect()
    }

    /// Whether what a line names is mounted at its place. Unless mount(8) is `done`, a disk may not
    /// answer, and nothing here asks one.
    fn stands(&self, row: &Row, before: &[(Vec<u8>, PathBuf, PathBuf)], after: &[(Vec<u8>, PathBuf, PathBuf)], done: bool) -> bool {
        let target = if done { real(&row.target) } else { row.target.clone() };
        let there = || after.iter().filter(|(_, at, _)| *at == target);
        let new = || there().any(|(id, ..)| before.iter().all(|(old, ..)| old != id));
        let from = |source: &Path| there().any(|(.., from)| from == source || from.starts_with("/dev") && real(from) == real(source));
        if row.source.starts_with("/dev") {
            return from(&row.source);
        }
        // UUID= and the others.
        if done && row.source.is_relative() && row.source.as_os_str().as_bytes().contains(&b'=') {
            let found = self.folder.join("disk");
            return match run(Command::new(self.findfs).arg(&row.source), &found, Duration::from_secs(5)) {
                Ok(Some(status)) if status.success() => {
                    fs::read(&found).is_ok_and(|text| from(Path::new(OsStr::from_bytes(text.trim_ascii()))))
                }
                Ok(Some(_)) => false,
                _ => new(),
            };
        }
        new() || from(&row.source)
    }
}

/// None if it still ran at the limit. Then it is ended with what it started, and the kernel gives up
/// a mount that it is in, however late the disk answers.
fn run(program: &mut Command, said: &Path, limit: Duration) -> io::Result<Option<ExitStatus>> {
    extern "C" {
        fn kill(pid: i32, signal: i32) -> i32;
    }
    let out = File::create(said)?;
    let mut child = program.stdin(Stdio::null()).stdout(out.try_clone()?).stderr(out).process_group(0).spawn()?;
    let start = Instant::now();
    let mut ended = false;
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(Some(status).filter(|_| !ended));
        }
        if start.elapsed() >= limit && !ended {
            // SAFETY: kill(2) takes two numbers. The group is the child's own, and the child is not reaped.
            unsafe { kill(-(child.id() as i32), 9) };
            ended = true;
        }
        // One that waits for its disk ends when that answers, and is reaped as any other child.
        if start.elapsed() >= limit + Duration::from_secs(1) {
            return Ok(None);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// A folder with programs in the place of mount(8) and findfs(8), and a list of mounts.
    struct Machine(PathBuf);

    impl Machine {
        fn new(name: &str) -> Self {
            let folder = std::env::temp_dir().join(format!("init-disks-{name}-{}", std::process::id()));
            fs::create_dir_all(&folder).unwrap();
            let machine = Self(real(&folder));
            machine.program("findfs", "[ $1 = LABEL=photos ] && echo /dev/disk2p1");
            machine
        }

        fn program(&self, name: &str, script: &str) {
            let path = self.0.join(name);
            fs::write(&path, format!("#!/bin/sh\ncd {}\n{script}\n", self.0.display())).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        }

        /// The lines that the console has, and those for the log alone.
        fn start(&self, table: &str, script: &str) -> [Vec<String>; 2] {
            self.program("mount", script);
            fs::write(self.0.join("mounts"), "1 1 8:0 / / rw - breenfs /dev/disk0 rw\n2 1 8:1 / /houses rw - breenfs /dev/disk1 rw\n").unwrap();
            let path = |name: &str| self.0.join(name).to_str().unwrap().to_owned();
            let (mount, findfs) = (path("mount"), path("findfs"));
            let pass = Pass { mount: &mount, findfs: &findfs, mounts: &self.0.join("mounts"), folder: &self.0, limit: Duration::from_secs(1) };
            let lines = pass.run(table.as_bytes());
            [true, false].map(|shown| lines.iter().filter(|line| line.0 == shown).map(|line| line.1.clone()).collect())
        }
    }

    impl Drop for Machine {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    const PHOTOS: &str = "echo '9 1 8:33 / /photos rw - breenfs /dev/disk2p1 rw' >> mounts";
    const NONE: [Vec<String>; 2] = [Vec::new(), Vec::new()];

    #[test]
    fn each_line_that_is_not_mounted_is_named_whatever_mount_says() {
        let machine = Machine::new("named");
        assert_eq!(machine.start(" # a comment\n\n", "echo called"), NONE);
        let photos = "LABEL=photos /photos breenfs defaults 0 2\n";
        assert_eq!(machine.start(photos, PHOTOS), NONE);
        // It is another disk that is there.
        let other = "/dev/disk3 /photos breenfs defaults 0 2\n";
        assert_eq!(machine.start(other, PHOTOS)[0], ["/photos is not mounted (/dev/disk3)"]);
        assert_eq!(machine.start("LABEL=mine /houses breenfs\n", "")[0], ["/houses is not mounted (LABEL=mine)"]);
        // mount(8) is content, and prints nothing.
        let table = "LABEL=gone /gone vfat nofail\n/dev/none /a\\040b ext2\n/dev/later /later ext2 noauto\nnone none swap sw\ntmpfs /scratch tmpfs\n";
        let [shown, logged] = machine.start(table, "echo '/later : ignored'\necho '8 1 0:9 / /scratch rw - tmpfs tmpfs rw' >> mounts");
        assert_eq!((shown, logged), (vec!["/a b is not mounted (/dev/none)".into()], vec!["/gone is not mounted (LABEL=gone)".into()]));
        // And when it fails, or is not there.
        assert_eq!(machine.start(photos, "echo 'mount: /photos: bad' >&2; exit 32")[0], ["mount: /photos: bad", "/photos is not mounted (LABEL=photos)"]);
        assert_eq!(machine.start("half a\n", "echo \"mount: $4: parse error at line 1\"")[0], ["mount: /etc/fstab: parse error at line 1"]);
        let pass = Pass { mount: "/nowhere/mount", findfs: "", mounts: &machine.0, folder: &machine.0, limit: Duration::from_secs(1) };
        let lines = pass.run(photos.as_bytes());
        assert!(lines.len() == 2 && lines[0].1.contains("/nowhere/mount") && lines[1].1.starts_with("/photos is not"), "{lines:?}");
    }

    #[test]
    fn at_the_limit_nothing_is_mounted_any_more() {
        let machine = Machine::new("limit");
        let table = "/dev/disk2p1 /photos breenfs\n/dev/disk3 /slow ext2\n/dev/disk4 /last ext2 nofail\n";
        // What mount(8) has started ends with it.
        let slow = "(sleep 2; echo '10 1 8:48 / /slow rw - ext2 /dev/disk3 rw' >> mounts) &\nwait\necho '11 1 8:64 / /last rw - ext2 /dev/disk4 rw' >> mounts";
        let start = Instant::now();
        let [shown, logged] = machine.start(table, &format!("{PHOTOS}\n{slow}"));
        assert!(start.elapsed() < Duration::from_secs(3));
        assert_eq!(shown, ["the disks of /etc/fstab took more than 1 s; going on without the rest", "/slow is not mounted (/dev/disk3)"]);
        assert_eq!(logged, ["/last is not mounted (/dev/disk4)"]);
        std::thread::sleep(Duration::from_secs(2));
        assert_eq!(fs::read_to_string(machine.0.join("mounts")).unwrap().lines().count(), 3);
    }

    #[test]
    fn each_line_is_for_one_pass_and_none_covers_what_the_system_mounted() {
        let local = "/dev/disk2 /a ext2 defaults 0 2\ntmpfs /run/mine tmpfs\n";
        let network = "//host/share /b smb credfile=/c\nhost:/d /d nfs4\n/dev/disk3 /e ext2 rw,_netdev 0 0\n";
        let systems = "/dev/disk0 / breenfs\nproc /proc proc\nsysfs /sys sysfs\ntmpfs /run tmpfs _netdev\ntmpfs /dev/shm tmpfs\nshm /dev tmpfs\n";
        let table = format!("# all\n{local}{network}{systems}half a\n");
        let lines = |network| {
            let bytes = part(table.as_bytes(), network).0;
            // Mount says the number of a bad line.
            assert_eq!(bytes.iter().filter(|&&b| b == b'\n').count(), table.lines().count() + 1);
            String::from_utf8(bytes).unwrap().lines().filter(|line| !line.is_empty()).map(|line| format!("{line}\n")).collect::<String>()
        };
        assert_eq!(lines(false), format!("# all\n{local}half a\n"));
        assert_eq!(lines(true), network);
        let machine = Machine::new("systems");
        let [shown, logged] = machine.start(systems, "echo called");
        assert_eq!((shown.len(), logged.len()), (0, 6), "{logged:?}");
        assert_eq!(logged[3], "/etc/fstab: the line for /run is left out: that place is the system's");
    }
}
