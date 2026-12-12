/// A shared clock lets the parent timeout and child report exclude the same interval.
#[repr(C)]
pub(super) struct CheckpointClock {
    sequence: AtomicU64,
    excluded: AtomicU64,
    active: AtomicU64,
    window_excluded: AtomicU64,
    perturb_attempted: AtomicBool,
}
impl CheckpointClock {
    pub(super) const fn new() -> Self {
        Self { sequence: AtomicU64::new(0), excluded: AtomicU64::new(0), active: AtomicU64::new(0), window_excluded: AtomicU64::new(0), perturb_attempted: AtomicBool::new(false) }
    }
    pub(super) fn start(&self, now: u64) {
        self.sequence.fetch_add(1, Ordering::SeqCst);
        self.active.store(now, Ordering::SeqCst);
        self.sequence.fetch_add(1, Ordering::SeqCst);
    }
    pub(super) fn stop(&self, now: u64) {
        self.sequence.fetch_add(1, Ordering::SeqCst);
        let start = self.active.swap(0, Ordering::SeqCst);
        self.excluded.fetch_add(now.saturating_sub(start), Ordering::SeqCst);
        self.sequence.fetch_add(1, Ordering::SeqCst);
    }
    fn excluded_at(&self, now: u64) -> u64 {
        for _ in 0..8 {
            let sequence = self.sequence.load(Ordering::SeqCst);
            if sequence & 1 != 0 { continue; }
            let excluded = self.excluded.load(Ordering::SeqCst);
            let active = self.active.load(Ordering::SeqCst);
            if self.sequence.load(Ordering::SeqCst) == sequence {
                return excluded.saturating_add(if active == 0 { 0 } else { now.saturating_sub(active) });
            }
        }
        // The writer may have died between sequence updates. Read the completed exclusion conservatively.
        self.excluded.load(Ordering::SeqCst)
    }
    pub(super) fn elapsed(&self, start: u64, now: u64) -> u64 {
        self.elapsed_from(start, now, 0)
    }
    pub(super) fn elapsed_from(&self, start: u64, now: u64, excluded_before: u64) -> u64 {
        now.saturating_sub(start).saturating_sub(self.excluded_at(now).saturating_sub(excluded_before))
    }
    pub(super) fn overdue(&self, now: u64) -> bool {
        let active = self.active.load(Ordering::SeqCst);
        active != 0 && now.saturating_sub(active) >= 120_000_000_000
    }
}
