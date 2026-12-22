//! How a nice value shares a processor among SCHED_OTHER and SCHED_BATCH
//! threads.
//!
//! sched(7) gives a factor of 1.25 for each unit of difference between two
//! threads' nice values. Threads of one rank take a CPU in turn, and each runs
//! until its quantum ends, so two CPU-bound threads sharing a CPU get it in the
//! ratio of their quanta. A thread's quantum is `BASE_TICKS * 1.25^-nice`,
//! rounded to whole timer ticks and kept between 1 tick and `MAX_TICKS`: nice
//! 9 to 19 get one tick, and nice -20 to -11 get `MAX_TICKS`. Between those
//! bounds the ratio is sched(7)'s within rounding; past them it stays at 10.
//!
//! A CPU also reschedules for reasons other than the end of a quantum: a
//! timer deadline falls due, or a thread wakes. A turn ends at its quantum,
//! not at such a reschedule (`keeps_turn`), or the CPU would divide evenly
//! whatever the quanta.

/// The threads of a SCHED_OTHER or SCHED_BATCH thread's rank queued on its
/// CPU, as `keeps_turn` sees them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rivals {
    /// No thread of its rank is queued.
    None,
    /// At least one queued thread of its rank has another nice value: the
    /// threads of its rank on the CPU are mixed.
    OtherNice,
    /// Threads of its rank are queued, each at its nice value.
    SameNice,
}

/// The rivals of a thread whose rank and nice value are `mine`, among the
/// threads queued on its CPU, given as theirs (no value for a thread
/// whose turns its nice value does not set). One queued thread at another
/// nice value makes them `OtherNice` whatever else is queued, so a peer at
/// the thread's own nice value does not cost it its weighted share.
pub fn rivals(mine: (u8, i8), queued: impl Iterator<Item = Option<(u8, i8)>>) -> Rivals {
    let mut found = Rivals::None;
    for (rank, nice) in queued.flatten() {
        if rank == mine.0 {
            if nice != mine.1 {
                return Rivals::OtherNice;
            }
            found = Rivals::SameNice;
        }
    }
    found
}

/// Whether a SCHED_OTHER or SCHED_BATCH thread switched out while it can
/// still run keeps its turn: it goes back to the head of its rank and keeps
/// its CPU while no queued thread ranks above it. It does while it has run
/// fewer than `quantum` ticks of the turn and its rivals on that CPU are
/// `Rivals::OtherNice`, unless it yielded. In a mixed queue each thread of
/// the rank then runs its whole quantum, so each gets its weighted share.
///
/// Otherwise the turn ends at the reschedule, as a turn did before nice set
/// a quantum: threads of the rank that share one nice value take turns
/// there while no thread at another nice value is queued, so a thread woken
/// among them is not held back for a CPU-bound peer's whole quantum (their
/// shares are equal either way), and a CPU with no rival queued still looks
/// for work queued on its peers.
pub fn keeps_turn(used: u64, quantum: u32, yielded: bool, rivals: Rivals) -> bool {
    !yielded && rivals == Rivals::OtherNice && used < u64::from(quantum)
}

/// The quantum at nice 0, in timer ticks: the timer interrupts' own
/// `TIME_QUANTUM`.
pub const BASE_TICKS: u32 = 10;

/// The longest quantum, at nice -11 and below: ten times nice 0's, which keeps
/// a CPU-bound thread at nice -20 from holding a CPU for more than that.
pub const MAX_TICKS: u32 = 10 * BASE_TICKS;

/// Quanta for nice -20 to 19, in that order.
const TABLE: [u32; 40] = table();

/// The quantum, in timer ticks, of a SCHED_OTHER or SCHED_BATCH thread at
/// `nice` (clamped to -20..=19).
pub fn ticks(nice: i8) -> u32 {
    TABLE[(nice.clamp(-20, 19) as i32 + 20) as usize]
}

const fn table() -> [u32; 40] {
    let mut out = [0u32; 40];
    let mut i = 0;
    while i < 40 {
        let nice = i as i32 - 20;
        // BASE * (4/5)^nice for nice >= 0 and BASE * (5/4)^-nice below it,
        // rounded half up: (2 * BASE * num + den) / (2 * den).
        let (num, den) = if nice >= 0 {
            (4u64.pow(nice as u32), 5u64.pow(nice as u32))
        } else {
            (5u64.pow((-nice) as u32), 4u64.pow((-nice) as u32))
        };
        let q = (2 * BASE_TICKS as u64 * num + den) / (2 * den);
        out[i] = if q < 1 {
            1
        } else if q > MAX_TICKS as u64 {
            MAX_TICKS
        } else {
            q as u32
        };
        i += 1;
    }
    out
}
