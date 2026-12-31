//! The TSC rate the processor states, and the rule that accepts it against a
//! measurement. Pure arithmetic over CPUID values, kept apart from `timer` so
//! the host executes it (`tests/x86_tsc_rate.rs`).
//!
//! Sources, from the Intel SDM vol. 2A (CPUID leaves 15H and 16H) and vol. 3B
//! ("Determining the Processor Base Frequency"):
//!
//! - Leaf 15H gives the TSC-to-core-crystal ratio EBX/EAX and, in ECX, the
//!   crystal frequency in Hz. With ECX nonzero the TSC rate is
//!   `ECX * EBX / EAX`.
//! - With ECX 0 the crystal is not enumerated. Leaf 16H EAX then gives the
//!   processor base frequency in MHz. It is only a candidate TSC rate:
//!   invariant TSC alone does not establish equality to this frequency.
//!
//! Neither is trusted alone: `choose` takes a stated rate only when it agrees
//! with the rate the PIT measured, so a hypervisor or a part whose leaves do
//! not describe its TSC falls back to the measurement.

/// The most a stated rate and the PIT measurement may differ by, in parts per
/// million, for the stated rate to be taken. The PIT must agree within
/// 200 ppm; hardware observations belong in private evidence.
pub const AGREEMENT_PPM: u64 = 200;

/// CPUID values the stated rate is derived from. A leaf the processor does not
/// implement (above `max_leaf`) is read as 0.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Leaves {
    pub max_leaf: u32,
    /// Leaf 15H EAX, EBX, ECX.
    pub ratio_denominator: u32,
    pub ratio_numerator: u32,
    pub crystal_hz: u32,
    /// Leaf 16H EAX bits 15:0.
    pub base_mhz: u32,
}

/// A TSC rate the processor states, and which leaf stated it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stated {
    pub hz: u64,
    pub source: &'static str,
}

/// The TSC rate leaves 15H and 16H state, if they state one.
pub fn stated(leaves: Leaves) -> Option<Stated> {
    if leaves.max_leaf >= 0x15
        && leaves.ratio_denominator != 0
        && leaves.ratio_numerator != 0
        && leaves.crystal_hz != 0
    {
        let hz = u64::from(leaves.crystal_hz) * u64::from(leaves.ratio_numerator)
            / u64::from(leaves.ratio_denominator);
        return Some(Stated { hz, source: "cpuid-15h" });
    }
    let base = leaves.base_mhz & 0xffff;
    if leaves.max_leaf >= 0x16 && base != 0 {
        return Some(Stated {
            hz: u64::from(base) * 1_000_000,
            source: "cpuid-16h",
        });
    }
    None
}

/// How far apart two rates are, in parts per million of `reference`.
pub fn ppm_apart(rate: u64, reference: u64) -> u64 {
    if reference == 0 {
        return u64::MAX;
    }
    let difference = rate.abs_diff(reference);
    (u128::from(difference) * 1_000_000 / u128::from(reference)) as u64
}

/// The rate to run the TSC clock at: the stated rate when it agrees with the
/// PIT's measurement within `AGREEMENT_PPM`, else the measurement.
pub fn choose(measured_hz: u64, stated: Option<Stated>) -> Stated {
    match stated {
        Some(stated) if ppm_apart(stated.hz, measured_hz) <= AGREEMENT_PPM => stated,
        _ => Stated {
            hz: measured_hz,
            source: "pit",
        },
    }
}

/// PIT input clock, in Hz, and the ticks between two rising edges of the square wave that
/// the TSC is timed by: about 50 ms.
pub const PIT_HZ: u64 = 1_193_182;
pub const PERIOD_TICKS: u16 = 59660;

/// What was seen between two rising edges that followed one another.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Interval {
    pub cycles: u64,
    /// The longest time between two polls in it.
    pub gap: u64,
    /// What the two edges together are unsure by.
    pub width: u64,
}

impl Interval {
    /// Whether it can hide no edge that was not seen: OUT is low for half a period.
    fn whole(&self) -> bool {
        self.gap.saturating_mul(4) < self.cycles
    }

    /// Whether its edges are known to within an eighth of it.
    fn sharp(&self) -> bool {
        self.width.saturating_mul(8) < self.cycles
    }

    fn hz(&self) -> u64 {
        (u128::from(self.cycles) * u128::from(PIT_HZ) / u128::from(PERIOD_TICKS)) as u64
    }
}

/// The rate of a machine that showed nothing to go by. It is an ordinary processor's.
pub const ASSUMED: Stated = Stated { hz: 2_500_000_000, source: "no clock" };

/// The rate to go on with when no collection of edges was whole, as on a virtual machine that
/// the host stops again and again: the best of `seen`, or the rate that the processor states
/// where that is as near as `seen` can tell. `timer::correct_rate` corrects it.
pub fn rough(seen: &[Interval], stated: Option<Stated>) -> Stated {
    let tests: [fn(&Interval) -> bool; 3] = [|i| i.whole() && i.sharp(), Interval::whole, |i| i.cycles != 0];
    let best = tests.iter().find_map(|test| {
        // A longer one missed an edge.
        let shortest = seen.iter().filter(|i| test(i)).map(|i| i.cycles).min()?;
        seen.iter().filter(|i| test(i) && i.cycles <= shortest + shortest / 2).min_by_key(|i| i.width)
    });
    let (Some(best), Some(stated)) = (best, stated) else {
        return best.map(|best| Stated { hz: best.hz(), source: "pit, roughly" }).or(stated).unwrap_or(ASSUMED);
    };
    let unsure = (u128::from(best.width) * 1_000_000 / u128::from(best.cycles)) as u64;
    if ppm_apart(stated.hz, best.hz()) <= unsure + AGREEMENT_PPM {
        stated
    } else {
        Stated { hz: best.hz(), source: "pit, roughly" }
    }
}

/// The ACPI power-management timer's fixed rate, in Hz (ACPI 6.5, 4.8.3.3).
pub const PM_TIMER_HZ: u64 = 3_579_545;

/// One reading of the PM timer: its count, the TSC in the middle of the read, and the
/// cycles that the read took.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PmReading {
    pub count: u32,
    pub at: u64,
    pub width: u64,
}

/// The TSC rate that the PM timer gives, and how far off it can be.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PmRate {
    pub hz: u64,
    pub within_ppm: u64,
}

/// The TSC rate between two readings of the PM timer, or none when it did not count.
/// `about_hz` says how often the timer started over: with 24 bits it does each 4.7 s.
pub fn by_pm_timer(start: PmReading, end: PmReading, wide: bool, about_hz: u64) -> Option<PmRate> {
    let range = 1u64 << if wide { 32 } else { 24 };
    let span = end.at.checked_sub(start.at).filter(|&span| span != 0)?;
    let seen = u64::from(end.count.wrapping_sub(start.count)) % range;
    let expected = (u128::from(span) * u128::from(PM_TIMER_HZ) / u128::from(about_hz.max(1))) as u64;
    let counted = seen + (expected + range / 2).saturating_sub(seen) / range * range;
    if counted == 0 {
        return None;
    }
    // The timer was read somewhere in each read, and it moves in steps.
    let unsure = (start.width + end.width) / 2 + about_hz / PM_TIMER_HZ;
    Some(PmRate {
        hz: (u128::from(span) * u128::from(PM_TIMER_HZ) / u128::from(counted)) as u64,
        within_ppm: (u128::from(unsure) * 1_000_000).div_ceil(u128::from(span)) as u64,
    })
}

/// How many cycles after `start` a second reading gives the rate within 10 ppm: at most a second.
pub fn pm_span(start: PmReading, about_hz: u64) -> u64 {
    (start.width + about_hz / PM_TIMER_HZ).saturating_mul(100_000).min(about_hz)
}

/// The most that a hypervisor's rate is corrected by, in ppm. When the PM timer is farther from
/// it, one of the two is not what it says.
pub const MOST_CORRECTED_PPM: u64 = 1000;

/// The rate for the clock of a virtual machine whose hypervisor `reported` one. A rough one
/// is no more than a guess, and any measurement takes its place (`timer::correct_rate`). The measured
/// rate takes its place when they are more than twice the measurement's bound apart, because
/// the reported one is then farther off than the measured one can be.
pub fn correct(reported: u64, measured: PmRate) -> u64 {
    let apart = ppm_apart(measured.hz, reported);
    if apart > 2 * measured.within_ppm && apart <= MOST_CORRECTED_PPM { measured.hz } else { reported }
}
