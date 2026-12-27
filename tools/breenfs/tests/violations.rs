//! Require isolated image violations to name only the intended invariant.

#[path = "support/violation_images.rs"]
mod images;

use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command;

fn check(path: &Path) -> (i32, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_breenfs-check"))
        .arg("--full")
        .arg(path)
        .output()
        .expect("run the built breenfs-check binary");
    (
        output.status.code().expect("checker exited normally"),
        format!(
            "{}{}",
            String::from_utf8(output.stdout).unwrap(),
            String::from_utf8(output.stderr).unwrap()
        ),
    )
}

#[test]
fn mkfs_images_check_clean_full() {
    let images = images::Corpus::new();
    for path in [&images.empty, &images.populated] {
        let (code, output) = check(path);
        assert_eq!(code, 0, "{}:\n{output}", path.display());
    }
}

#[test]
fn invariant_images_name_only_the_target() {
    // There are 27 invariant IDs; C1 has separate CRC-count and data-byte cases.
    let cases = [
        ("S1", "slot-reserved-byte"),
        ("S2", "ring-copy-disagreement"),
        ("S3", "no-matching-recovery-roots"),
        ("S4", "next-root-id"),
        ("N1", "root-pointer-crc"),
        ("N2", "future-node-generation"),
        ("N3", "child-level"),
        ("N4", "leaf-key-order"),
        ("N5", "unused-node-byte"),
        ("N6", "inode-reserved-byte"),
        ("A1", "uncovered-block"),
        ("A2", "adjacent-free-extents"),
        ("A3", "node-ref-kind"),
        ("A4", "node-refcount"),
        ("A5", "unreferenced-zero-refcount"),
        ("A6", "future-pending-generation"),
        ("C1", "data-crc-count"),
        ("C1", "data-byte"),
        ("F1", "root-parent"),
        ("F2", "object-without-inode"),
        ("F3", "directory-name-hash"),
        ("F4", "directory-index-bound"),
        ("F5", "file-link-count"),
        ("F6", "directory-parent-cycle"),
        ("F7", "nonzero-file-tail"),
        ("F8", "symlink-size"),
        ("F9", "duplicate-xattr-name"),
        ("F10", "next-inode"),
    ];
    let images = images::Corpus::new();
    let mut failures = Vec::new();
    for (id, name) in cases {
        let path = images.violation(name);
        let (code, output) = check(&path);
        let ids: BTreeSet<_> = output
            .lines()
            .filter_map(|line| line.strip_prefix("error "))
            .map(|line| line.split_whitespace().next().expect("error ID"))
            .collect();
        if code != 4 || ids != BTreeSet::from([id]) {
            failures.push(format!(
                "{name}: expected exit 4 and only error {id}; exit {code}, IDs {ids:?}:\n{output}"
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Recovery finds ring B by the volume's size, not the image's (format
/// section 5), so the checker does too. Without ring A only the image's last
/// four blocks say the size, and another volume's superblock there is an error.
#[test]
fn an_image_larger_than_its_volume_has_its_ring_b() {
    let images = images::Corpus::new();
    let mut bytes = std::fs::read(&images.empty).unwrap();
    let volume = bytes.len();
    let ring_b = bytes[volume - 4 * 4096..].to_vec();
    bytes.resize(volume + 4 * 4096, 0);
    let path = images.empty.with_extension("padded");
    std::fs::write(&path, &bytes).unwrap();
    let (code, output) = check(&path);
    assert_eq!(code, 0, "{output}");
    let ring_a = bytes[16 * 4096..20 * 4096].to_vec();
    for (at_end, code, says) in [(false, 8, "no valid superblock slot"), (true, 1, "only its ring B copy")] {
        bytes[16 * 4096..20 * 4096].fill(0);
        if at_end {
            bytes[volume..].copy_from_slice(&ring_b);
        }
        std::fs::write(&path, &bytes).unwrap();
        let (found, output) = check(&path);
        assert_eq!(found, code, "{output}");
        assert!(output.contains(says), "{output}");
    }
    bytes[16 * 4096..20 * 4096].copy_from_slice(&ring_a);
    for block in bytes[volume..].chunks_exact_mut(4096).filter(|block| block.starts_with(b"BREENFSS")) {
        block[16] ^= 1;
        let crc = breenfs::crc32c::checksum(&block[12..]);
        block[8..12].copy_from_slice(&crc.to_le_bytes());
    }
    std::fs::write(&path, &bytes).unwrap();
    let (code, output) = check(&path);
    assert_eq!(code, 4, "{output}");
    assert!(output.contains("a superblock of another volume"), "{output}");
}
