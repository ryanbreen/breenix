"""Check the ordering at the display and memory ownership boundaries."""
from pathlib import Path
import unittest


ROOT = Path(__file__).resolve().parents[1] / 'libs/libbreenix/src'


class ScreenProofLifetimeTest(unittest.TestCase):
    def test_intent_lays_out_every_page_under_one_settled_display_lease(self):
        show = (ROOT / 'suite_intent.rs').read_text().split('pub(super) fn show(', 1)[1]
        custody = (ROOT / 'suite_intent_frame.rs').read_text()
        self.assertLess(custody.index('gpu::modes()'), custody.index('graphics::take_over_display()'))
        self.assertLess(show.index('display.takeover()'), show.index('picture_pages('))
        self.assertEqual(show.count('display.takeover()'), 1)
        self.assertNotIn('self.takeover()', (ROOT / 'suite_intent.rs').read_text())

    def test_screen_upload_state_drops_before_the_memory_reading(self):
        run = (ROOT / 'suite.rs').read_text()
        self.assertLess(run.rindex('screen::upload_pending('), run.index('drop(screen_upload);'))
        self.assertLess(run.index('drop(screen_upload);'), run.index('memory_sample(self.id, "after"'))
        self.assertNotIn('static UPLOAD', (ROOT / 'suite_screen.rs').read_text())

    def test_end_evidence_waits_for_the_first_intent_hold(self):
        run = (ROOT / 'suite.rs').read_text().split('for checkpoint in screen::collect(self.id, &name)', 1)[1]
        flow = run.split('if self.gui && case.supervisor.is_some()', 1)[0]
        self.assertLess(flow.index('if let Some(picture)'), flow.index('screen::upload_pending('))
        show = (ROOT / 'suite_intent.rs').read_text().split('pub(super) fn show(', 1)[1]
        self.assertIn('if !uploaded { upload(); }', show)


if __name__ == '__main__':
    unittest.main()
