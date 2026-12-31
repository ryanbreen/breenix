#!/usr/bin/env python3
"""Exercise the production procfs lookup with one registered entry."""

from pathlib import Path
import subprocess
import sys
import tempfile


ROOT = Path(__file__).resolve().parents[1]
SOURCE = (ROOT / "kernel/src/fs/procfs/mod.rs").read_text()


def function(name):
    start = SOURCE.index(f"pub fn {name}(")
    return SOURCE[start : SOURCE.index("\n}", start) + 2]


FIXTURE = r'''
extern crate alloc;

#[derive(Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // No sysctl is registered here.
enum ProcEntryType { TraceReceiveCounters, Bus(()), Sysfs(()), Sysctl(()) }

impl ProcEntryType {
    fn name(&self) -> &'static str { "rx_counters" }
    fn path(&self) -> &'static str { "/proc/trace/rx_counters" }
}

#[derive(Clone)]
pub struct ProcEntry { entry_type: ProcEntryType }

impl ProcEntry {
    fn new(entry_type: ProcEntryType) -> Self { Self { entry_type } }
}

struct ProcFs { entries: [ProcEntry; 1] }

impl ProcFs {
    fn lock(&self) -> &Self { self }
}

static PROCFS: ProcFs = ProcFs {
    entries: [ProcEntry { entry_type: ProcEntryType::TraceReceiveCounters }],
};

mod bus { pub fn lookup(_: &str) -> Option<()> { None } }
mod sysfs { pub fn lookup(_: &str) -> Option<()> { None } }
fn lookup_pid_path(_: &str) -> Option<ProcEntry> { None }
fn lookup_pid_relative(_: &str) -> Option<ProcEntry> { None }
fn lookup_trace_teardown_path(_: &str) -> Option<ProcEntry> { None }
fn lookup_bond_path(_: &str) -> Option<ProcEntry> { None }

#[test]
fn receive_counters_require_the_registered_path() {
    let counters = |entry: Option<ProcEntry>| {
        entry.is_some_and(|entry| entry.entry_type == ProcEntryType::TraceReceiveCounters)
    };
    assert!(counters(lookup_by_path("/proc/trace/rx_counters")));
    assert!(counters(lookup("trace/rx_counters")));
    assert!(lookup_by_path("/proc/rx_counters").is_none());
    assert!(lookup("rx_counters").is_none());
}
'''


if __name__ == "__main__":
    production = "\n".join(function(name) for name in ("lookup", "lookup_by_path"))
    with tempfile.TemporaryDirectory(prefix="breenix-procfs-lookup-") as tmp:
        source = Path(tmp) / "lookup.rs"
        binary = Path(tmp) / "lookup"
        source.write_text(FIXTURE + production)
        subprocess.run(
            ["rustc", "--edition=2021", "-Dwarnings", "--test", str(source), "-o", str(binary)],
            cwd=ROOT,
            check=True,
        )
        sys.exit(subprocess.run([str(binary)]).returncode)
