"""/proc/breenix/reclaim's total must equal the census's per-row sum.

Defect it catches: bbench's fork-exec wait (await_reclamation) ends when the
total reads 0. A total that misses a settle never reaches 0 and fails the
sample; one that misses a creation, or a row dropped while still counting,
reads 0 while the census still owes frames and ends the timed window early.
"""
from pathlib import Path
import re
import unittest

from suite_collection_test import run_rust
from suite_memory_reclaim_settle_test import method

ROOT = Path(__file__).resolve().parents[1]


def drop_impl(source):
    start = source.index('impl Drop for Process {')
    opening = source.index('{', start)
    depth = 1
    end = opening + 1
    while depth:
        depth += (source[end] == '{') - (source[end] == '}')
        end += 1
    return source[start:end]


class ReclaimOutstandingTotal(unittest.TestCase):
    def test_total_matches_the_census_through_create_settle_and_drop(self):
        process = (ROOT / 'kernel/src/process/process.rs').read_text()
        manager = (ROOT / 'kernel/src/process/manager.rs').read_text()
        procfs = (ROOT / 'kernel/src/fs/procfs/mod.rs').read_text()
        # The file prints the total itself, not a census.
        arm = procfs[procfs.index('ProcEntryType::Reclaim => render('):]
        arm = arm[:arm.index('.map(String::into_bytes)')]
        self.assertIn('retirement_receipts_outstanding()', arm)
        self.assertNotIn('with_process_manager', arm)
        total = re.search(r'static RETIREMENT_RECEIPTS_OUTSTANDING:[^;]*;', process, re.S).group(0)
        start = process.index('\npub(crate) fn retirement_receipts_outstanding(') + 1
        reader = process[start:process.index('\n}\n', start) + 2]
        methods = '\n'.join(method(process, name) for name in (
            'note_receipt_created', 'settle_retirement_receipt'))
        census = method(manager, 'outstanding_retirement_receipts')
        run_rust(self, r'''
@TOTAL@
@READER@
struct Process { retirement_receipts: u32 }
impl Process {
    fn new() -> Self { Process { retirement_receipts: 0 } }
    fn outstanding_retirement_receipts(&self) -> u32 { self.retirement_receipts }
    fn latch_retired_if_settled(&mut self) -> bool { self.retirement_receipts == 0 }
    @METHODS@
}
@DROP@
struct Manager { processes: std::collections::BTreeMap<u64, Process> }
impl Manager { @CENSUS@ }

#[test]
fn total_is_the_census_sum_at_every_step() {
    let mut manager = Manager { processes: Default::default() };
    let check = |manager: &Manager| {
        assert_eq!(retirement_receipts_outstanding(), manager.outstanding_retirement_receipts());
    };
    for pid in 1..=3 { manager.processes.insert(pid, Process::new()); }
    // An exit's receipt, an exec's superseded roots and a second exit.
    manager.processes.get_mut(&1).unwrap().note_receipt_created();
    manager.processes.get_mut(&2).unwrap().note_receipt_created();
    manager.processes.get_mut(&2).unwrap().note_receipt_created();
    manager.processes.get_mut(&3).unwrap().note_receipt_created();
    check(&manager);
    assert_eq!(retirement_receipts_outstanding(), 4);
    // A drain settles one of row 2's receipts, then row 1's only one.
    assert!(!manager.processes.get_mut(&2).unwrap().settle_retirement_receipt());
    assert!(manager.processes.get_mut(&1).unwrap().settle_retirement_receipt());
    check(&manager);
    // A settle naming a row with no receipt saturates and leaves the total.
    assert!(manager.processes.get_mut(&1).unwrap().settle_retirement_receipt());
    check(&manager);
    // An unconditional removal drops a row still counting one receipt.
    drop(manager.processes.remove(&3));
    check(&manager);
    assert!(manager.processes.get_mut(&2).unwrap().settle_retirement_receipt());
    check(&manager);
    assert_eq!(retirement_receipts_outstanding(), 0);
}
'''.replace('@TOTAL@', total).replace('@READER@', reader).replace('@METHODS@', methods)
           .replace('@DROP@', drop_impl(process)).replace('@CENSUS@', census))


if __name__ == '__main__':
    unittest.main()
