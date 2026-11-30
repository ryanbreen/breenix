//! The profiling instrument's capture gate (`kernel/src/profile/gate.rs`).
//!
//! Review of #3397: stop could return while a CPU was still storing a sample,
//! a reset or restart could reuse ring slots while a dump read them, a scope
//! that began in one capture could count into the next, and an EL0 sample at
//! the PC just returned to was charged to the kernel even when the timer
//! became pending after the return (a hot user loop). Each case below drives
//! the gate through one fixed interleaving.
//!
//! Run: scripts/run-structure-tests.sh profile_gate
#[path = "../kernel/src/profile/gate.rs"]
mod gate;

use std::cell::RefCell;

use gate::{masked_return, DumpRefusal, Gate};

#[test]
fn close_waits_for_a_writer_inside_the_capture() {
    let gate: Gate<2> = Gate::new();
    let control = gate.control().expect("no other control operation");
    let generation = control.open();
    let mut writer = Some(gate.enter(1, generation).expect("capture is live"));
    let mut rounds = 0;
    // The writer on CPU 1 leaves only on the first wait round: close must not
    // return before then.
    assert!(control.close(|| {
        rounds += 1;
        writer.take();
    }));
    assert_eq!(rounds, 1, "close returned while a writer was inside");
    assert!(writer.is_none());
    assert!(gate.enter(1, generation).is_none(), "a writer entered a closed capture");
    assert_eq!(gate.live(), 0);
}

#[test]
fn a_scope_from_an_earlier_capture_cannot_count_into_the_next() {
    let gate: Gate<1> = Gate::new();
    let control = gate.control().unwrap();
    let first = control.open();
    assert!(control.close(|| unreachable!("no writer is inside")));
    let second = control.open();
    assert_ne!(first, second);
    assert!(gate.enter(0, first).is_none(), "the first capture's scope counted into the second");
    assert!(gate.enter(0, second).is_some());
    assert!(gate.enter(0, 0).is_none(), "generation 0 is no capture");
}

#[test]
fn control_operations_exclude_each_other() {
    let gate: Gate<1> = Gate::new();
    let held = gate.control().unwrap();
    assert!(gate.control().is_none(), "a second control operation ran beside the first");
    drop(held);
    assert!(gate.control().is_some());
}

#[test]
fn closing_a_stopped_capture_reports_it() {
    let gate: Gate<1> = Gate::new();
    let control = gate.control().unwrap();
    assert!(!control.close(|| unreachable!()));
}

#[test]
fn masked_return_needs_the_timer_pending_at_the_return() {
    let (pc, returned_at) = (0x40_1000, 1_000_000);
    // A hot user loop at the return PC: the timer became pending after the
    // return, so this is user time.
    assert!(!masked_return(false, pc, pc, returned_at, returned_at + 1));
    assert!(!masked_return(false, pc, pc, returned_at, returned_at + 249));
    // Pending at or before the return: taken at the first user instruction.
    assert!(masked_return(false, pc, pc, returned_at, returned_at));
    assert!(masked_return(false, pc, pc, returned_at, returned_at - 500));
    // Another PC, or a sample at EL1, is not a masked return.
    assert!(!masked_return(false, pc + 4, pc, returned_at, returned_at - 500));
    assert!(!masked_return(true, pc, pc, returned_at, returned_at - 500));
    // No return recorded yet on this CPU.
    assert!(!masked_return(false, 0, 0, 0, 0));
}

#[test]
fn a_dump_reads_one_capture_from_start_to_end() {
    // Review of #3397: `bprof dump` reads the dump in chunks, each its own
    // control operation, so a reset or a whole new capture between two chunks
    // spliced two captures into one file. A dump pins the contents it began
    // on, and a read of anything else is refused.
    let gate: Gate<1> = Gate::new();
    let control = gate.control().unwrap();
    control.open();
    assert!(control.close(|| {}));
    let pin = control.contents();
    assert_eq!(control.dump(pin), Ok(()));
    assert_eq!(control.dump(pin), Ok(()), "reading a dump changed its contents");
    // Another `bprof run` between two chunks: reset, start, stop.
    control.clear();
    assert_eq!(control.dump(pin), Err(DumpRefusal::Stale), "a reset kept the pin");
    let pin = control.contents();
    control.open();
    assert_eq!(control.dump(pin), Err(DumpRefusal::Live));
    assert!(control.close(|| {}));
    assert_eq!(control.dump(pin), Err(DumpRefusal::Stale), "a new capture kept the pin");
    assert_eq!(control.dump(control.contents()), Ok(()));
}

#[test]
fn stop_snapshots_images_after_the_last_sample_with_images_still_open() {
    // Review of #3397: stop recorded each running process's mappings and only
    // then closed the capture, so a sample taken between the two had no image
    // record at or after it. Stop now closes the capture to samples first, then
    // runs the snapshot while image recording is still open, then closes it.
    let gate: Gate<1> = Gate::new();
    let control = gate.control().unwrap();
    let generation = control.open();
    assert_eq!(gate.images(), generation, "a live capture records images");
    let writer = RefCell::new(Some(gate.enter(0, generation).unwrap()));
    let mut snapshots = 0;
    assert!(control.stop(
        || {
            writer.borrow_mut().take();
        },
        |snapshot| {
            assert_eq!(snapshot, generation);
            assert!(writer.borrow().is_none(), "the snapshot ran while a sampler was inside");
            assert!(gate.enter(0, snapshot).is_none(), "a sample could follow the snapshot");
            assert_eq!(gate.images(), snapshot, "image recording closed before the snapshot");
            snapshots += 1;
        },
    ));
    assert_eq!(snapshots, 1);
    assert_eq!(gate.images(), 0, "image recording stayed open after stop");
    assert!(!control.stop(|| {}, |_| unreachable!("no capture was live")));
}
