extern crate alloc;
extern crate self as spin;
pub struct Mutex<T>(std::sync::Mutex<T>);
impl<T> Mutex<T> {
    pub const fn new(value: T) -> Self {
        Self(std::sync::Mutex::new(value))
    }
    pub fn lock(&self) -> std::sync::MutexGuard<'_, T> {
        self.0.lock().unwrap()
    }
}

mod events {
    pub fn now_ns() -> u64 {
        1
    }
}
mod time {
    pub mod wakeup {
        pub fn stats() -> [u64; 3] {
            [4, 3, 99]
        }
    }
}
mod task {
    pub mod thread {
        pub fn current_thread_cpu_split_ns() -> Option<(u64, u64)> {
            None
        }
    }
    pub mod scheduler {
        pub struct Snapshot {
            pub per_cpu_ready_len: Vec<u64>,
            pub per_cpu_current: Vec<u64>,
        }
        pub fn current_cpu() -> usize {
            0
        }
        pub fn try_liveness_snapshot(_: usize) -> Option<Snapshot> {
            None
        }
    }
}

#[path = "../../../kernel/src/window/pipeline.rs"]
mod pipeline;
#[test]
fn other_windows_do_not_erase_input_stage_evidence() {
    let _ = pipeline::frame_stage;
    pipeline::record(1, 7, 100, 777);
    pipeline::record(2, 7, 9, 777);
    pipeline::record(3, 42, 0, 777);
    pipeline::record(4, 42, 0, 777);
    for n in 0..1000 {
        pipeline::record(8, 99, n, 0);
    }
    pipeline::record(8, 42, 12, 777);
    pipeline::record(9, 42, 12, 50);
    pipeline::record(10, 50, 7, 0);
    pipeline::record(11, 50, 7, 9);
    pipeline::record(12, 50, 7, 9);
    let text = pipeline::try_text().unwrap();
    assert!(text.ends_with("fine_wake_requests=4 fine_wake_irqs=3 fine_wake_late_max_ns=99\n"));
    let rows: Vec<Vec<u64>> = text
        .lines()
        .filter(|r| !r.starts_with("fine_wake_requests="))
        .map(|r| r.split_whitespace().map(|v| v.parse().unwrap()).collect())
        .collect();
    assert!(rows.len() <= 256);
    for stage in 1..=4 {
        assert!(
            rows.iter().any(|r| r[0] == stage && r[3] == 777),
            "input stage {stage} erased by other clients"
        );
    }
    for stage in 8..=12 {
        assert!(rows.iter().any(|r| r[0] == stage));
    }
    for n in 0..40000 {
        pipeline::record(14, 99, n, 0);
    }
    let full = pipeline::try_full_text().unwrap();
    let complete: Vec<_> = full.lines().collect();
    assert_eq!(complete.len(), 32768);
    assert_eq!(
        complete.last().unwrap().split_whitespace().nth(2),
        Some("39999")
    );
}
