//! The TSC rate rule (`kernel/src/arch_impl/x86_64/tsc_rate.rs`), executed:
//! which CPUID leaves state a rate, and when a stated rate replaces the PIT's
//! measurement.

#[path = "../kernel/src/arch_impl/x86_64/tsc_rate.rs"]
mod tsc_rate;

use tsc_rate::{by_pm_timer, choose, correct, pm_span, ppm_apart, rough, stated, Interval, Leaves, PmRate, PmReading,
    Stated, AGREEMENT_PPM, ASSUMED, MOST_CORRECTED_PPM, PERIOD_TICKS, PIT_HZ, PM_TIMER_HZ};

/// Synthetic CPUID values, unrelated to any measured machine.
const SYNTHETIC: Leaves = Leaves {
    max_leaf: 0x16,
    ratio_denominator: 3,
    ratio_numerator: 375,
    crystal_hz: 0,
    base_mhz: 3000,
};

#[test]
fn leaf_15h_states_the_rate_when_it_names_the_crystal() {
    let leaves = Leaves { crystal_hz: 24_000_000, ..SYNTHETIC };
    assert_eq!(stated(leaves), Some(Stated { hz: 3_000_000_000, source: "cpuid-15h" }));
    let leaves = Leaves { crystal_hz: 38_400_000, ratio_numerator: 125, ratio_denominator: 2, ..SYNTHETIC };
    assert_eq!(stated(leaves).unwrap().hz, 2_400_000_000);
}

#[test]
fn without_a_crystal_leaf_16h_base_frequency_states_it() {
    assert_eq!(stated(SYNTHETIC), Some(Stated { hz: 3_000_000_000, source: "cpuid-16h" }));
    // Only bits 15:0 of leaf 16H EAX are the base frequency.
    let leaves = Leaves { base_mhz: 0xabcd_0000 | 2400, ..SYNTHETIC };
    assert_eq!(stated(leaves).unwrap().hz, 2_400_000_000);
}

#[test]
fn leaves_the_processor_does_not_implement_state_nothing() {
    assert_eq!(stated(Leaves { max_leaf: 0x14, ..SYNTHETIC }), None, "a leaf-14H processor");
    assert_eq!(
        stated(Leaves { max_leaf: 0x15, crystal_hz: 0, ..SYNTHETIC }),
        None,
        "15H without a crystal, and no 16H"
    );
    assert_eq!(stated(Leaves { base_mhz: 0, ..SYNTHETIC }), None, "16H reporting 0");
    assert_eq!(stated(Leaves::default()), None);
}

#[test]
fn a_stated_rate_is_used_only_when_the_pit_agrees() {
    let cpuid = stated(SYNTHETIC);
    // A synthetic measurement ten ppm above the candidate.
    assert_eq!(ppm_apart(3_000_000_000, 3_000_030_000), 9);
    assert_eq!(choose(3_000_030_000, cpuid), cpuid.unwrap());
    // At the bound it is still taken; past it the measurement is.
    let at_bound = 3_000_000_000 * 1_000_000 / (1_000_000 - AGREEMENT_PPM) - 1;
    assert_eq!(choose(at_bound, cpuid).source, "cpuid-16h");
    assert_eq!(choose(3_001_500_000, cpuid).source, "pit", "a 500 ppm discrepancy is rejected");
    let measured = choose(3_010_000_000, cpuid);
    assert_eq!(measured, Stated { hz: 3_010_000_000, source: "pit" });
    assert_eq!(choose(2_399_000_000, None), Stated { hz: 2_399_000_000, source: "pit" });
}

/// A machine whose edges could not all be seen goes on with the best of what was.
#[test]
fn a_rough_rate_is_the_best_of_what_was_seen() {
    const HZ: u64 = 3_000_000_000;
    let period = HZ * u64::from(PERIOD_TICKS) / PIT_HZ;
    let poll = 30_000; // 10 us
    let seen = |cycles, gap, width| Interval { cycles, gap, width };
    let clean = seen(period + poll, poll, 2 * poll);
    // The host stopped the machine across an edge: that edge is late, the interval before it
    // is long, and the next one is short. In another it hid one edge.
    let late = seen(period + period / 3, period / 2, period / 2);
    let short = seen(period - period / 3, poll, period / 2);
    let hidden = seen(2 * period, period * 3 / 4, 2 * poll);
    // Two stops of more than half a period each hid two edges, and no gap tells of it.
    let two_hidden = seen(3 * period, period * 5 / 8, poll);
    let all = [late, short, hidden, two_hidden, clean, hidden];
    let found = rough(&all, None);
    assert_eq!(found.source, "pit, roughly");
    assert!(ppm_apart(found.hz, HZ) < 300, "{found:?}");
    // Whatever was seen, it is a rate, and near enough to be corrected.
    for some in [&all[..1], &all[1..2], &all[..3], &[hidden, late]] {
        let found = rough(some, None);
        assert!((HZ / 2..=2 * HZ).contains(&found.hz), "{some:?}: {found:?}");
    }
    // The processor's own word is better, unless what was seen speaks against it.
    let says = |hz| Some(Stated { hz, source: "cpuid-15h" });
    assert_eq!(rough(&all, says(HZ)).source, "cpuid-15h");
    assert_eq!(rough(&all, says(HZ + HZ / 100)).source, "pit, roughly");
    assert_eq!(rough(&[late], says(HZ)).source, "cpuid-15h");
    // Nothing was seen: no square wave.
    let nothing = [Interval::default(); 6];
    assert_eq!(rough(&nothing, says(HZ)).hz, HZ);
    assert_eq!(rough(&nothing, None), ASSUMED);
}

/// The PM timer corrects a rate that is far off, and one that was only assumed.
#[test]
fn a_rough_rate_is_near_enough_for_the_pm_timer() {
    for actual in [1_000_000_000u64, 3_000_000_000, 6_000_000_000] {
        for about in [ASSUMED.hz, actual / 2, actual * 2] {
            let start = PmReading { count: 0xff_f000, at: 5_000, width: 3_000 };
            let span = pm_span(start, about);
            let counted = u128::from(span) * u128::from(PM_TIMER_HZ) / u128::from(actual);
            let count = (u128::from(start.count) + counted) as u32 & 0xff_ffff;
            let end = PmReading { count, at: start.at + span, width: 3_000 };
            let found = by_pm_timer(start, end, false, about).unwrap();
            assert!(ppm_apart(found.hz, actual) <= 20, "{about} for {actual}: {found:?}");
        }
    }
}

#[test]
fn ppm_apart_is_relative_to_the_reference_and_survives_zero() {
    assert_eq!(ppm_apart(1_001_000, 1_000_000), 1000);
    assert_eq!(ppm_apart(999_000, 1_000_000), 1000);
    assert_eq!(ppm_apart(5, 0), u64::MAX);
}

/// Two readings `span_ns` of the host's time apart, of a counter that runs `ppm` faster than
/// `reported` says. Each takes `width` cycles, and the timer is read at one end of them: the
/// worst that the bound has to cover.
fn readings(reported: u64, ppm: i64, span_ns: u64, width: u64, bits: u32) -> (PmReading, PmReading, u64) {
    let actual = (reported as i64 + reported as i64 / 1_000_000 * ppm) as u64;
    let reading = |ns: u64, at: i64| {
        let count = (u128::from(ns) * u128::from(PM_TIMER_HZ) / 1_000_000_000) as u64 + 0xff_ff00;
        let tsc = (u128::from(ns) * u128::from(actual) / 1_000_000_000) as i64 + 1_000_000_000 + at;
        PmReading { count: (count & ((1 << bits) - 1)) as u32, at: tsc as u64, width }
    };
    let half = width as i64 / 2;
    (reading(1_000_000, -half), reading(1_000_000 + span_ns, half), actual)
}

#[test]
fn the_pm_timer_corrects_a_rate_that_the_hypervisor_reports_wrong() {
    const REPORTED: u64 = 2_200_000_000;
    // 15 us for a read, and up to a minute, in which a 24-bit timer starts over many times.
    for (span_ms, bits) in [(1000, 24), (4700, 24), (60_000, 24), (60_000, 32)] {
        for ppm in [-71, 71, 240] {
            let (start, end, actual) = readings(REPORTED, ppm, span_ms * 1_000_000, 33_000, bits);
            let measured = by_pm_timer(start, end, bits == 32, REPORTED).unwrap();
            assert!(ppm_apart(measured.hz, actual) <= measured.within_ppm, "{span_ms} {ppm} {measured:?}");
            let used = correct(REPORTED, measured);
            assert_eq!(used, measured.hz);
            assert!(ppm_apart(used, actual) < ppm_apart(REPORTED, actual), "{span_ms} {ppm} {measured:?}");
        }
    }
    // The span that gives 10 ppm, and no more than a second for slow reads.
    let (start, ..) = readings(REPORTED, 0, 0, 3_000, 24);
    let span = pm_span(start, REPORTED);
    assert!(span < REPORTED);
    let (start, end, _) = readings(REPORTED, 0, span * 1_000_000_000 / REPORTED, 3_000, 24);
    assert_eq!(by_pm_timer(start, end, false, REPORTED).unwrap().within_ppm, 10);
    assert_eq!(pm_span(PmReading { width: 100_000, ..start }, REPORTED), REPORTED);
}

#[test]
fn a_rate_that_the_pm_timer_does_not_disprove_stays() {
    const REPORTED: u64 = 2_200_000_000;
    let at = |ppm: u64, within_ppm| correct(REPORTED, PmRate { hz: REPORTED + REPORTED / 1_000_000 * ppm, within_ppm });
    assert_eq!(at(40, 20), REPORTED, "the measurement could be the one that is off");
    assert_ne!(at(41, 20), REPORTED);
    assert_eq!(at(MOST_CORRECTED_PPM + 1, 1), REPORTED, "a timer that does not run at its rate");
    let still = PmReading { count: 7, at: 1000, width: 10 };
    assert_eq!(by_pm_timer(still, PmReading { at: 110_000_000, ..still }, false, REPORTED), None);
    assert_eq!(by_pm_timer(still, still, false, REPORTED), None);
}
