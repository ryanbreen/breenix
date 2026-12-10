"""Run console handback lock lifetime with the production trace exporter.

The mode-switch body and its native presentation diagnostic tail are extracted
unchanged; MMIO presentation is modeled. BREENIX_RECEIPT_SOURCE_REV selects a
source tree with the same mode-report and trace interfaces.
"""
import unittest
from pathlib import Path

from gt710_gr_live_unwind_test import item
import gt710_receipt_timing_test as timing


class ConsoleTraceLock(unittest.TestCase):
    run_fixture = timing.ReceiptTiming.run_fixture

    def test_handback_exports_after_unlock_with_a_detached_snapshot(self):
        # Public SET_MODE validation still precedes native activation. The
        # internal fallback now discovers an invalid index under SESSION.
        display = timing.source('kernel/src/gpu/display.rs')
        entry = item(display, 'pub(super) fn set_mode(')
        validation = entry.index('return Err(refusal(EINVAL, abi::mode_phase::VALIDATION, "unsupported display mode"));')
        self.assertLess(validation, entry.index('activate_mode_report(a.index)?'))

        process = timing.source('kernel/src/gpu/gk208/ce/process.rs')
        native = timing.source('kernel/src/gpu/gk208/native.rs')
        present = item(native, 'fn present_inner(')
        tail = present[present.index('    super::display_evidence::record(regs, head, surface, &receipt, mode);'):]
        tail = tail[:tail.index('    Ok(Some(receipt))')]
        raster = '\n'.join([
            timing.statement(native, 'static RASTER_LATE:'),
            item(native, 'pub(in crate::gk208) fn take_raster_late(')
            .replace('pub(in crate::gk208)', 'pub(crate)'),
        ])
        mode = item(process, 'pub(crate) fn set_mode(').replace('super::super::', '')
        trace = timing.source('kernel/src/gpu/gk208/presentation_trace.rs').replace('//!', '//')
        phases = item(timing.source('libs/gpu-abi/src/lib.rs'), 'pub mod mode_phase {')
        # The harness itself belongs to this check, including when old production
        # sources are selected by the revision environment variable.
        fixture = (Path(__file__).parent / 'fixtures/gt710_console_trace.rs').read_text()
        fixture = (fixture.replace('// MODE_FUNCTION', mode).replace('// TRACE', trace)
                   .replace('// NATIVE_TAIL', tail).replace('// RASTER_LATE', raster)
                   .replace('// PHASES', phases))
        self.run_fixture(fixture)


if __name__ == '__main__':
    unittest.main()
