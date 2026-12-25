//! A virtio device writes a used-ring entry, and the buffers it covers, before
//! the used index that publishes them. The driver has to read them in the other
//! order: the index first, then a read barrier, then the entry and the buffers
//! (Virtio 1.2, 2.7.14). Without the barrier an ARM64 processor may do the second
//! read first, and pair a new index with an old entry. No host test can make a
//! processor do that on demand, so this one reads the order from the drivers.

use std::fs;
use std::path::PathBuf;

/// A function that reads a used index, the text of that read, and the text of
/// the first read of what the index covers.
struct Site {
    file: &'static str,
    function: &'static str,
    index: &'static str,
    covered: &'static str,
}

const SITES: [Site; 11] = [
    Site { file: "kernel/src/drivers/virtio/net_pci.rs", function: "pub fn receive(", index: "used.idx", covered: "used.ring" },
    Site { file: "kernel/src/drivers/virtio/net_pci.rs", function: "pub fn reclaim_tx_completed(", index: "used.idx", covered: "used.ring" },
    Site { file: "kernel/src/drivers/virtio/sound_mmio.rs", function: "fn drain_queue_completion(", index: "used.idx", covered: "used.ring" },
    // The caller reads the response once this function has returned.
    Site { file: "kernel/src/drivers/virtio/gpu_mmio.rs", function: "fn send_command(", index: "used.idx", covered: "break;" },
    Site { file: "kernel/src/drivers/virtio/input_mmio.rs", function: "fn poll_completions(", index: "read_volatile(used_idx)", covered: "used_ring.add" },
    Site { file: "kernel/src/drivers/virtio/rng_queue.rs", function: "pub fn completed(", index: "(*used).idx", covered: "(*used).ring" },
    Site { file: "kernel/src/drivers/virtio/queue.rs", function: "pub fn take_completed(", index: "(*self.used).idx", covered: "(*self.used).ring" },
    // These three return the index, already ordered before what it covers.
    Site { file: "kernel/src/drivers/virtio/net_mmio.rs", function: "fn read_used_idx(&self)", index: "read_volatile", covered: "\n        idx" },
    Site { file: "kernel/src/drivers/virtio/block_mmio.rs", function: "fn read_used_idx(", index: "read_volatile", covered: "\n        idx" },
    Site { file: "kernel/src/drivers/virtio/block.rs", function: "fn read_used_idx(", index: "read_volatile", covered: "\n        idx" },
    Site { file: "kernel/src/gpu/virgl/queue.rs", function: "pub fn pop_used(", index: "(used + 2)", covered: "(used + 4" },
];

/// What orders the loads before it with the loads after it on ARM64.
const BARRIERS: [&str; 5] =
    ["barrier::read()", "barrier::full()", "dsb_sy()", "fence(Ordering::Acquire)", "fence(Ordering::SeqCst)"];

fn function_body<'a>(source: &'a str, signature: &str) -> &'a str {
    let start = source.find(signature).unwrap_or_else(|| panic!("find {signature}"));
    let open = start + source[start..].find('{').unwrap_or_else(|| panic!("open brace of {signature}"));
    let mut depth = 0usize;
    for (offset, byte) in source.as_bytes()[open..].iter().enumerate() {
        match byte {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return &source[open + 1..open + offset];
                }
            }
            _ => {}
        }
    }
    panic!("close brace of {signature}")
}

#[test]
fn a_used_entry_is_read_after_the_index_that_covers_it() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let mut unordered = Vec::new();
    for Site { file, function, index, covered } in SITES {
        let source = fs::read_to_string(root.join(file)).unwrap_or_else(|error| panic!("read {file}: {error}"));
        let code: String = source
            .lines()
            .map(|line| line.find("//").map_or(line, |cut| &line[..cut]))
            .collect::<Vec<_>>()
            .join("\n");
        let body = function_body(&code, function);
        let after = body.find(index).unwrap_or_else(|| panic!("{file}, {function}: no {index}")) + index.len();
        let reads = body[after..].find(covered).unwrap_or_else(|| panic!("{file}, {function}: no {covered}"));
        if !BARRIERS.iter().any(|barrier| body[after..after + reads].contains(barrier)) {
            unordered.push(format!("{file}, {function}"));
        }
    }
    assert!(unordered.is_empty(), "no barrier between the used index and what it covers: {unordered:#?}");
}
