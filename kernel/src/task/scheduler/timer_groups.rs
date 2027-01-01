//! The processes whose interval or POSIX timers are armed, expired by any CPU
//! without a scheduler lock (#1649).
//!
//! The scheduler kept them in a list under its lock, and the pass that expired
//! them took the whole scheduler, every run-queue lock included, so a CPU
//! stopped in that pass stopped scheduling everywhere. Each armed group now
//! sits in a slot of a table that holds a reference to it: a timer syscall
//! claims a free slot, any CPU's pass reads the slots, and a group
//! whose timers are all disarmed is dropped from the table, and its reference
//! released once no pass can still be reading it (`rq::Pin`). An expiry is
//! claimed by the timer's own lock, which the pass only tries, so two passes
//! never deliver one expiry twice. The threads a signal may go to are found
//! through the thread index, and woken under their owners' locks or held for
//! them (`rq::notify_or_hold`).
//!
//! A pass runs with interrupts masked, and programs decide how many groups are
//! armed and how many threads each has. So a group knows one of its threads
//! (`IntervalTimers::member`), which is asked first and spares most groups a
//! look through the index, and a pass that has done `PASS_WORK` leaves the
//! rest of the table to the next one, a tick later.

use super::rq;
use crate::signal::constants::sig_mask;
use crate::signal::{IntervalTimers, ThreadSignals};
use crate::task::thread::CpuAccount;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicPtr, AtomicU64, AtomicU8, AtomicUsize, Ordering};

const SLOTS: usize = 512;

/// What one pass does at most, counted in entries read: of the table, of the
/// thread index, and `GROUP_WORK` for each armed group and `TIMER_WORK` for
/// each of its POSIX timers, armed or not: a visit looks through them all that
/// many times. That is 512 groups with an interval timer each.
const PASS_WORK: usize = 32 * 1024;
const GROUP_WORK: usize = 64;
const TIMER_WORK: usize = 4;
/// Groups whose references one pass releases at most.
const RELEASE_BATCH: usize = 64;

/// Slot states: free; being filled or emptied; holding an armed group; and
/// holding a group dropped from the table whose reference a pass may still
/// read.
const FREE: u8 = 0;
const CLAIMED: u8 = 1;
const LIVE: u8 = 2;
const RETIRED: u8 = 3;

struct Group {
    state: AtomicU8,
    /// A reference to the group's timers (`Arc::into_raw`), and to the CPU
    /// account they count.
    timers: AtomicPtr<IntervalTimers>,
    account: AtomicPtr<CpuAccount>,
}

impl Group {
    const EMPTY: Self = Self {
        state: AtomicU8::new(FREE),
        timers: AtomicPtr::new(core::ptr::null_mut()),
        account: AtomicPtr::new(core::ptr::null_mut()),
    };
}

static GROUPS: [Group; SLOTS] = [const { Group::EMPTY }; SLOTS];
/// More slots, `SLOTS` at a time, allocated in this order by the timer system
/// call that found the others taken, and kept.
static MORE: [spin::Once<Vec<Group>>; 63] = [const { spin::Once::new() }; 63];

fn slot(at: usize) -> Option<&'static Group> {
    match at / SLOTS {
        0 => GROUPS.get(at),
        more => MORE.get(more - 1)?.get()?.get(at % SLOTS),
    }
}

fn slots() -> impl Iterator<Item = &'static Group> {
    (0..).map_while(slot)
}

/// Allocate the next `SLOTS` slots. False without memory, or with every one of
/// `MORE` allocated.
fn grow() -> bool {
    MORE.iter().find(|more| !more.is_completed()).is_some_and(|more| {
        more.try_call_once(|| {
            let mut groups = Vec::new();
            groups.try_reserve_exact(SLOTS)?;
            groups.resize_with(SLOTS, || Group::EMPTY);
            Ok::<_, alloc::collections::TryReserveError>(groups)
        })
        .is_ok()
    })
}

/// Raised by every registration once its slot is live: a pass that read the
/// count before a registration raised it asks for another pass rather than
/// publish a check that misses the newly armed timer, and a pass that read it
/// after sees the slot live.
static REGISTRATIONS: AtomicU64 = AtomicU64::new(0);

/// The round of passes over the table that is under way: the slot its next
/// pass starts at, 0 between two rounds; the earliest check that its groups
/// have asked for; and the registrations it began with.
static ROUND_AT: AtomicUsize = AtomicUsize::new(0);
static ROUND_NEXT: AtomicU64 = AtomicU64::new(u64::MAX);
static ROUND_REGISTRATIONS: AtomicU64 = AtomicU64::new(0);

/// The monotonic time a pass started at, 0 when none runs: one CPU runs the
/// pass at a time, unless the one running it has not finished within
/// `PASS_TAKEOVER_NS`, as when its vCPU stopped mid-pass. A pass is safe to
/// run beside another: each expiry is claimed by its timer's lock.
static PASS_STARTED: AtomicU64 = AtomicU64::new(0);
const PASS_TAKEOVER_NS: u64 = 2_000_000;

/// Give `timers`, which count `account`, a slot, arm one of them with `change`,
/// and ask for a pass by the time of the group's next check.
/// None without memory for a slot. Nothing has changed then, so nothing has to
/// be undone, which could cancel what another thread of the process armed.
///
/// `arming` keeps the group active, and so in its slot, until the timer is
/// armed. It is raised before the slot reads in `listed`, which orders it
/// against a pass retiring the slot (`expire`): either `listed` sees the slot
/// retired and claims another, or the pass sees the group active and keeps it.
/// The count and the check are sequentially consistent with the pass's two
/// reads of the count and its publication of the check, so a pass that
/// missed this timer either reads the raised count after publishing, or
/// publishes before this check is asked for.
pub(super) fn arm<T>(
    timers: &Arc<IntervalTimers>,
    account: &Arc<CpuAccount>,
    change: impl FnOnce() -> T,
) -> Option<T> {
    timers.arming.fetch_add(1, Ordering::SeqCst);
    let slotted = loop {
        if list(timers, account) {
            break true;
        }
        if !grow() {
            break false;
        }
    };
    let changed = slotted.then(change);
    timers.arming.fetch_sub(1, Ordering::Release);
    let now = crate::signal::monotonic_nanos();
    let tick = now.saturating_add(super::TICK_NS);
    let next = next_check(timers, tick).max(1);
    REGISTRATIONS.fetch_add(1, Ordering::SeqCst);
    // 0 asks for a pass at the next tick.
    let _ = super::SIGNAL_TIMERS_NEXT.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |asked| {
        (next < if asked == 0 { tick } else { asked }).then_some(next)
    });
    arm_check();
    changed
}

/// When the group's timers are to be looked at next, no later than at `tick` while one
/// of them counts CPU time.
fn next_check(timers: &IntervalTimers, tick: u64) -> u64 {
    let real = timers.real.deadline_micros().map_or(u64::MAX, |micros| micros.saturating_mul(1000));
    let counts = timers.virtual_timer.is_active() || timers.prof.is_active();
    real.min(if counts { tick } else { u64::MAX })
        .min(timers.posix.next_check_ns(&crate::signal::timers::Now::read(0)))
}

/// Set this CPU's timer for the next check, if that is near and no other CPU's is.
fn arm_check() {
    crate::arch_without_interrupts(|| {
        let cpu = super::current_cpu_id_raw();
        if cpu < super::MAX_CPUS {
            super::arm_own_deadline(cpu);
        }
    });
}

/// List the timers of a process that calls exec, which has nothing to return an
/// error to and holds locks: only in the slots there are. The group of a
/// process that has armed a timer is listed already.
pub(super) fn register_in_place(timers: &Arc<IntervalTimers>, account: &Arc<CpuAccount>) {
    if timers.is_active() {
        list(timers, account);
    }
    request_check();
}

/// Whether the group has a slot, after claiming one if it had none.
fn list(timers: &Arc<IntervalTimers>, account: &Arc<CpuAccount>) -> bool {
    core::sync::atomic::fence(Ordering::SeqCst);
    listed(timers) || claim(timers, account)
}

/// A newly armed timer or a wall change can invalidate an in-flight pass.
pub(super) fn request_check() {
    REGISTRATIONS.fetch_add(1, Ordering::SeqCst);
    super::SIGNAL_TIMERS_NEXT.store(0, Ordering::SeqCst);
}

fn listed(timers: &Arc<IntervalTimers>) -> bool {
    let address = Arc::as_ptr(timers) as *mut IntervalTimers;
    slots()
        .any(|group| group.state.load(Ordering::Acquire) == LIVE && group.timers.load(Ordering::Acquire) == address)
}

/// Put `timers` in a free slot. Two registrations of one group can race to
/// two slots; a pass then visits it twice, which claims nothing twice.
fn claim(timers: &Arc<IntervalTimers>, account: &Arc<CpuAccount>) -> bool {
    for group in slots() {
        if group.state.load(Ordering::Relaxed) != FREE
            || group
                .state
                .compare_exchange(FREE, CLAIMED, Ordering::AcqRel, Ordering::Relaxed)
                .is_err()
        {
            continue;
        }
        group.timers.store(Arc::into_raw(timers.clone()) as *mut IntervalTimers, Ordering::Release);
        group.account.store(Arc::into_raw(account.clone()) as *mut CpuAccount, Ordering::Release);
        group.state.store(LIVE, Ordering::Release);
        return true;
    }
    false
}

/// Release the references of the groups dropped from the table, once no pin
/// is held: no pass can still read them.
fn release_retired() {
    for group in slots().filter(|group| group.state.load(Ordering::Acquire) == RETIRED).take(RELEASE_BATCH) {
        if !rq::unpinned() {
            continue;
        }
        if group
            .state
            .compare_exchange(RETIRED, CLAIMED, Ordering::AcqRel, Ordering::Relaxed)
            .is_err()
        {
            continue;
        }
        let timers = group.timers.swap(core::ptr::null_mut(), Ordering::AcqRel);
        let account = group.account.swap(core::ptr::null_mut(), Ordering::AcqRel);
        // SAFETY: the slot held one reference to each, taken by `claim`, and
        // no pass reads them any more.
        unsafe {
            drop(Arc::from_raw(timers));
            drop(Arc::from_raw(account));
        }
        group.state.store(FREE, Ordering::Release);
    }
}

/// Expire the due timers of the groups that this pass reaches, and publish the
/// next check: the earliest that any group asked for once a round has reached
/// every slot, and the next tick until then. No scheduler lock is held;
/// interrupts are masked.
pub(super) fn expire() {
    let now = crate::signal::monotonic_nanos();
    let mine = now.max(1);
    let started = PASS_STARTED.load(Ordering::Acquire);
    if started != 0 && now.saturating_sub(started) <= PASS_TAKEOVER_NS {
        return;
    }
    if PASS_STARTED.compare_exchange(started, mine, Ordering::AcqRel, Ordering::Acquire).is_err() {
        return;
    }
    super::SIGNAL_PASS_REQUESTED.store(false, Ordering::Release);
    let mut at = ROUND_AT.load(Ordering::Relaxed);
    if at == 0 {
        ROUND_REGISTRATIONS.store(REGISTRATIONS.load(Ordering::SeqCst), Ordering::SeqCst);
        ROUND_NEXT.store(u64::MAX, Ordering::Relaxed);
    }
    release_retired();
    crate::signal::timers::retry_job_control();
    let tick = now.saturating_add(super::TICK_NS);
    let (complete, next) = {
        let pin = rq::Pin::new();
        let mut pass = Pass {
            pin: &pin,
            wall: crate::signal::monotonic_micros(),
            tick,
            next: ROUND_NEXT.load(Ordering::Relaxed),
            charged: false,
            work: 0,
        };
        let complete = loop {
            let Some(group) = slot(at) else {
                break true;
            };
            if pass.work >= PASS_WORK {
                break false;
            }
            pass.work += 1;
            at += 1;
            if group.state.load(Ordering::Acquire) == LIVE {
                pass.expire_group(group);
            }
        };
        (complete, pass.next)
    };
    if PASS_STARTED.load(Ordering::Acquire) == mine {
        ROUND_AT.store(if complete { 0 } else { at }, Ordering::Relaxed);
        ROUND_NEXT.store(next, Ordering::Relaxed);
        super::SIGNAL_TIMERS_NEXT.store(if complete { next } else { tick }, Ordering::SeqCst);
        if complete && REGISTRATIONS.load(Ordering::SeqCst) != ROUND_REGISTRATIONS.load(Ordering::SeqCst) {
            super::SIGNAL_TIMERS_NEXT.store(0, Ordering::SeqCst);
        }
        // Whoever had the same check before may have given it up since.
        super::SIGNAL_TIMERS_ARMED.store(u64::MAX, Ordering::Relaxed);
        arm_check();
    }
    // Another CPU took over from a pass that was stopped for long: what the
    // two published may mix, so ask for a round that begins after both.
    if PASS_STARTED.compare_exchange(mine, 0, Ordering::AcqRel, Ordering::Relaxed).is_err() {
        request_check();
    }
}

/// A thread of a group, by ID, with its signal state.
type Member<'a> = (u64, &'a ThreadSignals);

/// Wake the thread when it takes one of the signals of `mask` or waits to be told
/// of one.
fn wake((tid, signals): Member, mask: u64) {
    if (signals.accepts() | signals.told()) & mask != 0 {
        rq::notify_or_hold(tid, &[rq::Notice::Signal, rq::Notice::ChildExit]);
    }
}

/// Which thread of a group a signal sent to its process goes to: the first
/// that does not block the signal or waits for it, else the first.
struct Recipients<'a> {
    pin: &'a rq::Pin,
    group: usize,
    first: Member<'a>,
    /// For each signal, the first thread that accepts it, once the first
    /// thread of all has turned one down.
    accepting: Option<[Option<Member<'a>>; 64]>,
    /// The signals that were asked for.
    sent: u64,
    work: usize,
}

impl<'a> Recipients<'a> {
    fn of(&mut self, sig: u32) -> Member<'a> {
        let mask = sig_mask(sig);
        self.sent |= mask;
        if self.first.1.accepts() & mask != 0 {
            return self.first;
        }
        if self.accepting.is_none() {
            let mut accepting = [None; 64];
            let mut missing = !0u64;
            self.work += rq::each_of_group(self.pin, self.group, |tid, signals| {
                let mut new = signals.accepts() & missing;
                missing &= !new;
                while new != 0 {
                    accepting[new.trailing_zeros() as usize] = Some((tid, signals));
                    new &= new - 1;
                }
            });
            self.accepting = Some(accepting);
        }
        let found = self.accepting.as_ref().and_then(|found| *found.get(mask.trailing_zeros() as usize)?);
        found.unwrap_or(self.first)
    }

    /// Wake the threads that wait to be told of what was sent to the process, which
    /// is pending now, whoever takes it.
    fn tell(&mut self) {
        let sent = self.sent;
        if sent != 0 && crate::signal::types::any_waits_to_be_told() {
            self.work += rq::each_of_group(self.pin, self.group, |tid, signals| {
                wake((tid, signals), signals.told() & sent);
            });
        }
    }
}

struct Pass<'a> {
    pin: &'a rq::Pin,
    wall: u64,
    /// When the next tick is due.
    tick: u64,
    next: u64,
    /// The running threads' CPU time is in their accounts.
    charged: bool,
    work: usize,
}

impl<'a> Pass<'a> {
    fn expire_group(&mut self, slot: &'a Group) {
        // SAFETY: a live slot holds a reference to both, which is released
        // only after the slot is retired and no pin is held.
        let (timers, account) = unsafe {
            (
                &*slot.timers.load(Ordering::Acquire),
                &*slot.account.load(Ordering::Acquire),
            )
        };
        self.work += GROUP_WORK + timers.posix.count() * TIMER_WORK;
        let group = timers as *const IntervalTimers as usize;
        // A process whose every thread has exited keeps its row until it is
        // reaped, but its timers stop.
        let first = self.member(timers, group);
        if first.is_none() {
            timers.disarm_all();
        }
        if !timers.is_active() {
            if slot.state.compare_exchange(LIVE, RETIRED, Ordering::AcqRel, Ordering::Relaxed).is_err() {
                return;
            }
            // A system call that arms a timer since the check above may have
            // found this slot while it was still live (`arm`): it stays live
            // then. The pin held here keeps `release_retired` from freeing it
            // meanwhile.
            core::sync::atomic::fence(Ordering::SeqCst);
            if !timers.is_active()
                || slot.state.compare_exchange(RETIRED, LIVE, Ordering::AcqRel, Ordering::Relaxed).is_err()
            {
                return;
            }
        }
        // A timer counting CPU time reads the account its threads are charged
        // to, so the threads running on any CPU are charged first.
        let counts_cpu = timers.virtual_timer.is_active() || timers.prof.is_active() || timers.posix.counts_cpu();
        if counts_cpu && !self.charged {
            rq::charge_running();
            self.charged = true;
        }
        if let Some(first) = first {
            let mut recipients = Recipients { pin: self.pin, group, first, accepting: None, sent: 0, work: 0 };
            let (user_ns, system_ns) = account.split_ns();
            expire_posix(timers, &mut recipients, user_ns.saturating_add(system_ns));
            let user = user_ns / 1000;
            let system = system_ns / 1000;
            let pending = [
                (timers.real.expire(self.wall), crate::signal::constants::SIGALRM),
                (timers.virtual_timer.expire(user), crate::signal::constants::SIGVTALRM),
                (timers.prof.expire(user.saturating_add(system)), crate::signal::constants::SIGPROF),
            ];
            for (expired, sig) in pending {
                if expired {
                    let recipient = recipients.of(sig);
                    recipient.1.timer_pending.fetch_or(sig_mask(sig), Ordering::Release);
                    wake(recipient, sig_mask(sig));
                }
            }
            recipients.tell();
            self.work += recipients.work;
        }
        self.next = self.next.min(next_check(timers, self.tick));
    }

    /// A thread of the group that has not terminated: the one it knows, else
    /// the first in the index, which it then knows.
    fn member(&mut self, timers: &IntervalTimers, group: usize) -> Option<Member<'a>> {
        let known = timers.member.load(Ordering::Relaxed);
        if let Some(signals) = self.pin.member(group, known) {
            return Some((known, signals));
        }
        let mut first = None;
        self.work += rq::each_of_group(self.pin, group, |tid, signals| {
            first.get_or_insert((tid, signals));
        });
        timers.member.store(first.map_or(0, |(tid, _)| tid), Ordering::Relaxed);
        first
    }
}

/// Expire a group's POSIX timers, given its process's CPU time. Each newly
/// generated signal goes to the thread SIGEV_THREAD_ID names, or to the one
/// that `recipients` has for it. The threads a signal became due for are woken
/// if they have it unblocked or wait for it.
fn expire_posix(timers: &IntervalTimers, recipients: &mut Recipients, process_cpu: u64) {
    if !timers.posix.is_active() {
        return;
    }
    let (pin, group) = (recipients.pin, recipients.group);
    let mut only = None;
    let mut several = false;
    let now = crate::signal::timers::Now::read(process_cpu);
    let due = timers.posix.expire(&now, |thread, sig| {
        let recipient = match thread {
            Some(tid) => (tid, pin.member(group, tid)?),
            None => recipients.of(sig),
        };
        several |= only.is_some_and(|(tid, _)| tid != recipient.0);
        only = Some(recipient);
        Some(recipient.1)
    });
    let wake_due = |member: Member| wake(member, member.1.posix_pending.load(Ordering::Acquire));
    if due && several {
        recipients.work += rq::each_of_group(pin, group, |tid, signals| wake_due((tid, signals)));
    } else if let Some(member) = only.filter(|_| due) {
        wake_due(member);
    }
}
