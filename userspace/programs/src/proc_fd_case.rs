//! Opens through /proc/<pid>/fd and the names shown there: proc_pid_fd(5),
//! proc_pid_maps(5) and open(2).
use super::*;
use libbreenix::syscall::nr::{DUP3, MUNMAP, READ};

const EBADF: i64 = 9;
const O_PATH: u64 = 0o10000000;
const S_IFIFO: u32 = 0o010000;
const MAP_PRIVATE: u64 = 2;

fn read_fd(fd: i64, bytes: &mut [u8]) -> i64 {
    sc(READ, &[fd as u64, bytes.as_mut_ptr() as u64, bytes.len() as u64])
}

fn fd_path(fd: i64) -> String { format!("/proc/self/fd/{fd}") }

/// read(2) and write(2) on `fd` give EBADF, with and without bytes to move.
fn no_io(what: &str, fd: i64) -> Checked {
    for len in [0, 1] {
        refused(&format!("read of {what}"), read_fd(fd, &mut [0u8; 1][..len]), EBADF)?;
        refused(&format!("write of {what}"), write_fd(fd, &b"x"[..len]), EBADF)?;
    }
    Ok(())
}

/// Root's pipe, FIFO and console, handed to a second user.
pub fn second_user() -> CaseResult {
    let dir = Dir::new("proc-fd-fifo", 0o755, 0, 0)?;
    let fifo = dir.path("fifo");
    ok("mkfifo", mknod(&fifo, S_IFIFO | 0o600, 0))?;
    let (reader, writer) = io::pipe()?;
    let held = [
        ("a pipe's read end", reader.raw() as i64),
        ("a pipe's write end", writer.raw() as i64),
        ("a FIFO", ok("open the FIFO", open(&fifo, O_RDWR, 0))?),
        ("the console", ok("open /dev/console", open("/dev/console", O_WRONLY, 0))?),
    ];
    ok("fill the pipe", write_fd(writer.raw() as i64, b"test\n"))?;
    as_user(B, || {
        // proc_pid_fd(5): echo test | sudo -u nobody cat /proc/self/fd/0
        // gives "Permission denied".
        ok("pipe to standard input", sc(DUP3, &[reader.raw() as u64, 0, 0]))?;
        refused("open of the pipe at /proc/self/fd/0", try_open(&fd_path(0), O_RDONLY), EACCES)?;
        for (what, fd) in held {
            let path = ok(&format!("O_PATH open of {what}"), open(&fd_path(fd), O_PATH, 0))?;
            no_io(&format!("{what} opened with O_PATH"), path)?;
            for flags in [O_RDONLY, O_WRONLY, O_RDWR] {
                refused(&format!("open of {what}, flags {flags}"), try_open(&fd_path(fd), flags), EACCES)?;
                refused(&format!("open of the O_PATH {what}, flags {flags}"), try_open(&fd_path(path), flags), EACCES)?;
            }
            close(path);
        }
        Ok(())
    })?;
    // The owner's O_PATH handle has no data access either, and opens again.
    let path = ok("root's O_PATH open", open(&fd_path(reader.raw() as i64), O_PATH, 0))?;
    no_io("root's O_PATH pipe", path)?;
    let again = ok("root's open of its O_PATH pipe", open(&fd_path(path), O_RDONLY, 0))?;
    let mut bytes = [0u8; 8];
    let count = ok("read of the pipe opened again", read_fd(again, &mut bytes))?;
    check(&bytes[..count as usize] == b"test\n", "the pipe's bytes")?;
    for fd in [again, path, held[2].1, held[3].1] { close(fd); }
    io::close(reader)?;
    io::close(writer)?;
    Ok(())
}

/// read(2), write(2): EBADF when the descriptor is not open for that access.
pub fn device_access() -> CaseResult {
    let fd = ok("open /dev/null for writing", open("/dev/null", O_WRONLY, 0))?;
    for len in [0, 1] {
        refused("read of a write-only device", read_fd(fd, &mut [0u8; 1][..len]), EBADF)?;
    }
    ok("write of a write-only device", write_fd(fd, b"x"))?;
    close(fd);
    let fd = ok("open /dev/null for reading", open("/dev/null", O_RDONLY, 0))?;
    for len in [0, 1] {
        refused("write of a read-only device", write_fd(fd, &b"x"[..len]), EBADF)?;
    }
    ok("read of a read-only device", read_fd(fd, &mut [0u8; 1]))?;
    close(fd);
    Ok(())
}

/// A held file's link and its mapping rows through renames and removals.
pub fn names() -> CaseResult {
    let dir = Dir::new("proc-fd-names", 0o700, 0, 0)?;
    for sub in ["a", "b"] { ok("mkdir", mkdir(&dir.path(sub), 0o700))?; }
    dir.file("a/f", 0, 0, 0o600, b"held")?;
    let fd = ok("open the file", open(&dir.path("a/f"), O_RDONLY, 0))?;
    let addr = ok("mmap", sc(nr::MMAP, &[0, 4096, PROT_READ, MAP_PRIVATE, fd as u64, 0]))?;
    let shows = |what: &str, want: &str| -> Checked {
        let link = readlink(&fd_path(fd)).map_err(|e| format!("{what}: readlink failed with {}", shown(e)))?;
        want_name(what, "link", &link, want)?;
        for report in ["maps", "smaps"] {
            let text = fs::read_to_string(format!("/proc/self/{report}")).map_err(|e| format!("{what}: {report}: {e}"))?;
            let start = format!("{addr:x}-");
            let row = text.lines().find(|row| row.trim_start_matches('0').starts_with(&start))
                .ok_or_else(|| format!("{what}: no {report} row at {addr:x}"))?;
            let name = row.find('/').map_or("", |at| &row[at..]);
            want_name(what, report, name, want)?;
        }
        Ok(())
    };
    shows("opened", &dir.path("a/f"))?;
    ok("rename into another directory", rename(&dir.path("a/f"), &dir.path("b/g")))?;
    shows("file renamed", &dir.path("b/g"))?;
    ok("rename the directory", rename(&dir.path("b"), &dir.path("c")))?;
    shows("directory renamed", &dir.path("c/g"))?;
    ok("link", link(&dir.path("c/g"), &dir.path("a/h")))?;
    ok("unlink the opened name", unlink(&dir.path("c/g")))?;
    let deleted = format!("{} (deleted)", dir.path("c/g"));
    shows("another link left", &deleted)?;
    ok("unlink the last name", unlink(&dir.path("a/h")))?;
    shows("file removed", &deleted)?;
    // Holding the file does not hold its directory.
    ok("rmdir of the held file's directory", rmdir(&dir.path("c")))?;
    shows("directory removed", &deleted)?;
    close(fd);
    ok("munmap", sc(MUNMAP, &[addr as u64, 4096]))?;
    Ok(())
}

/// proc_pid_exe(5): the link names the running file through a rename, a
/// replacement at its old name, and its removal, and opens that file.
/// proc_pid_stat(5): the process started between the two uptimes around it.
pub fn program() -> CaseResult {
    let uptime = || -> Result<f64, String> {
        let text = fs::read_to_string("/proc/uptime").map_err(|e| format!("/proc/uptime: {e}"))?;
        text.split(' ').next().and_then(|up| up.parse().ok()).ok_or_else(|| format!("/proc/uptime reads {text:?}"))
    };
    let dir = Dir::new("proc-exe", 0o700, 0, 0)?;
    let image = fs::read("/bin/sleep").map_err(|e| format!("reading /bin/sleep: {e}"))?;
    let path = dir.file("sleep", 0, 0, 0o700, &image)?;
    let before = uptime()?;
    let mut child = std::process::Command::new(&path).arg("60").spawn().map_err(|e| format!("start {path}: {e}"))?;
    let after = uptime()?;
    let link = format!("/proc/{}/exe", child.id());
    let shows = |what: &str, want: &str| -> Checked {
        let name = readlink(&link).map_err(|e| format!("{what}: readlink failed with {}", shown(e)))?;
        want_name(what, "exe", &name, want)?;
        let opened = fs::read(&link).map_err(|e| format!("{what}: open {link}: {e}"))?;
        super::want(opened == image, format!("{what}: {link} opened {} other bytes", opened.len()))
    };
    let checks = (|| -> Checked {
        let stat = fs::read_to_string(format!("/proc/{}/stat", child.id())).map_err(|e| format!("stat: {e}"))?;
        // starttime is field 22, in hundredths; the command's name ends at the last ')'.
        let start: f64 = stat.rsplit(')').next().and_then(|rest| rest.split_whitespace().nth(19))
            .and_then(|ticks| ticks.parse().ok()).ok_or_else(|| format!("no starttime in {stat:?}"))?;
        let start = start / 100.0;
        super::want((before - 0.011..=after + 0.011).contains(&start), format!("started at {start}, between {before} and {after}"))?;
        shows("started", &path)?;
        let moved = dir.path("moved");
        ok("rename the program", rename(&path, &moved))?;
        make_file(&path, b"replacement")?;
        shows("renamed, with another file at its old name", &moved)?;
        ok("rename the replacement over it", rename(&path, &moved))?;
        shows("replaced", &format!("{moved} (deleted)"))
    })();
    let _ = child.kill();
    let _ = child.wait();
    Ok(checks?)
}

fn want_name(what: &str, source: &str, got: &str, wanted: &str) -> Checked {
    want(got == wanted, format!("{what}: {source} shows {got:?}, expected {wanted:?}"))
}
