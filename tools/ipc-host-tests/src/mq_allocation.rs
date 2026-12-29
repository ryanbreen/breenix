// The syscall and queue admission are compiled from their production bodies.
// Sending and receiving are too. Only scheduler and process access, the
// notification's delivery, and the unused descriptor I/O methods are stubbed.
use crate::fs::attrs::{Kgid, Kuid};
use crate::allocation::with_budget;
use crate::fs::notify::Acted;
use crate::fs::permissions::Credentials;
use crate::ipc::fd::{status_flags, FdKind, FileDescriptor};
use crate::ipc::object::IpcFile;
use crate::irq_safe_mutex::IrqSafeMutex;
use crate::mq_store::{self as store, MessageStore, MqAttr, NameTable, Refused, Sender, Usage, Waiter};
use crate::process::{self, Dirs, Ids, Manager, Process};
use crate::task::waitqueue::WaitQueue;
use crate::syscall::errno::{EACCES, EAGAIN, EEXIST, EINVAL, ENOENT, ENOMEM, EPERM, ESRCH, ETIMEDOUT, RESTART_CALL};
use crate::wait::{wait_on, IpcDeadline, Moment, WaitEnd};
use std::sync::{
    atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering},
    Arc,
};

/// The initial IPC namespace's names.
pub struct Ipc;

impl Ipc {
    pub fn queues(&self) -> &'static IrqSafeMutex<admission::QueueNames> {
        &admission::MQ_NAMES
    }
}

pub fn initial() -> Ipc {
    Ipc
}

#[derive(Debug)]
pub struct Registration;

fn realtime_ns() -> i64 {
    0
}

std::thread_local! {
    static TOLD: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn notify_arrival(_: Registration, _: Sender) {
    TOLD.set(TOLD.get() + 1);
}

/// A counter. What `COUNTED` holds runs as another thread would, right after
/// the next addition.
pub struct AtomicU64(std::sync::atomic::AtomicU64);

std::thread_local! {
    static COUNTED: std::cell::Cell<Option<Box<dyn FnOnce()>>> = const { std::cell::Cell::new(None) };
}

#[allow(dead_code)]
impl AtomicU64 {
    pub const fn new(value: u64) -> Self {
        Self(std::sync::atomic::AtomicU64::new(value))
    }
    pub fn load(&self, order: Ordering) -> u64 {
        self.0.load(order)
    }
    pub fn store(&self, value: u64, order: Ordering) {
        self.0.store(value, order);
    }
    pub fn fetch_add(&self, value: u64, order: Ordering) -> u64 {
        let was = self.0.fetch_add(value, order);
        if let Some(other) = COUNTED.take() {
            other();
        }
        was
    }
}

// The descriptor's reads and writes are outside this fixture.
#[allow(dead_code)]
mod admission {
    use super::*;
    include!(concat!(env!("OUT_DIR"), "/mq_admission.rs"));

    impl IpcFile for MqFile {
        fn as_any(&self) -> &dyn core::any::Any {
            self
        }
        fn fill_stat(&self, _: &mut crate::syscall::fs::Stat) {}
        fn read(&self, _: u64, _: usize) -> Result<u64, u64> {
            unreachable!()
        }
        fn write(&self, _: &[u8], _: bool) -> Result<u64, u64> {
            unreachable!()
        }
    }

    /// MQ_NAMES and MQ_USAGE are shared by the tests of this module.
    static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn caller_process() -> Process {
        Process {
            cred: Ids { uid: crate::fs::attrs::Kuid::stored(42), gid: crate::fs::attrs::Kgid::stored(42), ..Ids::root() },
            pid_ns: Default::default(),
            cwd: Dirs { umask: 0 },
            limits: process::limits::Limits,
            fd_table: crate::fd::FdTable::empty(),
            namespaces: process::Namespaces,
        }
    }

    // The /dev/mqueue listing, compiled from its production body.
    mod directory {
        use super::*;
        use crate::devfs_entries::MQUEUE_DIRECTORY_INO;
        use crate::ipc::object::DirentBatch;
        use crate::syscall::fs::Stat;
        use std::sync::atomic::AtomicU64;

        fn fill_directory(_: &mut Stat) {}

        include!(concat!(env!("OUT_DIR"), "/mq_directory.rs"));

        /// getdents(2) lists no ENOMEM, so listing /dev/mqueue must not
        /// allocate: with a budget of 0 allocations it still returns the 3
        /// records `.`, `..` and the one queue, then 0 at the end.
        #[test]
        fn listing_the_queues_allocates_nothing() {
            let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
            *MQ_NAMES.lock() = NameTable::new();
            *MQ_USAGE.lock() = Usage::new();
            process::MANAGER.set(Some(Manager(caller_process())));
            let name = b"listed-without-memory";
            calls::open_descriptor(name, O_CREAT | O_EXCL | O_RDWR, 0o600, None, O_RDWR, &mut Acted::new(0)).unwrap();
            let dir = MqDirectory { position: AtomicU64::new(0) };
            let mut bytes = [0u8; 4096];
            let listed = with_budget(0, || dir.getdents(bytes.as_mut_ptr() as u64, bytes.len()));
            let n = listed.expect("getdents with no memory") as usize;
            let records = &bytes[..n];
            let has = |name: &[u8]| records.windows(name.len()).any(|w| w == name);
            assert!(has(b".\0") && has(b"..\0") && has(b"listed-without-memory\0"), "{records:?}");
            let end = with_budget(0, || dir.getdents(bytes.as_mut_ptr() as u64, bytes.len()));
            assert_eq!(end, Ok(0));
            unlink(name, &Credentials::current(false).unwrap()).unwrap();
            process::MANAGER.set(None);
        }
    }

    fn queue(maxmsg: usize) -> Arc<MessageQueue> {
        MQ_USAGE.lock().charge(Kuid::stored(42), 0, u64::MAX, true).unwrap();
        Arc::new(MessageQueue::new(maxmsg, 64, 0o600, Kuid::stored(0), Kgid::stored(0), (Kuid::stored(42), 0), Arc::default()))
    }

    const SENDER: Sender = (1, Kuid::ROOT);
    const AT_ONCE: IpcDeadline = IpcDeadline::Never;

    /// POSIX mq_receive and mq_notify: a message that arrives on an empty
    /// queue goes to a receive that waits there, and then notifies nobody. A
    /// receive that comes before the waiting one has run finds an empty queue.
    #[test]
    fn a_message_a_receive_waited_for_goes_to_no_later_receive() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        // The second time, the message comes as the wait's time runs out.
        for deadline in [IpcDeadline::Never, IpcDeadline::Monotonic(50)] {
            crate::time::MONO.set(0);
            let queue = queue(1);
            queue.inner.lock().notify = Some(Registration);
            TOLD.set(0);
            let others = queue.clone();
            *queue.receivers.asleep.lock() = Some(Box::new(move || {
                assert_eq!(others.send(b"first".to_vec(), 0, true, &AT_ONCE, SENDER), Ok(()));
                assert_eq!(others.receive(true, &AT_ONCE), Err(EAGAIN as u64));
                // The queue is still empty, so another message fits, and it
                // is the one that notifies.
                assert_eq!(TOLD.get(), 0);
                assert_eq!(others.send(b"second".to_vec(), 9, true, &AT_ONCE, SENDER), Ok(()));
                assert_eq!(TOLD.get(), 1);
            }));
            assert_eq!(queue.receive(false, &deadline), Ok((b"first".to_vec(), 0)));
            assert_eq!(queue.receive(true, &AT_ONCE), Ok((b"second".to_vec(), 9)));
        }
    }

    /// POSIX mq_receive: the message goes to the receive that has waited
    /// longest, though one that came later runs again first.
    #[test]
    fn a_message_goes_to_no_receive_that_waited_less() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        crate::time::MONO.set(0);
        let queue = queue(1);
        let later = queue.clone();
        *queue.receivers.asleep.lock() = Some(Box::new(move || {
            let sender = later.clone();
            *later.receivers.asleep.lock() = Some(Box::new(move || {
                assert_eq!(sender.send(b"m".to_vec(), 3, true, &AT_ONCE, SENDER), Ok(()));
            }));
            assert_eq!(later.receive(false, &IpcDeadline::Monotonic(50)), Err(ETIMEDOUT as u64));
        }));
        assert_eq!(queue.receive(false, &IpcDeadline::Never), Ok((b"m".to_vec(), 3)));
    }

    /// POSIX mq_receive: of the receives that wait, the message goes to the one
    /// whose thread has the highest priority, though another waited longer, and
    /// though the priority was given while it waited.
    #[test]
    fn a_message_goes_to_the_waiting_receive_of_the_highest_priority() {
        use crate::task::scheduler::{as_thread, set_ranks};
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        crate::time::MONO.set(0);
        let queue = queue(1);
        let urgent = queue.clone();
        *queue.receivers.asleep.lock() = Some(Box::new(move || {
            let sender = urgent.clone();
            *urgent.receivers.asleep.lock() = Some(Box::new(move || {
                set_ranks(&[(2, 50)]);
                assert_eq!(sender.send(b"1".to_vec(), 0, true, &AT_ONCE, SENDER), Ok(()));
                assert_eq!(sender.send(b"2".to_vec(), 9, true, &AT_ONCE, SENDER), Ok(()));
            }));
            let got = as_thread(2, || urgent.receive(false, &IpcDeadline::Monotonic(50)));
            assert_eq!(got, Ok((b"1".to_vec(), 0)));
        }));
        let got = queue.receive(false, &IpcDeadline::Never);
        set_ranks(&[]);
        assert_eq!(got, Ok((b"2".to_vec(), 9)));
    }

    /// Calls that wait until the same moment are all in time for a message or a
    /// place, or all too late: the clock moves on between two looks at it, so one
    /// look decides for all of them. Else the first in line could lose its turn to
    /// a call whose time ends with its own.
    #[test]
    fn one_look_at_the_clock_decides_for_every_waiting_call() {
        use crate::task::scheduler::{as_thread, set_ranks};
        use crate::time::{MONO, MONO_STEP};
        const UNTIL: IpcDeadline = IpcDeadline::Monotonic(50);
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        /// What another thread does just before the deadline.
        fn just_in_time(act: impl FnOnce()) {
            MONO.set(49);
            MONO_STEP.set(1);
            act();
            MONO_STEP.set(0);
        }

        MONO.set(0);
        let queue = queue(1);
        let urgent = queue.clone();
        *queue.receivers.asleep.lock() = Some(Box::new(move || {
            let sender = urgent.clone();
            *urgent.receivers.asleep.lock() = Some(Box::new(move || {
                set_ranks(&[(2, 50)]);
                just_in_time(|| assert_eq!(sender.send(b"1".to_vec(), 0, true, &AT_ONCE, SENDER), Ok(())));
            }));
            assert_eq!(as_thread(2, || urgent.receive(false, &UNTIL)), Ok((b"1".to_vec(), 0)));
        }));
        assert_eq!(queue.receive(false, &UNTIL), Err(ETIMEDOUT as u64));

        MONO.set(0);
        set_ranks(&[]);
        assert_eq!(queue.send(b"2".to_vec(), 0, true, &AT_ONCE, SENDER), Ok(()));
        let urgent = queue.clone();
        *queue.senders.asleep.lock() = Some(Box::new(move || {
            let receiver = urgent.clone();
            *urgent.senders.asleep.lock() = Some(Box::new(move || {
                set_ranks(&[(2, 50)]);
                just_in_time(|| assert_eq!(receiver.receive(true, &AT_ONCE), Ok((b"2".to_vec(), 0))));
            }));
            assert_eq!(as_thread(2, || urgent.send(b"4".to_vec(), 0, false, &UNTIL, SENDER)), Ok(()));
        }));
        let sent = queue.send(b"3".to_vec(), 0, false, &UNTIL, SENDER);
        set_ranks(&[]);
        assert_eq!(sent, Err(ETIMEDOUT as u64));
        assert_eq!(queue.receive(true, &AT_ONCE), Ok((b"4".to_vec(), 0)));
    }

    /// The priorities compared are those of one moment. Here both fall while a
    /// send compares them, and the second receive's is the higher one before and
    /// after.
    #[test]
    fn priorities_that_change_meanwhile_are_not_mixed() {
        use crate::task::scheduler::{as_thread, set_ranks, set_ranks_after_a_look};
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        crate::time::MONO.set(0);
        let queue = queue(1);
        let urgent = queue.clone();
        *queue.receivers.asleep.lock() = Some(Box::new(move || {
            let sender = urgent.clone();
            *urgent.receivers.asleep.lock() = Some(Box::new(move || {
                set_ranks(&[(1, 20), (2, 30)]);
                set_ranks_after_a_look(&[(1, 5), (2, 10)]);
                assert_eq!(sender.send(b"1".to_vec(), 0, true, &AT_ONCE, SENDER), Ok(()));
                assert_eq!(sender.send(b"2".to_vec(), 0, true, &AT_ONCE, SENDER), Ok(()));
            }));
            let got = as_thread(2, || urgent.receive(false, &IpcDeadline::Monotonic(99)));
            assert_eq!(got, Ok((b"1".to_vec(), 0)));
        }));
        let got = queue.receive(false, &IpcDeadline::Never);
        set_ranks(&[]);
        assert_eq!(got, Ok((b"2".to_vec(), 0)));
    }

    /// POSIX mq_send: the place a receive makes goes to the send that has waited
    /// longest, though one that came later runs again first, and one that did
    /// not wait asks before either.
    #[test]
    fn a_place_goes_to_no_send_that_waited_less() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        crate::time::MONO.set(0);
        let queue = queue(1);
        assert_eq!(queue.send(b"1".to_vec(), 0, true, &AT_ONCE, SENDER), Ok(()));
        let later = queue.clone();
        *queue.senders.asleep.lock() = Some(Box::new(move || {
            let others = later.clone();
            *later.senders.asleep.lock() = Some(Box::new(move || {
                assert_eq!(others.receive(true, &AT_ONCE), Ok((b"1".to_vec(), 0)));
                assert_eq!(others.send(b"4".to_vec(), 0, true, &AT_ONCE, SENDER), Err(EAGAIN as u64));
            }));
            let sent = later.send(b"3".to_vec(), 0, false, &IpcDeadline::Monotonic(50), SENDER);
            assert_eq!(sent, Err(ETIMEDOUT as u64));
        }));
        assert_eq!(queue.send(b"2".to_vec(), 0, false, &IpcDeadline::Never, SENDER), Ok(()));
        assert_eq!(queue.receive(true, &AT_ONCE), Ok((b"2".to_vec(), 0)));
        assert_eq!(queue.receive(true, &AT_ONCE), Err(EAGAIN as u64));
    }

    /// POSIX mq_send: of the sends that wait, the place goes to the one whose
    /// thread has the highest priority. The message's own priority is another
    /// matter: it orders the messages once they are queued.
    #[test]
    fn a_place_goes_to_the_waiting_send_of_the_highest_priority() {
        use crate::task::scheduler::{as_thread, set_ranks};
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        crate::time::MONO.set(0);
        let queue = queue(1);
        assert_eq!(queue.send(b"1".to_vec(), 0, true, &AT_ONCE, SENDER), Ok(()));
        let urgent = queue.clone();
        *queue.senders.asleep.lock() = Some(Box::new(move || {
            let others = urgent.clone();
            *urgent.senders.asleep.lock() = Some(Box::new(move || {
                set_ranks(&[(2, 50)]);
                assert_eq!(others.receive(true, &AT_ONCE), Ok((b"1".to_vec(), 0)));
            }));
            let sent = as_thread(2, || urgent.send(b"3".to_vec(), 0, false, &IpcDeadline::Never, SENDER));
            assert_eq!(sent, Ok(()));
        }));
        let sent = queue.send(b"2".to_vec(), 9, false, &IpcDeadline::Monotonic(50), SENDER);
        set_ranks(&[]);
        assert_eq!(sent, Err(ETIMEDOUT as u64));
        assert_eq!(queue.receive(true, &AT_ONCE), Ok((b"3".to_vec(), 0)));
        assert_eq!(queue.receive(true, &AT_ONCE), Err(EAGAIN as u64));
    }

    /// mq_notify(3): a waiting send's message that a receive lets in arrives on
    /// an empty queue when there was no other, and notifies. Both changes count
    /// for epoll, though the queue is as long as before.
    #[test]
    fn a_message_let_in_by_a_receive_notifies_as_any_other() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        crate::time::MONO.set(0);
        let queue = queue(1);
        assert_eq!(queue.send(b"1".to_vec(), 0, true, &AT_ONCE, SENDER), Ok(()));
        queue.inner.lock().notify = Some(Registration);
        TOLD.set(0);
        let others = queue.clone();
        *queue.senders.asleep.lock() = Some(Box::new(move || {
            assert_eq!(others.receive(true, &AT_ONCE), Ok((b"1".to_vec(), 0)));
        }));
        assert_eq!(queue.send(b"2".to_vec(), 0, false, &IpcDeadline::Never, SENDER), Ok(()));
        assert_eq!(TOLD.get(), 1);
        let changes = (queue.arrivals.load(Ordering::Relaxed), queue.departures.load(Ordering::Relaxed));
        assert_eq!((changes, queue.depth.load(Ordering::Relaxed)), ((2, 1), 1));
    }

    /// mq_receive(3): a buffer of mq_msgsize bytes is enough for each message, so
    /// a queue of shorter messages takes no SIGEV_THREAD cookie.
    #[test]
    fn a_cookie_goes_only_to_a_queue_whose_messages_can_hold_it() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let cookie = [7; COOKIE_LEN];
        for msgsize in [1, COOKIE_LEN - 1] {
            MQ_USAGE.lock().charge(Kuid::stored(42), 0, u64::MAX, true).unwrap();
            let short = Arc::new(MessageQueue::new(1, msgsize, 0o600, Kuid::stored(0), Kgid::stored(0), (Kuid::stored(42), 0), Arc::default()));
            assert_eq!(Delivery::new(short, &cookie).err(), Some(EINVAL as u64));
        }
        MQ_USAGE.lock().charge(Kuid::stored(42), 0, u64::MAX, true).unwrap();
        let queue = Arc::new(MessageQueue::new(1, COOKIE_LEN, 0o600, Kuid::stored(0), Kgid::stored(0), (Kuid::stored(42), 0), Arc::default()));
        Delivery::new(queue.clone(), &cookie).unwrap().send(NOTIFIED, false);
        let (message, _) = queue.receive(true, &AT_ONCE).unwrap();
        assert_eq!(message, [&cookie[..COOKIE_LEN - 1], &[NOTIFIED]].concat());
    }

    /// An EPOLLET look reads the change counts and then the readiness, so
    /// whoever sees a count move must find the queue as that change left it.
    #[test]
    fn a_change_is_counted_only_once_poll_can_see_it() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let queue = queue(1);
        let looks = Arc::new(AtomicUsize::new(0));
        let look = |depth: usize| {
            let (queue, looks) = (queue.clone(), looks.clone());
            COUNTED.set(Some(Box::new(move || {
                assert_eq!(queue.depth.load(Ordering::Acquire), depth);
                looks.fetch_add(1, Ordering::Relaxed);
            })));
        };
        look(1);
        assert_eq!(queue.send(b"m".to_vec(), 0, true, &AT_ONCE, SENDER), Ok(()));
        look(0);
        assert_eq!(queue.receive(true, &AT_ONCE), Ok((b"m".to_vec(), 0)));
        assert_eq!(looks.load(Ordering::Relaxed), 2);
    }

    /// POSIX mq_timedreceive: a receive that gave up waits no more, so the next
    /// message is queued and notifies.
    #[test]
    fn a_message_after_a_receive_gave_up_is_queued() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        crate::time::MONO.set(0);
        let queue = queue(1);
        queue.inner.lock().notify = Some(Registration);
        TOLD.set(0);
        assert_eq!(queue.receive(false, &IpcDeadline::Monotonic(50)), Err(ETIMEDOUT as u64));
        assert_eq!(queue.send(b"m".to_vec(), 0, true, &AT_ONCE, SENDER), Ok(()));
        assert_eq!(TOLD.get(), 1);
        assert_eq!(queue.receive(true, &AT_ONCE), Ok((b"m".to_vec(), 0)));
    }

    /// POSIX mq_timedsend: the wait ends when the time runs out, whenever the
    /// thread runs next. A place made after that goes to a send that still
    /// waits, or stays free.
    #[test]
    fn a_place_made_after_a_sends_deadline_is_not_for_it() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        for another_waits in [true, false] {
            crate::time::MONO.set(0);
            let queue = queue(1);
            assert_eq!(queue.send(b"1".to_vec(), 0, true, &AT_ONCE, SENDER), Ok(()));
            let others = queue.clone();
            let receiver = queue.clone();
            let late = move || {
                crate::time::MONO.set(50);
                assert_eq!(receiver.receive(true, &AT_ONCE), Ok((b"1".to_vec(), 0)));
            };
            *queue.senders.asleep.lock() = Some(Box::new(move || {
                if another_waits {
                    *others.senders.asleep.lock() = Some(Box::new(late));
                    assert_eq!(others.send(b"3".to_vec(), 0, false, &IpcDeadline::Monotonic(99), SENDER), Ok(()));
                } else {
                    late();
                }
            }));
            let sent = queue.send(b"2".to_vec(), 9, false, &IpcDeadline::Monotonic(50), SENDER);
            assert_eq!(sent, Err(ETIMEDOUT as u64));
            let left = if another_waits { Ok((b"3".to_vec(), 0)) } else { Err(EAGAIN as u64) };
            assert_eq!(queue.receive(true, &AT_ONCE), left);
        }
    }

    /// POSIX mq_timedreceive: the same for a message that comes after a receive's
    /// time ran out. With no other receive it is queued, and notifies.
    #[test]
    fn a_message_after_a_receives_deadline_is_not_for_it() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        for another_waits in [true, false] {
            crate::time::MONO.set(0);
            let queue = queue(1);
            queue.inner.lock().notify = Some(Registration);
            TOLD.set(0);
            let others = queue.clone();
            let sender = queue.clone();
            let late = move || {
                crate::time::MONO.set(50);
                assert_eq!(sender.send(b"m".to_vec(), 0, true, &AT_ONCE, SENDER), Ok(()));
            };
            *queue.receivers.asleep.lock() = Some(Box::new(move || {
                if another_waits {
                    *others.receivers.asleep.lock() = Some(Box::new(late));
                    assert_eq!(others.receive(false, &IpcDeadline::Monotonic(99)), Ok((b"m".to_vec(), 0)));
                } else {
                    late();
                }
            }));
            assert_eq!(queue.receive(false, &IpcDeadline::Monotonic(50)), Err(ETIMEDOUT as u64));
            assert_eq!(TOLD.get(), usize::from(!another_waits));
            let left = if another_waits { Err(EAGAIN as u64) } else { Ok((b"m".to_vec(), 0)) };
            assert_eq!(queue.receive(true, &AT_ONCE), left);
        }
    }

    /// signal(7): a handler installed with SA_RESTART makes the call go on, and a
    /// call that goes on finds the messages and places that came meanwhile. So one
    /// whose time has run out ends with ETIMEDOUT, whatever woke it: made again, it
    /// would take what came after its deadline.
    #[test]
    fn a_signal_does_not_restart_a_call_whose_time_ran_out() {
        use crate::syscall::errno::EINTR;
        use crate::time::REAL;
        const UNTIL: IpcDeadline = IpcDeadline::Realtime(50);
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        crate::time::MONO.set(0);
        let queue = queue(1);
        for (signal, woken_at, error) in [
            (RESTART_CALL, 49, RESTART_CALL),
            (RESTART_CALL, 50, ETIMEDOUT),
            (EINTR, 49, EINTR),
        ] {
            for line in [&queue.receivers, &queue.senders] {
                line.interrupted.set(true);
                line.error.set(signal);
                line.realtime_after.set(Some(woken_at));
            }
            REAL.set(0);
            assert_eq!(queue.receive(false, &UNTIL), Err(error as u64), "receive, {signal} at {woken_at}");
            REAL.set(0);
            assert_eq!(queue.send(b"1".to_vec(), 0, true, &AT_ONCE, SENDER), Ok(()));
            let sent = queue.send(b"2".to_vec(), 0, false, &UNTIL, SENDER);
            assert_eq!(sent, Err(error as u64), "send, {signal} at {woken_at}");
            assert_eq!(queue.receive(true, &AT_ONCE), Ok((b"1".to_vec(), 0)));
            assert_eq!(queue.receive(true, &AT_ONCE), Err(EAGAIN as u64));
        }

        // The clock is set back after the message that the call was too late for.
        queue.receivers.error.set(RESTART_CALL);
        queue.receivers.realtime_after.set(Some(0));
        let sender = queue.clone();
        *queue.receivers.asleep.lock() = Some(Box::new(move || {
            REAL.set(50);
            assert_eq!(sender.send(b"3".to_vec(), 0, true, &AT_ONCE, SENDER), Ok(()));
        }));
        assert_eq!(queue.receive(false, &UNTIL), Err(ETIMEDOUT as u64));
        assert_eq!(queue.receive(true, &AT_ONCE), Ok((b"3".to_vec(), 0)));
        REAL.set(0);
    }

    /// POSIX mq_timedsend: ETIMEDOUT only when no room was made before the
    /// deadline, though the sender may run again only after it.
    #[test]
    fn a_send_given_room_before_its_deadline_succeeds_after_it() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        crate::time::MONO.set(0);
        let queue = queue(1);
        let changes = || (queue.arrivals.load(Ordering::Relaxed), queue.departures.load(Ordering::Relaxed));
        assert_eq!(queue.send(b"1".to_vec(), 0, true, &AT_ONCE, SENDER), Ok(()));
        let others = queue.clone();
        *queue.senders.asleep.lock() = Some(Box::new(move || {
            assert_eq!(others.receive(true, &AT_ONCE), Ok((b"1".to_vec(), 0)));
        }));
        assert_eq!(queue.send(b"2".to_vec(), 0, false, &IpcDeadline::Monotonic(50), SENDER), Ok(()));
        assert_eq!(changes(), (2, 1));
        assert_eq!(
            queue.send(b"3".to_vec(), 0, false, &IpcDeadline::Monotonic(100), SENDER),
            Err(ETIMEDOUT as u64)
        );
        assert_eq!(queue.receive(true, &AT_ONCE), Ok((b"2".to_vec(), 0)));
    }

    #[test]
    fn failed_mq_open_never_links_a_queue_or_consumes_a_descriptor() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let name = b"alloc-sweep";
        let mut failures = 0;
        let mut violations = Vec::new();
        for n in 0..16 {
            *MQ_NAMES.lock() = NameTable::new();
            *MQ_USAGE.lock() = Usage::new();
            process::MANAGER.set(Some(Manager(caller_process())));
            let opened = with_budget(n, || {
                calls::open_descriptor(name, O_CREAT | O_EXCL | O_RDWR, 0o600, None, O_RDWR, &mut Acted::new(0))
            });
            match opened {
                Err(error) => {
                    if MQ_NAMES.lock().get(name).is_some() {
                        violations.push((n, "left a linked name", error));
                        unlink(name, &Credentials::current(false).unwrap()).unwrap();
                    }
                    assert_eq!(MQ_USAGE.lock().queues(), 0);
                    assert_eq!(MQ_USAGE.lock().charged(Kuid::stored(42)), 0);
                    process::with_process_manager(|m| {
                        assert_eq!(m.0.fd_table.open_fd_count(), 0);
                        let fd = m.0.fd_table.try_reserve_slot().unwrap();
                        assert_eq!(fd, 0);
                        m.0.fd_table.release_reserved(fd);
                    })
                    .unwrap();
                    if error != ENOMEM as u64 {
                        violations.push((n, "wrong errno", error));
                    }
                    failures += 1;
                }
                Ok(fd) => {
                    assert_eq!(fd, 0);
                    assert!(MQ_NAMES.lock().get(name).is_some());
                    unlink(name, &Credentials::current(false).unwrap()).unwrap();
                    process::MANAGER.set(None);
                    assert_eq!(MQ_USAGE.lock().queues(), 0);
                    break;
                }
            }
        }
        assert!(violations.is_empty(), "{violations:?}");
        assert!(
            (5..16).contains(&failures),
            "failed allocations before success: {failures}"
        );
    }
}
