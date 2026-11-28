//! E1-8 (plan 5.6): each driver under `kernel/src/drivers` takes memory for a device through
//! `dma::alloc`, with the address limit its controller reports. A driver
//! that called the frame allocator itself would get frames from `NORMAL`,
//! above 4 GiB, while `DMA32` still had room, and a 32-bit device would
//! fail or write elsewhere. This lists each frame-allocator call under
//! `kernel/src/drivers` and fails on any, so a new driver cannot skip its
//! limit.
//!
//! E1-9 (plan 5.6, 6.1): the heap is no longer DMA memory, so each device
//! address in the device directories comes from `dma::bus_address` or a
//! `DmaBuffer`, not from a private translation of a kernel address.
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

/// The code under `kernel/src`'s device directories that turns a kernel
/// address into a device address by itself: a private `virt_to_phys`, a
/// subtraction of the direct map's offset, or `kernel_va_to_ipa`. Each is
/// right only for direct-map and image memory, and reports no error when
/// given other memory.
const PRIVATE_TRANSLATIONS: [&str; 4] = [
    "fnvirt_to_phys(",
    "-crate::memory::physical_memory_offset()",
    "checked_sub(crate::memory::physical_memory_offset()",
    "kernel_va_to_ipa(",
];

/// The directories whose code hands memory to devices.
const DEVICE_DIRS: [&str; 3] = ["drivers", "gpu", "console"];

/// Each line's code before any `//` comment, squeezed of whitespace, so a
/// call rustfmt splits after its receiver is still one line's text. Unlike
/// `code_only` it does not track string literals, so a `'"'` character
/// literal in the device code cannot hide the rest of a file.
fn private_translations(source: &str) -> Vec<(usize, &'static str)> {
    let mut found = Vec::new();
    for (index, line) in source.lines().enumerate() {
        let code = line.split("//").next().unwrap_or("");
        let squeezed: String = code.chars().filter(|c| !c.is_whitespace()).collect();
        for pattern in PRIVATE_TRANSLATIONS {
            if squeezed.contains(pattern) {
                found.push((index + 1, pattern));
            }
        }
    }
    found
}

/// Check first (plan E1-9, "Tests"; 5.6): after E1-9 a heap buffer is a
/// slab object, or a span or vmap block whose pages are order-0 frames in no
/// order, so a driver's own translation of it gives the device a wrong
/// address and no error (`a_span_buffer_gets_a_wrong_address_from_the_private_translation`).
/// Each address a device is given comes from `dma::bus_address`, which
/// refuses span and vmap memory at the call, or from a `DmaBuffer`. The old
/// tree has 8 private `virt_to_phys` helpers (AHCI and 7 virtio drivers),
/// and e1000, the GPU core and the console translate by the offset or by
/// `kernel_va_to_ipa`, which is red.
#[test]
fn device_addresses_come_only_from_the_dma_api() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../kernel/src");
    let mut files = Vec::new();
    for dir in DEVICE_DIRS {
        rust_files(&src.join(dir), &mut files);
    }
    files.sort();
    assert!(files.len() > 100, "the scan reaches the device directories");
    let mut offenders = Vec::new();
    for file in &files {
        let source = std::fs::read_to_string(file).expect("kernel source");
        for (line, pattern) in private_translations(&source) {
            offenders.push(format!("{}:{line} {pattern}", file.strip_prefix(&src).unwrap().display()));
        }
    }
    assert!(offenders.is_empty(), "{} private device-address translations bypass dma::bus_address:\n{}", offenders.len(), offenders.join("\n"));
}

/// The scan sees each form of private translation in code, across the
/// spacing rustfmt gives it, and not in a comment; a physical address
/// turned into a direct-map one is not a translation for a device.
#[test]
fn the_translation_scan_sees_code_and_not_comments() {
    let source = "fn virt_to_phys(addr: u64) -> u64 {\n    addr - crate::memory::physical_memory_offset().as_u64()\n}\n/// Unlike kernel_va_to_ipa(va), this checks.\nlet c = '\"';\nlet p = va\n    .checked_sub(crate::memory::physical_memory_offset().as_u64());\nlet q = crate::platform_config::kernel_va_to_ipa(va); // kernel_va_to_ipa(\nlet v = crate::memory::physical_memory_offset().as_u64() + pa;\n";
    let found: Vec<usize> = private_translations(source).into_iter().map(|(line, _)| line).collect();
    assert_eq!(found, [1, 2, 7, 8]);
}

const SPAN_BASE: u64 = 0xffff_8080_0000_0000;
const DIRECT: u64 = 0xffff_8000_0000_0000;
/// Order-0 frames backing the three pages that the offset 8 KiB buffer touches.
const FRAMES: [u64; 3] = [0x8000_9000, 0x8000_3000, 0x8000_c000];

/// A span window and a direct map.
struct Space;

impl dma_core::AddressSpace for Space {
    fn region(&self, va: u64) -> dma_core::Region {
        if (SPAN_BASE..SPAN_BASE + (1 << 30)).contains(&va) {
            dma_core::Region::Window { window: 0 }
        } else if (DIRECT..DIRECT + (1 << 40)).contains(&va) {
            dma_core::Region::DirectMap
        } else {
            dma_core::Region::Other
        }
    }

    fn bus(&self, va: u64) -> Option<u64> {
        match va {
            _ if (SPAN_BASE..SPAN_BASE + FRAMES.len() as u64 * 4096).contains(&va) => {
                Some(FRAMES[((va - SPAN_BASE) / 4096) as usize] + va % 4096)
            }
            _ if (DIRECT..DIRECT + (1 << 40)).contains(&va) => Some(va - DIRECT),
            _ => None,
        }
    }
}

/// An 8 KiB heap buffer under the routed heap (6.1 row 2) is a span block
/// across noncontiguous frames. The drivers' private
/// translations give it an address with no error: x86's direct-map offset
/// (AHCI's x86 arm and the virtio copies, `va - offset`) and ARM64's
/// `kernel_va_to_ipa`. Neither is the first frame's, and neither puts the
/// second page at the second frame, so a device would read and write other
/// memory. `bus_address` refuses the buffer, and the same 8 KiB from
/// `dma::alloc`, a direct-map run, is accepted at its frame.
#[test]
fn a_span_buffer_gets_a_wrong_address_from_the_private_translation() {
    let buffer = SPAN_BASE + 0x40;
    assert_eq!(dma_core::AddressSpace::bus(&Space, buffer + 8191), Some(FRAMES[2] + 63));
    let x86 = buffer.checked_sub(DIRECT).expect("the window lies above the direct map's offset");
    let arm64 = arm64_boot_contract::kernel_va_to_ipa(buffer, 0);
    for (name, private) in [("x86 offset", x86), ("ARM64 kernel_va_to_ipa", arm64)] {
        assert_ne!(private, FRAMES[0] + 0x40, "{name}: the private translation found the first frame");
        assert_ne!(private + 4096 - 0x40, FRAMES[1], "{name}: the private translation found the second frame");
    }
    assert_eq!(dma_core::bus_address(&Space, buffer, 8192), Err(dma_core::DmaError::Window { window: 0 }));
    let run = DIRECT + 0x8000_4000;
    assert_eq!(dma_core::bus_address(&Space, run, 8192), Ok(0x8000_4000));
}
