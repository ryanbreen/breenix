#[path = "../kernel/src/fs/procfs/status_memory.rs"]
mod status_memory;

#[test]
fn status_reports_page_table_frames_in_kibibytes() {
    for frames in [0, 1, 7, 123] {
        let text = status_memory::vm_pte(frames).to_string();
        assert_eq!(text, format!("VmPTE:\t{} kB\n", frames * 4));
    }
}

#[test]
fn status_reports_swapped_pages_in_kibibytes() {
    assert_eq!(status_memory::vm_swap(0).to_string(), "VmSwap:\t0 kB\n");
    assert_eq!(status_memory::vm_swap(25).to_string(), "VmSwap:\t100 kB\n");
}

/// Two executable segments may end and begin in one page.
#[test]
fn a_page_of_text_that_two_segments_share_counts_once() {
    let covered = |ranges: &[(u64, u64)]| status_memory::covered(ranges.iter().copied());
    assert_eq!(covered(&[]), 0);
    assert_eq!(covered(&[(0x1000, 0x3000), (0x2000, 0x5000), (0x8000, 0x9000)]), 0x5000);
    assert_eq!(covered(&[(0x1000, 0x5000), (0x2000, 0x3000), (0x4000, 0x6000)]), 0x5000);
    assert_eq!(covered(&[(0x8000, 0x9000), (0x1000, 0x2000)]), 0x2000);
}

#[test]
fn status_uses_the_process_page_table_count() {
    let source = include_str!("../kernel/src/fs/procfs/mod.rs");
    let status = source.split("fn generate_pid_status(").nth(1).unwrap()
        .split("fn generate_pid_stat(").next().unwrap();
    // The count is read from the address space the process runs on, under its
    // page-table lock, before PROCESS_MANAGER is taken (E2.8).
    assert!(status.contains("memory.table_frames"));
    assert!(status.contains("status_memory::vm_pte("));
    let space = include_str!("../kernel/src/memory/address_space.rs");
    let snapshot = space.split("impl MemorySnapshot {").nth(1).unwrap()
        .split("fn of_process(").next().unwrap();
    assert!(snapshot.contains("table.table_frames()"));
}
