//! Process and scheduling interface cases for the users suite: the execution
//! domain (personality(2)), sched_setattr(2) and sched_getattr(2), the core
//! scheduling stub (prctl(2) PR_SCHED_CORE), and Breenix's login-session tag
//! (`docs/users/login.md`). Numbers and constants are the rust-lang libc
//! crate's; where the crate lacks one, the comment names the man page or the
//! published header that gives it.
use super::{as_account, become_account, close, ok, open, refused, sc, wait, want, Checked, A, EACCES, EPERM, ESRCH, SIGKILL};
use breenix_suite::suite::CaseResult;
use libbreenix::process::{self, ForkResult, PR_GET_LOGIN_TAG, PR_KILL_LOGIN_TAG, PR_SET_LOGIN_TAG};
use libbreenix::syscall::{nr, raw};
use std::ffi::CString;
use std::time::{Duration, Instant};

const ECHILD: i64 = 10;
const EINVAL: i64 = 22;
const E2BIG: i64 = 7;
const EOPNOTSUPP: i64 = 95;
/// setpriority(2) (libc crate; libbreenix's table lacks it).
#[cfg(target_arch = "x86_64")]
const SETPRIORITY: u64 = 141;
#[cfg(target_arch = "aarch64")]
const SETPRIORITY: u64 = 140;
/// memfd_create(2) (libc crate; libbreenix's table lacks it).
#[cfg(target_arch = "x86_64")]
const MEMFD_CREATE: u64 = 319;
#[cfg(target_arch = "aarch64")]
const MEMFD_CREATE: u64 = 279;
/// getrlimit(2)'s RLIMIT_NICE (libc crate).
const RLIMIT_NICE: u64 = 13;
const O_RDONLY: u64 = 0;
const WNOHANG: u64 = 1;

/// personality(2): the query value and flags (sys/personality.h in the libc
/// crate). PER_LINUX32 is the published <linux/personality.h> value; the libc crate lacks it.
const QUERY: u64 = 0xffff_ffff;
const UNAME26: u64 = 0x0002_0000;
const ADDR_NO_RANDOMIZE: u64 = 0x0004_0000;
const READ_IMPLIES_EXEC: u64 = 0x0040_0000;
const ADDR_COMPAT_LAYOUT: u64 = 0x0020_0000;
const PER_LINUX32: u64 = 8;

/// sched(7) policies and sched_setattr(2)'s flags and sizes. VER0 is the
/// man page's SCHED_ATTR_SIZE_VER0; 56 is the size of the struct it gives.
const SCHED_OTHER: u32 = 0;
const SCHED_FIFO: u32 = 1;
const SCHED_BATCH: u32 = 3;
const SCHED_FLAG_RESET_ON_FORK: u64 = 0x01;
const SCHED_FLAG_KEEP_ALL: u64 = 0x18;
const SCHED_FLAG_UTIL_CLAMP_MIN: u64 = 0x20;
const SCHED_FLAG_UTIL_CLAMP_MAX: u64 = 0x40;
const VER0: u32 = 48;
const SIZE: usize = 56;

/// prctl(2) PR_SCHED_CORE and its GET and CREATE commands (libc crate).
const PR_SCHED_CORE: u64 = 62;
const PR_SCHED_CORE_GET: u64 = 0;
const PR_SCHED_CORE_CREATE: u64 = 1;

fn personality(value: u64) -> i64 { sc(nr::PERSONALITY, &[value]) }

/// uname(2)'s release and machine fields (struct utsname: six 65-byte fields).
fn uname() -> Result<(String, String), String> {
    let mut buf = [0u8; 6 * 65];
    ok("uname", sc(nr::UNAME, &[buf.as_mut_ptr() as u64]))?;
    let field = |i: usize| {
        let f = &buf[i * 65..(i + 1) * 65];
        let end = f.iter().position(|&b| b == 0).unwrap_or(65);
        String::from_utf8_lossy(&f[..end]).into_owned()
    };
    Ok((field(2), field(4)))
}

pub(super) fn read_text(path: &str) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|e| format!("reading {path}: {e}"))
}

/// Run `/bin/cat path` in a forked child with its standard output on a pipe,
/// and return what it printed: the file as a process that went through exec
/// sees it.
pub(super) fn cat_after_exec(path: &str) -> Result<String, String> {
    run_after_exec("/bin/cat", path)
}

/// What `program`, a cat, prints of `path` after an exec by this process.
pub(super) fn run_after_exec(program: &str, path: &str) -> Result<String, String> {
    let (r, w) = libbreenix::io::pipe().map_err(|e| format!("pipe: {e}"))?;
    match process::fork().map_err(|e| format!("fork: {e}"))? {
        ForkResult::Child => {
            let _ = libbreenix::io::close(r);
            sc(nr::DUP3, &[w.raw(), 1, 0]);
            let prog = CString::new(program).expect("no NUL");
            let arg = CString::new(path).expect("no NUL");
            let argv = [prog.as_ptr(), arg.as_ptr(), core::ptr::null()];
            let envp: [*const i8; 1] = [core::ptr::null()];
            sc(nr::EXEC, &[prog.as_ptr() as u64, argv.as_ptr() as u64, envp.as_ptr() as u64]);
            process::exit(127)
        }
        ForkResult::Parent(child) => {
            let _ = libbreenix::io::close(w);
            let mut out = Vec::new();
            let mut buf = [0u8; 512];
            while let Ok(n) = libbreenix::io::read(r, &mut buf) {
                if n == 0 { break; }
                out.extend_from_slice(&buf[..n]);
            }
            let _ = libbreenix::io::close(r);
            let status = wait(child.raw() as i32)?;
            want(status == 0, format!("{program} {path} ended with status {status:#x}"))?;
            Ok(String::from_utf8_lossy(&out).into_owned())
        }
    }
}

/// Fork a child that runs `f`; passes when it exits 0. `f` reports a failed
/// step as its exit code, since the child has no other way back.
pub(super) fn in_child(what: &str, f: impl FnOnce() -> i32) -> Checked {
    match process::fork().map_err(|e| format!("fork: {e}"))? {
        ForkResult::Child => process::exit(f()),
        ForkResult::Parent(child) => {
            let status = wait(child.raw() as i32)?;
            want(status == 0, format!("{what}: the child failed at step {} (status {status:#x})", (status >> 8) & 0xff))
        }
    }
}

/// "M.x rest" as UNAME26 reports it: "2.6.(40+x)rest" (personality(2)).
fn uname26(release: &str) -> Option<String> {
    let (_, after) = release.split_once('.')?;
    let digits = after.bytes().take_while(u8::is_ascii_digit).count();
    let minor: u32 = after[..digits].parse().ok()?;
    Some(format!("2.6.{}{}", 40 + minor, &after[digits..]))
}

/// The protections that /proc/self/maps shows of the page at `addr`.
fn protection(addr: i64) -> Result<String, String> {
    let maps = read_text("/proc/self/maps")?;
    let shown = maps.lines().find_map(|line| {
        let (range, rest) = line.split_once(' ')?;
        let (start, end) = range.split_once('-')?;
        let inside = i64::from_str_radix(start, 16).ok()? <= addr && addr < i64::from_str_radix(end, 16).ok()?;
        inside.then(|| rest[..4].to_string())
    });
    shown.ok_or(format!("no mapping at {addr:#x}"))
}

/// Whether a child on this process's memory (CLONE_VM, CLONE_VFORK, SIGCHLD)
/// that takes READ_IMPLIES_EXEC took it.
fn reads_execute_in_a_vfork_child() -> Checked {
    // The child runs on this very frame, so it calls nothing but these, which are inlined.
    // SAFETY: the child makes two system calls and ends.
    let child = unsafe {
        let child = raw::syscall6(nr::CLONE, 0x100 | 0x4000 | 17, 0, 0, 0, 0, 0) as i64;
        if child == 0 {
            let before = raw::syscall1(nr::PERSONALITY, READ_IMPLIES_EXEC);
            loop {
                raw::syscall1(nr::EXIT, before);
            }
        }
        child
    };
    let status = wait(ok("clone", child)? as i32)?;
    want(status == 0, format!("the vfork child ended with {status:#x}"))
}

/// READ_IMPLIES_EXEC and a file on a noexec mount: neither mmap(2) nor
/// mprotect(2) makes it executable, and to ask for PROT_EXEC is EACCES.
fn noexec_stays() -> Checked {
    let dir = super::Dir::new("persona", 0o755, 0, 0)?;
    // MS_NOEXEC of mount(2).
    let scratch = super::suite_mount::Mounted::tmpfs(dir.path.clone(), 8, "")?;
    let file = std::fs::File::options().read(true).write(true).create(true).open(scratch.path("f"));
    let file = file.map_err(|e| format!("a file on the mount: {e}"))?;
    file.set_len(4096).map_err(|e| format!("its length: {e}"))?;
    let fd = std::os::fd::AsRawFd::as_raw_fd(&file) as u64;
    for (flags, first, second) in [(1, "r--s", "rw-s"), (2, "r--p", "rw-p")] {
        let at = ok("mmap of the file", sc(nr::MMAP, &[0, 4096, 1, flags, fd, 0]))?;
        let mapped = protection(at)?;
        ok("mprotect", sc(nr::MPROTECT, &[at as u64, 4096, 3]))?;
        let changed = protection(at)?;
        let asked = sc(nr::MPROTECT, &[at as u64, 4096, 5]);
        ok("munmap", sc(nr::MUNMAP, &[at as u64, 4096]))?;
        want((&*mapped, &*changed) == (first, second), format!("on a noexec mount: {mapped}, then {changed}"))?;
        refused("mprotect with PROT_EXEC on a noexec mount", asked, EACCES)?;
    }
    drop(file);
    drop(scratch);
    Ok(())
}

/// Show with the exit status whether the second of two mappings lies above the first.
pub(super) fn mapping_order_program() -> ! {
    let map = || sc(nr::MMAP, &[0, 64 << 20, 1, 0x22, u64::MAX, 0]);
    let (first, second) = (map(), map());
    process::exit(if first <= 0 || second <= 0 { 3 } else { i32::from(second > first) })
}

/// What `mapping_order_program` ends with when Breenix's spawn starts it.
fn spawned_order() -> Result<i32, String> {
    let program = std::env::current_exe().map_err(|e| format!("this program: {e}"))?;
    let program = CString::new(program.to_string_lossy().as_bytes()).expect("no NUL");
    let argv = [program.as_ptr().cast(), c"--mapping-order".as_ptr().cast(), core::ptr::null()];
    let child = process::spawnv(program.as_bytes_with_nul(), argv.as_ptr()).map_err(|e| format!("spawn: {e}"))?;
    Ok(wait(child.raw() as i32)? >> 8)
}

/// What an exec leaves of 0x0fff0000, as on Debian 13: a program that its file gives a
/// user or group ID loses the flags that move its memory (ADDR_NO_RANDOMIZE,
/// MMAP_PAGE_ZERO, and ADDR_COMPAT_LAYOUT) too, unless no_new_privs withholds the ID.
fn set_id_exec_drops_flags() -> Checked {
    const SHOWN: &str = "/proc/self/personality";
    let dir = super::Dir::new("persona-id", 0o755, 0, 0)?;
    let copy = |from: &str, name: &str, group: u32, mode: u32| -> Result<String, String> {
        let path = dir.path(name);
        std::fs::copy(from, &path).map_err(|e| format!("a copy of {from}: {e}"))?;
        ok("chown", super::chown(&path, 0, group))?;
        ok("chmod", super::chmod(&path, mode))?;
        Ok(path)
    };
    let plain = copy("/bin/cat", "plain", 0, 0o755)?;
    let user = copy("/bin/cat", "user", 0, 0o4755)?;
    let group = copy("/bin/cat", "group", super::UG, 0o2755)?;
    let order = copy("/proc/self/exe", "order", 0, 0o4755)?;
    want(personality(0x0fff_0000) >= 0, "the flags were not taken")?;
    let shown = [run_after_exec(&plain, SHOWN)?, run_after_exec(&user, SHOWN)?, run_after_exec(&group, SHOWN)?];
    want(shown == ["0fbf0000\n", "0f8b0000\n", "0f8b0000\n"], format!("after a plain, a set-user-ID, and a set-group-ID exec: {shown:?}"))?;
    // It ends with 0 when its mappings go downward.
    run_after_exec(&order, "--mapping-order")?;
    in_child("a set-user-ID exec under no_new_privs", || {
        // PR_SET_NO_NEW_PRIVS (libc crate).
        if sc(nr::PRCTL, &[38, 1, 0, 0, 0]) != 0 { return 1; }
        if run_after_exec(&user, SHOWN).as_deref() == Ok("0fbf0000\n") { 0 } else { 2 }
    })?;
    want(personality(0) >= 0, "restoring PER_LINUX failed")
}

/// personality(2): the query, its reach into uname(2), mmap(2), mprotect(2),
/// shared memory, fork, vfork, spawn, exec, and /proc/<pid>/personality, and
/// PER_LINUX32 where a 32-bit domain exists.
pub(super) fn personality_case() -> CaseResult {
    as_account(None, || {
        want(personality(QUERY) == 0, format!("the first query gave {:#x}, not PER_LINUX", personality(QUERY)))?;
        // PROT_READ (1) of a private anonymous page (0x22), and of one mapped with no access.
        let map = |prot: u64| ok("mmap", sc(nr::MMAP, &[0, 4096, prot, 0x22, u64::MAX, 0]));
        reads_execute_in_a_vfork_child()?;
        let plain = map(1)?;
        want(personality(READ_IMPLIES_EXEC) == 0, "READ_IMPLIES_EXEC was not taken")?;
        let (mapped, changed) = (map(1)?, map(0)?);
        ok("mprotect", sc(nr::MPROTECT, &[changed as u64, 4096, 1]))?;
        let shown = [protection(plain)?, protection(mapped)?, protection(changed)?];
        want(shown == ["r--p", "r-xp", "r-xp"], format!("under READ_IMPLIES_EXEC the pages are {shown:?}"))?;
        // MAP_SHARED of a memfd, and a System V segment (IPC_PRIVATE), attached and removed.
        let memory = ok("memfd_create", sc(MEMFD_CREATE, &[c"persona".as_ptr() as u64, 0]))?;
        ok("ftruncate", sc(nr::FTRUNCATE, &[memory as u64, 4096]))?;
        let shared = ok("mmap", sc(nr::MMAP, &[0, 4096, 1, 1, memory as u64, 0]))?;
        close(memory);
        let segment = ok("shmget", sc(nr::SHMGET, &[0, 4096, 0o600]))? as u64;
        let attached = sc(nr::SHMAT, &[segment, 0, 0]);
        sc(nr::SHMCTL, &[segment, 0, 0]);
        let shown = [protection(shared)?, protection(ok("shmat", attached)?)?];
        want(shown == ["r-xs", "rwxs"], format!("under READ_IMPLIES_EXEC shared memory is {shown:?}"))?;
        noexec_stays()?;
        let after_exec = cat_after_exec("/proc/self/personality")?;
        want(after_exec == "00000000\n", format!("after exec READ_IMPLIES_EXEC reads {after_exec:?}"))?;
        want(personality(ADDR_COMPAT_LAYOUT) >= 0, "ADDR_COMPAT_LAYOUT was not taken")?;
        want(personality(QUERY) == ADDR_COMPAT_LAYOUT as i64, "ADDR_COMPAT_LAYOUT was not kept")?;
        let upward = spawned_order()?;
        want(personality(0) >= 0, "restoring PER_LINUX failed")?;
        let downward = spawned_order()?;
        want((upward, downward) == (1, 0), format!("a spawned program's mappings: {upward} with ADDR_COMPAT_LAYOUT, {downward} without"))?;
        let (release, machine) = uname()?;
        let set = UNAME26 | ADDR_NO_RANDOMIZE;
        want(personality(set) == 0, "setting UNAME26|ADDR_NO_RANDOMIZE did not return the previous 0")?;
        want(personality(QUERY) == set as i64, format!("the query after the set gave {:#x}", personality(QUERY)))?;
        let shown = read_text("/proc/self/personality")?;
        want(shown == "00060000\n", format!("/proc/self/personality read {shown:?}"))?;
        let (r26, m26) = uname()?;
        if let Some(expected) = uname26(&release) {
            want(r26 == expected, format!("UNAME26 release {r26:?}, expected {expected:?} from {release:?}"))?;
        } else {
            want(r26 == release, format!("release {release:?} has no numeric minor, yet UNAME26 changed it to {r26:?}"))?;
        }
        want(m26 == machine, "UNAME26 changed the machine field")?;
        in_child("the fork child's personality", || if personality(QUERY) == set as i64 { 0 } else { 1 })?;
        let after_exec = cat_after_exec("/proc/self/personality")?;
        want(after_exec == "00060000\n", format!("after exec /proc/self/personality read {after_exec:?}"))?;
        if cfg!(target_arch = "x86_64") {
            want(personality(PER_LINUX32) == set as i64, "PER_LINUX32 did not return the previous persona")?;
            let (_, m32) = uname()?;
            want(m32 == "i686", format!("under PER_LINUX32 the machine is {m32:?}"))?;
        } else {
            refused("personality(PER_LINUX32) without a 32-bit domain", personality(PER_LINUX32), EINVAL)?;
        }
        want(personality(0) >= 0, "restoring PER_LINUX failed")?;
        want(personality(QUERY) == 0 && uname()? == (release.clone(), machine.clone()), "PER_LINUX did not restore uname")?;
        set_id_exec_drops_flags()
    })?;
    as_account(Some(A), || {
        let fd = open("/proc/1/personality", O_RDONLY, 0);
        close(fd);
        refused("opening init's /proc/1/personality as a user", fd.min(0), EACCES)?;
        want(read_text("/proc/self/personality")? == "00000000\n", "a user's own /proc/self/personality")
    })
}

/// A sched_attr buffer with room past the 56 bytes the kernel knows.
struct Attr([u8; 72]);

impl Attr {
    fn new(size: u32, policy: u32, flags: u64, nice: i32, priority: u32) -> Self {
        let mut b = [0u8; 72];
        b[0..4].copy_from_slice(&size.to_ne_bytes());
        b[4..8].copy_from_slice(&policy.to_ne_bytes());
        b[8..16].copy_from_slice(&flags.to_ne_bytes());
        b[16..20].copy_from_slice(&nice.to_ne_bytes());
        b[20..24].copy_from_slice(&priority.to_ne_bytes());
        Attr(b)
    }
    fn u32_at(&self, at: usize) -> u32 { u32::from_ne_bytes(self.0[at..at + 4].try_into().expect("four bytes")) }
    fn size(&self) -> u32 { self.u32_at(0) }
    fn policy(&self) -> u32 { self.u32_at(4) }
    fn flags(&self) -> u64 { u64::from_ne_bytes(self.0[8..16].try_into().expect("eight bytes")) }
    fn nice(&self) -> i32 { self.u32_at(16) as i32 }
    fn priority(&self) -> u32 { self.u32_at(20) }
    fn util(&self) -> (u32, u32) { (self.u32_at(48), self.u32_at(52)) }
    fn set(&mut self, pid: i32, flags: u64) -> i64 { sc(nr::SCHED_SETATTR, &[pid as i64 as u64, self.0.as_mut_ptr() as u64, flags]) }
}

fn getattr(pid: i32, size: u32, flags: u64) -> Result<Attr, i64> {
    let mut a = Attr([0xaa; 72]);
    let ret = sc(nr::SCHED_GETATTR, &[pid as i64 as u64, a.0.as_mut_ptr() as u64, size as u64, flags]);
    if ret < 0 { Err(ret) } else { Ok(a) }
}

fn own() -> Result<Attr, String> { getattr(0, SIZE as u32, 0).map_err(|e| format!("sched_getattr failed with {e}")) }

/// sched_setattr(2) and sched_getattr(2): the layout, the size handshake,
/// SCHED_BATCH with a nice value, SCHED_FIFO, RESET_ON_FORK, and the errors.
pub(super) fn sched_attr() -> CaseResult {
    as_account(None, || {
        let start = own()?;
        want(start.size() == SIZE as u32 && start.policy() == SCHED_OTHER, format!("getattr reported size {} policy {}", start.size(), start.policy()))?;
        want(start.util() == (0, 1024), format!("getattr reported clamps {:?}, not the whole range", start.util()))?;
        want(start.0[SIZE..].iter().all(|&b| b == 0xaa), "getattr wrote past the 56 bytes it was given")?;
        let short = getattr(0, VER0, 0).map_err(|e| format!("getattr of 48 bytes failed with {e}"))?;
        want(short.0[VER0 as usize..].iter().all(|&b| b == 0xaa), "getattr of 48 bytes wrote past them")?;
        want(short.0[..VER0 as usize] == start.0[..VER0 as usize], "getattr of 48 bytes did not write the first 48 bytes of the 56")?;
        let all_ones = u64::from(u32::MAX);
        let mut probe = Attr::new(VER0, SCHED_OTHER, 0, 0, 0);
        refused("getattr of thread 0xffffffff (pid_t -1)", sc(nr::SCHED_GETATTR, &[all_ones, probe.0.as_mut_ptr() as u64, SIZE as u64, 0]), EINVAL)?;
        refused("setattr of thread 0xffffffff (pid_t -1)", sc(nr::SCHED_SETATTR, &[all_ones, probe.0.as_mut_ptr() as u64, 0]), EINVAL)?;
        refused("getattr of 47 bytes", getattr(0, VER0 - 1, 0).err().unwrap_or(0), EINVAL)?;
        refused("getattr with flags", getattr(0, SIZE as u32, 1).err().unwrap_or(0), EINVAL)?;
        refused("getattr of no process", getattr(0x7fff_fff0, SIZE as u32, 0).err().unwrap_or(0), ESRCH)?;

        ok("setattr SCHED_BATCH nice 5", Attr::new(VER0, SCHED_BATCH, 0, 5, 0).set(0, 0))?;
        let batch = own()?;
        want(batch.policy() == SCHED_BATCH && batch.nice() == 5, format!("after the set: policy {} nice {}", batch.policy(), batch.nice()))?;
        want(sc(nr::SCHED_GETSCHEDULER, &[0]) == SCHED_BATCH as i64, "sched_getscheduler disagrees with getattr")?;

        let mut big = Attr::new(64, SCHED_OTHER, 0, 0, 0);
        ok("setattr of 64 bytes with a zero tail", big.set(0, 0))?;
        big.0[60] = 1;
        refused("setattr of 64 bytes with a nonzero tail", big.set(0, 0), E2BIG)?;
        want(big.size() == SIZE as u32, format!("the E2BIG refusal wrote size {}, not 56", big.size()))?;
        refused("setattr of 40 bytes", Attr::new(40, SCHED_OTHER, 0, 0, 0).set(0, 0), EINVAL)?;
        refused("setattr with a flags argument", Attr::new(VER0, SCHED_OTHER, 0, 0, 0).set(0, 1), EINVAL)?;
        refused("setattr of policy 6", Attr::new(VER0, 6, 0, 0, 0).set(0, 0), EINVAL)?;
        refused("setattr SCHED_FIFO priority 0", Attr::new(VER0, SCHED_FIFO, 0, 0, 0).set(0, 0), EINVAL)?;
        refused("setattr of no process", Attr::new(VER0, SCHED_OTHER, 0, 0, 0).set(0x7fff_fff0, 0), ESRCH)?;

        ok("setattr SCHED_FIFO priority 10", Attr::new(VER0, SCHED_FIFO, 0, 0, 10).set(0, 0))?;
        let fifo = own()?;
        ok("setattr SCHED_OTHER with RESET_ON_FORK", Attr::new(VER0, SCHED_OTHER, SCHED_FLAG_RESET_ON_FORK, 0, 0).set(0, 0))?;
        want(fifo.policy() == SCHED_FIFO && fifo.priority() == 10, format!("after FIFO: policy {} priority {}", fifo.policy(), fifo.priority()))?;
        let reset = own()?;
        want(reset.policy() == SCHED_OTHER && reset.flags() == SCHED_FLAG_RESET_ON_FORK, format!("RESET_ON_FORK read back as policy {} flags {:#x}", reset.policy(), reset.flags()))?;
        Ok(())
    })?;
    // The case's own thread, root's, which waits for the child below.
    let root_thread = sc(nr::GETTID, &[]) as i32;
    as_account(Some(A), || {
        ok("a user raising its own nice to 10", Attr::new(VER0, SCHED_OTHER, 0, 10, 0).set(0, 0))?;
        refused("a user lowering its nice to 5", Attr::new(VER0, SCHED_OTHER, 0, 5, 0).set(0, 0), EPERM)?;
        refused("a user's setpriority to 5", sc(SETPRIORITY, &[0, 0, 5]), EACCES)?;
        want(own()?.nice() == 10, "the refused lowering changed the nice value")?;
        refused("a user changing a root thread's policy", Attr::new(VER0, SCHED_BATCH, 0, 0, 0).set(root_thread, 0), EPERM)
    })?;
    // 20 less a limit of 15 is 5.
    as_account(None, || {
        let limit = [15u64; 2];
        ok("RLIMIT_NICE 15", sc(nr::PRLIMIT64, &[0, RLIMIT_NICE, limit.as_ptr() as u64, 0]))?;
        become_account(A)?;
        ok("a user raising its own nice to 10", Attr::new(VER0, SCHED_OTHER, 0, 10, 0).set(0, 0))?;
        refused("a user lowering its nice to 4", Attr::new(VER0, SCHED_OTHER, 0, 4, 0).set(0, 0), EPERM)?;
        refused("a user's setpriority to 4", sc(SETPRIORITY, &[0, 0, 4]), EACCES)?;
        ok("a user lowering its nice to 6", Attr::new(VER0, SCHED_OTHER, 0, 6, 0).set(0, 0))?;
        ok("a user's setpriority to 5", sc(SETPRIORITY, &[0, 0, 5]))?;
        want(own()?.nice() == 5, format!("the nice value is {}, not 5", own()?.nice()))
    })
}

/// Utilization clamps are refused with EOPNOTSUPP, with or without the KEEP
/// flags, and leave the thread as it was.
pub(super) fn sched_clamp() -> CaseResult {
    as_account(None, || {
        let before = own()?;
        refused("UTIL_CLAMP_MIN", Attr::new(VER0, SCHED_OTHER, SCHED_FLAG_UTIL_CLAMP_MIN, 0, 0).set(0, 0), EOPNOTSUPP)?;
        let both = SCHED_FLAG_KEEP_ALL | SCHED_FLAG_UTIL_CLAMP_MIN | SCHED_FLAG_UTIL_CLAMP_MAX;
        refused("KEEP_ALL with both clamps", Attr::new(VER0, SCHED_BATCH, both, 3, 0).set(0, 0), EOPNOTSUPP)?;
        let after = own()?;
        want(after.policy() == before.policy() && after.nice() == before.nice() && after.util() == (0, 1024), "a refused clamp changed the thread")
    })
}

/// sched_setaffinity(2) (libc crate; libbreenix's table lacks it), and
/// clock_gettime(2)'s CLOCK_PROCESS_CPUTIME_ID.
#[cfg(target_arch = "x86_64")]
const SCHED_SETAFFINITY: u64 = 203;
#[cfg(target_arch = "aarch64")]
const SCHED_SETAFFINITY: u64 = 122;
const CLOCK_PROCESS_CPUTIME_ID: u32 = 2;

/// How long the two spinners of `sched_nice` share one CPU.
const SHARE_WINDOW: Duration = Duration::from_millis(800);

/// A `sched_nice` spinner: on CPU 0, at `nice` (set through sched_setattr),
/// busy until `until`, then writes its tag and CPU time in nanoseconds to `w`.
/// Exits with the step that failed.
fn spinner(tag: u8, nice: i32, until: Instant, w: libbreenix::types::Fd) -> ! {
    let mask = 1u64;
    if sc(SCHED_SETAFFINITY, &[0, 8, &mask as *const u64 as u64]) != 0 {
        process::exit(1)
    }
    if Attr::new(VER0, SCHED_OTHER, 0, nice, 0).set(0, 0) != 0 {
        process::exit(2)
    }
    while Instant::now() < until {
        core::hint::spin_loop();
    }
    let mut ts = libbreenix::types::Timespec { tv_sec: 0, tv_nsec: 0 };
    if libbreenix::time::clock_gettime(CLOCK_PROCESS_CPUTIME_ID, &mut ts).is_err() {
        process::exit(3)
    }
    let ns = ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64;
    let mut msg = [tag; 9];
    msg[1..].copy_from_slice(&ns.to_ne_bytes());
    process::exit(if matches!(libbreenix::io::write(w, &msg), Ok(9)) { 0 } else { 4 })
}

/// A nice value set through sched_setattr changes how a shared CPU is
/// divided: two CPU-bound SCHED_OTHER processes pinned to CPU 0, one at nice
/// 0 and one at nice 19, and the niced one gets under a quarter of their CPU
/// time together (the scheduler gives 1 tick to 10; equal turns give half).
pub(super) fn sched_nice() -> CaseResult {
    as_account(None, || {
        let (r, w) = libbreenix::io::pipe().map_err(|e| format!("pipe: {e:?}"))?;
        let until = Instant::now() + SHARE_WINDOW;
        let mut children = [0i32; 2];
        for (slot, (tag, nice)) in [(b'a', 0), (b'b', 19)].into_iter().enumerate() {
            children[slot] = match process::fork().map_err(|e| format!("fork: {e}"))? {
                ForkResult::Child => spinner(tag, nice, until, w),
                ForkResult::Parent(child) => child.raw() as i32,
            };
        }
        let _ = libbreenix::io::close(w);
        let mut got = [0u8; 18];
        let mut have = 0;
        while have < got.len() {
            match libbreenix::io::read(r, &mut got[have..]) {
                Ok(0) | Err(_) => break,
                Ok(n) => have += n,
            }
        }
        let _ = libbreenix::io::close(r);
        for child in children {
            let status = wait(child)?;
            want(status == 0, format!("a spinner failed at step {} (status {status:#x})", (status >> 8) & 0xff))?;
        }
        want(have == got.len(), format!("the spinners reported {have} of 18 bytes"))?;
        let mut ns = [0u64; 2];
        for record in got.chunks(9) {
            let at = usize::from(record[0] == b'b');
            ns[at] = u64::from_ne_bytes(record[1..].try_into().expect("eight bytes"));
        }
        let (plain, niced) = (ns[0], ns[1]);
        want(niced > 0, format!("the nice 19 spinner got no CPU time ({plain} ns at nice 0)"))?;
        want(
            plain >= 3 * niced,
            format!("CPU 0 split {plain} ns at nice 0 against {niced} ns at nice 19: nice 19 got more than a quarter"),
        )
    })
}

/// PR_SCHED_CORE is a stub: each command is refused with EINVAL, prctl(2)'s
/// error for an option this system does not support.
pub(super) fn sched_core() -> CaseResult {
    as_account(None, || {
        let mut cookie = 0u64;
        refused("PR_SCHED_CORE_GET", sc(nr::PRCTL, &[PR_SCHED_CORE, PR_SCHED_CORE_GET, 0, 0, &mut cookie as *mut u64 as u64]), EINVAL)?;
        refused("PR_SCHED_CORE_CREATE", sc(nr::PRCTL, &[PR_SCHED_CORE, PR_SCHED_CORE_CREATE, 0, 0, 0]), EINVAL)
    })
}

fn get_tag() -> Result<u64, i64> {
    let mut tag = 0u64;
    let ret = sc(nr::PRCTL, &[PR_GET_LOGIN_TAG, &mut tag as *mut u64 as u64]);
    if ret < 0 { Err(ret) } else { Ok(tag) }
}
fn set_tag(tag: u64) -> i64 { sc(nr::PRCTL, &[PR_SET_LOGIN_TAG, tag]) }
fn kill_tag(tag: u64, sig: i32) -> i64 { sc(nr::PRCTL, &[PR_KILL_LOGIN_TAG, tag, sig as u64]) }

/// The LoginTag line of a /proc/<pid>/status text.
fn status_tag(status: &str) -> Option<u64> {
    status.lines().find_map(|l| l.strip_prefix("LoginTag:")).and_then(|v| v.trim().parse().ok())
}

const TAG: u64 = u64::from_be_bytes(*b"suitetag");
const CHAIN_TAG: u64 = u64::from_be_bytes(*b"suitechn");

/// The login-session tag: root sets it, each way a process starts keeps it,
/// setsid and a change of user do not drop it, and only root may set it or
/// signal by it.
pub(super) fn login_tag() -> CaseResult {
    as_account(None, || {
        ok("setting the tag", set_tag(TAG))?;
        want(get_tag() == Ok(TAG), "the tag read back differently")?;
        want(status_tag(&read_text("/proc/self/status")?) == Some(TAG), "/proc/self/status does not show the tag")?;
        want(kill_tag(TAG, 0) == 0, "signal 0 to the caller's own tag was refused")?;
        refused("signal 0 to an unused tag", kill_tag(CHAIN_TAG, 0), ESRCH)?;
        refused("signalling tag 0", kill_tag(0, 0), EINVAL)?;
        refused("signal 99 to a tag", kill_tag(TAG, 99), EINVAL)?;
        in_child("setsid and a change of user", || {
            if sc(nr::SETSID, &[]) < 0 { return 1; }
            if get_tag() != Ok(TAG) { return 2; }
            if super::become_account(A).is_err() { return 3; }
            if get_tag() != Ok(TAG) { return 4; }
            if set_tag(1) != -EPERM { return 5; }
            if kill_tag(TAG, 0) != -EPERM { return 6; }
            if get_tag() != Ok(TAG) { return 7; }
            0
        })?;
        let exec_status = cat_after_exec("/proc/self/status")?;
        want(status_tag(&exec_status) == Some(TAG), "a process that went through exec lost the tag")?;
        let prog = b"/bin/sleep\0";
        let argv = [b"sleep\0".as_ptr(), b"10\0".as_ptr(), core::ptr::null()];
        let spawned = process::spawnv(prog, argv.as_ptr()).map_err(|e| format!("spawn /bin/sleep: {e}"))?.raw() as i32;
        let shown = read_text(&format!("/proc/{spawned}/status"));
        sc(nr::KILL, &[spawned as u64, SIGKILL as u64]);
        wait(spawned)?;
        want(status_tag(&shown?) == Some(TAG), "a spawned process does not hold the tag")?;
        ok("clearing the tag", set_tag(0))?;
        want(get_tag() == Ok(0), "the tag did not clear")
    })
}

/// One PR_KILL_LOGIN_TAG ends a fork chain racing to outrun it: each
/// generation forks its successor and exits, and the walk still reaches the
/// last of them (docs/users/login.md).
pub(super) fn login_tag_chain() -> CaseResult {
    as_account(None, || {
        process::set_child_subreaper(true).map_err(|e| format!("subreaper: {e}"))?;
        want(get_tag() != Ok(CHAIN_TAG), "the case process already holds the chain tag")?;
        let leader = match process::fork().map_err(|e| format!("fork: {e}"))? {
            ForkResult::Child => {
                if set_tag(CHAIN_TAG) < 0 { process::exit(2) }
                for _ in 0..1_000_000u32 {
                    match process::fork() {
                        Ok(ForkResult::Child) => continue,
                        Ok(ForkResult::Parent(_)) => process::exit(0),
                        Err(_) => {}
                    }
                }
                process::exit(3)
            }
            ForkResult::Parent(child) => child.raw() as i32,
        };
        std::thread::sleep(Duration::from_millis(50));
        let sent = kill_tag(CHAIN_TAG, SIGKILL);
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut reaped = 0u32;
        let mut killed = 0u32;
        let mut failed = None;
        let mut leftover = 0;
        loop {
            let mut status = 0i32;
            let r = sc(nr::WAIT4, &[u64::MAX, &mut status as *mut i32 as u64, WNOHANG, 0]);
            if r == -ECHILD { break; }
            if r > 0 {
                reaped += 1;
                if status & 0x7f == SIGKILL {
                    killed += 1;
                } else if status != 0 {
                    failed = Some(status);
                }
            }
            if Instant::now() > deadline {
                // Clean up for the cases after this one, for at most 5 s more.
                leftover = 1;
                let cleanup = Instant::now() + Duration::from_secs(5);
                while sc(nr::WAIT4, &[u64::MAX, 0, WNOHANG, 0]) != -ECHILD && Instant::now() < cleanup {
                    kill_tag(CHAIN_TAG, SIGKILL);
                    std::thread::sleep(Duration::from_millis(10));
                }
                break;
            }
            if r <= 0 {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        want(sent == 0, format!("PR_KILL_LOGIN_TAG returned {sent}"))?;
        want(leftover == 0, format!("one SIGKILL by tag left the chain running after 5 s (leader {leader}, {reaped} reaped)"))?;
        // A generation that forked its successor exits 0; the one the kill
        // reached ends by SIGKILL; any other end is the chain failing.
        if let Some(status) = failed {
            return Err(format!("a chain process ended with status {status:#x}, neither exit 0 nor SIGKILL"));
        }
        want(killed >= 1, format!("none of the {reaped} reaped chain processes ended by SIGKILL"))?;
        // Each generation that exited came back to this subreaper: the
        // chain had to be forking, not only its leader alive, for the kill
        // to have had a race to win.
        want(reaped >= 3, format!("only {reaped} of the chain's processes were reaped; it never ran past its leader"))?;
        refused("signal 0 to the ended chain's tag", kill_tag(CHAIN_TAG, 0), ESRCH)
    })
}
