#!/usr/bin/env python3
"""The executor's selection gate fails a run whose selection names no test.

Ruling DEV-104(3): a kernel built with BREENIX_BOOT_TESTS_ONLY whose list
names a test this architecture does not register must fail the run, not boot
fewer cases. tests/boot_test_selection.rs checks the name matching alone; this
checks the executor's own branch (#3377 review).

It takes from kernel/src/test_framework/executor.rs, verbatim: the
`if let Some(list) = SELECTION { ... }` block at the top of run_all_tests,
`fn selected`, and, where the tree has them, `static SELECTION_REFUSED` and
`fn registered_here`. It compiles them with the tree's
kernel/src/test_framework/selection.rs (when present), a three-test registry
stub with one test registered only on another architecture, a fixed SELECTION
and a serial_println! that records lines. Each case is its own binary.

Run: python3 tests/boot_test_selection_gate_test.py
"""
from pathlib import Path
import os
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
EXECUTOR = ROOT / "kernel/src/test_framework/executor.rs"
SELECTION_RS = ROOT / "kernel/src/test_framework/selection.rs"


def balanced(source, opening):
    """Index just past the brace matching source[opening], skipping strings."""
    depth, index, in_string = 0, opening, False
    while True:
        char = source[index]
        if in_string:
            if char == "\\":
                index += 1
            elif char == '"':
                in_string = False
        elif char == '"':
            in_string = True
        elif char == "{":
            depth += 1
        elif char == "}":
            depth -= 1
            if depth == 0:
                return index + 1
        index += 1


def item(source, header):
    start = source.find(header)
    if start < 0:
        return None
    return source[start:balanced(source, source.index("{", start))]


def gate_block(source):
    body = item(source, "pub fn run_all_tests(")
    start = body.index("if let Some(list) = SELECTION {")
    return body[start:balanced(body, body.index("{", start))]


def refused_static(source):
    for line in source.splitlines():
        if line.startswith("static SELECTION_REFUSED"):
            return line
    return ""


HARNESS = r'''
#![allow(dead_code, unused_imports)]
use std::sync::Mutex;
static LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());
macro_rules! serial_println {
    ($($arg:tt)*) => { crate::LINES.lock().unwrap().push(format!($($arg)*)) };
}
mod test_framework {
    __SELECTION_MODULE__
    pub mod executor {
        use core::sync::atomic::{AtomicBool, AtomicU8, Ordering};
        pub struct Arch(bool);
        impl Arch { pub fn matches_current(&self) -> bool { self.0 } }
        pub struct TestDef { pub name: &'static str, pub arch: Arch }
        pub struct Subsystem { pub tests: &'static [TestDef] }
        pub static SUBSYSTEMS: &[Subsystem] = &[Subsystem { tests: &[
            TestDef { name: "a_test", arch: Arch(true) },
            TestDef { name: "b_test", arch: Arch(true) },
            TestDef { name: "other_arch_test", arch: Arch(false) },
        ] }];
        const SELECTION: Option<&str> = Some(__LIST__);
        __REFUSED__
        __SELECTED__
        __REGISTERED__
        pub fn gate() -> u32 {
            __GATE__
            0
        }
        pub fn select(name: &str) -> bool { selected(name) }
    }
}
fn main() {
    let failures = test_framework::executor::gate();
    println!("failures={}", failures);
    for line in super_lines() { println!("line={}", line); }
    for name in ["a_test", "b_test"] {
        println!("selected:{}={}", name, test_framework::executor::select(name));
    }
}
fn super_lines() -> Vec<String> { LINES.lock().unwrap().clone() }
'''


def run_case(scratch, source, selection_module, index, selection):
    text = (HARNESS
            .replace("__SELECTION_MODULE__", selection_module)
            .replace("__LIST__", '"' + selection + '"')
            .replace("__REFUSED__", refused_static(source))
            .replace("__SELECTED__", item(source, "fn selected(") or "")
            .replace("__REGISTERED__", item(source, "fn registered_here(") or "")
            .replace("__GATE__", gate_block(source)))
    program = scratch / f"case{index}.rs"
    program.write_text(text)
    binary = scratch / f"case{index}"
    subprocess.run([os.environ.get("RUSTC", "rustc"), "--edition=2021", "-o", str(binary),
                    str(program)], check=True)
    output = subprocess.run([str(binary)], check=True, stdout=subprocess.PIPE,
                            text=True).stdout.splitlines()
    failures = int(output[0].removeprefix("failures="))
    lines = [line.removeprefix("line=") for line in output if line.startswith("line=")]
    chosen = {line.split("=")[0].removeprefix("selected:"): line.endswith("=true")
              for line in output if line.startswith("selected:")}
    return failures, lines, chosen


CASES = [
    # (name, selection, failures, serial lines, selected a_test, selected b_test)
    ("a misspelt name fails the run before any test and selects nothing",
     "a_test,b_tset", 1,
     ["[BOOT_TESTS:SELECTION:a_test,b_tset]", "[BOOT_TESTS:SELECTION_UNMATCHED:b_tset]",
      "[BOOT_TESTS:FAIL:SELECTION]"], False, False),
    ("a test registered only on another architecture is unmatched here",
     "a_test,other_arch_test", 1,
     ["[BOOT_TESTS:SELECTION:a_test,other_arch_test]",
      "[BOOT_TESTS:SELECTION_UNMATCHED:other_arch_test]", "[BOOT_TESTS:FAIL:SELECTION]"],
     False, False),
    ("a selection naming only registered tests runs exactly those",
     " a_test ", 0, ["[BOOT_TESTS:SELECTION: a_test ]"], True, False),
]


def main():
    source = EXECUTOR.read_text()
    selection_module = (f'#[path = "{SELECTION_RS}"] pub mod selection;'
                        if SELECTION_RS.exists() else "pub mod selection {}")
    failed = 0
    with tempfile.TemporaryDirectory(prefix="boot-test-selection-gate-") as temporary:
        for index, (name, selection, failures, lines, a_test, b_test) in enumerate(CASES):
            got = run_case(Path(temporary), source, selection_module, index, selection)
            want = (failures, lines, {"a_test": a_test, "b_test": b_test})
            if got != want:
                failed += 1
                print(f"FAIL: {name}\n  want {want}\n  got  {got}")
            else:
                print(f"ok: {name}")
    print(f"{len(CASES) - failed} of {len(CASES)} passed")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
