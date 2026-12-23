//! DEV-323(3): the private anonymous zero-fill publishes the entries it
//! installs with barriers on ARM64, not a broadcast TLB invalidation per page.
//!
//! The Arm ARM ("Translation Lookaside Buffers") lets a TLB cache only
//! translations that do not generate a Translation fault, so an entry written
//! over an invalid descriptor replaces no entry a TLB holds. On the profile
//! kernel the broadcast `tlbi vaae1is` and its `dsb ish` were 242 to 366 ns of
//! a 619 to 762 ns single-page fault (three samples), the largest stage of the
//! memory.anonymous-touch-descending row.
//!
//! The barrier is sound only for an entry installed over an invalid
//! descriptor, so this also pins that `fault_ahead::fill` reaches the space's
//! flush only from an `install_absent` that installed. Both properties are in
//! the production source, and TLB state cannot be observed off ARM64
//! hardware, so this reads the source, as the other `*_structure` tests do.
//!
//! Run: cargo test --test anon_new_entry_publish_structure

use std::fs;
use std::path::PathBuf;

fn source(rel: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(rel);
    fs::read_to_string(&path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()))
}

/// The source with each line's `//` comment removed, so prose cannot satisfy
/// or break a check.
fn code(text: &str) -> String {
    text.lines()
        .map(|line| line.find("//").map_or(line, |at| &line[..at]))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The text from `start` to the end of the item it opens: the first line
/// after it that is `}` at the indentation `start` is found at.
fn item<'a>(text: &'a str, start: &str) -> &'a str {
    let at = text.find(start).unwrap_or_else(|| panic!("{start} not found"));
    let indent = at - text[..at].rfind('\n').map_or(0, |line| line + 1);
    let close = format!("\n{}}}", " ".repeat(indent));
    let rest = &text[at..];
    let end = rest.find(&close).map_or(rest.len(), |end| end + close.len());
    &rest[..end]
}

#[test]
fn the_zero_fill_publishes_new_entries_with_barriers_on_arm64() {
    let anon = code(&source("kernel/src/memory/anon_map.rs"));
    let zero_fill = item(&anon, "impl super::fault_ahead::ZeroFill for Anon");
    let flush = item(zero_fill, "fn flush(");
    assert!(flush.contains("publish_new_entries(first, pages)"), "Anon::flush:\n{flush}");
    for broadcast in ["flush_new_mapping", "flush_new_run", "tlb::", "tlbi"] {
        assert!(!flush.contains(broadcast), "Anon::flush calls {broadcast}:\n{flush}");
    }
    let arm64 = item(&anon, "#[cfg(target_arch = \"aarch64\")]\npub(crate) fn publish_new_entries(");
    assert!(arm64.contains("dsb ishst") && arm64.contains("isb"), "ARM64 publish:\n{arm64}");
    assert!(!arm64.contains("tlbi") && !arm64.contains("tlb::"), "ARM64 publish invalidates:\n{arm64}");
}

/// DEV-338(2)d: on x86-64 the publish invalidates nothing. The Intel SDM
/// (Vol. 3A, 4.10.4.3, "Optional Invalidation"): a change of the P flag from
/// 0 to 1 needs no invalidation, because no TLB or paging-structure cache
/// entry is created from an entry whose P flag is 0. Main ran `invlpg` per
/// page here (`flush_new_mapping`).
/// claim-lint:ok: Intel SDM Vol. 3A 4.10.4.3, quoted in kernel/src/memory/anon_map.rs at `publish_new_entries`.
#[test]
fn the_zero_fill_publishes_new_entries_without_invalidation_on_x86() {
    let anon = code(&source("kernel/src/memory/anon_map.rs"));
    let x86 = item(&anon, "#[cfg(target_arch = \"x86_64\")]\npub(crate) fn publish_new_entries(");
    for invalidation in ["flush_new_mapping", "flush_tlb", "tlb::", "invlpg", "Cr3"] {
        assert!(!x86.contains(invalidation), "x86 publish invalidates ({invalidation}):\n{x86}");
    }
}

#[test]
fn the_fill_flushes_only_after_an_install_over_an_absent_entry() {
    let fill = code(&source("kernel/src/memory/fault_ahead.rs"));
    let lines: Vec<&str> = fill.lines().collect();
    let indent = |line: &str| line.len() - line.trim_start().len();
    let mut flushes = 0;
    for (number, line) in lines.iter().enumerate().filter(|(_, line)| line.contains("space.flush(")) {
        flushes += 1;
        // The match arm the flush runs in: the nearest line above it, less
        // indented, that opens an arm.
        let arm = lines[..number]
            .iter()
            .rev()
            .find(|above| indent(above) < indent(line) && above.contains("=>"))
            .unwrap_or_else(|| panic!("no arm encloses line {}: {line}", number + 1));
        assert!(arm.trim_start().starts_with("Installed::Installed =>"), "{line} runs in the arm {arm}");
    }
    assert_eq!(flushes, 3, "fill_one's flush, fill_run's run flush and its retry's flush");
    let install = item(&fill, "pub fn install_absent<");
    let mapped = install.find("table.mapped(address)").expect("install_absent checks the entry");
    let installs = install.find("table.install(address, frame)").expect("install_absent installs");
    assert!(mapped < installs, "install_absent installs before it checks:\n{install}");
}
