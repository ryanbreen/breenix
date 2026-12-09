//! The xHCI recovery exercise's production-cleanliness ratchet, executed (#1931).
//!
//! The exercise is compiled only with `xhci_fault_inject`, so a production
//! metal kernel has no code that reads `/etc/breenix/xhci-fault`. That is a
//! claim about the delivered kernel, so these tests run
//! `scripts/check-xhci-fault-production-clean.sh`:
//!
//! * `production_metal_kernel_carries_no_fault_exercise` builds the x86 kernel
//!   the way the metal build does and fails on any symbol from the exercise's
//!   module or any `xhci-fault` bytes in the UEFI image.
//! * `the_scan_requires_both_fault_traces` drives both detectors with small
//!   artifacts. The pre-merge check requires both legs to fire on a full
//!   `xhci_fault_inject` build.

use std::fs;
use std::path::PathBuf;
use std::process::Command;

#[path = "support/scan_elf.rs"]
mod scan_elf;

fn run(args: &[&str]) -> (bool, String) {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let output = Command::new(root.join("scripts/check-xhci-fault-production-clean.sh"))
        .current_dir(&root)
        .args(args)
        .output()
        .unwrap_or_else(|e| panic!("failed to spawn the xHCI fault ratchet: {e}"));
    let combined = format!(
        "--- stdout ---\n{}\n--- stderr ---\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    (output.status.success(), combined)
}

#[test]
fn production_metal_kernel_carries_no_fault_exercise() {
    let (ok, output) = run(&[]);
    assert!(ok, "the production metal kernel carries part of the xHCI fault exercise:\n{output}");
}

#[test]
fn the_scan_requires_both_fault_traces() {
    let fixture = scan_elf::ScanElf::new("xhci-fault-scan");
    for (symbol, marker, proves_both) in [
        ("fault_exercise", "xhci-fault", true),
        ("unrelated", "xhci-fault", false),
        ("fault_exercise", "unrelated", false),
    ] {
        let elf = fixture.assemble("x86_64-none-elf", symbol, "");
        let image = elf.with_file_name("disk.img");
        fs::write(&image, marker).unwrap();
        let (ok, output) = run(&["--prove", "--artifacts", elf.to_str().unwrap(), image.to_str().unwrap()]);
        assert_eq!(ok, proves_both, "{symbol} / {marker}:\n{output}");
    }
}

#[test]
#[ignore = "pre-merge tier (DEV-300): build a full xHCI fault-test kernel"]
fn the_scan_reddens_on_a_fault_test_build() {
    let (ok, output) = run(&["--prove"]);
    assert!(
        ok,
        "the scan did not detect a build that does carry the xHCI fault exercise, \
         so a clean verdict from it means nothing:\n{output}"
    );
}
