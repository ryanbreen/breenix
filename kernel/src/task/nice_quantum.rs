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
