//! Host execution of the production Unix message queue with counted-descriptor
//! shims. Filesystem and scheduler behaviour still require guest validation.
#![cfg(test)]
#![feature(allocator_api)]
extern crate alloc;

#[path = "../../test-support/masked.rs"]
mod masked;
#[path = "../../../kernel/src/socket/addr.rs"]
pub mod addr;
// `struct sockaddr_ll`, which addresses decode to for AF_PACKET. The frame
// classes are the packet sockets'; only the address is used here.
#[allow(dead_code)]
#[path = "../../../kernel/src/net/link_layer.rs"]
mod link_layer;
pub mod net {
    pub(crate) use super::link_layer;
    /// What sock_diag(7) tells of a socket; its message is checked with the others'.
    pub mod diag {
        #[derive(Debug, Default)]
        pub struct UnixRow {
            pub kind: u8,
            pub state: u8,
            pub ino: Option<u64>,
            pub name: Vec<u8>,
            pub place: Option<(u64, u64)>,
            pub peer: Option<u64>,
            pub waiting: Option<Vec<u32>>,
            pub queues: (usize, usize),
            pub held: (usize, usize),
            pub buffers: (u32, u32),
            pub shut: u8,
            pub uid: u32,
        }
    }
}
mod namespace_support;
#[path = "../../../kernel/src/socket/unix_msg.rs"]
pub mod unix_msg;
#[path = "../../../kernel/src/socket/unix_ns.rs"]
pub mod unix_ns;
pub use namespace_support::{fs, irq_safe_mutex};

#[path = "../../../kernel/src/socket/unix.rs"]
pub mod proto;
mod protocol_support;
pub use protocol_support::{object, wait};
pub mod opts {
    pub const SO_PASSCRED: i32 = 16;
    pub const SO_PEERCRED: i32 = 17;
}
pub mod socket {
    pub use crate::{addr, object, proto as unix, unix_msg, unix_ns, wait};
}
#[path = "../../../kernel/src/ipc/user_ledger.rs"]
pub mod user_ledger;
pub mod ipc {
    pub use crate::user_ledger;
    pub mod fd {
        pub enum FdKind {
            Socket(std::sync::Arc<crate::object::Socket>),
            File(std::sync::Arc<()>),
        }
        pub struct FileDescriptor {
            pub kind: FdKind,
        }
        impl FileDescriptor {
            pub fn try_counted_copies<'a>(
                entries: impl ExactSizeIterator<Item = Result<&'a Self, i32>>,
            ) -> Result<Vec<Self>, i32> {
                let mut result = Vec::new();
                result.try_reserve_exact(entries.len()).map_err(|_| 12)?;
                for entry in entries {
                    result.push(entry?.copy());
                }
                Ok(result)
            }

            fn copy(&self) -> Self {
                Self {
                    kind: match &self.kind {
                        FdKind::Socket(s) => FdKind::Socket(s.clone()),
                        FdKind::File(f) => FdKind::File(f.clone()),
                    },
                }
            }
        }
    }
}
pub mod syscall {
    pub enum SyscallResult {
        Ok(u64),
        Err(u64),
    }
    pub use crate::namespace_support::fifo_policy;
    pub mod fs {
        pub const S_IFSOCK: u32 = 0o140000;
        pub fn tell_created<T>(_: &T, _: bool) {}
        pub fn settle_names<T>(_: &T, _: Option<(u64, bool)>) -> Result<(), crate::namespace_support::errno::Errno> {
            Ok(())
        }
    }
    pub mod userptr {
        pub fn copy_from_user<T: Copy>(ptr: *const T) -> Result<T, u64> {
            if ptr.is_null() {
                return Err(14);
            }
            Ok(unsafe { ptr.read_unaligned() })
        }
        pub fn copy_to_user<T: Copy>(ptr: *mut T, val: &T) -> Result<(), u64> {
            if ptr.is_null() {
                return Err(14);
            }
            unsafe {
                ptr.write_unaligned(*val);
            }
            Ok(())
        }
        pub fn read_user_bytes(dst: *mut u8, src: u64, len: usize) -> Result<(), u64> {
            if len == 0 {
                return Ok(());
            }
            if src == 0 {
                return Err(14);
            }
            unsafe { core::ptr::copy_nonoverlapping(src as *const u8, dst, len) };
            Ok(())
        }
        pub fn write_user_prefix(dst: u64, src: *const u8, len: usize) -> usize {
            if len == 0 || dst == 0 {
                return 0;
            }
            unsafe { core::ptr::copy_nonoverlapping(src, dst as *mut u8, len) };
            len
        }
    }
    pub mod errno {
        pub const EAGAIN: i32 = 11;
        pub const EMSGSIZE: i32 = 90;
        pub const ENOMEM: i32 = 12;
        pub const EAFNOSUPPORT: i32 = 97;
        pub const EINVAL: i32 = 22;
        pub const EFAULT: i32 = 14;
        pub const EIO: i32 = 5;
        pub const ENOENT: i32 = 2;
        pub const EACCES: i32 = 13;
        pub const ECONNREFUSED: i32 = 111;
        pub const EEXIST: i32 = 17;
        pub const EADDRINUSE: i32 = 98;
        pub const ENOBUFS: i32 = 105;
        pub const EOPNOTSUPP: i32 = 95;
        pub const EPROTOTYPE: i32 = 91;
        pub const EISCONN: i32 = 106;
        pub const EPIPE: i32 = 32;
        pub const EDESTADDRREQ: i32 = 89;
        pub const EPERM: i32 = 1;
        pub const ENOTCONN: i32 = 107;
        pub const ENOSPC: i32 = 28;
        pub const ECONNRESET: i32 = 104;
        pub const ENOPROTOOPT: i32 = 92;
    }
}
pub mod task {
    pub mod process_task {
        pub fn close_extracted_fds(
            entries: impl IntoIterator<Item = (usize, crate::ipc::fd::FileDescriptor)>,
        ) {
            for entry in entries {
                drop(entry);
            }
        }
    }
}

use socket::{
    addr::UnixName,
    object::UCred,
    unix_msg::{UnixMsg, UnixQueue, MAX_RIGHTS},
};
fn message(data: &[u8]) -> UnixMsg {
    UnixMsg::new(
        data,
        Vec::new(),
        UCred {
            pid: object::ProcessId(7),
            user: Some((fs::attrs::Kuid::stored(8), fs::attrs::Kgid::stored(9))),
        },
        UnixName::Unnamed,
    )
    .unwrap()
}

#[test]
fn records_keep_boundaries_and_zero_length_messages() {
    let mut q = UnixQueue::new();
    for bytes in [&b"one"[..], &b"seven!!"[..], &b""[..]] {
        assert!(q.push(message(bytes), 64).is_ok());
    }
    for bytes in [&b"one"[..], &b"seven!!"[..], &b""[..]] {
        let msg = q.pop().unwrap();
        assert_eq!(msg.bytes(), bytes);
        assert_eq!(msg.cred.pid, object::ProcessId(7));
        assert_eq!(msg.from, UnixName::Unnamed);
    }
    assert!(q.is_empty());
    assert_eq!(q.room(64), 64);
}

#[test]
fn partial_stream_reads_release_only_consumed_capacity() {
    let mut q = UnixQueue::new();
    assert!(q.push(message(b"abcdef"), 8).is_ok());
    q.consume(2);
    assert_eq!(q.front().unwrap().bytes(), b"cdef");
    assert_eq!(q.room(8), 4);
    assert_eq!(q.charged_bytes(), 4);
    assert!(q.push(message(b"ghij"), 8).is_ok());
    assert_eq!(q.room(8), 0);
    assert_eq!(q.pop().unwrap().bytes(), b"cdef");
    assert_eq!(q.front_mut().unwrap().bytes(), b"ghij");
    q.consume(100);
    assert_eq!(q.pop().unwrap().bytes(), b"");
    assert_eq!(q.room(8), 8);
}

#[test]
fn stream_writes_coalesce_and_reclaim_consumed_prefixes() {
    let mut q = UnixQueue::new();
    for _ in 0..2048 {
        assert!(q.push_stream(message(b"a"), 2048).is_ok());
    }
    assert_eq!(q.stream_room(2048), 0);
    assert_eq!(q.iter().count(), 1);
    q.consume(1024);
    assert_eq!(q.stream_room(2048), 1024);
    for _ in 0..1024 {
        assert!(q.push_stream(message(b"b"), 2048).is_ok());
    }
    assert_eq!(q.charged_bytes(), 2048);
    let msg = q.pop().unwrap();
    assert_eq!(msg.bytes().len(), 2048);
    assert!(msg.bytes()[..1024].iter().all(|b| *b == b'a'));
    assert!(msg.bytes()[1024..].iter().all(|b| *b == b'b'));
}

#[test]
fn full_queue_refuses_without_discarding_existing_records() {
    let mut q = UnixQueue::new();
    assert!(q.push(message(b"1234"), 4).is_ok());
    assert_eq!(
        q.push(message(b"x"), 4).err().unwrap().0,
        syscall::errno::EAGAIN
    );
    assert_eq!(
        q.push(message(b"12345"), 4).err().unwrap().0,
        syscall::errno::EMSGSIZE
    );
    assert_eq!(q.pop().unwrap().bytes(), b"1234");
    for _ in 0..1024 {
        assert!(q.push(message(b""), 2048).is_ok());
    }
    assert_eq!(q.room(2048), 0);
    assert_eq!(
        q.push(message(b""), 2048).err().unwrap().0,
        syscall::errno::EAGAIN
    );
}

#[test]
fn rights_live_in_flight_and_transfer_once_to_receiver() {
    let file = std::sync::Arc::new(());
    let mut q = UnixQueue::new();
    let msg = UnixMsg::new(
        b"F",
        vec![ipc::fd::FileDescriptor {
            kind: ipc::fd::FdKind::File(file.clone()),
        }],
        UCred {
            pid: object::ProcessId(1),
            user: Some((fs::attrs::Kuid::stored(2), fs::attrs::Kgid::stored(3))),
        },
        UnixName::Path(b"/tmp/sock".to_vec()),
    )
    .unwrap();
    assert!(q.push(msg, 64).is_ok());
    assert_eq!(std::sync::Arc::strong_count(&file), 2);
    let before = q.room(64);
    let received = q.take_rights();
    assert_eq!(received.len(), 1);
    assert!(q.take_rights().is_empty());
    assert!(q.room(64) > before);
    drop(q);
    assert_eq!(std::sync::Arc::strong_count(&file), 2);
    drop(received);
    assert_eq!(std::sync::Arc::strong_count(&file), 1);
}

#[test]
fn discarded_messages_close_rights_including_rejected_sends() {
    let file = std::sync::Arc::new(());
    let mut q = UnixQueue::new();
    let msg = UnixMsg::new(
        b"F",
        vec![ipc::fd::FileDescriptor {
            kind: ipc::fd::FdKind::File(file.clone()),
        }],
        UCred {
            pid: object::ProcessId(1),
            user: Some((fs::attrs::Kuid::stored(2), fs::attrs::Kgid::stored(3))),
        },
        UnixName::Abstract(b"a\0b".to_vec()),
    )
    .unwrap();
    assert!(q.push(msg, 64).is_ok());
    drop(q);
    assert_eq!(std::sync::Arc::strong_count(&file), 1);
    let rights = (0..MAX_RIGHTS + 1)
        .map(|_| ipc::fd::FileDescriptor {
            kind: ipc::fd::FdKind::File(file.clone()),
        })
        .collect();
    assert!(matches!(
        UnixMsg::new(
            b"F",
            rights,
            UCred {
                pid: object::ProcessId(1),
            user: Some((fs::attrs::Kuid::stored(2), fs::attrs::Kgid::stored(3))),
            },
            UnixName::Unnamed
        ),
        Err(syscall::errno::EMSGSIZE)
    ));
    assert_eq!(std::sync::Arc::strong_count(&file), 1);
}

#[path = "../../test-support/fail_alloc.rs"]
mod fail_alloc;
mod protocol_tests;
