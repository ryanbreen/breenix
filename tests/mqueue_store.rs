//! Exercise the POSIX message queue store and its argument checks on the host.
extern crate alloc;
mod syscall {
    pub mod errno {
        pub const ENOENT: i32 = 2;
        pub const ENOMEM: i32 = 12;
        pub const EACCES: i32 = 13;
        pub const EINVAL: i32 = 22;
        pub const EMFILE: i32 = 24;
        pub const ENOSPC: i32 = 28;
        pub const ENAMETOOLONG: i32 = 36;
        pub const EMSGSIZE: i32 = 90;
    }
}
#[path = "../kernel/src/fs/attrs.rs"]
mod attrs;
mod fs {
    pub(crate) use crate::attrs;
}
use attrs::Kuid;
#[path = "../kernel/src/ipc/mqueue/store.rs"]
mod store;
use std::{cell::Cell, rc::Rc};
use store::{MessageStore as Store, *};

type MessageStore = Store<Call>;

/// A waiting call, whose rank and time the test changes.
#[derive(Clone, Debug)]
struct Call {
    rank: Rc<Cell<i8>>,
    over: Rc<Cell<bool>>,
}

impl Call {
    fn new(rank: i8) -> Self {
        Self { rank: Rc::new(Cell::new(rank)), over: Rc::default() }
    }
}

impl Waiter for Call {
    fn rank(&self) -> i8 {
        self.rank.get()
    }
    /// The test sets `over` in place of the clock.
    type Moment = ();
    fn now() {}
    fn timed_out(&self, (): &()) -> bool {
        self.over.get()
    }
    fn with_ranks_held<R>(look: impl FnOnce() -> R) -> R {
        look()
    }
}

const ENOENT: u64 = 2;
const EACCES: u64 = 13;
const EINVAL: u64 = 22;
const EMFILE: u64 = 24;
const ENOSPC: u64 = 28;
const ENAMETOOLONG: u64 = 36;
const EMSGSIZE: u64 = 90;

fn attr(maxmsg: i64, msgsize: i64) -> MqAttr {
    MqAttr { mq_maxmsg: maxmsg, mq_msgsize: msgsize, ..MqAttr::default() }
}

#[test]
fn mq_attr_has_the_linux_layout() {
    assert_eq!(core::mem::size_of::<MqAttr>(), 64);
    let a = MqAttr::default();
    let base = &a as *const MqAttr as usize;
    assert_eq!(&a.mq_flags as *const i64 as usize - base, 0);
    assert_eq!(&a.mq_maxmsg as *const i64 as usize - base, 8);
    assert_eq!(&a.mq_msgsize as *const i64 as usize - base, 16);
    assert_eq!(&a.mq_curmsgs as *const i64 as usize - base, 24);
}

#[test]
fn names_are_checked_as_linux_checks_them() {
    assert_eq!(check_name(b"queue"), Ok(()));
    assert_eq!(check_name(&[b'q'; NAME_MAX]), Ok(()));
    assert_eq!(check_name(&[b'q'; NAME_MAX + 1]), Err(ENAMETOOLONG));
    // mq_open("/") and mq_unlink("/") reach the kernel as the empty name.
    assert_eq!(check_name(b""), Err(ENOENT));
    assert_eq!(check_name(b"."), Err(EACCES));
    assert_eq!(check_name(b".."), Err(EACCES));
    assert_eq!(check_name(b"..."), Ok(()));
    assert_eq!(check_name(b"a/b"), Err(EACCES));
    assert_eq!(check_name(b"/a"), Err(EACCES));
}

#[test]
fn names_are_byte_strings() {
    assert_eq!(check_name(b"\xff"), Ok(()));
    assert_eq!(check_name(b"\xc3\x28queue"), Ok(()));
}

#[test]
fn a_long_name_with_a_slash_is_eacces_before_enametoolong() {
    let mut long = vec![b'q'; NAME_MAX + 10];
    assert_eq!(check_name(&long), Err(ENAMETOOLONG));
    long[NAME_MAX + 5] = b'/';
    assert_eq!(check_name(&long), Err(EACCES));
    // As the kernel scans it: only the first NAME_MAX bytes are kept.
    assert_eq!(check_scanned(&long[..NAME_MAX], long.len(), true), Err(EACCES));
    assert_eq!(check_scanned(&long[..NAME_MAX], long.len(), false), Err(ENAMETOOLONG));
    assert_eq!(check_scanned(b".", 1, false), Err(EACCES));
    // The kernel looks PATH_MAX bytes far for the terminator.
    assert!(NAME_MAX < PATH_MAX);
}

#[test]
fn no_attributes_gives_the_defaults() {
    assert_eq!(check_attr(None, false), Ok((10, 8192)));
    assert_eq!(check_attr(None, true), Ok((10, 8192)));
}

#[test]
fn attributes_of_zero_or_less_are_einval() {
    for (maxmsg, msgsize) in [(0, 64), (4, 0), (-1, 64), (4, -1)] {
        assert_eq!(check_attr(Some(&attr(maxmsg, msgsize)), true), Err(EINVAL), "{maxmsg} {msgsize}");
    }
}

#[test]
fn attributes_above_the_callers_cap_are_einval() {
    assert_eq!(check_attr(Some(&attr(10, 8192)), false), Ok((10, 8192)));
    assert_eq!(check_attr(Some(&attr(11, 64)), false), Err(EINVAL));
    assert_eq!(check_attr(Some(&attr(4, 8193)), false), Err(EINVAL));
    assert_eq!(check_attr(Some(&attr(65536, 16 << 20)), true), Ok((65536, 16 << 20)));
    assert_eq!(check_attr(Some(&attr(65537, 64)), true), Err(EINVAL));
    assert_eq!(check_attr(Some(&attr(4, (16 << 20) + 1)), true), Err(EINVAL));
}

#[test]
fn sends_check_priority_before_size() {
    assert_eq!(check_send(64, MQ_PRIO_MAX - 1, 64), Ok(()));
    assert_eq!(check_send(0, 0, 64), Ok(()));
    assert_eq!(check_send(64, MQ_PRIO_MAX, 64), Err(EINVAL));
    assert_eq!(check_send(65, 0, 64), Err(EMSGSIZE));
    assert_eq!(check_send(65, MQ_PRIO_MAX, 64), Err(EINVAL));
}

#[test]
fn a_receive_buffer_shorter_than_msgsize_is_emsgsize() {
    assert_eq!(check_receive(64, 64), Ok(()));
    assert_eq!(check_receive(4096, 64), Ok(()));
    assert_eq!(check_receive(63, 64), Err(EMSGSIZE));
}

#[test]
fn timeouts_are_checked_whole_and_first() {
    assert_eq!(check_timeout(0, 0), Ok(0));
    assert_eq!(check_timeout(1, 999_999_999), Ok(1_999_999_999));
    assert_eq!(check_timeout(-1, 0), Err(EINVAL));
    assert_eq!(check_timeout(1, -1), Err(EINVAL));
    assert_eq!(check_timeout(1, 1_000_000_000), Err(EINVAL));
    assert_eq!(check_timeout(i64::MAX, 999_999_999), Ok(u64::MAX));
}

#[test]
fn setattr_changes_only_o_nonblock() {
    let mut a = attr(99, 99);
    a.mq_curmsgs = 99;
    assert_eq!(check_setattr(&a), Ok(false));
    a.mq_flags = O_NONBLOCK;
    assert_eq!(check_setattr(&a), Ok(true));
    a.mq_flags = O_NONBLOCK | 0o2;
    assert_eq!(check_setattr(&a), Err(EINVAL));
}

#[test]
fn messages_leave_highest_priority_first_and_oldest_first_within_one() {
    let mut q = MessageStore::new(8);
    for (msg, prio) in [("a1", 1), ("b5", 5), ("c1", 1), ("d5", 5), ("e0", 0), ("f31", 31)] {
        q.push(prio, msg.as_bytes().to_vec()).unwrap();
    }
    assert_eq!(q.len(), 6);
    let mut order = Vec::new();
    while let Some((msg, prio)) = q.pop() {
        order.push(format!("{}@{prio}", String::from_utf8(msg).unwrap()));
    }
    assert_eq!(order, ["f31@31", "b5@5", "d5@5", "a1@1", "c1@1", "e0@0"]);
    assert!(q.is_empty());
}

#[test]
fn many_messages_of_one_priority_stay_in_order() {
    let mut q = MessageStore::new(1000);
    for i in 0..1000u32 {
        q.push(7, i.to_le_bytes().to_vec()).unwrap();
    }
    for i in 0..1000u32 {
        assert_eq!(q.pop(), Some((i.to_le_bytes().to_vec(), 7)));
    }
}

#[test]
fn a_full_queue_refuses_a_message_and_hands_it_back() {
    let mut q = MessageStore::new(2);
    q.push(0, b"1".to_vec()).unwrap();
    q.push(0, b"2".to_vec()).unwrap();
    assert!(q.is_full());
    assert_eq!(q.push(7, b"3".to_vec()), Err(Refused::Full(b"3".to_vec())));
    assert_eq!(q.len(), 2);
    assert_eq!(q.pop(), Some((b"1".to_vec(), 0)));
    assert!(!q.is_full());
    q.push(7, b"3".to_vec()).unwrap();
    assert_eq!(q.pop(), Some((b"3".to_vec(), 7)));
    assert_eq!(q.pop(), Some((b"2".to_vec(), 0)));
    assert_eq!(q.pop(), None);
}

/// POSIX mq_receive: when a message arrives and several receives wait, the one
/// that has waited longest gets it, whichever of them runs first.
#[test]
fn a_message_is_handed_to_the_receive_that_waited_longest() {
    let mut q = MessageStore::new(1);
    let first = q.start_waiting(Call::new(0)).unwrap();
    let second = q.start_waiting(Call::new(0)).unwrap();
    q.push(1, b"a".to_vec()).unwrap();
    assert_eq!(q.take_handed(second), None);
    // The second receive still waits, so another message passes a queue of
    // one, and it stays empty; the third is queued.
    assert!(q.is_awaited());
    q.push(5, b"b".to_vec()).unwrap();
    assert!(!q.is_awaited());
    q.push(9, b"c".to_vec()).unwrap();
    assert_eq!((q.handovers(), q.len(), q.is_full()), (2, 1, true));
    assert_eq!(q.take_handed(second), Some((b"b".to_vec(), 5)));
    assert_eq!(q.take_handed(first), Some((b"a".to_vec(), 1)));
    assert_eq!(q.take_handed(first), None);
    assert_eq!(q.pop(), Some((b"c".to_vec(), 9)));
    assert_eq!(q.pop(), None);
}

#[test]
fn a_receive_that_stops_waiting_is_handed_nothing() {
    let mut q = MessageStore::new(2);
    let gave_up = q.start_waiting(Call::new(0)).unwrap();
    let waits = q.start_waiting(Call::new(0)).unwrap();
    q.stop_waiting(gave_up);
    q.try_reserve_notification().unwrap();
    q.push_reserved(0, b"cookie".to_vec());
    q.push(0, b"sent".to_vec()).unwrap();
    assert_eq!((q.handovers(), q.len(), q.reserved()), (1, 1, 0));
    assert_eq!(q.take_handed(gave_up), None);
    assert_eq!(q.take_handed(waits), Some((b"cookie".to_vec(), 0)));
    assert_eq!(q.pop(), Some((b"sent".to_vec(), 0)));
}

/// POSIX mq_send, and `MessageStore`'s reserved places: a notification can
/// fill the queue past `maxmsg`, and then a message taken makes no place.
#[test]
fn a_waiting_send_gets_a_place_only_when_one_is_free() {
    let mut q = MessageStore::new(1);
    q.try_reserve_notification().unwrap();
    q.push(5, b"sent".to_vec()).unwrap();
    q.push_reserved(0, b"cookie".to_vec());
    let first = q.start_sending(Call::new(0), 0, b"a".to_vec(), (10, Kuid::stored(0))).unwrap();
    let gave_up = q.start_sending(Call::new(0), 0, b"b".to_vec(), (20, Kuid::stored(0))).unwrap();
    let last = q.start_sending(Call::new(0), 0, b"c".to_vec(), (30, Kuid::stored(0))).unwrap();
    assert_eq!(q.stop_sending(gave_up), Some(b"b".to_vec()));
    q.pop().unwrap();
    assert_eq!(q.admit(), None);
    q.pop().unwrap();
    assert_eq!(q.admit(), Some(Admitted { from: (10, Kuid::stored(0)), was_empty: true }));
    assert_eq!((q.is_sending(first), q.is_sending(last), q.len()), (false, true, 1));
    assert_eq!(q.stop_sending(first), None);
    // Room for one of them only, however often it is asked.
    assert_eq!(q.admit(), None);
    assert_eq!(q.pop(), Some((b"a".to_vec(), 0)));
    assert_eq!(q.admit(), Some(Admitted { from: (30, Kuid::stored(0)), was_empty: true }));
    assert_eq!((q.admissions(), q.passed()), (2, (4, 3)));
}

/// POSIX mq_receive with the Priority Scheduling option: the highest priority
/// goes first, by what it is when the message comes, and a call that left the
/// line is out of it.
#[test]
fn the_highest_priority_in_line_goes_first() {
    let mut q = MessageStore::new(1);
    let calls = [Call::new(0), Call::new(3), Call::new(0), Call::new(5)];
    let [first, second, third, left] = calls.clone().map(|call| q.start_waiting(call).unwrap());
    calls[2].rank.set(3);
    q.stop_waiting(left);
    for (prio, to) in [(1, second), (2, third), (3, first)] {
        assert_eq!(q.push(prio, vec![prio as u8]), Ok(false));
        assert_eq!(q.take_handed(to), Some((vec![prio as u8], prio)));
    }
}

/// POSIX mq_timedreceive and mq_timedsend: a call whose time ran out before a
/// message or a place came gets neither, whatever its priority, and also when
/// the clock was set back before its thread ran.
#[test]
fn a_call_whose_time_ran_out_is_passed_over() {
    let mut q = MessageStore::new(1);
    let late = Call::new(9);
    let receive = q.start_waiting(late.clone()).unwrap();
    assert!(q.is_awaited() && !q.was_too_late(receive));
    late.over.set(true);
    assert_eq!(q.push(0, b"1".to_vec()), Ok(true));
    late.over.set(false);
    assert_eq!((q.is_awaited(), q.was_too_late(receive), q.len()), (false, true, 1));
    q.stop_waiting(receive);

    let sends = [(late.clone(), b"2"), (Call::new(0), b"3")]
        .map(|(call, msg)| q.start_sending(call, 0, msg.to_vec(), (10, Kuid::stored(0))).unwrap());
    late.over.set(true);
    q.pop().unwrap();
    assert_eq!(q.admit(), Some(Admitted { from: (10, Kuid::stored(0)), was_empty: true }));
    assert_eq!(sends.map(|send| (q.is_sending(send), q.was_too_late(send))), [(true, true), (false, false)]);
    assert_eq!(q.pop(), Some((b"3".to_vec(), 0)));
    assert_eq!(q.admit(), None);
    assert_eq!(q.stop_sending(sends[0]), Some(b"2".to_vec()));
}

#[test]
fn a_name_already_in_the_table_is_not_inserted_again() {
    let mut table: NameTable<u32> = NameTable::new();
    assert_eq!(table.insert(b"a", 1), Ok(()));
    assert_eq!(table.insert(b"a", 2), Err((EINVAL, 2)));
    assert_eq!(table.get(b"a"), Some(&1));
}

#[test]
fn empty_messages_are_messages() {
    let mut q = MessageStore::new(1);
    q.push(3, Vec::new()).unwrap();
    assert_eq!(q.len(), 1);
    assert_eq!(q.pop(), Some((Vec::new(), 3)));
    assert!(q.is_empty());
}

#[test]
fn a_reserved_place_takes_a_message_past_maxmsg_without_allocating() {
    let mut q = MessageStore::new(1);
    q.try_reserve_notification().unwrap();
    q.try_reserve_notification().unwrap();
    q.push(0, b"sent".to_vec()).unwrap();
    assert!(q.is_full());
    assert_eq!(q.reserved(), 2);
    let expected_len = q.len() + 2;
    q.push_reserved(0, b"cookie-1".to_vec());
    q.push_reserved(0, b"cookie-2".to_vec());
    assert_eq!((q.len(), q.reserved()), (expected_len, 0));
    // A sent message still finds the queue full.
    assert_eq!(q.push(0, b"more".to_vec()), Err(Refused::Full(b"more".to_vec())));
    assert_eq!(q.bytes(), 4 + 8 + 8);
    assert_eq!(q.pop(), Some((b"sent".to_vec(), 0)));
    assert_eq!(q.pop(), Some((b"cookie-1".to_vec(), 0)));
}

#[test]
fn a_place_given_back_is_not_kept() {
    let mut q = MessageStore::new(4);
    q.try_reserve_notification().unwrap();
    q.unreserve();
    assert_eq!(q.reserved(), 0);
    q.unreserve();
    assert_eq!(q.reserved(), 0);
}

#[test]
fn the_name_table_lists_in_name_order() {
    let mut table: NameTable<u32> = NameTable::new();
    for (name, v) in [(&b"b"[..], 2), (b"a", 1), (b"c", 3)] {
        table.insert(name, v).unwrap();
    }
    let listed: Vec<_> = table.iter().map(|(n, v)| (n.to_vec(), *v)).collect();
    assert_eq!(listed, [(b"a".to_vec(), 1), (b"b".to_vec(), 2), (b"c".to_vec(), 3)]);
}

/// getrlimit(2), RLIMIT_MSGQUEUE: a queue counts for its messages at their
/// longest and for what the kernel keeps with each, so a queue of zero-length
/// or one-byte messages is not free either.
#[test]
fn a_queue_counts_for_all_that_it_can_hold() {
    let kept = |maxmsg: usize, msgsize: usize| {
        MessageStore::footprint(maxmsg, msgsize) - maxmsg as u64 * msgsize as u64
    };
    // A message's priority, its place in line, and where its bytes are.
    assert!(kept(1, 1) >= 4 + 8 + 24, "{}", kept(1, 1));
    // The same for each message, whatever its length.
    for (maxmsg, msgsize) in [(10, 8192), (65536, 1), (65536, 16 << 20)] {
        assert_eq!(kept(maxmsg, msgsize), maxmsg as u64 * kept(1, 1));
    }
    // The default limit is room for several queues of the default size.
    let (maxmsg, msgsize) = check_attr(None, false).unwrap();
    assert!(DEFAULT_MSGQUEUE_BYTES / MessageStore::footprint(maxmsg, msgsize) >= 8);
}

#[test]
fn the_charge_is_per_real_user_and_released_with_the_queue() {
    let mut u = Usage::new();
    let limit = 1000;
    assert_eq!(u.charge(Kuid::stored(5), 600, limit, false), Ok(()));
    assert_eq!(u.charge(Kuid::stored(5), 401, limit, false), Err(EMFILE));
    // Privilege does not lift RLIMIT_MSGQUEUE.
    assert_eq!(u.charge(Kuid::stored(5), 401, limit, true), Err(EMFILE));
    assert_eq!(u.charge(Kuid::stored(5), 400, limit, false), Ok(()));
    assert_eq!(u.charge(Kuid::stored(6), 1000, limit, false), Ok(()));
    assert_eq!(u.charged(Kuid::stored(5)), 1000);
    assert_eq!(u.queues(), 3);
    u.release(Kuid::stored(5), 600);
    assert_eq!(u.charged(Kuid::stored(5)), 400);
    assert_eq!(u.charge(Kuid::stored(5), u64::MAX, u64::MAX, false), Err(EMFILE));
    u.release(Kuid::stored(5), 400);
    u.release(Kuid::stored(6), 1000);
    assert_eq!((u.charged(Kuid::stored(5)), u.charged(Kuid::stored(6)), u.queues()), (0, 0, 0));
}

#[test]
fn queues_max_bounds_callers_without_privilege() {
    let mut u = Usage::new();
    for _ in 0..QUEUES_MAX {
        u.charge(Kuid::stored(1), 1, u64::MAX, false).unwrap();
    }
    assert_eq!(u.charge(Kuid::stored(2), 1, u64::MAX, false), Err(ENOSPC));
    assert_eq!(u.charge(Kuid::stored(0), 1, u64::MAX, true), Ok(()));
    u.release(Kuid::stored(0), 1);
    u.release(Kuid::stored(1), 1);
    assert_eq!(u.charge(Kuid::stored(2), 1, u64::MAX, false), Ok(()));
}

#[test]
fn the_name_table_finds_byte_names() {
    let mut t: NameTable<u32> = NameTable::new();
    for (i, name) in [b"b".as_slice(), b"\xff", b"a", b"ab"].into_iter().enumerate() {
        t.insert(name, i as u32).unwrap();
    }
    assert_eq!(t.get(b"\xff"), Some(&1));
    assert_eq!(t.get(b"a"), Some(&2));
    assert_eq!(t.get(b"ab"), Some(&3));
    assert_eq!(t.get(b"c"), None);
    assert_eq!(t.remove(b"a"), Some(2));
    assert_eq!(t.get(b"a"), None);
    assert_eq!(t.get(b"b"), Some(&0));
}
