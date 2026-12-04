#!/usr/bin/env python3
"""Compile the procfs xHCI routes and formatter for x86, then execute them.

The harness retains the source cfg attributes and match arms. Hardware reads
use distinct fixture values; the formatter itself comes from the kernel file.
On Apple Silicon the x86 host executable runs through Rosetta, without a VM.
"""
from pathlib import Path
import platform
import re
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
CHAR = re.compile(r"'(?:\\(?:x[0-9a-fA-F]{2}|u\{[0-9a-fA-F]+\}|.)|[^\\'\n])'")
RAW = re.compile(r'r(#*)"')


def brace_depths(text):
    """Brace depth before each byte of Rust source, skipping comments, strings and chars."""
    depths, depth, i = [0] * (len(text) + 1), 0, 0
    while i < len(text):
        skip = 0
        if text.startswith("//", i):
            skip = (text.find("\n", i) + 1 or len(text) + 1) - 1 - i
        elif text.startswith("/*", i):
            skip = text.index("*/", i) + 2 - i
        elif (raw := RAW.match(text, i)) and not (text[i - 1:i].isalnum() or text[i - 1:i] == "_"):
            skip = text.index('"' + raw.group(1), raw.end()) + 1 + len(raw.group(1)) - i
        elif text[i] == '"':
            j = i + 1
            while text[j] != '"':
                j += 2 if text[j] == "\\" else 1
            skip = j + 1 - i
        elif text[i] == "'" and (char := CHAR.match(text, i)):
            skip = char.end() - i
        if skip:
            depths[i:i + skip] = [depth] * skip
            i += skip
            continue
        depths[i] = depth
        depth += {"{": 1, "}": -1}.get(text[i], 0)
        i += 1
    depths[len(text)] = depth
    return depths


def outer_attributes(source, item):
    """The attributes directly above `item`, across blank lines, comments and multi-line attributes."""
    found, end = [], item
    while True:
        head = source[:end].rstrip()
        last = head.rsplit("\n", 1)[-1].lstrip()
        if last.startswith("//"):
            end = len(head) - len(head.rsplit("\n", 1)[-1])
        elif head.endswith("]"):
            depth, j = 0, len(head) - 1
            while True:
                depth += {"]": 1, "[": -1}.get(head[j], 0)
                if depth == 0:
                    break
                j -= 1
            if not head[:j].endswith("#"):
                return found
            found.append(head[j - 1:])
            end = j - 1
        else:
            return found


class XhciProcfsX86(unittest.TestCase):
    def test_routes_and_counter_output(self):
        source = (ROOT / "kernel/src/fs/procfs/mod.rs").read_text()
        attrs = r'(?:^[ \t]*#\[[^\n]+\]\n)*'
        module = re.search(attrs + r'^mod xhci;', source, re.M).group()
        # The routes must come from the reader x86 compiles. A reader split by
        # architecture, or routes nested in conditional blocks, would let this
        # harness take another target's arms.
        readers = [m.start() for m in re.finditer(r'^[ \t]*(?:pub(?:\([^)]*\))?[ \t]+)?fn read_entry\(',
                                                   source, re.M)]
        self.assertEqual(len(readers), 1, "procfs must define read_entry once, for every architecture")
        for attribute in outer_attributes(source, readers[0]):
            self.assertNotIn("cfg", attribute, "read_entry must not be conditionally compiled")
        depths = brace_depths(source)
        body = source.index("{", readers[0])
        end = next(i for i in range(body + 1, len(source)) if depths[i + 1] == depths[body])
        reader = source[readers[0]:end + 1]
        outer = re.search(r'\bmatch entry_type \{', reader)
        self.assertTrue(outer, "read_entry no longer matches on entry_type")
        top = depths[readers[0] + outer.end()]
        arms = []
        for arm in re.finditer(attrs + r'^([ \t]*)ProcEntryType::Xhci(?:Trace|Counters|Pointers) => [^\n]+',
                               reader, re.M):
            self.assertEqual(depths[readers[0] + arm.end(1)], top,
                             f"xHCI route is not an arm of read_entry's match: {arm.group().strip()}")
            arms.append(arm.group())
        for name in ("Trace", "Counters", "Pointers"):
            self.assertTrue(any(f"ProcEntryType::Xhci{name} =>" in arm for arm in arms),
                            f"procfs xHCI {name} match arm is missing")
        # The routes hand generator results to procfs's own `text` conversion.
        start = source.index("\nfn text(") + 1
        body = source.index("{", start)
        route_text = source[start:next(i for i in range(body + 1, len(source))
                                       if depths[i + 1] == depths[body]) + 1] + "\n"
        generator = ROOT / "kernel/src/fs/procfs/xhci.rs"
        helpers = ROOT / "kernel/src/fs/procfs/text.rs"
        module = module.replace('mod xhci;', f'#[path = "{generator}"] mod xhci;')
        harness = r'''
extern crate alloc;
use alloc::string::String;
use alloc::vec::Vec;
// The generators render through procfs's fallible text helpers.
#[allow(dead_code)]
#[path = "__HELPERS__"] mod text;
use text::oom;
pub mod drivers {
    pub mod hid_boot {
        pub static NONZERO_KBD_COUNT: core::sync::atomic::AtomicU64 =
            core::sync::atomic::AtomicU64::new(14);
    }
    pub mod xhci {
        pub fn state() -> &'static str { "running" }
        pub fn is_initialized() -> bool { true }
        pub fn interrupt_count() -> u64 { 15 }
        pub static POINTER_WRITE_FAILS: core::sync::atomic::AtomicBool =
            core::sync::atomic::AtomicBool::new(false);
        pub fn describe_pointers(text: &mut impl core::fmt::Write) -> core::fmt::Result {
            if POINTER_WRITE_FAILS.load(core::sync::atomic::Ordering::SeqCst) {
                return Err(core::fmt::Error);
            }
            text.write_str("pointer port=31 slot=32\n")
        }
        pub mod host_keys {
            use core::sync::atomic::AtomicU64;
            pub static QUEUED: AtomicU64 = AtomicU64::new(21);
            pub static REPLAYED: AtomicU64 = AtomicU64::new(22);
            pub static DISPATCHED: AtomicU64 = AtomicU64::new(23);
            pub static CHANGED: AtomicU64 = AtomicU64::new(24);
            pub static REPLAY_MAX_NS: AtomicU64 = AtomicU64::new(3_000_000_025);
        }
    }
}
pub mod tracing { pub mod providers { pub mod xhci {
    pub struct Counter(pub u64);
    impl Counter { pub fn aggregate(&self) -> u64 { self.0 } }
    pub static XHCI_MSI_EVENT_TOTAL: Counter = Counter(11);
    pub static XHCI_IRQ_ENTRY_TOTAL: Counter = Counter(12);
    pub static XHCI_LOCK_CONTENDED_TOTAL: Counter = Counter(13);
} } }
__MODULE__
#[path = "__GENERATOR__"] mod direct_generator;
enum ProcEntryType { XhciTrace, XhciCounters, XhciPointers }
__TEXT__
fn read(entry: ProcEntryType) -> Result<Vec<u8>, i32> {
    match entry { __ARMS__ }
}
fn read_text(entry: ProcEntryType) -> String {
    String::from_utf8(read(entry).expect("procfs xHCI read failed")).unwrap()
}
fn check_counters(output: &str) {
    for field in ["XHCI_MSI_EVENT_TOTAL=11", "XHCI_IRQ_ENTRY_TOTAL=12",
        "XHCI_LOCK_CONTENDED_TOTAL=13", "KBD_NONZERO_TOTAL=14",
        "HOSTKEY_QUEUED=21", "HOSTKEY_REPLAYED=22", "HOSTKEY_DISPATCHED=23",
        "HOSTKEY_CHANGED=24", "HOSTKEY_REPLAY_MAX_NS=3000000025"] {
        assert!(output.split_whitespace().any(|value| value == field),
            "missing {field} in {output:?}");
    }
}
#[test]
fn x86_routes_to_live_generators() {
    use core::sync::atomic::Ordering::SeqCst;
    assert_eq!(read_text(ProcEntryType::XhciTrace),
        "xhci state=running initialized=true interrupts=15\n");
    check_counters(&read_text(ProcEntryType::XhciCounters));
    assert_eq!(read_text(ProcEntryType::XhciPointers), "pointer port=31 slot=32\n");
    // A pointer snapshot the writer cannot hold reaches the reader as ENOMEM.
    drivers::xhci::POINTER_WRITE_FAILS.store(true, SeqCst);
    let failed = read(ProcEntryType::XhciPointers);
    drivers::xhci::POINTER_WRITE_FAILS.store(false, SeqCst);
    assert_eq!(failed, Err(-12));
}
#[test]
fn generator_formats_replay_measurements() {
    check_counters(&direct_generator::generate_xhci_counters().unwrap());
    assert_eq!(direct_generator::generate_xhci_trace().unwrap(),
        "xhci state=running initialized=true interrupts=15\n");
    assert_eq!(direct_generator::generate_xhci_pointers().unwrap(), "pointer port=31 slot=32\n");
}
'''.replace('__MODULE__', module).replace('__GENERATOR__', str(generator)).replace(
            '__HELPERS__', str(helpers)).replace('__TEXT__', route_text).replace('__ARMS__', '\n'.join(arms))
        target = 'x86_64-apple-darwin' if platform.system() == 'Darwin' else 'x86_64-unknown-linux-gnu'
        with tempfile.TemporaryDirectory(prefix='xhci-procfs-x86-') as directory:
            path = Path(directory)
            (path / 'check.rs').write_text(harness)
            command = ['rustc', '--edition=2021', '--test', '--target', target,
                       '-Dwarnings', str(path / 'check.rs'), '-o', str(path / 'check')]
            if platform.system() == 'Darwin':
                command = ['taskpolicy', '-b', *command]
            subprocess.run(command, check=True)
            subprocess.run([str(path / 'check'), '--test-threads=1'], check=True)


if __name__ == '__main__':
    unittest.main()
