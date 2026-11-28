use super::{diagnostics, flush_panel, Feed, Screen};

impl Screen {
    pub(super) fn frame(&mut self, feed: &Feed) {
        if self.session_active {
            return;
        }
        if self.gui {
            self.stage_result(crate::suite_stage::tick());
            return;
        }
        let (Some(fb), Some(area), true) = (self.fb.as_mut(), self.area, self.live) else {
            return;
        };
        Self::with_live(feed, |live| diagnostics::draw_live(fb, area, live));
        flush_panel(fb);
    }
}
