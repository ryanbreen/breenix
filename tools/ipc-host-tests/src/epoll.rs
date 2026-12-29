//! The production epoll calls over production descriptors, pipes, and
//! readiness, with one thread that a hook interrupts where another would run.
use crate::fs::attrs::{Kgid, Kuid};
use crate::allocation::with_budget;
use crate::fd::{FdKind, FdTable, FileDescriptor, ProcfsFile};
use crate::ipc::poll::{self, events::POLLIN};
use crate::object::IpcFile;
use crate::process::{limits::Limits, with_process_manager, Dirs, Ids, Manager, Namespaces, Process, MANAGER};
use crate::syscall::{epoll::*, multiplex, userptr::UNMAPPED, SyscallResult};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

const ADD: i32 = 1;
const DEL: i32 = 2;
const MOD: i32 = 3;
const EPOLLIN: u32 = 1;
const EXCLUSIVE: u32 = 1 << 28;
const ONE_SHOT: u32 = 1 << 30;
const EDGE: u32 = 1 << 31;
const EINVAL: u64 = 22;
const ELOOP: u64 = 40;

/// Run `test` as a process with no descriptors.
fn in_process(test: impl FnOnce()) {
    MANAGER.set(Some(Manager(Process {
        cred: Ids::root(),
        pid_ns: Default::default(),
        cwd: Dirs { umask: 0 },
        limits: Limits,
        fd_table: FdTable::empty(),
        namespaces: Namespaces,
    })));
    test();
    MANAGER.set(None);
}

fn install(entry: FileDescriptor) -> i32 {
    with_process_manager(|m| m.0.fd_table.alloc_with_entry(entry)).unwrap().unwrap()
}

fn close(fd: i32) {
    drop(with_process_manager(|m| m.0.fd_table.close(fd)).unwrap().unwrap());
}

fn entry(fd: i32) -> FileDescriptor {
    with_process_manager(|m| m.0.fd_table.get(fd).unwrap().try_snapshot()).unwrap().unwrap()
}

type Pipe = Arc<spin::Mutex<crate::pipe::PipeBuffer>>;

/// A pipe's read end as a descriptor, and the pipe to write to.
fn pipe() -> (i32, Pipe) {
    let (reader, writer) = crate::pipe::create_pipe(crate::pipe::PipeUser::KERNEL).unwrap();
    (install(FileDescriptor::new(FdKind::PipeRead(reader))), writer)
}

fn epoll() -> i32 {
    match sys_epoll_create1(0) {
        SyscallResult::Ok(fd) => fd as i32,
        refused => panic!("{refused:?}"),
    }
}

/// epoll_ctl with `fd` as the interest's data.
fn ctl(epfd: i32, op: i32, fd: i32, events: u32) -> SyscallResult {
    let event = EpollEvent { events, data: fd as u64 };
    sys_epoll_ctl(epfd, op, fd, &event as *const EpollEvent as u64)
}

fn add(epfd: i32, fd: i32, events: u32) {
    assert_eq!(ctl(epfd, ADD, fd, events), SyscallResult::Ok(0));
}

/// The data of up to `max` events, waiting `timeout` milliseconds.
fn wait(epfd: i32, max: usize, timeout: i32) -> Vec<u64> {
    let mut out = [EpollEvent { events: 0, data: 0 }; 8];
    match sys_epoll_pwait(epfd, out.as_mut_ptr() as u64, max as i32, timeout, 0, 0) {
        SyscallResult::Ok(n) => out[..n as usize].iter().map(|event| event.data).collect(),
        refused => panic!("{refused:?}"),
    }
}

/// A file with something to read whose change count the test sets.
#[derive(Debug)]
struct Counted(AtomicU64);
impl IpcFile for Counted {
    fn as_any(&self) -> &dyn core::any::Any {
        self
    }
    fn fill_stat(&self, _: &mut crate::syscall::fs::Stat) {}
    fn poll_events(&self) -> i16 {
        POLLIN
    }
    fn changes(&self) -> Option<(u64, u64)> {
        Some((self.0.load(Ordering::Relaxed), 0))
    }
}

/// A file that keeps no count of its changes, and has something to read or not.
#[derive(Debug)]
struct Uncounted(AtomicBool);
impl IpcFile for Uncounted {
    fn as_any(&self) -> &dyn core::any::Any {
        self
    }
    fn fill_stat(&self, _: &mut crate::syscall::fs::Stat) {}
    fn poll_events(&self) -> i16 {
        if self.0.load(Ordering::Relaxed) { POLLIN } else { 0 }
    }
}

/// An open procfs file that holds "text".
fn procfs_file() -> Arc<ProcfsFile> {
    crate::fs::procfs::TEXTS.set(0);
    Arc::new(ProcfsFile::open(crate::fs::procfs::ProcEntryType::Text, 1, 0o444, (Kuid::stored(0), Kgid::stored(0)), true, crate::process::pid_ns::PidNs::FIRST).unwrap())
}

/// epoll(7): an interest goes when every descriptor for its open file
/// description is closed, wherever they are. A child that inherited the read
/// end keeps the parent's interest alive after the parent closes its own.
#[test]
fn an_interest_lasts_while_any_process_has_its_file_open() {
    in_process(|| {
        let (epfd, (reader, writer)) = (epoll(), pipe());
        add(epfd, reader, EPOLLIN);
        let inherited = with_process_manager(|m| {
            FileDescriptor::try_counted_copies([Ok(m.0.fd_table.get(reader).unwrap())].into_iter())
        });
        close(reader);
        assert_eq!(writer.lock().write(b"x"), Ok(1));
        assert_eq!(wait(epfd, 8, 0), [reader as u64]);
        drop(inherited);
        assert_eq!(wait(epfd, 8, 0), []);
    });
}

/// epoll(7): EPOLLET reports an IPC object, a message queue among them, once
/// for each change, however long it stays ready.
#[test]
fn an_edge_triggered_ipc_file_is_reported_once_for_each_change() {
    in_process(|| {
        let file = Arc::new(Counted(AtomicU64::new(1)));
        let fd = install(FileDescriptor::new(FdKind::Ipc(file.clone())));
        let epfd = epoll();
        add(epfd, fd, EPOLLIN | EDGE);
        assert_eq!(wait(epfd, 8, 0), [fd as u64]);
        assert_eq!(wait(epfd, 8, 0), []);
        file.0.store(2, Ordering::Relaxed);
        assert_eq!(wait(epfd, 8, 0), [fd as u64]);
        assert_eq!(wait(epfd, 8, 0), []);
    });
}

/// epoll(7): an epoll descriptor is readable while it has events waiting, to
/// poll(2) and to another instance. Looking takes no event and no memory.
#[test]
fn an_epoll_descriptor_is_readable_while_its_instance_has_events() {
    in_process(|| {
        let (outer, inner, (reader, writer)) = (epoll(), epoll(), pipe());
        add(inner, reader, EPOLLIN | ONE_SHOT);
        add(outer, inner, EPOLLIN);
        assert_eq!(wait(outer, 8, 5), []);
        assert_eq!(poll::poll_fd(&entry(inner), POLLIN), 0);
        assert_eq!(writer.lock().write(b"x"), Ok(1));
        assert_eq!(wait(outer, 8, 0), [inner as u64]);
        let file = entry(inner);
        assert_eq!(with_budget(0, || poll::poll_fd(&file, POLLIN)), POLLIN);
        assert_eq!(poll::poll_fd(&file, 0), 0);
        assert_eq!(wait(inner, 8, 0), [reader as u64]);
        assert_eq!(wait(outer, 8, 0), []);
    });
}

/// An edge-triggered interest in an epoll descriptor reports it again only
/// once a file inside has changed.
#[test]
fn an_edge_triggered_epoll_descriptor_follows_the_files_inside() {
    in_process(|| {
        let (outer, inner, (reader, writer)) = (epoll(), epoll(), pipe());
        add(inner, reader, EPOLLIN);
        add(outer, inner, EPOLLIN | EDGE);
        assert_eq!(writer.lock().write(b"x"), Ok(1));
        assert_eq!(wait(outer, 8, 0), [inner as u64]);
        assert_eq!(wait(outer, 8, 0), []);
        assert_eq!(writer.lock().write(b"y"), Ok(1));
        assert_eq!(wait(outer, 8, 0), [inner as u64]);
        // Another file added inside is news too.
        let (second, other) = pipe();
        assert_eq!(other.lock().write(b"z"), Ok(1));
        add(inner, second, EPOLLIN);
        assert_eq!(wait(outer, 8, 0), [inner as u64]);
        assert_eq!(wait(outer, 8, 0), []);
    });
}

/// epoll_ctl(2): ELOOP for an ADD that closes a loop, or that nests epoll
/// instances more than 5 deep. A removed interest no longer counts.
#[test]
fn nesting_that_loops_or_goes_too_deep_is_refused() {
    in_process(|| {
        let chain: Vec<i32> = (0..6).map(|_| epoll()).collect();
        assert_eq!(ctl(chain[0], ADD, chain[0], EPOLLIN), SyscallResult::Err(EINVAL));
        // Built from both ends, so the depth is not read off one instance.
        for i in [0, 3, 1, 2] {
            add(chain[i], chain[i + 1], EPOLLIN);
        }
        assert_eq!(ctl(chain[4], ADD, chain[5], EPOLLIN), SyscallResult::Err(ELOOP));
        assert_eq!(ctl(chain[4], ADD, chain[0], EPOLLIN), SyscallResult::Err(ELOOP));
        assert_eq!(ctl(chain[0], DEL, chain[1], 0), SyscallResult::Ok(0));
        add(chain[4], chain[5], EPOLLIN);
        assert_eq!(ctl(chain[2], ADD, chain[1], EPOLLIN), SyscallResult::Err(ELOOP));
        // An instance that is closed leaves the chain.
        close(chain[1]);
        add(chain[5], chain[0], EPOLLIN | EDGE);
        assert_eq!(ctl(chain[5], MOD, chain[0], EPOLLIN), SyscallResult::Ok(0));
    });
}

/// A file with nothing to read, after each look at which `poll::AFTER_LOOK` runs.
#[derive(Debug)]
struct Quiet;
impl IpcFile for Quiet {
    fn as_any(&self) -> &dyn core::any::Any {
        self
    }
    fn fill_stat(&self, _: &mut crate::syscall::fs::Stat) {}
    fn changes(&self) -> Option<(u64, u64)> {
        if let Some(other) = poll::AFTER_LOOK.take() {
            other();
        }
        Some((0, 0))
    }
}

/// Once the walk down a chain has looked at instance `at`, move the only
/// nesting there is to below that instance, and do so again for the next.
fn keep_ahead(chain: Arc<Vec<i32>>, at: usize, events: u32, moves: Arc<AtomicU64>) {
    poll::AFTER_LOOK.set(Some(Box::new(move || {
        if at + 1 == chain.len() {
            return;
        }
        if at > 0 {
            assert_eq!(ctl(chain[at - 1], DEL, chain[at], 0), SyscallResult::Ok(0));
        }
        add(chain[at], chain[at + 1], events);
        moves.fetch_add(1, Ordering::Relaxed);
        keep_ahead(chain, at + 1, events, moves);
    })));
}

/// epoll_ctl(2) nests instances at most 5 deep, and a look goes no deeper,
/// though other threads rearrange them ahead of it: they are never nested more
/// than 2 deep here, and a look that followed would go down all 64.
#[test]
fn a_look_goes_no_deeper_than_instances_may_nest() {
    for events in [EPOLLIN, EPOLLIN | EDGE] {
        in_process(|| {
            let quiet = install(FileDescriptor::new(FdKind::Ipc(Arc::new(Quiet))));
            let chain: Vec<i32> = (0..64).map(|_| epoll()).collect();
            chain.iter().for_each(|&epfd| add(epfd, quiet, EPOLLIN));
            let moves = Arc::new(AtomicU64::new(0));
            let top = entry(chain[0]);
            keep_ahead(Arc::new(chain), 0, events, moves.clone());
            assert_eq!(poll::poll_fd(&top, POLLIN), 0);
            poll::AFTER_LOOK.set(None);
            // One for each of 5 instances; EPOLLET goes down a second time, for
            // the changes, from wherever the first left the nesting.
            let moves = moves.load(Ordering::Relaxed);
            assert!((5..=10).contains(&moves), "{moves}");
        });
    }
}

/// epoll(7): closing a file, here by another thread while epoll_wait sleeps on
/// it, closes it at once and ends the interest.
#[test]
fn a_file_closed_during_a_wait_is_let_go_at_once() {
    in_process(|| {
        let epfd = epoll();
        let socket = Arc::new(crate::socket::object::Socket { family: 1, kind: 1, common: Default::default() });
        let held = Arc::downgrade(&socket);
        let fd = install(FileDescriptor::new(FdKind::Socket(socket)));
        add(epfd, fd, EPOLLIN);
        let closed = held.clone();
        multiplex::ASLEEP.set(Some(Box::new(move || {
            assert_eq!(closed.strong_count(), 1);
            close(fd);
            assert_eq!(closed.strong_count(), 0);
        })));
        assert_eq!(wait(epfd, 8, 5), []);
        assert_eq!(held.strong_count(), 0);
    });
}

/// The wake that a change gives one wait (EPOLLEXCLUSIVE) is not lost on a wait
/// whose interest another thread removed while it slept: the next wait on the
/// socket gets it. With the interest still there, that wait has it.
#[test]
fn an_exclusive_wake_for_a_removed_interest_goes_to_the_next_wait() {
    use crate::socket::object::{Side, Socket};
    const NEXT: u64 = 99;
    for (removed, still_asleep) in [(true, false), (false, true)] {
        in_process(|| {
            let epfd = epoll();
            let socket = Arc::new(Socket { family: 2, kind: 1, common: Default::default() });
            let fd = install(FileDescriptor::new(FdKind::Socket(socket.clone())));
            add(epfd, fd, EPOLLIN | EXCLUSIVE);
            let other = socket.clone();
            multiplex::ASLEEP.set(Some(Box::new(move || {
                assert!(other.common.exclusive(Side::Receive).add_waiter(NEXT));
                if removed {
                    assert_eq!(ctl(epfd, DEL, fd, 0), SyscallResult::Ok(0));
                }
                other.common.notify_readable();
                assert!(other.common.exclusive(Side::Receive).contains_waiter(NEXT));
            })));
            assert_eq!(wait(epfd, 8, 5), []);
            assert_eq!(socket.common.exclusive(Side::Receive).contains_waiter(NEXT), still_asleep);
        });
    }
}

/// A file that becomes ready after a wait's last look at it, and before the
/// wait sleeps, ends the wait.
#[test]
fn readiness_that_comes_before_the_sleep_is_not_missed() {
    in_process(|| {
        let (epfd, (reader, writer)) = (epoll(), pipe());
        add(epfd, reader, EPOLLIN);
        let write = move || {
            let _ = writer.lock().write(b"x").unwrap();
        };
        multiplex::BEFORE_SLEEP.set(Some(Box::new(write)));
        assert_eq!(wait(epfd, 8, -1), [reader as u64]);
    });
}

/// A wait on an instance that watches another sleeps on what that one watches,
/// with no timer, and an interest that another thread adds there ends it: while
/// it sleeps, and between its last look and its sleep.
#[test]
fn a_wait_on_a_nested_instance_sleeps_until_its_files_change() {
    use crate::time::MONO;
    let hooks = [(0, &multiplex::ASLEEP), (1, &multiplex::ASLEEP), (1, &multiplex::BEFORE_SLEEP)];
    for (adds, hook) in hooks {
        in_process(|| {
            let (outer, inner, (reader, writer)) = (epoll(), epoll(), pipe());
            add(outer, inner, EPOLLIN);
            let change = move || {
                writer.lock().write(b"x").unwrap();
            };
            let start = MONO.get();
            if adds == 1 {
                change();
                hook.set(Some(Box::new(move || add(inner, reader, EPOLLIN))));
            } else {
                add(inner, reader, EPOLLIN);
                hook.set(Some(Box::new(change)));
            }
            assert_eq!(wait(outer, 8, -1), [inner as u64]);
            assert_eq!(MONO.get(), start, "it looked again on a timer");
        });
    }
}

/// An instance that is closed leaves its chain at once, also while a wait on one
/// that watches it sleeps.
#[test]
fn a_sleeping_wait_keeps_no_closed_instance_in_its_chain() {
    in_process(|| {
        let [outer, a, b, c, d, e, f] = [(); 7].map(|()| epoll());
        for (watcher, inner) in [(outer, a), (a, b), (c, d), (d, e), (e, f)] {
            add(watcher, inner, EPOLLIN);
        }
        assert_eq!(ctl(b, ADD, c, EPOLLIN), SyscallResult::Err(ELOOP));
        let joined = Arc::new(std::sync::Mutex::new(None));
        let result = joined.clone();
        multiplex::ASLEEP.set(Some(Box::new(move || {
            close(a);
            *result.lock().unwrap() = Some(ctl(b, ADD, c, EPOLLIN));
        })));
        assert_eq!(wait(outer, 8, 5), []);
        assert_eq!(joined.lock().unwrap().take(), Some(SyscallResult::Ok(0)));
    });
}

/// A procfs file inside a nested instance counts like any other: it is always
/// readable, as Linux has it, also when its open file description has read it all.
#[test]
fn a_nested_instance_reports_a_procfs_file() {
    in_process(|| {
        let file = procfs_file();
        let fd = install(FileDescriptor::new(FdKind::ProcfsFile(file.clone())));
        let (outer, inner) = (epoll(), epoll());
        add(inner, fd, EPOLLIN);
        add(outer, inner, EPOLLIN);
        assert_eq!(wait(inner, 8, 0), [fd as u64]);
        assert_eq!(wait(outer, 8, 0), [inner as u64]);
        file.seek(4, 0).unwrap();
        assert_eq!(wait(inner, 8, 0), [fd as u64]);
        assert_eq!(wait(outer, 8, 0), [inner as u64]);
    });
}

/// epoll(7): an EPOLLET interest in an instance is news only when something
/// changed in it. A procfs file, always the same, and a file that keeps no
/// count but has nothing to read do not make an unread pipe news again.
#[test]
fn a_nested_instance_is_not_news_while_none_of_its_files_changed() {
    in_process(|| {
        let (outer, inner, (reader, writer)) = (epoll(), epoll(), pipe());
        let uncounted = Arc::new(Uncounted(AtomicBool::new(false)));
        let quiet = install(FileDescriptor::new(FdKind::Ipc(uncounted.clone())));
        let text = install(FileDescriptor::new(FdKind::ProcfsFile(procfs_file())));
        [reader, quiet, text].iter().for_each(|&fd| add(inner, fd, EPOLLIN));
        add(outer, inner, EPOLLIN | EDGE);
        assert_eq!(wait(outer, 8, 0), [inner as u64]);
        assert_eq!(wait(outer, 8, 0), []);
        for _ in 0..2 {
            assert_eq!(writer.lock().write(b"x"), Ok(1));
            assert_eq!(wait(outer, 8, 0), [inner as u64]);
            assert_eq!(wait(outer, 8, 0), []);
        }
        // Each of its changes may be missed once it is ready, so it is news.
        uncounted.0.store(true, Ordering::Relaxed);
        assert_eq!(wait(outer, 8, 0), [inner as u64]);
        assert_eq!(wait(outer, 8, 0), [inner as u64]);
        // By itself too, a procfs file is news once.
        let alone = epoll();
        add(alone, text, EPOLLIN | EDGE);
        assert_eq!(wait(alone, 8, 0), [text as u64]);
        assert_eq!(wait(alone, 8, 0), []);
    });
}

/// POSIX XSH 2.9.7: two reads of one open file description, through
/// duplicated descriptors, each get a part of their own, also when the second
/// starts while the first still copies. A read that faults takes none.
#[test]
fn concurrent_reads_of_a_procfs_file_share_no_part_and_skip_none() {
    let file = procfs_file();
    let read = |file: &ProcfsFile, during: &dyn Fn()| {
        let mut bytes = Vec::new();
        let copied = file.read(usize::MAX, 2, |at, chunk| {
            assert_eq!(at, bytes.len());
            during();
            bytes.extend_from_slice(chunk);
            Ok::<(), ()>(())
        });
        assert_eq!(copied, Ok(bytes.len()));
        bytes
    };
    assert_eq!(file.read(usize::MAX, 2, |_, _| Err(())), Err(14));
    let (done, second) = std::sync::mpsc::channel();
    let first = read(&file, &|| {
        let (file, done) = (file.clone(), done.clone());
        std::thread::spawn(move || done.send(read(&file, &|| ())));
        // Time for the second to end, if nothing holds it back.
        std::thread::sleep(std::time::Duration::from_millis(50));
    });
    assert_eq!((first, second.recv().unwrap()), (b"te".to_vec(), b"xt".to_vec()));
    assert_eq!(read(&file, &|| ()), b"");
    // An `end` before the position leaves nothing.
    assert_eq!(procfs_file().read(3, 9, |_, chunk| if chunk == b"tex" { Ok(()) } else { Err(()) }), Ok(3));
    assert_eq!(file.read(3, 9, |_, _| Err(())), Ok(0));
}

/// A generated file is read from any place, and lseek(2) moves its position. A
/// read of its start tells of now, and one further on goes on in the same text.
/// Black-box runs of Debian on /proc/meminfo and /proc/uptime.
#[test]
fn a_procfs_file_is_sought_and_its_start_tells_of_now() {
    use crate::fs::procfs::TEXTS;
    in_process(|| {
        let file = procfs_file();
        let bytes = |read: &dyn Fn(&mut dyn FnMut(usize, &[u8]) -> Result<(), ()>) -> Result<usize, u64>| {
            let mut bytes = Vec::new();
            read(&mut |_, chunk| { bytes.extend_from_slice(chunk); Ok(()) }).unwrap();
            String::from_utf8(bytes).unwrap()
        };
        let next = |count| bytes(&|copy| file.read(usize::MAX, count, copy));
        let at = |from, count| bytes(&|copy| file.read_at(from, usize::MAX, count, copy));
        assert_eq!((next(2), next(9), next(9)), ("te".into(), "xt".into(), "".into()));
        assert_eq!((file.seek(1, 0), next(2), file.seek(-2, 1), file.position()), (Ok(1), "ex".into(), Ok(1), 1));
        for (offset, whence) in [(-2, 1), (-1, 0), (0, 2), (0, 3), (0, 4), (0, 9)] {
            assert_eq!(file.seek(offset, whence), Err(EINVAL), "{offset} {whence}");
        }
        assert_eq!((at(2, 9), at(1 << 20, 9), file.position()), ("xt".into(), "".into(), 1));
        // So far one text, made at the open; its start, asked for again, makes the next.
        assert_eq!((TEXTS.get(), at(0, 9), at(5, 9), TEXTS.get()), (1, "text 2".into(), "2".into(), 2));
        assert_eq!((file.seek(0, 0), next(9), next(9)), (Ok(0), "text 3".into(), "".into()));
        // Another namespace's or user's read does not leave its own view for the opener.
        let view = crate::process::namespaces::VIEW.replace([9, 2]);
        assert_eq!((at(0, 9), TEXTS.get()), ("text 3".into(), 3));
        crate::process::namespaces::VIEW.set(view);
        with_process_manager(|manager| manager.0.cred.fsuid = Kuid::stored(7)).unwrap();
        assert_eq!((at(0, 9), TEXTS.get()), ("text 3".into(), 3));
    });
}

/// A write goes where the position is and moves it, as lseek(2) does, and the
/// next read tells of what it left. One that fails leaves both.
#[test]
fn a_write_to_a_procfs_file_shares_its_position() {
    in_process(|| {
        let file = procfs_file();
        let write = |answer| {
            let mut at = None;
            (file.write(3, |position| { at = Some(position); answer }), at)
        };
        assert_eq!((write(Ok(())), write(Ok(()))), ((Ok(()), Some(0)), (Ok(()), Some(3))));
        assert_eq!((file.seek(0, 1), file.seek(0, 0), write(Err(1))), (Ok(6), Ok(0), (Err(1), Some(0))));
        assert_eq!((write(Ok(())), file.position()), ((Ok(()), Some(0)), 3));
        let mut text = Vec::new();
        let read = file.read(usize::MAX, 9, |_, chunk| { text.extend_from_slice(chunk); Ok::<(), ()>(()) });
        assert_eq!((read, &text[..]), (Ok(3), &b"t 2"[..]));
    });
}

/// What an open file told of can go. Each later read of its start says ESRCH,
/// whichever sign its generator gives the errno.
#[test]
fn a_procfs_file_whose_subject_has_gone_keeps_saying_so() {
    use crate::fs::procfs::{ProcEntryType, TEXTS};
    for errno in [2, -2] {
        in_process(|| {
            TEXTS.set(0);
            let file = ProcfsFile::open(ProcEntryType::Gone(errno), 1, 0o444, (Kuid::stored(0), Kgid::stored(0)), true, crate::process::pid_ns::PidNs::FIRST).unwrap();
            let read = || file.read(usize::MAX, 9, |_, _| Ok::<(), ()>(()));
            assert_eq!((read(), file.seek(0, 0)), (Ok(4), Ok(0)));
            assert_eq!((read(), read(), file.position()), (Err(3), Err(3), 0));
        });
    }
}

/// Two calls with room for one event and two one-shot interests ready: the
/// one that finds its choice already taken reports the other, not nothing.
#[test]
fn a_wait_whose_event_was_taken_reports_the_next_one_ready() {
    in_process(|| {
        let epfd = epoll();
        let readers = [(); 2].map(|()| {
            let (reader, writer) = pipe();
            assert_eq!(writer.lock().write(b"x"), Ok(1));
            add(epfd, reader, EPOLLIN | ONE_SHOT);
            reader as u64
        });
        let taken = Arc::new(std::sync::Mutex::new(Vec::new()));
        let other = taken.clone();
        // The other thread's call runs whole once this one has looked at the
        // first file, before it claims it.
        poll::AFTER_LOOK.set(Some(Box::new(move || other.lock().unwrap().extend(wait(epfd, 1, 0)))));
        let mut all = wait(epfd, 1, 0);
        all.extend(taken.lock().unwrap().iter());
        all.sort_unstable();
        assert_eq!(all, readers);
        assert_eq!(wait(epfd, 1, 0), []);
    });
}

/// epoll_wait(2) that cannot store its events (EFAULT) uses none of them up: the
/// next call reports them, an edge-triggered and a one-shot interest too.
#[test]
fn events_that_could_not_be_stored_are_reported_by_the_next_wait() {
    for once in [EDGE, ONE_SHOT] {
        in_process(|| {
            let (epfd, (reader, writer)) = (epoll(), pipe());
            assert_eq!(writer.lock().write(b"x"), Ok(1));
            add(epfd, reader, EPOLLIN | once);
            for _ in 0..2 {
                assert_eq!(sys_epoll_pwait(epfd, UNMAPPED, 1, 0, 0, 0), SyscallResult::Err(14));
            }
            assert_eq!(wait(epfd, 8, 0), [reader as u64]);
            assert_eq!(wait(epfd, 8, 0), []);
        });
    }
}

/// Calls with room for one event go round all of the ready files.
#[test]
fn successive_waits_with_little_room_starve_no_file() {
    in_process(|| {
        let epfd = epoll();
        let readers = [(); 3].map(|()| {
            let (reader, writer) = pipe();
            assert_eq!(writer.lock().write(b"x"), Ok(1));
            add(epfd, reader, EPOLLIN);
            reader as u64
        });
        let seen: Vec<u64> = (0..6).flat_map(|_| wait(epfd, 1, 0)).collect();
        assert_eq!(seen, [readers, readers].concat());
    });
}

/// One look at the top of nested instances looks at each file once, though
/// the ways down to it multiply with each layer.
#[test]
fn one_look_goes_through_each_nested_instance_once() {
    in_process(|| {
        let (reader, _writer) = pipe();
        let top = epoll();
        let mut layer = vec![top];
        for _ in 0..3 {
            let next = vec![epoll(), epoll(), epoll()];
            for &watcher in &layer {
                next.iter().for_each(|&inner| add(watcher, inner, EPOLLIN | EDGE));
            }
            layer = next;
        }
        layer.iter().for_each(|&watcher| add(watcher, reader, EPOLLIN | EDGE));
        let file = entry(top);
        poll::LOOKS.set(0);
        assert_eq!(poll::poll_fd(&file, POLLIN), 0);
        // The three instances at the bottom, and the look at the top itself.
        assert_eq!(poll::LOOKS.get(), 4);
    });
}
