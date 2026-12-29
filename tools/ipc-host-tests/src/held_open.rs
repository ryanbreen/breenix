//! Opens through /proc/<pid>/fd/<n> as the holder's owner and as a second
//! user, on the production `syscall::held_open`.
//!
//! proc_pid_fd(5) gives the expected result of the pipe case: in
//! `echo test | sudo -u nobody cat /proc/self/fd/0` the open fails with
//! "Permission denied". open(2) gives the O_PATH rules.
use crate::fs::attrs::{Kgid, Kuid};
use crate::fd::{FdKind, FdTable, FileDescriptor};
use crate::fd_flags::O_PATH;
use crate::fs::attrs::InodeAttrs;
use crate::fs::devfs::DeviceType;
use crate::permissions::Credentials;
use crate::syscall::held_open::{open, path_only, PathOnly};
use crate::{fifo, pipe};

const O_RDONLY: u32 = 0;
const O_WRONLY: u32 = 1;
const O_RDWR: u32 = 2;
const EACCES: u64 = 13;
const ENXIO: u64 = 6;

const OWNER: u32 = 1000;
const SECOND: u32 = 1001;

fn user(id: u32) -> Credentials {
    Credentials::user(id, id)
}

/// An open through /proc/<pid>/fd/<n> of `fd`. `syscall::fs::reopen_held`
/// replaces an O_PATH handle by the object it holds before it hands a pipe,
/// FIFO, terminal or device to `held_open::open`.
fn open_as(fd: &FileDescriptor, flags: u32, id: u32) -> Result<FileDescriptor, u64> {
    let fd = PathOnly::held(&fd.kind).unwrap_or(fd);
    open(fd.try_snapshot().unwrap(), flags, &user(id), &|_| Ok(true))
}

fn pipe_end(uid: u32, write: bool) -> FileDescriptor {
    let (reader, writer) = pipe::create_pipe(pipe::PipeUser::KERNEL).unwrap();
    reader.lock().owner = (Kuid::stored(uid), Kgid::stored(uid));
    let (kind, flags) = if write { (FdKind::PipeWrite(writer), O_WRONLY) } else { (FdKind::PipeRead(reader), O_RDONLY) };
    FileDescriptor::try_opened(kind, flags).unwrap()
}

fn fifo_end(uid: u32, mode: u32) -> FileDescriptor {
    let node = crate::handle_with(21, 1, InodeAttrs::new(0o010000 | mode, uid, uid));
    let entry = fifo::FifoRegistry::new().get_or_create(node).unwrap();
    let fifo::FifoOpenResult::Ready(buffer) = fifo::open_fifo_readwrite(&entry, pipe::PipeUser::KERNEL) else {
        panic!("duplex open");
    };
    FileDescriptor::try_opened(FdKind::FifoReadWrite("/f".into(), buffer, entry), O_RDWR).unwrap()
}

fn device(device: DeviceType, flags: u32) -> FileDescriptor {
    FileDescriptor::try_opened(FdKind::Device(device), flags).unwrap()
}

fn slave(uid: u32) -> FileDescriptor {
    let pair = crate::tty::pty::PtyPair::for_owner(uid, 0o620);
    FileDescriptor::try_opened(FdKind::PtySlave(alloc::sync::Arc::new(pair)), O_RDWR).unwrap()
}

/// The kinds that have an owner, each belonging to `OWNER`.
fn owned() -> [FileDescriptor; 5] {
    [pipe_end(OWNER, false), pipe_end(OWNER, true), fifo_end(OWNER, 0o600), slave(OWNER), device(DeviceType::Owned(OWNER), O_RDWR)]
}

#[test]
fn a_second_user_opens_no_object_of_the_owner() {
    for fd in &owned() {
        for flags in [O_RDONLY, O_WRONLY, O_RDWR] {
            assert_eq!(open_as(fd, flags, SECOND).err(), Some(EACCES), "{:?} {flags}", fd.kind);
        }
        for flags in [O_RDONLY, O_WRONLY] {
            let opened = open_as(fd, flags, OWNER).unwrap();
            assert_eq!((opened.readable(), opened.writable()), (flags == O_RDONLY, flags == O_WRONLY));
        }
    }
}

#[test]
fn an_o_path_open_gives_no_io_and_no_way_around_the_check() {
    for fd in &owned() {
        for id in [OWNER, SECOND] {
            let path = open_as(fd, O_PATH, id).unwrap();
            assert!(PathOnly::held(&path.kind).is_some(), "{:?} is live", path.kind);
            assert!(!path.readable() && !path.writable());
            let mut table = FdTable::new();
            let n = table.alloc_with_entry(path.try_snapshot().unwrap()).unwrap();
            assert!(table.get_for_read(n).is_none() && table.get_for_write(n).is_none());
            // Through any number of path handles, the object decides.
            let again = open_as(&path, O_PATH, SECOND).unwrap();
            for path in [&path, &again] {
                for flags in [O_RDONLY, O_WRONLY, O_RDWR] {
                    assert_eq!(open_as(path, flags, SECOND).err(), Some(EACCES), "{flags}");
                }
                assert!(open_as(path, O_RDONLY, OWNER).unwrap().readable());
            }
        }
    }
}

/// `syscall::fs::sys_open` hands `path_only` the descriptor it finds, which may
/// be a path handle already: fstat and a later open look one handle deep.
#[test]
fn a_path_handle_of_a_path_handle_holds_the_object() {
    let mut fd = device(DeviceType::Null, O_RDONLY);
    for _ in 0..3 {
        fd = path_only(fd.try_snapshot().unwrap(), O_PATH).unwrap();
        let held = PathOnly::held(&fd.kind).unwrap();
        assert!(matches!(held.kind, FdKind::Device(DeviceType::Null)), "{:?}", held.kind);
    }
}

#[test]
fn a_path_handle_is_no_pipe_reader_or_writer() {
    let writer = pipe_end(OWNER, true);
    let FdKind::PipeWrite(pipe) = &writer.kind else { unreachable!() };
    let path = open_as(&writer, O_PATH, OWNER).unwrap();
    pipe.lock().close_write().deliver();
    assert_eq!(pipe.lock().read(&mut [0; 1]), Ok(0), "end of file");
    drop(path);
}

#[test]
fn the_opened_end_is_the_one_checked() {
    let writer = pipe_end(OWNER, true);
    let reader = open_as(&writer, O_RDONLY, OWNER).unwrap();
    assert!(matches!(reader.kind, FdKind::PipeRead(_)));
    // 0400 grants its owner the read end only.
    let fifo = fifo_end(OWNER, 0o400);
    assert!(matches!(open_as(&fifo, O_RDONLY, OWNER).unwrap().kind, FdKind::FifoRead(..)));
    for flags in [O_WRONLY, O_RDWR] {
        assert_eq!(open_as(&fifo, flags, OWNER).err(), Some(EACCES));
    }
}

/// As black-box runs on Linux show it for fchown, fchmod, and a chmod through
/// /proc/self/fd: both ends share the attributes, and an open follows them.
#[test]
fn a_pipe_has_an_owner_and_a_mode_that_its_ends_share() {
    use crate::attributes::AttributeChange::{Mode, Owner};
    let writer = pipe_end(OWNER, true);
    let FdKind::PipeWrite(pipe) = &writer.kind else { unreachable!() };
    let change = |change, id| pipe.lock().change(change, &user(id)).map_err(|errno| errno.0);
    for refused in [Mode(0o666), Owner(Some(Kuid::stored(SECOND)), None)] {
        assert_eq!(change(refused, SECOND), Err(1));
    }
    assert_eq!(change(Owner(Some(Kuid::stored(SECOND)), None), OWNER), Err(1), "an owner gives nothing away");
    assert_eq!(change(Owner(Some(Kuid::stored(OWNER)), Some(Kgid::stored(OWNER))), OWNER), Ok(()));
    assert_eq!(change(Mode(0o604), OWNER), Ok(()));
    assert!(open_as(&writer, O_RDONLY, SECOND).is_ok());
    assert_eq!(open_as(&writer, O_WRONLY, SECOND).err(), Some(EACCES));
    assert_eq!(change(Mode(0o600), OWNER), Ok(()));
    assert!(pipe.lock().change(Owner(Some(Kuid::stored(SECOND)), None), &Credentials::kernel()).is_ok());
    assert_eq!(pipe.lock().owner, (Kuid::stored(SECOND), Kgid::stored(OWNER)));
    assert!(open_as(&writer, O_WRONLY, SECOND).is_ok());
    assert_eq!(open_as(&writer, O_WRONLY, OWNER).err(), Some(EACCES));
}

#[test]
fn an_object_without_an_owner_is_refused_in_every_mode() {
    #[derive(Debug)]
    struct Anonymous;
    impl crate::object::IpcFile for Anonymous {
        fn as_any(&self) -> &dyn core::any::Any {
            self
        }
        fn fill_stat(&self, _: &mut crate::syscall::fs::Stat) {}
    }
    let master = crate::tty::pty::PtyPair::for_owner(OWNER, 0o620);
    for (kind, errno) in [
        (FdKind::Ipc(alloc::sync::Arc::new(Anonymous)), ENXIO),
        (FdKind::PtyMaster(alloc::sync::Arc::new(master)), EACCES),
    ] {
        let fd = FileDescriptor::try_opened(kind, O_RDWR).unwrap();
        for flags in [O_RDONLY, O_WRONLY, O_RDWR, O_PATH] {
            for id in [0, OWNER] {
                assert_eq!(open_as(&fd, flags, id).err(), Some(errno), "{:?} {flags:#x}", fd.kind);
            }
        }
    }
}

#[test]
fn a_terminal_read_takes_the_controlling_terminal_rule() {
    let fd = device(DeviceType::Owned(OWNER), O_WRONLY);
    let open = |flags| open(fd.try_snapshot().unwrap(), flags, &user(OWNER), &|_| Ok(false));
    assert_eq!(open(O_RDONLY).err(), Some(EACCES));
    assert_eq!(open(O_RDWR).err(), Some(EACCES));
    assert!(open(O_WRONLY).unwrap().writable());
}

/// read(2) and write(2): EBADF when fd is not open for reading or writing.
#[test]
fn device_io_needs_the_access_the_descriptor_was_opened_with() {
    for kind in [|| FdKind::Device(DeviceType::Null), || FdKind::StdIo(0)] {
        for (flags, reads, writes) in
            [(O_RDONLY, true, false), (O_WRONLY, false, true), (O_RDWR, true, true), (O_PATH, false, false)]
        {
            let mut table = FdTable::new();
            let fd = table.alloc_with_entry(FileDescriptor::try_opened(kind(), flags).unwrap()).unwrap();
            assert_eq!(table.get_for_read(fd).is_some(), reads, "read {flags:#x}");
            assert_eq!(table.get_for_write(fd).is_some(), writes, "write {flags:#x}");
        }
    }
}
