//! Copy exec inputs and resolve interpreters before publishing a new image.

use super::errno::{E2BIG, EACCES, EFAULT, EISDIR, ELOOP, ENOEXEC, ENOMEM};
use crate::exec_elf::{Image, ProcessImage};
use alloc::{boxed::Box, string::String, vec::Vec};
use core::ops::Range;

// Reserve runtime stack below the arguments within the default soft limit.
pub(crate) const DEFAULT_STACK_LIMIT: u64 = crate::memory::layout::DEFAULT_USER_STACK_LIMIT;
pub(crate) const ARG_MAX: usize = DEFAULT_STACK_LIMIT as usize / 4;

pub(crate) fn manager_errno(error: &str) -> u64 {
    match error {
        "exec credentials changed while its image was prepared" => super::errno::EAGAIN as u64,
        "exec arguments too large" => E2BIG as u64,
        _ => ENOMEM as u64,
    }
}

/// No waker is registered on this queue: an exec waiting for the other threads
/// of its process to end sleeps on it one interval at a time and checks again.
static OTHER_THREADS_WAIT: crate::task::waitqueue::WaitQueue = crate::task::waitqueue::WaitQueue::new();

/// Entries of OTHER_THREADS_WAIT's list held by exec rooms
/// (`OtherThreadsWaitRoom`). Raised only under PROCESS_MANAGER, so two
/// reservations do not count on the same spare entry.
static OTHER_THREADS_WAIT_HELD: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

/// One entry of OTHER_THREADS_WAIT's list, held by an exec from before its
/// kill until its commit, so the wait past the kill registers without
/// allocating (E1-13, #3371 second review Major 2). The list only holds
/// threads waiting in `wait_for_other_threads`, each of which holds one.
pub(crate) struct OtherThreadsWaitRoom(());

impl Drop for OtherThreadsWaitRoom {
    fn drop(&mut self) {
        OTHER_THREADS_WAIT_HELD.fetch_sub(1, core::sync::atomic::Ordering::AcqRel);
    }
}

/// Hold an entry of OTHER_THREADS_WAIT's list, under PROCESS_MANAGER
/// (`ProcessManager::hold_exec_room`). The list's capacity covers the
/// held entries: each reservation grows it to its length plus the entries
/// held, its own included, and a registration fills an entry its thread
/// holds. Refused when the list cannot grow.
pub(crate) fn reserve_other_threads_wait() -> Result<OtherThreadsWaitRoom, ()> {
    use core::sync::atomic::Ordering;
    let held = OTHER_THREADS_WAIT_HELD.load(Ordering::Acquire).saturating_add(1);
    if !OTHER_THREADS_WAIT.try_reserve_waiters(held) {
        return Err(());
    }
    OTHER_THREADS_WAIT_HELD.fetch_add(1, Ordering::AcqRel);
    Ok(OtherThreadsWaitRoom(()))
}

/// POSIX exec by a thread of a multithreaded process (S2), before the new
/// image is committed: end the process's other threads. This is exec's
/// point of no return (`exec_point::run`). Under the PROCESS_MANAGER hold
/// that marks the other threads, exec's room is checked again first
/// (`ProcessManager::recheck_exec_room`): the credentials its image was
/// prepared with, and the descriptor room against the table now. A change
/// or a refusal there returns its errno (EAGAIN, ENOMEM) with no thread
/// ended. When another thread's exec or an exit of the process marked this
/// thread first, it kills no thread and returns EINTR; the pending SIGKILL
/// ends the thread at its return from the system call. A refused peer list
/// or reservation kills no thread and returns ENOMEM.
pub(crate) fn kill_other_threads(
    pid: crate::process::ProcessId,
    room: &mut crate::process::manager::ExecRoom,
) -> Result<(), u64> {
    // The existing kill path defers peers inside a system call and protects
    // their roots until their last dispatch ends.
    crate::signal::delivery::terminate_peers_for_exec(pid, |manager| manager.recheck_exec_room(pid, room))
}

/// After `kill_other_threads`: wait until the other threads are gone
/// (`ProcessManager::exec_waits_for_group`), and make the calling row the
/// process's (`ProcessManager::exec_take_over_group`). Returns the process
/// ID the caller's row now has: its thread group's ID, which is `pid` when
/// the caller already led its process or shares no thread group. Rows that
/// share the address space without sharing the thread group (CLONE_VM only,
/// vfork) are left running; the commit gives the caller a new address space
/// and leaves them the old one.
///
/// The wait sleeps a millisecond at a time, so lower-priority threads run to
/// their end, and drives the deferred reclaim that retires the leader's row.
/// It is past exec's point of no return, so only a fatal signal ends it
/// early: its entry on the queue is held by exec's room
/// (`reserve_other_threads_wait`), and a caught signal stays pending for the
/// new image (`wait_prepared_killable`). A fatal signal returns EINTR, and
/// ends the process at the return from the system call.
pub(crate) fn wait_for_other_threads(pid: crate::process::ProcessId) -> Result<crate::process::ProcessId, u64> {
    const INTERVAL_NS: u64 = 1_000_000;
    loop {
        let ended = crate::process::with_process_manager(|manager| {
            (!manager.exec_waits_for_group(pid)).then(|| {
                // Before the row takes the process's number: its lock words
                // hold the thread's.
                let left = manager.get_process_mut(pid).and_then(super::thread_end::Left::take);
                (manager.exec_take_over_group(pid), left)
            })
        })
        .ok_or(super::errno::ESRCH as u64)?;
        // Past the point of no return, the thread leaves its old memory.
        let ended = ended.map(|(taken, left)| {
            if let Some(left) = left {
                left.settle();
            }
            taken
        });
        match ended {
            Some(None) => return Ok(pid),
            Some(Some((process, leader_row, traces))) => {
                drop(leader_row);
                traces.into_iter().flatten().for_each(crate::process::manager::TraceEnded::settle);
                super::pidfd::ended_or_reaped();
                if let Some(thread) = crate::task::scheduler::current_thread_id() {
                    crate::task::scheduler::adopt_exec_owner(thread, process.as_u64());
                }
                // Adoption precedes clearing the PM-owned interlock. A kill
                // in the publication gap must leave SIGKILL pending instead
                // of claiming an empty scheduler owner set.
                crate::process::with_process_manager(|manager| {
                    if let Some(row) = manager.get_process_mut(process) {
                        row.exec_owner_pending = false;
                    }
                });
                return Ok(process);
            }
            None => {}
        }
        crate::task::process_task::reclaim_deferred_process_resources();
        let (sec, nsec) = crate::time::get_monotonic_time_ns();
        let at = sec.saturating_mul(1_000_000_000).saturating_add(nsec).saturating_add(INTERVAL_NS);
        let outcome = OTHER_THREADS_WAIT.begin_wait_if(
            crate::task::thread::ThreadState::BlockedOnIO,
            Some(at),
            || true,
        );
        // Only a fatal signal ends the wait; any other end checks again.
        if super::blocking_io::wait_prepared_killable(&OTHER_THREADS_WAIT, outcome).is_err()
            && super::fatal_signal_pending()
        {
            return Err(super::errno::EINTR as u64);
        }
    }
}

/// After a committed exec, outside PROCESS_MANAGER: close the FD_CLOEXEC
/// descriptors the commit's close room had no room for (`close_cloexec`).
/// A thread of the process may have marked a descriptor FD_CLOEXEC with an
/// `fcntl` it entered before the kill, after the room was checked; a
/// descriptor it would add then is refused
/// (`ipc::fd::refuse_marked_installer`). Each is
/// taken out under one PROCESS_MANAGER hold, with its record locks dropped
/// as `close_cloexec`'s are, and closed after it, with no allocation; the
/// new image has not run, and no other thread or row holds the table: the
/// commit made it private (`FdTable::unshare_into`).
pub(crate) fn close_remaining_cloexec() {
    let Some(thread) = crate::task::scheduler::current_thread_id() else {
        return;
    };
    loop {
        let next = crate::process::with_process_manager(|manager| {
            let (_, process) = manager.find_process_by_thread_mut(thread)?;
            let owner = crate::ipc::object::close_owner(process.id, process.thread_group_id);
            let entry = process.fd_table.take_one_cloexec(owner)?;
            crate::fs::locks::release_closed(process.lock_owner.id(), &entry.1.kind);
            Some(entry)
        })
        .flatten();
        let Some(entry) = next else {
            return;
        };
        crate::task::process_task::close_extracted_fds(core::iter::once(entry));
    }
}

/// execve(2)'s failure after the point of no return: exec's room was refused
/// after the other threads of `pid`'s process were ended, so the process
/// ends with SIGKILL (`exec_point::run`, DEV-98(2)). SIGKILL is left pending
/// on the calling row, whose thread acts on it at its return from the
/// system call, as a peer exec marks the thread it runs on. The row's exit
/// queues its roots in the room the row has held since its creation; exec's
/// room goes to the row only if the row lacks one (E1-13c). The thread is
/// then marked kill-pending, as a deferred kill marks its victim's
/// (`kill_process_now`): x86-64's return acts on SIGKILL without
/// PROCESS_MANAGER only for a marked thread
/// (`exit_if_killed_on_syscall_return`), and its lock-free delivery of a
/// caught signal refuses one (`deliver_current_lockless`).
pub(crate) fn end_exec_past_point_of_no_return(
    pid: crate::process::ProcessId,
    reclaim_room: Option<crate::task::process_task::ReclaimRoom>,
) {
    crate::process::with_process_manager(|manager| {
        if let Some(row) = manager.get_process_mut(pid) {
            row.signals.set_pending(crate::signal::constants::SIGKILL);
            // The exit queues the running image's roots into the row's room.
            if row.exit_reclaim_room.is_none() {
                row.exit_reclaim_room = reclaim_room;
            }
        }
    });
    crate::task::scheduler::with_current(|sched| {
        if let Some(thread) = sched.current_thread_mut() {
            thread.mark_kill_pending();
        }
    });
}

/// The program an exec was given.
pub(crate) struct Request {
    /// The pathname that was given or, for one below or in a descriptor, the
    /// name that /dev/fd gives it: what a script's interpreter opens.
    path: Vec<u8>,
    /// What execveat(2) found.
    found: Option<crate::fs::vfs::exec::Program>,
    /// The descriptor that `path` goes through is closed by the exec, so that
    /// no interpreter can open it (execveat(2), "BUGS").
    closes: bool,
    /// The program is a descriptor's own file, whose name the process gets.
    by_descriptor: bool,
}

impl Request {
    /// execve(2).
    pub(crate) fn named(pathname: u64) -> Result<Self, u64> {
        if pathname == 0 {
            return Err(EFAULT as u64);
        }
        let path = super::userptr::copy_path_bytes_from_user(pathname)?;
        Ok(Self { path, found: None, closes: false, by_descriptor: false })
    }

    /// execveat(2): `pathname` from the directory that `dirfd` holds, or with
    /// AT_EMPTY_PATH what `dirfd` holds itself.
    pub(crate) fn at(dirfd: i32, pathname: u64, flags: u32) -> Result<Self, u64> {
        use super::{at_path::AT_FDCWD, errno::{EINVAL, ENOENT}, metadata::AT_EMPTY_PATH};
        use crate::fs::{namei, vfs::exec::Program};
        const AT_SYMLINK_NOFOLLOW: u32 = 0x100;
        if flags & !(AT_SYMLINK_NOFOLLOW | AT_EMPTY_PATH) != 0 {
            return Err(EINVAL as u64);
        }
        let mut request = Self::named(pathname)?;
        let follow = flags & AT_SYMLINK_NOFOLLOW == 0;
        let below = dirfd != AT_FDCWD && !request.path.starts_with(b"/");
        if !below && follow {
            return Ok(request);
        }
        let cred = crate::fs::permissions::Credentials::current(false)?;
        let empty = request.path.is_empty();
        if empty && (!below || flags & AT_EMPTY_PATH == 0) {
            return Err(ENOENT as u64);
        }
        // What `dirfd` stands for, and whether it closes, by one look.
        let mut closes = false;
        let mut held = || {
            let held = super::metadata::descriptor_entry(dirfd)?;
            closes = held.flags & crate::ipc::fd::flags::FD_CLOEXEC != 0;
            Ok::<_, u64>(held)
        };
        let found = if empty {
            namei::resolve_descriptor(held()?, &cred)?
        } else {
            let start = super::at_path::directory_start(dirfd, !below, |_| super::metadata::directory_of(held()?))?;
            namei::resolve_from(&request.path, follow, start, &cred)?
        };
        if matches!(found.target, namei::Target::Inode { file_type: crate::fs::vfs::NodeKind::Symlink, .. }) {
            return Err(ELOOP as u64);
        }
        if below {
            let mut path = crate::fs::procfs::rendered(format_args!("/dev/fd/{dirfd}"))?;
            path.try_reserve_exact(1 + request.path.len()).map_err(|_| ENOMEM as u64)?;
            if !empty {
                super::staging::append_bytes(&mut path, b"/");
                super::staging::append_bytes(&mut path, &request.path);
            }
            request.path = path;
            request.closes = closes;
        }
        request.found = Some(Program::at(found).map_err(u64::from)?);
        request.by_descriptor = empty;
        Ok(request)
    }

    pub(crate) fn take_path(&mut self) -> Vec<u8> {
        core::mem::take(&mut self.path)
    }

    /// For `read_image`: the program that execveat(2) found, and otherwise what
    /// `by_name` loads from `path`, a script's interpreter included.
    pub(crate) fn load(
        &mut self,
        path: &[u8],
        by_name: impl FnOnce(&[u8]) -> Result<(Image, Identity, Program), i32>,
    ) -> Result<(Image, Identity, Program), i32> {
        let Some(program) = self.found.take() else {
            return by_name(path);
        };
        let cred = crate::fs::permissions::Credentials::current(false).map_err(|errno| errno as i32)?;
        let loaded =
            crate::fs::vfs::exec::load_program(program, &cred, caller_killed, crate::exec_elf::Purpose::Exec)
                .map_err(|errno| errno.0)?;
        if self.closes && matches!(loaded.0, Image::Script(_)) {
            return Err(super::errno::ENOENT);
        }
        Ok(loaded)
    }

    /// The name of the process: `path`, the program's pathname as it was given,
    /// or the name of the file that a descriptor holds.
    pub(crate) fn process_name(&self, path: &[u8], exe: Option<&Program>) -> Result<String, u64> {
        match exe {
            Some(exe) if self.by_descriptor => display_path(&exe.path()?),
            _ => display_path(path),
        }
    }
}

type Identity = crate::process::credentials::ExecIdentity;
type Program = alloc::sync::Arc<crate::fs::vfs::exec::Executable>;

// Strings share one allocation; ranges are offsets within that owned buffer.
pub(crate) struct Arguments {
    /// The most that strings and pointers together may take.
    limit: usize,
    bytes: Vec<u8>,
    argv: Vec<Range<usize>>,
    envp: Vec<Range<usize>>,
}

/// The arguments and environment that a caller with this soft limit of the stack can pass: a
/// quarter of it, and 32 pages however low it is (execve(2)). `ARG_MAX` is this kernel's bound.
fn arguments_limit(stack: u64) -> usize {
    (stack / 4).clamp(32 * 4096, ARG_MAX as u64) as usize
}

impl Arguments {
    fn empty(limit: usize) -> Self {
        Self {
            limit,
            bytes: Vec::new(),
            argv: Vec::new(),
            envp: Vec::new(),
        }
    }

    pub fn copy_from_user(path: impl AsRef<[u8]>, argv: u64, envp: u64) -> Result<Self, u64> {
        let limit = arguments_limit(crate::process::limits::callers(crate::process::limits::STACK));
        let mut args = Self::empty(limit);
        let mut budget = limit;
        args.argv = copy_vector(argv, &mut budget, &mut args.bytes)?;
        args.envp = copy_vector(envp, &mut budget, &mut args.bytes)?;
        // libbreenix's no-argv convenience call uses the pathname as argv[0].
        if argv == 0 {
            args.argv.try_reserve(1).map_err(|_| ENOMEM as u64)?;
            let range = args.append_arg(path.as_ref())?;
            super::staging::push_reserved(&mut args.argv, range);
        }
        args.check_size()?;
        Ok(args)
    }

    /// The lists of spawn(path, argv, envp), under exec's limit. A NULL or
    /// empty argument list gives the child its pathname as argv[0]; a NULL
    /// environment is an empty one, as exec's is.
    pub fn for_spawn(path: impl AsRef<[u8]>, argv: u64, envp: u64) -> Result<Self, u64> {
        let path = path.as_ref();
        let args = Self::copy_from_user(path, argv, envp)?;
        if args.argv.is_empty() {
            return Self::copy_from_user(path, 0, envp);
        }
        Ok(args)
    }

    fn append_arg(&mut self, value: &[u8]) -> Result<Range<usize>, u64> {
        let start = self.bytes.len();
        self.bytes
            .try_reserve(value.len() + 1)
            .map_err(|_| ENOMEM as u64)?;
        super::staging::append_bytes(&mut self.bytes, value);
        super::staging::push_reserved(&mut self.bytes, 0);
        Ok(start..self.bytes.len())
    }

    pub fn check_size(&self) -> Result<(), u64> {
        let size = (self.argv.len() + self.envp.len())
            .checked_mul(8)
            .and_then(|n| n.checked_add(self.bytes.len()))
            .ok_or(E2BIG as u64)?;
        if size > self.limit {
            Err(E2BIG as u64)
        } else {
            Ok(())
        }
    }

    pub fn slices(&self) -> Result<(Vec<&[u8]>, Vec<&[u8]>), u64> {
        let mut argv = Vec::new();
        let mut envp = Vec::new();
        argv.try_reserve_exact(self.argv.len())
            .map_err(|_| ENOMEM as u64)?;
        envp.try_reserve_exact(self.envp.len())
            .map_err(|_| ENOMEM as u64)?;
        for range in &self.argv {
            super::staging::push_reserved(&mut argv, &self.bytes[range.clone()]);
        }
        for range in &self.envp {
            super::staging::push_reserved(&mut envp, &self.bytes[range.clone()]);
        }
        Ok((argv, envp))
    }

    fn interpreter(&mut self, interpreter: &[u8], optional: &[u8], path: &[u8]) -> Result<(), u64> {
        let mut expanded = Self::empty(self.limit);
        expanded
            .argv
            .try_reserve_exact(self.argv.len() + 3)
            .map_err(|_| ENOMEM as u64)?;
        expanded
            .envp
            .try_reserve_exact(self.envp.len())
            .map_err(|_| ENOMEM as u64)?;
        let range = expanded.append_arg(interpreter)?;
        super::staging::push_reserved(&mut expanded.argv, range);
        if !optional.is_empty() {
            let range = expanded.append_arg(optional)?;
            super::staging::push_reserved(&mut expanded.argv, range);
        }
        let range = expanded.append_arg(path)?;
        super::staging::push_reserved(&mut expanded.argv, range);
        for range in self.argv.iter().skip(1) {
            let range = expanded.append_arg(&self.bytes[range.start..range.end - 1])?;
            super::staging::push_reserved(&mut expanded.argv, range);
        }
        for range in &self.envp {
            let range = expanded.append_arg(&self.bytes[range.start..range.end - 1])?;
            super::staging::push_reserved(&mut expanded.envp, range);
        }
        expanded.check_size()?;
        *self = expanded;
        Ok(())
    }
}

fn copy_vector(
    mut vector: u64,
    budget: &mut usize,
    bytes: &mut Vec<u8>,
) -> Result<Vec<Range<usize>>, u64> {
    let mut strings = Vec::new();
    if vector == 0 {
        return Ok(strings);
    }
    loop {
        let pointer = super::userptr::copy_from_user(vector as *const u64)?;
        if pointer == 0 {
            return Ok(strings);
        }
        *budget = budget.checked_sub(8).ok_or(E2BIG as u64)?;
        let start = bytes.len();
        let mut address = pointer;
        loop {
            if *budget == 0 {
                return Err(E2BIG as u64);
            }
            // Never read past a page containing a possible terminator.
            let mut chunk = [0u8; 256];
            let count = chunk
                .len()
                .min(4096 - (address as usize & 4095))
                .min(*budget);
            super::userptr::read_user_bytes(chunk.as_mut_ptr(), address, count)?;
            let length = chunk[..count]
                .iter()
                .position(|&byte| byte == 0)
                .map_or(count, |end| end + 1);
            bytes.try_reserve(length).map_err(|_| ENOMEM as u64)?;
            super::staging::append_bytes(bytes, &chunk[..length]);
            *budget -= length;
            if bytes.last() == Some(&0) {
                break;
            }
            address = address.checked_add(length as u64).ok_or(EFAULT as u64)?;
        }
        strings.try_reserve(1).map_err(|_| ENOMEM as u64)?;
        super::staging::push_reserved(&mut strings, start..bytes.len());
        vector = vector.checked_add(8).ok_or(EFAULT as u64)?;
    }
}

pub(crate) fn copy_string(value: &str) -> Result<String, u64> {
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(value.len()).map_err(|_| ENOMEM as u64)?;
    super::staging::append_bytes(&mut bytes, value.as_bytes());
    // SAFETY: bytes is a copy of an existing str.
    Ok(unsafe { String::from_utf8_unchecked(bytes) })
}

pub(crate) fn try_box<T>(value: T) -> Result<Box<T>, &'static str> {
    Box::try_new(value).map_err(|_| "exec allocation failed")
}

/// Whether a SIGKILL is pending for the calling thread's process. An exec or
/// spawn reading a program image for it can stop: the process dies at this
/// syscall's return whatever the call does (`KillCustody::enter_syscall_as`).
/// It does not wait for the process manager, so it may be asked with a filesystem
/// lock held; while the manager is busy the answer is no.
pub(crate) fn caller_killed() -> bool {
    let Some(thread_id) = crate::task::scheduler::current_thread_id() else {
        return false;
    };
    let Some(guard) = crate::process::try_manager() else {
        return false;
    };
    guard
        .as_ref()
        .and_then(|manager| manager.find_process_by_thread(thread_id))
        .is_some_and(|(_, process)| {
            process.signals.pending() & crate::signal::constants::sig_mask(crate::signal::constants::SIGKILL)
                != 0
        })
}

/// A pathname as display text, such as a process name: invalid UTF-8 becomes
/// U+FFFD. The resolver and interpreter arguments keep the raw bytes.
pub(crate) fn display_path(mut path: &[u8]) -> Result<String, u64> {
    let mut text = Vec::new();
    text.try_reserve_exact(path.len().checked_mul(3).ok_or(ENOMEM as u64)?)
        .map_err(|_| ENOMEM as u64)?;
    while !path.is_empty() {
        match core::str::from_utf8(path) {
            Ok(valid) => {
                super::staging::append_bytes(&mut text, valid.as_bytes());
                break;
            }
            Err(error) => {
                let valid = error.valid_up_to();
                super::staging::append_bytes(&mut text, &path[..valid]);
                super::staging::append_bytes(&mut text, "\u{fffd}".as_bytes());
                path = &path[valid + error.error_len().unwrap_or(path.len() - valid)..];
            }
        }
    }
    // SAFETY: the buffer contains valid spans and UTF-8 replacement characters.
    Ok(unsafe { String::from_utf8_unchecked(text) })
}

/// Resolve scripts using byte pathnames and preserve every argument byte. A
/// relative pathname is one from the working directory, also when it has no
/// slash (execve(2)): the search in PATH is the caller's (execvp(3)).
/// `read` maps an ELF as it reads it, so the program comes back ready for
/// `prepare_exec_image`.
/// claim-lint:ok: tests/exec_image_host.py non_utf8_image_and_script_arguments_are_preserved
pub(crate) fn read_image<I>(
    path: impl AsRef<[u8]>,
    args: &mut Arguments,
    mut read: impl FnMut(&[u8]) -> Result<(Image, I), i32>,
) -> Result<(ProcessImage<'static>, I), u64> {
    let input = path.as_ref();
    let mut path = Vec::new();
    path.try_reserve_exact(input.len()).map_err(|_| ENOMEM as u64)?;
    super::staging::append_bytes(&mut path, input);
    for depth in 0..=5 {
        let (image, identity) = read(&path).map_err(|errno| if errno == EISDIR { EACCES as u64 } else { errno as u64 })?;
        let script = match image {
            Image::Elf(elf) => return Ok((ProcessImage::Mapped(elf), identity)),
            Image::Bytes(data) if !data.starts_with(b"#!") => {
                validate_elf(&data)?;
                return Ok((ProcessImage::Owned(data), identity));
            }
            Image::Bytes(data) => {
                let end = data.iter().position(|&b| b == b'\n').unwrap_or(data.len());
                let mut line = Vec::new();
                line.try_reserve_exact(end - 2).map_err(|_| ENOMEM as u64)?;
                super::staging::append_bytes(&mut line, &data[2..end]);
                line
            }
            Image::Script(line) => line,
        };
        if depth == 5 { return Err(ELOOP as u64); }
        let mut line = script.as_slice();
        while line.first().is_some_and(|b| matches!(b, b' ' | b'\t')) { line = &line[1..]; }
        while line.last().is_some_and(|b| matches!(b, b' ' | b'\t')) { line = &line[..line.len()-1]; }
        let split = line.iter().position(|b| matches!(b, b' ' | b'\t')).unwrap_or(line.len());
        let interpreter = &line[..split];
        if interpreter.is_empty() { return Err(ENOEXEC as u64); }
        let mut optional = &line[split..];
        while optional.first().is_some_and(|b| matches!(b, b' ' | b'\t')) { optional = &optional[1..]; }
        args.interpreter(interpreter, optional, &path)?;
        path.clear();
        path.try_reserve(interpreter.len()).map_err(|_| ENOMEM as u64)?;
        super::staging::append_bytes(&mut path, interpreter);
    }
    Err(ELOOP as u64)
}

/// Check the complete ELF file structure before allocating or modifying an
/// address space. Mapping/allocation failures then remain ENOMEM rather than
/// being confused with an invalid executable's ENOEXEC.
fn validate_elf(data: &[u8]) -> Result<(), u64> {
    let bad = ENOEXEC as u64;
    if data.len() < 64 || &data[..4] != b"\x7fELF" || data[4..7] != [2, 1, 1] {
        return Err(bad);
    }
    let u16_at = |at| u16::from_le_bytes(data[at..at + 2].try_into().unwrap());
    let u64_at = |at| u64::from_le_bytes(data[at..at + 8].try_into().unwrap());
    #[cfg(target_arch = "x86_64")]
    let machine = 62;
    #[cfg(target_arch = "aarch64")]
    let machine = 183;
    if u16_at(16) != 2 || u16_at(18) != machine || u16_at(52) != 64 || u16_at(54) != 56 {
        return Err(bad);
    }
    let count = u16_at(56) as usize;
    let offset = u64_at(32) as usize;
    let end = offset
        .checked_add(count.checked_mul(56).ok_or(bad)?)
        .ok_or(bad)?;
    if count == 0 || end > data.len() {
        return Err(bad);
    }
    let mut executable_entry = false;
    for at in (offset..end).step_by(56) {
        let kind = u32::from_le_bytes(data[at..at + 4].try_into().unwrap());
        // Dynamic-linker images are not supported by either loader.
        if kind == 3 {
            return Err(bad);
        }
        if kind != 1 {
            continue;
        }
        let file_offset = u64_at(at + 8);
        let address = u64_at(at + 16);
        let file_size = u64_at(at + 32);
        let memory_size = u64_at(at + 40);
        let file_end = file_offset.checked_add(file_size).ok_or(bad)?;
        // Exclusive: a segment may fill the last user page.
        let memory_end = address.checked_add(memory_size).ok_or(bad)?;
        if file_size > memory_size
            || file_end > data.len() as u64
            || memory_end > crate::memory::layout::USER_STACK_REGION_END
        {
            return Err(bad);
        }
        if data[at + 4] & 1 != 0 && (address..memory_end).contains(&u64_at(24)) {
            executable_entry = true;
        }
    }
    if executable_entry {
        Ok(())
    } else {
        Err(bad)
    }
}

/// Map enough initial stack for the full strings, pointers, static-image auxv,
/// the pathname of the exec, alignment, and 64 KiB of runtime stack below them.
pub(crate) fn stack_size(path: &[u8], argv: &[&[u8]], envp: &[&[u8]]) -> Result<usize, &'static str> {
    let mut size = (argv.len() + envp.len())
        .checked_mul(8)
        .ok_or("exec arguments too large")?;
    for string in argv.iter().chain(envp) {
        let length = string.len() + usize::from(string.last() != Some(&0));
        size = size.checked_add(length).ok_or("exec arguments too large")?;
    }
    if size > ARG_MAX {
        return Err("exec arguments too large");
    }
    // argc, two NULL pointers, auxv, AT_RANDOM bytes, alignment, and AT_EXECFN's string.
    let metadata = path.len() + 1 + 3 * 8 + crate::exec_elf::ExecPlan::STATIC_AUXV_SIZE + 16 + 23;
    Ok((size + metadata + 64 * 1024 + 4095) & !4095)
}
