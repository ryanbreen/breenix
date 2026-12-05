//! The slab window oracle's switching cases judge the order from one read
//! of T's saved ELR (`kernel/src/task/slab_window_witness.rs`). This replays
//! reads the oracle records, including the one from #3579's merge gate.

#[path = "../../../kernel/src/task/slab_window_witness.rs"]
mod slab_window_witness;

use slab_window_witness::{order, Order, Read};

/// The pop window's start; boundary k is `START + 4 * k`.
const START: u64 = 0xffff_0000_4010_0000;

fn read(k: u64, elr: u64, returned: bool, b_free: bool) -> Read {
    Read {
        elr,
        lo: START,
        hi: START + 4 * k,
        returned,
        b_free,
        gave_up: false,
    }
}

/// Neither order: the read cannot say on which CPU T's window ran.
fn places_t(read: Read) -> bool {
    matches!(order(read), Order::PartnerFirst | Order::TFirstOnA)
}

/// #3579's merge gate, cortex-a72 serial line 923: pop/migrate k=0 attempt
/// 1 recorded elr_off=0, returned_at_read=1, read_cpu=1, cpu=2, t_got=b2,
/// a_loaded=3, b_loaded=2. T's window ran on CPU B, which it can reach only
/// once V stops holding B, and U read after that. The oracle judged the
/// attempt as T first on A and expected a2.
#[test]
fn the_gate_failure_read_after_v_let_b_go_places_t_nowhere() {
    let recorded = read(0, START, true, true);
    assert!(
        !places_t(recorded),
        "U read after V stopped holding CPU B and T's window returned; T ran it on B, but the read gave {:?}",
        order(recorded),
    );
}

/// U stopped waiting before T injected (its deadline passed while T was
/// kept off CPU A), so it did not read T's ELR: `T_SWITCHED_AT` keeps its
/// reset value and `T_RETURNED_AT_READ` its false. U's stop ends V's hold, so T,
/// injecting after it, migrates to B and pops b2 there. Review of #3580:
/// that read must not put T first on A, where the oracle expects a2.
#[test]
fn a_migrate_read_u_gave_up_on_places_t_nowhere() {
    let never_read = Read {
        elr: u64::MAX,
        lo: START,
        hi: START,
        returned: false,
        b_free: false,
        gave_up: true,
    };
    assert!(
        !places_t(never_read),
        "U did not read T's ELR, and its stop let V release CPU B, but the read gave {:?}",
        order(never_read),
    );
}

/// The same release, with U's read landing before T's flag: T ran its
/// window on B and was switched out between the landing and the store of
/// `T_RETURNED`, or inside the window again. No ELR read after V let B go
/// orders T against the injected interrupt.
#[test]
fn any_read_after_v_let_b_go_places_t_nowhere() {
    for (what, r) in [
        (
            "an ELR after the window, T not yet flagged returned",
            read(5, START + 0x400, false, true),
        ),
        (
            "an ELR in the window, T not returned",
            read(5, START + 8, false, true),
        ),
        (
            "an ELR before the window, T returned",
            read(5, START - 4, true, true),
        ),
    ] {
        assert!(!places_t(r), "{what}: the read gave {:?}", order(r));
    }
}

/// The case's real switch: V holds B, T is suspended in its injected window
/// (rewound to the window's start, or at the boundary itself), and U reads
/// before T returns.
#[test]
fn a_read_in_the_window_while_v_holds_b_is_the_injected_switch() {
    for elr in [START, START + 4 * 5] {
        assert_eq!(
            order(read(5, elr, false, false)),
            Order::PartnerFirst,
            "ELR {elr:#x}"
        );
    }
}

/// While V holds B, T cannot run there: a read after T returned, or of an
/// ELR outside the window, means T's window ran on A first.
#[test]
fn a_read_while_v_holds_b_that_is_not_the_switch_puts_t_first_on_a() {
    assert_eq!(
        order(read(5, START + 8, true, false)),
        Order::TFirstOnA,
        "returned"
    );
    assert_eq!(
        order(read(5, START + 0x400, false, false)),
        Order::TFirstOnA,
        "outside the window"
    );
}

/// Preempt has no holder (`b_free` is false): T is pinned to A, so a read
/// after its window returned, including the reentry check's later window,
/// puts T first on A.
#[test]
fn a_preemption_read_after_the_return_puts_t_first_on_a() {
    assert_eq!(order(read(18, START, true, false)), Order::TFirstOnA);
}
