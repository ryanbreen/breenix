//! The lock validator (E2.6a, docs/plans/e2-sleepable-contexts.md §4.2).
//!
//! Our own design. Lock ordering as a deadlock-avoidance rule is Havender's
//! "ordered resources" (IBM Systems Journal 7(2), 1968) and OSTEP's "Common
//! Concurrency Problems". This file has no kernel dependencies: the kernel
//! runs one [`Validator`] in testing builds (`sync`), and
//! `tools/sync-host-tests` drives this same code directly.
//!
//! Each lock has a class, the site that constructed it ([`Class`]). The
//! validator keeps, in fixed tables:
//!
//! * per class, whether it has been taken in hard IRQ and whether it has been
//!   held with interrupts enabled. A class with both can deadlock against its
//!   own interrupt handler on one CPU: [`Violation::IrqUnsafe`];
//! * each held-to-acquired edge between classes. An edge that closes a cycle
//!   can deadlock across CPUs: [`Violation::Cycle`];
//! * per context, the classes it holds ([`HeldStack`]). A spinning class held
//!   where the context may park, at `park::wait` or at a sleeping lock's
//!   acquisition, strands that CPU's contenders: [`Violation::SpinAcrossPark`].
//!
//! Each violation is a receipt in a fixed ring. The validator's code uses
//! only atomics on fixed tables and does not allocate, block or take a
//! lock, so it can run in interrupt context.
//!
//! An edge from a class to itself is not recorded. A class covers the locks
//! built at one site, and nesting two of them (two sockets, two ports) is
//! ordered by the caller, which the class cannot see.

use super::lock_core::Class;
use core::panic::Location;
use core::sync::atomic::{AtomicPtr, AtomicU16, AtomicU64, AtomicU8, Ordering};

/// The most classes the tables hold. Class 0 is the empty marker.
pub const CLASSES: usize = 512;
const WORDS: usize = CLASSES / 64;
/// The most locks one context's [`HeldStack`] holds.
pub const HELD_MAX: usize = 16;
/// Receipts kept; older ones are overwritten.
pub const RECEIPTS: usize = 64;

/// What kind of lock a class is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Spin,
    IrqSpin,
    Sleep,
}

impl Kind {
    const fn code(self) -> u16 {
        match self {
            Kind::Spin => 1,
            Kind::IrqSpin => 2,
            Kind::Sleep => 3,
        }
    }

    const fn spins(code: u16) -> bool {
        code == 1 || code == 2
    }
}

/// A rule the validator found broken.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Violation {
    /// Class `a` was taken in hard IRQ and also held with interrupts enabled.
    IrqUnsafe,
    /// The new edge `a -> b` closes a cycle: `b` already reaches `a`.
    Cycle,
    /// Spinning class `a` was held where the context may park: at the
    /// acquisition of sleeping class `b`, or at `park::wait` when `b` is 0.
    SpinAcrossPark,
    /// The class table is full; class `a` is 0 and the lock goes unchecked.
    ClassesFull,
    /// A context held more than [`HELD_MAX`] locks; `a` was not recorded.
    HeldFull,
    /// A blocking acquisition of sleeping class `a` was attempted in hard IRQ.
    SleepInHardIrq,
    /// Releasing IRQ spin class `a` restores IRQs with IRQ spin class `b` held.
    IrqRestoreWhileHeld,
}

impl Violation {
    const fn code(self) -> u64 {
        match self {
            Violation::IrqUnsafe => 1,
            Violation::Cycle => 2,
            Violation::SpinAcrossPark => 3,
            Violation::ClassesFull => 4,
            Violation::HeldFull => 5,
            Violation::SleepInHardIrq => 6,
            Violation::IrqRestoreWhileHeld => 7,
        }
    }

    const fn from_code(code: u64) -> Option<Self> {
        Some(match code {
            1 => Violation::IrqUnsafe,
            2 => Violation::Cycle,
            3 => Violation::SpinAcrossPark,
            4 => Violation::ClassesFull,
            5 => Violation::HeldFull,
            6 => Violation::SleepInHardIrq,
            7 => Violation::IrqRestoreWhileHeld,
            _ => return None,
        })
    }
}

/// One violation: which rule, the classes involved, and the call site (the
/// address of its `Location`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ValidatorReceipt {
    pub violation: Violation,
    pub a: u16,
    pub b: u16,
    pub site: u64,
}

// ---------------------------------------------------------------- held stacks

/// A held entry: the class in bits 0-11, its kind's code in bits 12-13.
const ID_MASK: u16 = 0x0fff;
const KIND_SHIFT: u16 = 12;
/// A slot released out of order, below the top.
const HOLE: u16 = 0xffff;

/// The locks one context holds, in acquisition order.
///
/// Its writers are its own context and interrupts nested on top of it,
/// whose acquisitions are released before they return. A push reserves its
/// slot before it writes it, and only a hole is trimmed, never a reserved
/// slot not yet written, so a nested push and release cannot lose an entry.
/// claim-lint:ok: tools/sync-host-tests/src/tests.rs an_out_of_order_release_keeps_the_held_stack checks the trim.
pub struct HeldStack {
    len: AtomicU8,
    entries: [AtomicU16; HELD_MAX],
}

impl Default for HeldStack {
    fn default() -> Self {
        Self::new()
    }
}

impl HeldStack {
    pub const fn new() -> Self {
        Self { len: AtomicU8::new(0), entries: [const { AtomicU16::new(0) }; HELD_MAX] }
    }

    fn push(&self, entry: u16) -> bool {
        let index = self.len.fetch_add(1, Ordering::Relaxed) as usize;
        if index >= HELD_MAX {
            self.len.fetch_sub(1, Ordering::Relaxed);
            return false;
        }
        self.entries[index].store(entry, Ordering::Relaxed);
        true
    }

    /// Remove the newest entry of class `id`. False when this stack holds
    /// no entry of it.
    fn remove(&self, id: u16) -> bool {
        let len = (self.len.load(Ordering::Relaxed) as usize).min(HELD_MAX);
        let Some(index) = (0..len).rev().find(|&i| {
            let entry = self.entries[i].load(Ordering::Relaxed);
            entry != HOLE && entry & ID_MASK == id
        }) else {
            return false;
        };
        if index + 1 != len {
            self.entries[index].store(HOLE, Ordering::Relaxed);
            return true;
        }
        self.entries[index].store(0, Ordering::Relaxed);
        let mut top = index;
        while self.len.compare_exchange(top as u8 + 1, top as u8, Ordering::Relaxed, Ordering::Relaxed).is_ok() {
            if top == 0 || self.entries[top - 1].load(Ordering::Relaxed) != HOLE {
                break;
            }
            top -= 1;
            self.entries[top].store(0, Ordering::Relaxed);
        }
        true
    }

    fn for_each(&self, mut f: impl FnMut(u16, u16)) {
        let len = (self.len.load(Ordering::Relaxed) as usize).min(HELD_MAX);
        for slot in &self.entries[..len] {
            let entry = slot.load(Ordering::Relaxed);
            if entry != 0 && entry != HOLE {
                f(entry & ID_MASK, entry >> KIND_SHIFT);
            }
        }
    }

    fn last_irq_spin(&self) -> Option<u16> {
        let mut last = None;
        self.for_each(|id, kind| {
            if kind == Kind::IrqSpin.code() {
                last = Some(id);
            }
        });
        last
    }

    /// How many locks this context holds.
    pub fn depth(&self) -> usize {
        let mut n = 0;
        self.for_each(|_, _| n += 1);
        n
    }
}

/// The stacks of the acquiring context. Spinning locks keep their holder on
/// its CPU, so they go on the CPU's stack; a sleeping lock's holder may sleep
/// and move, so it goes on the thread's. Interrupt context passes no thread
/// stack: it does not run under the interrupted thread's sleeping locks.
#[derive(Clone, Copy)]
pub struct Held<'a> {
    pub cpu: &'a HeldStack,
    pub thread: Option<&'a HeldStack>,
    /// Searched on release, for a lock taken on another stack (before
    /// per-CPU init, say) and released here.
    pub fallback: Option<&'a HeldStack>,
}

impl<'a> Held<'a> {
    fn target(self, kind: Kind) -> &'a HeldStack {
        match (kind, self.thread) {
            (Kind::Sleep, Some(thread)) => thread,
            _ => self.cpu,
        }
    }

    fn for_each(self, mut f: impl FnMut(u16, u16)) {
        self.cpu.for_each(&mut f);
        if let Some(thread) = self.thread {
            thread.for_each(&mut f);
        }
    }
}

/// The facts of one acquisition.
#[derive(Clone, Copy, Debug)]
pub struct Acquisition {
    pub kind: Kind,
    /// Taken in hard IRQ context.
    pub hardirq: bool,
    /// Held with interrupts enabled (false for an `IrqSpinLock`, which masks).
    pub irqs_on: bool,
    /// The call site, for receipts.
    pub site: u64,
}

// ------------------------------------------------------------------ validator

const IN_IRQ: u8 = 1;
const IRQS_ON: u8 = 2;
const REPORTED: u8 = 4;
const PARK_REPORTED: u8 = 8;

struct Slot {
    stamp: AtomicU64,
    site: AtomicU64,
    what: AtomicU64,
}

/// The validator's tables. Fixed size; `const`-constructible for a static.
pub struct Validator {
    sites: [AtomicPtr<Location<'static>>; CLASSES],
    usage: [AtomicU8; CLASSES],
    /// `edges[a]` bit `b`: `b` was acquired while `a` was held.
    edges: [[AtomicU64; WORDS]; CLASSES],
    full_reported: AtomicU8,
    written: AtomicU64,
    ring: [Slot; RECEIPTS],
}

impl Default for Validator {
    fn default() -> Self {
        Self::new()
    }
}

fn same_site(a: &Location<'_>, b: &Location<'_>) -> bool {
    core::ptr::eq(a, b) || (a.line() == b.line() && a.column() == b.column() && a.file() == b.file())
}

fn site_hash(site: &Location<'_>) -> usize {
    let file = site.file().as_bytes();
    let mut h = (site.line() as usize).wrapping_mul(31).wrapping_add(site.column() as usize);
    for &b in file.iter().rev().take(16) {
        h = h.wrapping_mul(131).wrapping_add(b as usize);
    }
    h
}

impl Validator {
    pub const fn new() -> Self {
        Self {
            sites: [const { AtomicPtr::new(core::ptr::null_mut()) }; CLASSES],
            usage: [const { AtomicU8::new(0) }; CLASSES],
            edges: [const { [const { AtomicU64::new(0) }; WORDS] }; CLASSES],
            full_reported: AtomicU8::new(0),
            written: AtomicU64::new(0),
            ring: [const { Slot { stamp: AtomicU64::new(0), site: AtomicU64::new(0), what: AtomicU64::new(0) } };
                RECEIPTS],
        }
    }

    /// `Some(index)` for the class, registering it on first use, or the
    /// empty option once the table is full.
    pub fn class_id(&self, class: &Class) -> Option<u16> {
        let cached = class.cached_id();
        if cached != 0 {
            return Some(cached);
        }
        let site = class.site();
        let mut index = 1 + site_hash(site) % (CLASSES - 1);
        for _ in 1..CLASSES {
            let mut current = self.sites[index].load(Ordering::Acquire);
            if current.is_null() {
                let mine = site as *const Location<'static> as *mut Location<'static>;
                match self.sites[index].compare_exchange(
                    core::ptr::null_mut(),
                    mine,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                ) {
                    Ok(_) => current = mine,
                    Err(other) => current = other,
                }
            }
            // SAFETY: only `&'static Location`s are stored.
            if same_site(unsafe { &*current }, site) {
                class.cache_id(index as u16);
                return Some(index as u16);
            }
            index = if index + 1 == CLASSES { 1 } else { index + 1 };
        }
        if self.full_reported.swap(1, Ordering::Relaxed) == 0 {
            self.record(Violation::ClassesFull, 0, 0, site as *const Location<'static> as u64);
        }
        None
    }

    /// The construction site of class `id`.
    pub fn class_site(&self, id: u16) -> Option<&'static Location<'static>> {
        let ptr = self.sites.get(id as usize)?.load(Ordering::Acquire);
        // SAFETY: only `&'static Location`s are stored.
        (!ptr.is_null()).then(|| unsafe { &*ptr })
    }

    /// Whether `b` was ever acquired while `a` was held.
    pub fn has_edge(&self, a: u16, b: u16) -> bool {
        let (a, b) = (a as usize, b as usize);
        a < CLASSES && b < CLASSES && self.edges[a][b / 64].load(Ordering::Relaxed) & (1 << (b % 64)) != 0
    }

    /// Whether `to` is reachable from `from` through recorded edges.
    fn reaches(&self, from: u16, to: u16) -> bool {
        let mut seen = [0u64; WORDS];
        let mut frontier = [0u64; WORDS];
        frontier[from as usize / 64] |= 1 << (from % 64);
        seen[from as usize / 64] |= 1 << (from % 64);
        loop {
            let Some(word) = frontier.iter().position(|&w| w != 0) else {
                return false;
            };
            let bit = frontier[word].trailing_zeros() as usize;
            frontier[word] &= !(1 << bit);
            let node = word * 64 + bit;
            if node == to as usize {
                return true;
            }
            for (w, row) in self.edges[node].iter().enumerate() {
                let next = row.load(Ordering::Relaxed) & !seen[w];
                seen[w] |= next;
                frontier[w] |= next;
            }
        }
    }

    /// A lock of `class` was acquired by the context that `held` describes.
    pub fn acquire(&self, held: Held<'_>, class: &Class, acquisition: Acquisition) {
        let Some(id) = self.class_id(class) else {
            return;
        };
        let site = acquisition.site;
        let flag = if acquisition.hardirq {
            IN_IRQ
        } else if acquisition.irqs_on {
            IRQS_ON
        } else {
            0
        };
        if flag != 0 {
            let before = self.usage[id as usize].fetch_or(flag, Ordering::Relaxed);
            let now = before | flag;
            if now & (IN_IRQ | IRQS_ON) == IN_IRQ | IRQS_ON && before & REPORTED == 0 {
                let before = self.usage[id as usize].fetch_or(REPORTED, Ordering::Relaxed);
                if before & REPORTED == 0 {
                    self.record(Violation::IrqUnsafe, id, 0, site);
                }
            }
        }
        held.for_each(|holder, kind| {
            if acquisition.kind == Kind::Sleep && Kind::spins(kind) {
                self.spin_across_park(holder, id, site);
            }
            if holder == id {
                return;
            }
            let (word, bit) = (id as usize / 64, 1u64 << (id % 64));
            let before = self.edges[holder as usize][word].fetch_or(bit, Ordering::Relaxed);
            if before & bit == 0 && self.reaches(id, holder) {
                self.record(Violation::Cycle, holder, id, site);
            }
        });
        if !held.target(acquisition.kind).push(id | acquisition.kind.code() << KIND_SHIFT) {
            self.record(Violation::HeldFull, id, 0, site);
        }
    }

    /// A lock of `class` is being released by the context `held` describes.
    pub fn release(&self, held: Held<'_>, class: &Class, kind: Kind) {
        let id = class.cached_id();
        if id == 0 {
            return;
        }
        let target = held.target(kind);
        if target.remove(id) {
            return;
        }
        for stack in [Some(held.cpu), held.thread, held.fallback].into_iter().flatten() {
            if !core::ptr::eq(stack, target) && stack.remove(id) {
                return;
            }
        }
    }

    /// Record a rejected blocking call before it touches the sleeping lock.
    pub fn sleep_in_hardirq(&self, class: &Class, site: &'static Location<'static>) {
        let id = self.class_id(class).unwrap_or(0);
        self.record(Violation::SleepInHardIrq, id, 0, site as *const Location<'static> as u64);
    }

    /// After removing the releasing guard, check whether restoring its saved
    /// state will unmask interrupts while another IRQ guard is still held.
    pub fn irq_restore(&self, held: Held<'_>, class: &Class) {
        if let Some(inner) = held.cpu.last_irq_spin().or_else(|| held.fallback.and_then(HeldStack::last_irq_spin)) {
            self.record(Violation::IrqRestoreWhileHeld, class.cached_id(), inner, class.site() as *const Location<'static> as u64);
        }
    }

    /// The context is about to park (`park::wait`): a spinning class it
    /// holds is a violation.
    pub fn park(&self, held: Held<'_>, site: u64) {
        held.for_each(|holder, kind| {
            if Kind::spins(kind) {
                self.spin_across_park(holder, 0, site);
            }
        });
    }

    /// One receipt per spinning class, so a hot path does not flood the ring.
    fn spin_across_park(&self, holder: u16, parker: u16, site: u64) {
        if self.usage[holder as usize].fetch_or(PARK_REPORTED, Ordering::Relaxed) & PARK_REPORTED == 0 {
            self.record(Violation::SpinAcrossPark, holder, parker, site);
        }
    }

    fn record(&self, violation: Violation, a: u16, b: u16, site: u64) {
        let index = self.written.fetch_add(1, Ordering::Relaxed);
        let slot = &self.ring[(index % RECEIPTS as u64) as usize];
        slot.stamp.store(0, Ordering::Release);
        slot.site.store(site, Ordering::Relaxed);
        slot.what.store(violation.code() | (a as u64) << 16 | (b as u64) << 32, Ordering::Relaxed);
        slot.stamp.store(index + 1, Ordering::Release);
    }

    /// How many receipts were ever recorded.
    pub fn written(&self) -> u64 {
        self.written.load(Ordering::Acquire)
    }

    /// Copy the newest receipts into `out`, newest first. Returns the count.
    pub fn receipts(&self, out: &mut [ValidatorReceipt]) -> usize {
        let written = self.written();
        let mut n = 0;
        let mut index = written;
        while n < out.len() && index > 0 && written - index < RECEIPTS as u64 {
            index -= 1;
            let slot = &self.ring[(index % RECEIPTS as u64) as usize];
            if slot.stamp.load(Ordering::Acquire) != index + 1 {
                continue;
            }
            let what = slot.what.load(Ordering::Relaxed);
            let site = slot.site.load(Ordering::Relaxed);
            let Some(violation) = Violation::from_code(what & 0xffff) else {
                continue;
            };
            if slot.stamp.load(Ordering::Acquire) == index + 1 {
                out[n] = ValidatorReceipt { violation, a: (what >> 16) as u16, b: (what >> 32) as u16, site };
                n += 1;
            }
        }
        n
    }
}
