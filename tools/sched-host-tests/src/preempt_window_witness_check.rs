//! #3568: `preempt_window_oracle` must not take a switch T's own later
//! `preempt_count()` made for the switch its injected interrupt made.
//!
//! The oracle injects into `breenix_preempt_read`, the routine
//! `preempt_count()` calls. When the switch decision gives the injected
//! interrupt up (CPU A's run-queue lock busy), T stays on A, runs the read and
//! returns to the landing. Its record then calls `preempt_count()`, and
//! `kthread_exit` calls it again. An interrupt that switches T out in either
//! call is rewound to the window's start (`restart_point`), which is the ELR
//! the injected switch saves. U reads that ELR, the case is judged
//! exercised although T stayed on A at the injection, and R1 fails with T
//! on CPU A.
//!
//! The kernel's ELF fixes the addresses; these fixtures keep the layout
//! `percpu.rs` pins: the read's commit is its third instruction, the update's
//! its seventh.

use crate::preempt_window::{restart_point, Window};
use crate::preempt_window_witness::{switched_back, Read};

const READ_START: u64 = 0xffff_0000_4010_0000;
const READ_COMMIT: u64 = READ_START + 8;
const UPDATE_START: u64 = 0xffff_0000_4010_0040;
const UPDATE_COMMIT: u64 = UPDATE_START + 24;

/// R1's boundary in the failing record, `read:1`.
const R1_READ_1: u64 = READ_START + 4;

/// The windows `percpu::rewind_preempt_window` passes, in its order.
fn windows() -> [Window; 2] {
    [
        Window {
            start: UPDATE_START,
            commit: UPDATE_COMMIT,
        },
        Window {
            start: READ_START,
            commit: READ_COMMIT,
        },
    ]
}

#[test]
fn a_switch_after_t_returned_is_not_the_injected_switch() {
    // The interrupt that switched T out in a later `preempt_count()` can be
    // taken at any of the read window's 3 instructions.
    for k in 0..=2 {
        let read = Read {
            elr: restart_point(READ_START + 4 * k, &windows()),
            returned: true,
        };
        assert_eq!(
            switched_back(read, READ_START, R1_READ_1),
            None,
            "a switch saved after T returned (returned={}, ELR at the window's start + {}) \
             was counted as R1's injected switch",
            read.returned,
            read.elr - READ_START,
        );
    }
}

#[test]
fn the_injected_switch_is_still_counted() {
    // The injected interrupt at `read:1`, rewound to the window's start,
    // before T returned: one instruction back from the boundary.
    let read = Read {
        elr: restart_point(R1_READ_1, &windows()),
        returned: false,
    };
    assert_eq!(switched_back(read, READ_START, R1_READ_1), Some(1));
}
