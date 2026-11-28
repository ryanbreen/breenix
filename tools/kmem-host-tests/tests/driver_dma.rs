//! E1-8 (plan 5.6): each driver under `kernel/src/drivers` takes memory for a device through
//! `dma::alloc`, with the address limit its controller reports. A driver
//! that called the frame allocator itself would get frames from `NORMAL`,
//! above 4 GiB, while `DMA32` still had room, and a 32-bit device would
//! fail or write elsewhere. This lists each frame-allocator call under
//! `kernel/src/drivers` and fails on any, so a new driver cannot skip its
//! limit.
use std::path::{Path, PathBuf};

#[allow(dead_code)]
#[path = "../../../kernel/src/memory/dma_core.rs"]
mod dma_core;

/// The frame allocator's allocation entry points.
const CALLS: [&str; 4] = ["allocate_frame", "allocate_frame_for", "allocate_frame_leased", "allocate_contiguous_frames"];

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("drivers directory") {
        let path = entry.expect("directory entry").path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

/// The source with comments and string literals blanked, keeping offsets.
fn code_only(source: &str) -> Vec<u8> {
    let bytes = source.as_bytes();
    let mut out = bytes.to_vec();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i..].starts_with(b"//") {
            while i < bytes.len() && bytes[i] != b'\n' {
                out[i] = b' ';
                i += 1;
            }
        } else if bytes[i..].starts_with(b"/*") {
            let mut depth = 0;
            while i < bytes.len() {
                if bytes[i..].starts_with(b"/*") {
                    depth += 1;
                    out[i] = b' ';
                    out[i + 1] = b' ';
                    i += 2;
                } else if bytes[i..].starts_with(b"*/") {
                    depth -= 1;
                    out[i] = b' ';
                    out[i + 1] = b' ';
                    i += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    if bytes[i] != b'\n' {
                        out[i] = b' ';
                    }
                    i += 1;
                }
            }
        } else if bytes[i] == b'"' {
            i += 1;
            while i < bytes.len() && bytes[i] != b'"' {
                if bytes[i] == b'\\' {
                    out[i] = b' ';
                    i += 1;
                }
                if i < bytes.len() && bytes[i] != b'\n' {
                    out[i] = b' ';
                }
                i += 1;
            }
            i += 1;
        } else {
            i += 1;
        }
    }
    out
}

fn calls_in(source: &str) -> Vec<(usize, &'static str)> {
    let code = code_only(source);
    let ident = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'_';
    let mut found = Vec::new();
    for call in CALLS {
        let needle = format!("{call}(");
        let mut start = 0;
        while let Some(offset) = code[start..].windows(needle.len()).position(|window| window == needle.as_bytes()) {
            let at = start + offset;
            if at == 0 || !ident(code[at - 1]) {
                let line = source[..at].matches('\n').count() + 1;
                found.push((line, call));
            }
            start = at + needle.len();
        }
    }
    found
}

#[test]
fn drivers_take_device_memory_only_through_dma_alloc() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../kernel/src/drivers");
    let mut files = Vec::new();
    rust_files(&root, &mut files);
    files.sort();
    assert!(files.len() > 20, "the scan reaches the drivers");
    let mut offenders = Vec::new();
    for file in &files {
        let source = std::fs::read_to_string(file).expect("driver source");
        for (line, call) in calls_in(&source) {
            offenders.push(format!("{}:{line} {call}", file.strip_prefix(&root).unwrap().display()));
        }
    }
    assert!(offenders.is_empty(), "{} driver frame-allocator calls skip dma::alloc:\n{}", offenders.len(), offenders.join("\n"));
}

/// The scan finds a call, and not a comment, a string or a longer name.
#[test]
fn the_scan_sees_calls_and_only_calls() {
    let source = "// allocate_frame()\nlet a = \"allocate_frame()\";\nlet b = my_allocate_frame();\nlet c = frame_allocator::allocate_frame();\n/* allocate_contiguous_frames(1) */\nlet d = allocate_contiguous_frames(2, limit, &mut out);\n";
    assert_eq!(calls_in(source), [(4, "allocate_frame"), (6, "allocate_contiguous_frames")]);
}

/// Legacy VirtIO queue registers hold a 32-bit 4 KiB page number
/// (virtio 1.0, 4.1.4.8 and 4.2.4), which reaches 16 TiB. A queue at or
/// above 16 TiB is refused; truncated, it would program page 0, which a
/// legacy device reads as a queue not in use, and the driver's readback of
/// that same truncated value would accept it.
#[test]
fn legacy_queue_page_numbers_refuse_queues_beyond_16_tib() {
    const TIB: u64 = 1 << 40;
    assert_eq!(dma_core::page_number_32(0x4000_1000), Ok(0x4_0001));
    assert_eq!(dma_core::page_number_32(16 * TIB - 4096), Ok(u32::MAX));
    assert!(dma_core::page_number_32(16 * TIB).is_err(), "16 TiB truncates to page 0");
    assert!(dma_core::page_number_32(16 * TIB + 0x5000).is_err(), "16 TiB + 20 KiB truncates to page 5");
}
