"""A dead address space must not be walked before publishing its zombie."""
from pathlib import Path
import unittest

from suite_collection_test import run_rust

ROOT = Path(__file__).resolve().parents[1]


class ArmExitDeferral(unittest.TestCase):
    def test_exit_hook_takes_its_receipt_from_the_choice(self):
        source = (ROOT / 'kernel/src/task/process_task.rs').read_text()
        self.assertIn('#[cfg(target_arch = "aarch64")]\n                    let tables_only = true;', source)
        self.assertIn('#[cfg(target_arch = "x86_64")]\n                    let tables_only = own_space_taken;', source)
        self.assertIn('exit_receipt::exit_reclaim(process, already_terminated, deferred_release, tables_only)', source)

    def test_exit_hands_large_unmapped_root_to_bounded_reclaimer(self):
        run_rust(self, r'''
#[path = "@ROOT@/kernel/src/task/exit_receipt.rs"]
mod exit_receipt;
use exit_receipt::{exit_reclaim, ExitTables};
struct Process { pages: usize, receipts: usize }
struct Pending { pages: usize }
impl ExitTables for Process {
    type Pending = Pending;
    fn defer_remaining_tables(&mut self) -> Option<Pending> {
        (self.pages != 0).then(|| self.defer_process_resources())
    }
    fn defer_process_resources(&mut self) -> Pending {
        self.receipts += 1;
        Pending { pages: std::mem::take(&mut self.pages) }
    }
}
#[test]
fn zombie_publication_hands_every_leaf_to_one_receipt() {
    // ARM64 passes true; x86_64 passes whether Phase 0 took the row's own space.
    for tables_only in [true, false] {
        let mut process = Process { pages: 32768, receipts: 0 };
        let pending = exit_reclaim(&mut process, false, false, tables_only)
            .expect("lost retirement receipt");
        assert_eq!((process.pages, process.receipts, pending.pages), (0, 1, 32768),
            "receipt must retain the leaf custody for the existing bounded drain");
        assert!(exit_reclaim(&mut process, true, false, tables_only).is_none(),
            "repeat exit issued another receipt");
        assert_eq!(process.receipts, 1);
    }
}
#[test]
fn a_deferred_release_still_gets_its_receipt() {
    for tables_only in [true, false] {
        let mut process = Process { pages: 7, receipts: 0 };
        let pending = exit_reclaim(&mut process, true, true, tables_only).expect("lost deferred receipt");
        assert_eq!((process.receipts, pending.pages), (1, 7));
    }
}
'''.replace('@ROOT@', str(ROOT)))


if __name__ == '__main__':
    unittest.main()
