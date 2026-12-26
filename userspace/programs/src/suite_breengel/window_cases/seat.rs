//! isolation: the console seat, `/dev/seat0` (`docs/users/design.md` section 2; contract
//! section 17.4). Root keeps the rights it has; a caller that is not root takes the display,
//! the first mode set, the compositor claim, the input event reader and sound only as the
//! seat's owner, and loses each of them when root assigns the seat again.

use crate::*;
use super::composition::{give_back, take_over};
use super::kit::*;
use abi::{op, Plain};
use libbreenix::audio::Output;
use libbreenix::errno::Errno;
use libbreenix::error::Error;
use libbreenix::fs;
use libbreenix::seat::Seat;
use libbreenix::syscall::nr;

const EACCES: i64 = 13;
const ENOENT: i64 = 2;
const SECTION: &str = "17.4";

/// The seat, assigned for one case and given back to root when the case ends, however it
/// ends, so later cases see the seat as boot leaves it.
struct Assigned(Seat);

impl Assigned {
    fn to(uid: u32, gid: u32) -> Result<Assigned, String> {
        let seat = Seat::open().map_err(|e| format!("root's open of /dev/seat0: {e:?}"))?;
        seat.assign(uid, gid).map_err(|e| format!("root's SEAT_ASSIGN to {uid}:{gid}: {e:?}"))?;
        Ok(Assigned(seat))
    }

    fn assign(&self, uid: u32, gid: u32) -> Result<(), String> {
        self.0.assign(uid, gid).map_err(|e| format!("root's SEAT_ASSIGN to {uid}:{gid}: {e:?}"))
    }
}

impl Drop for Assigned {
    fn drop(&mut self) {
        let _ = self.0.assign(0, 0);
    }
}

/// The runner gives the display back, if it holds it, for the length of a case so the next
/// mode set is a first one, and takes it again when the case ends.
struct Released(bool);

impl Released {
    fn display() -> Result<Released, String> {
        let held = give_back() == 0;
        let depth = owner_depth()?;
        if depth != 0 {
            return Err(format!("the display still has {depth} owners after the runner gave it back; a first mode set needs none"));
        }
        Ok(Released(held))
    }
}

impl Drop for Released {
    fn drop(&mut self) {
        if self.0 {
            let _ = take_over();
        }
    }
}

/// A helper's failure: say why on its output, where the runner reads its next line.
fn stop(why: String) -> i32 {
    let _ = io::write(Fd::STDOUT, format!("{why}\n").as_bytes());
    1
}

fn errno_of(e: &Error) -> i64 {
    match e {
        Error::Os(errno) => *errno as i64,
    }
}

/// Sound, or None on a boot without a sound device, which has no `/dev/sound`.
fn open_sound() -> Result<Option<Output>, i64> {
    match Output::open() {
        Ok(output) => Ok(Some(output)),
        Err(e) if errno_of(&e) == ENOENT => Ok(None),
        Err(e) => Err(-errno_of(&e)),
    }
}

fn claim() -> Result<u64, i64> {
    let mut c = abi::Claim::ZERO;
    let r = call(op::CLAIM_COMPOSITOR, &mut c);
    if r < 0 { Err(r) } else { Ok(c.epoch) }
}

fn release() -> i64 {
    call_at(op::RELEASE_COMPOSITOR, 0, 0)
}

fn open_events() -> Result<Fd, i64> {
    fs::open("/dev/input/events", fs::O_RDONLY).map_err(|e| -errno_of(&e))
}

/// The current mode's index, which a first mode set asks for again.
fn current_mode() -> Result<u32, String> {
    let (ret, modes) = libbreenix::gpu::modes();
    if ret == 0 { Ok(modes.current) } else { Err(format!("MODES {}", outcome(ret))) }
}

fn owner_depth() -> Result<u32, String> {
    let (ret, modes) = libbreenix::gpu::modes();
    if ret == 0 { Ok(modes.owner_depth) } else { Err(format!("MODES {}", outcome(ret))) }
}

/// In a process of `who` that does not own the seat: each of the five is refused.
fn refused(who: &str, mode: u32) -> Result<(), String> {
    let errno = |ret: i64, want: i64, what: &str| if ret == -want { Ok(()) } else {
        Err(format!("{who}'s {what} {}; the seat refuses it with {}", outcome(ret), errno_name(want)))
    };
    errno(libbreenix::gpu::set_mode(mode), EPERM as i64, "first SET_MODE")?;
    errno(take_over(), EPERM as i64, "TAKE_OVER_DISPLAY")?;
    errno(claim().err().unwrap_or(0), EPERM as i64, "CLAIM_COMPOSITOR")?;
    errno(open_events().err().unwrap_or(0), EACCES, "open of /dev/input/events")?;
    match open_sound() {
        Ok(None) => Ok(()),
        opened => errno(opened.err().unwrap_or(0), EACCES, "open of /dev/sound"),
    }
}

pub(super) fn seat_unowned_refused() -> CaseResult {
    interface()?;
    let seat = Assigned::to(0, 0).cite(SECTION)?;
    let _released = Released::display().cite("18")?;
    let mode = current_mode().cite("18")?;
    step(SECTION, child("uid 1000 with the seat root's", 3_000, Some(1000), || refused("a uid 1000 process", mode)))?;
    seat.assign(1000, 1000).cite(SECTION)?;
    step(SECTION, child("uid 1001 with the seat uid 1000's", 3_000, Some(1001), || refused("a uid 1001 process", mode)))
}

pub(super) fn seat_owner_admitted() -> CaseResult {
    interface()?;
    let _seat = Assigned::to(1000, 1000).cite(SECTION)?;
    let _released = Released::display().cite("18")?;
    let mode = current_mode().cite("18")?;
    step(SECTION, child("the seat's owner", 3_000, Some(1000), || {
        let who = "the seat's owner (uid 1000)";
        let r = libbreenix::gpu::set_mode(mode);
        if r != 0 { return Err(format!("{who}'s first SET_MODE {mode} {}", outcome(r))); }
        let r = take_over();
        if r != 0 { return Err(format!("{who}'s TAKE_OVER_DISPLAY {}", outcome(r))); }
        let r = give_back();
        if r != 0 { return Err(format!("{who}'s GIVE_BACK_DISPLAY {}", outcome(r))); }
        let epoch = claim().map_err(|r| format!("{who}'s CLAIM_COMPOSITOR {}", outcome(r)))?;
        if epoch == 0 { return Err(format!("{who}'s claim gave epoch 0; epochs start at 1")); }
        let r = release();
        if r != 0 { return Err(format!("{who}'s RELEASE_COMPOSITOR {}", outcome(r))); }
        let events = open_events().map_err(|r| format!("{who}'s open of /dev/input/events {}", outcome(r)))?;
        let _ = io::close(events);
        open_sound().map(|_| ()).map_err(|r| format!("{who}'s open of /dev/sound {}", outcome(r)))
    }))
}

pub(super) fn seat_assign_revokes() -> CaseResult {
    interface()?;
    let seat = Assigned::to(1000, 1000).cite(SECTION)?;
    let mut body = || {
        if setuid(1000) != 0 { return stop(String::from("setuid(1000) failed")); }
        let took = take_over();
        if took != 0 { return stop(format!("TAKE_OVER_DISPLAY {}", outcome(took))); }
        if let Err(r) = claim() { return stop(format!("CLAIM_COMPOSITOR {}", outcome(r))); }
        let events = match open_events() {
            Ok(fd) => fd,
            Err(r) => return stop(format!("open of /dev/input/events {}", outcome(r))),
        };
        let sound = match open_sound() {
            Ok(sound) => sound,
            Err(r) => return stop(format!("open of /dev/sound {}", outcome(r))),
        };
        let _ = io::write(Fd::STDOUT, b"held\n");
        // Events already queued are read through; the assignment ends the stream.
        let mut batch = vec![0u8; 32 * 256];
        let last = loop {
            match io::read(events, &mut batch) {
                Ok(0) => break 0,
                Ok(_) => continue,
                Err(e) => break -errno_of(&e),
            }
        };
        // Without a sound device there is nothing to take back.
        let sound = sound.map_or(-(EPERM as i64), |sound| sound.write(&[0; 2]).map_or_else(|e| -errno_of(&e), |n| n as i64));
        let said = format!("read {last}\nsound {sound}\ngive {}\nrelease {}\n", give_back(), release());
        let _ = io::write(Fd::STDOUT, said.as_bytes());
        let mut hold = [0u8; 1];
        let _ = io::read(Fd::STDIN, &mut hold);
        0
    };
    let mut owner = Helper::call(&mut body).cite("24")?;
    let held = owner.line(5_000).cite("24")?;
    ensure(held == "held", SECTION, format!("the seat's owner did not take its rights: `{held}`"))?;
    let before = owner_depth().cite("18")?;
    seat.assign(1001, 1001).cite(SECTION)?;
    let after = owner_depth().cite("18")?;
    ensure(after + 1 == before, "18", format!(
        "the display's ownership stack is {after} deep after the assignment and was {before}; the old owner is popped"))?;
    let reply = |owner: &mut Helper, key: &str| -> Result<i64, String> {
        let line = owner.line(3_000)?;
        line.strip_prefix(key).and_then(|v| v.trim().parse().ok())
            .ok_or_else(|| format!("the old owner said `{line}`, not `{key} N`"))
    };
    let read = reply(&mut owner, "read").cite(SECTION)?;
    ensure(read == 0, SECTION, format!("the old owner's input reader {} after the assignment; it reads end of file", outcome(read)))?;
    let sound = reply(&mut owner, "sound").cite(SECTION)?;
    want_errno(sound, EPERM, SECTION, "the old owner's write to /dev/sound after the assignment")?;
    let give = reply(&mut owner, "give").cite(SECTION)?;
    want_errno(give, EPERM, "18", "the old owner's GIVE_BACK_DISPLAY after the assignment")?;
    let released = reply(&mut owner, "release").cite(SECTION)?;
    want_errno(released, EPERM, "18", "the old owner's RELEASE_COMPOSITOR after the assignment")?;
    // The claim is gone: root claims with no live claim in the way.
    let epoch = claim().map_err(|r| format!("root's CLAIM_COMPOSITOR after the assignment {}; the old owner's claim ended", outcome(r))).cite("18")?;
    ensure(epoch >= 1, "18", format!("root's claim gave epoch {epoch}"))?;
    want_ok(release(), "18", "root's RELEASE_COMPOSITOR")?;
    owner.kill_checked().cite("24")
}

const MARK_BEFORE: &[u8; 16] = b"seat-tree-before";
const MARK_AFTER: &[u8; 16] = b"seat-tree-after!";

/// Commit root's window `w` with `mark` at the start of the committed buffer's tree.
fn commit_mark(w: &W, mark: &[u8; 16]) -> Result<(), String> {
    let a = w.acquire(2_000_000_000).map_err(|r| format!("root's ACQUIRE {}", outcome(r)))?;
    fill(w.target(a.buffer), w.c.width, w.c.height, 40)?;
    w.tree(a.buffer)[..16].copy_from_slice(mark);
    w.commit(a.buffer, &[full(&w.c)]).map(|_| ()).map_err(|r| format!("root's COMMIT {}", outcome(r)))
}

/// #4279: what a compositor took through its claim ends with the claim. After root assigns the
/// seat again, the old owner's read-only `MAP_TREE` mapping of root's window faults instead of
/// showing the trees root commits later, and its presentation descriptor is refused.
pub(super) fn seat_assign_unmaps() -> CaseResult {
    interface()?;
    let w = W::new(4, 4, 2)?;
    want_ok(w.register(b"seat-unmaps"), "17.1", "REGISTER")?;
    commit_mark(&w, MARK_BEFORE).cite("17.3")?;
    let seat = Assigned::to(1000, 1000).cite(SECTION)?;
    let id = w.id();
    let mut body = || {
        if setuid(1000) != 0 { return stop(String::from("setuid(1000) failed")); }
        if let Err(r) = claim() { return stop(format!("CLAIM_COMPOSITOR {}", outcome(r))); }
        let mut m = abi::MapTree::ZERO;
        m.id = id;
        let r = call(op::MAP_TREE, &mut m);
        if r < 0 { return stop(format!("MAP_TREE of root's window {id} {}", outcome(r))); }
        let fd = call_id(op::PRESENTATION_FD, 0);
        if fd < 0 { return stop(format!("PRESENTATION_FD {}", outcome(fd))); }
        let presentation = Fd::from_raw(fd as u64);
        let read = || {
            let mut generation = [0u8; 8];
            match io::read(presentation, &mut generation) {
                Ok(n) => n as i64,
                Err(e) => -errno_of(&e),
            }
        };
        // How many times `mark` appears in the mapping. The scan reads the whole mapping, so
        // before the assignment it faults in both buffers' tree pages, wherever the marks land.
        let has = |mark: &[u8; 16]| {
            // SAFETY: MAP_TREE mapped `len` bytes read-only at `addr`; this helper does not
            // unmap them (the kernel may take the pages back, which faults, as the case expects).
            let tree = unsafe { core::slice::from_raw_parts(m.addr as *const u8, m.len as usize) };
            tree.windows(mark.len()).filter(|bytes| *bytes == mark).count()
        };
        let _ = io::write(Fd::STDOUT, format!("held {} {}\n", has(MARK_BEFORE), read()).as_bytes());
        let mut go = [0u8; 16];
        let _ = io::read(Fd::STDIN, &mut go);
        // The descriptor first: a read of a mapping taken back ends this process.
        let _ = io::write(Fd::STDOUT, format!("presentation {}\n", read()).as_bytes());
        let _ = io::write(Fd::STDOUT, format!("tree {}\n", has(MARK_AFTER)).as_bytes());
        let mut hold = [0u8; 1];
        let _ = io::read(Fd::STDIN, &mut hold);
        0
    };
    let mut compositor = Helper::call(&mut body).cite("24")?;
    let held = compositor.line(5_000).cite("24")?;
    ensure(held == "held 1 8", SECTION, format!(
        "the seat's owner, as compositor, answered `{held}`; mapping root's tree and reading its presentation descriptor give `held 1 8`"))?;
    seat.assign(1001, 1001).cite(SECTION)?;
    commit_mark(&w, MARK_AFTER).cite("17.3")?;
    let said = compositor.ask("go").cite("24")?;
    let presentation: i64 = said.strip_prefix("presentation ").and_then(|v| v.parse().ok())
        .ok_or_else(|| format!("the old compositor said `{said}`, not `presentation N`")).cite("24")?;
    let mut wrong = Vec::new();
    if presentation != -(EPERM as i64) {
        wrong.push(format!("presentation read {} (want EPERM)", outcome(presentation)));
    }
    match compositor.try_line(3_000) {
        Ok(Some(line)) => wrong.push(format!(
            "tree mapping still readable, `{line}` (count of the later mark; want SIGBUS)")),
        Ok(None) => wrong.push(String::from("no tree read and no exit within 3000 ms")),
        Err(_) => {
            let pid = compositor.pid;
            compositor.pid = 0;
            let mut status = 0;
            process::waitpid(pid, &mut status, 0).map_err(|e| format!("waitpid({pid}): {e}")).cite("24")?;
            if !(process::wifsignaled(status) && process::wtermsig(status) == signal::SIGBUS) {
                wrong.push(if process::wifsignaled(status) {
                    format!("tree read ended it with signal {} (want SIGBUS)", process::wtermsig(status))
                } else {
                    format!("exited {} without faulting on its tree mapping (want SIGBUS)", process::wexitstatus(status))
                });
            }
        }
    }
    ensure(wrong.is_empty(), SECTION, format!("old compositor after the seat moved: {}", wrong.join("; ")))?;
    if compositor.pid > 0 { compositor.kill_checked().cite("24") } else { Ok(()) }
}

pub(super) fn seat_assign_root_only() -> CaseResult {
    interface()?;
    let seat = Assigned::to(1000, 1000).cite(SECTION)?;
    step(SECTION, child("the seat's owner", 3_000, Some(1000), || {
        let who = "the seat's owner (uid 1000)";
        let mine = Seat::open().map_err(|e| format!("{who}'s open of /dev/seat0 for reading and writing: {e:?}"))?;
        let st = fs::fstat(mine.fd()).map_err(|e| format!("{who}'s fstat of /dev/seat0: {e:?}"))?;
        if (st.st_mode, st.st_uid, st.st_gid) != (0o020600, 1000, 1000) {
            return Err(format!("/dev/seat0 is mode {:o} {}:{}; root's assignment gives 20600 1000:1000", st.st_mode, st.st_uid, st.st_gid));
        }
        for (uid, gid) in [(1000, 1000), (1001, 1001), (0, 0)] {
            match mine.assign(uid, gid) {
                Err(Error::Os(Errno::EPERM)) => {}
                other => return Err(format!("{who}'s SEAT_ASSIGN to {uid}:{gid} gave {other:?}; only root assigns the seat")),
            }
        }
        // SAFETY: fchown and fchmod take no pointer.
        let chown = unsafe { raw::syscall3(nr::FCHOWN, mine.fd().raw(), 1001, 1001) as i64 };
        if chown != -(EPERM as i64) { return Err(format!("{who}'s fchown of /dev/seat0 {}; only root changes its owner", outcome(chown))); }
        // SAFETY: as above.
        let chmod = unsafe { raw::syscall2(nr::FCHMOD, mine.fd().raw(), 0o666) as i64 };
        if chmod != -(EPERM as i64) { return Err(format!("{who}'s fchmod of /dev/seat0 {}; only root changes its mode", outcome(chmod))); }
        Ok(())
    }))?;
    step(SECTION, child("another account", 3_000, Some(1001), || match Seat::open() {
        Err(e) if errno_of(&e) == EACCES => Ok(()),
        Err(e) => Err(format!("a uid 1001 process's open of /dev/seat0 gave {e:?}; its mode refuses it with EACCES")),
        Ok(_) => Err(String::from("a uid 1001 process opened /dev/seat0, which uid 1000 owns at 0600")),
    }))?;
    seat.assign(0, 0).cite(SECTION)?;
    let st = fs::fstat(seat.0.fd()).map_err(|e| format!("root's fstat of /dev/seat0: {e:?}")).cite(SECTION)?;
    ensure((st.st_mode, st.st_uid, st.st_gid) == (0o020600, 0, 0), SECTION, format!(
        "after root's assignment back to root, /dev/seat0 is mode {:o} {}:{}, not 20600 0:0", st.st_mode, st.st_uid, st.st_gid))
}

pub(super) fn window_owner_uid() -> CaseResult {
    interface()?;
    let root = W::new(4, 4, 2)?;
    want_ok(root.register(b"owner-root"), "17.1", "REGISTER")?;
    let mut body = || {
        let result = (|| -> Result<(), String> {
            let w = W::new(4, 4, 2).map_err(|e| format!("CREATE: {e:?}"))?;
            if w.register(b"owner-user") < 0 { return Err(String::from("REGISTER failed")); }
            // The listed uid is the owner's now, not at creation.
            if setuid(1000) != 0 { return Err(String::from("setuid(1000) failed")); }
            io::write(Fd::STDOUT, format!("{}\n", w.id()).as_bytes()).map_err(|e| format!("ready: {e}"))?;
            let mut hold = [0u8; 1];
            io::read(Fd::STDIN, &mut hold).map_err(|e| format!("hold: {e}"))?;
            Ok(())
        })();
        if result.is_ok() { 0 } else { 1 }
    };
    let mut owner = Helper::call(&mut body).cite("24")?;
    let id: u64 = owner.line(3_000).cite("24")?.parse().map_err(|_| String::from("the owner did not report a window ID")).cite("24")?;
    let entries = list().cite("17.2")?;
    let find = |id: u64| entries.iter().find(|w| w.id == id).copied();
    let mine = find(root.id()).ok_or("root's window is not listed").cite("17.2")?;
    let theirs = find(id).ok_or("the uid 1000 window is not listed to root").cite("17.2")?;
    ensure(mine.owner_uid == 0, "17.2", format!("root's window lists owner uid {}", mine.owner_uid))?;
    ensure(theirs.owner_uid == 1000, "17.2", format!("the window of a process now acting as uid 1000 lists owner uid {}", theirs.owner_uid))?;
    ensure(theirs.owner as i32 == owner.pid, "17.2", format!("the uid 1000 window lists owner {}, not its process {}", theirs.owner, owner.pid))?;
    step("17.2", child("the owner's account", 3_000, Some(1000), || {
        let seen = list()?;
        match seen.iter().find(|w| w.id == id) {
            Some(w) if w.owner_uid == 1000 => Ok(()),
            Some(w) => Err(format!("uid 1000's own LIST gives owner uid {}", w.owner_uid)),
            None => Err(String::from("uid 1000's own LIST does not show its window")),
        }
    }))
}
