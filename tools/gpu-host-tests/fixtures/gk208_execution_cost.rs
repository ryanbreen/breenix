mod signal {
    pub fn monotonic_nanos() -> u64 {
        crate::NOW.load(std::sync::atomic::Ordering::Relaxed)
    }
}
static NOW: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(100);
#[path = "../../../kernel/src/gpu/gk208/cost.rs"]
pub mod cost;
fn main() {
    assert!(cost::execution(cost::Slot::ScratchCopy).is_none());
    cost::snapshot();
    let failed = cost::execution(cost::Slot::ScratchCopy);
    drop(failed);
    assert!(cost::snapshot()[40..].iter().all(|&v| v == 0));
    for (i, slot) in [
        cost::Slot::ScratchPrepare,
        cost::Slot::ScratchCopy,
        cost::Slot::DrawExecute,
        cost::Slot::NativeSubmit,
    ]
    .into_iter()
    .enumerate()
    {
        let start = 100 + i as u64 * 100;
        NOW.store(start, std::sync::atomic::Ordering::Relaxed);
        if matches!(slot, cost::Slot::ScratchCopy | cost::Slot::DrawExecute) {
            let pending = cost::execution(slot).unwrap();
            NOW.store(start + 25, std::sync::atomic::Ordering::Relaxed);
            pending.finish();
        } else {
            let phase = cost::phase(slot);
            NOW.store(start + 25, std::sync::atomic::Ordering::Relaxed);
            drop(phase);
        }
        assert_eq!(&cost::snapshot()[40 + 2 * i..42 + 2 * i], &[1, 25]);
    }
}
