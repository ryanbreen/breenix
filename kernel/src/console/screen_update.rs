impl Screen {
    /// Draw the rows that differ from what the screen shows, then flush them.
    /// Returns how many rows were written.
    fn update(&mut self, snapshot: &Snapshot) -> usize {
        if !self.cleared {
            raster::clear(&mut self.shadow, &self.layout);
            let result = if !self.display.write(&self.shadow, 0..self.layout.height, may_draw) {
                Err("the screen clear could not write its backing")
            } else if !may_draw() {
                Err("the display changed owners during screen clear")
            } else {
                self.display.flush(0..self.layout.height)
            };
            self.last_failure = result.err();
            self.cleared = result.is_ok();
            if !self.cleared {
                self.complete = false;
                return 0;
            }
        }
        let mut drawn = 0;
        let mut failed = false;
        let mut dirty: Option<core::ops::Range<usize>> = None;
        for row in 0..snapshot.rows {
            let (cursor_row, cursor_col) = snapshot.cursor;
            let cursor = (snapshot.cursor_visible && cursor_row == row).then_some(cursor_col);
            let text = snapshot.row(row);
            if self.shown.get(row).is_some_and(|s| s.cursor == cursor && s.text == text) {
                continue;
            }
            match self.face.as_deref() {
                Some(face) => raster::draw_text(&mut self.shadow, &self.layout, row, text, cursor, face),
                None => raster::draw_row(&mut self.shadow, &self.layout, row, text, cursor),
            }
            let band = self.layout.band(row);
            if self.display.write(&self.shadow, band.clone(), may_draw) {
                self.shown.set(row, text, cursor);
                drawn += 1;
                dirty = Some(match dirty {
                    Some(lines) => lines.start.min(band.start)..lines.end.max(band.end),
                    None => band,
                });
            } else {
                self.shown.clear(row);
                self.last_failure = Some("the screen band could not write its backing");
                failed = true;
            }
        }
        if let Some(lines) = dirty {
            let flushed = if may_draw() { self.display.flush(lines.clone()) }
                else { Err("the display changed owners before screen flush") };
            if let Err(error) = flushed {
                self.last_failure = Some(error);
                // The rows are drawn and flushed again on the next pass.
                let line_height = self.layout.font.line_height();
                for row in lines.start / line_height..lines.end.div_ceil(line_height) {
                    self.shown.clear(row);
                }
                failed = true;
            }
        }
        if self.panel_dirty {
            if let Some(panel) = &self.panel {
                if !may_draw_panel() {
                    self.complete = false;
                    return drawn;
                }
                panel.paint(&mut self.shadow, &self.layout);
                let rows = panel.rows();
                let result = if !self.display.write(&self.shadow, rows.clone(), may_draw_panel) {
                    Err("the console panel could not write its backing")
                } else if !may_draw_panel() {
                    Err("the display changed owners before panel flush")
                } else { self.display.flush(rows) };
                if let Err(error) = result {
                    self.last_failure = Some(error);
                    failed = true;
                } else { self.panel_dirty = false; }
            } else { self.panel_dirty = false; }
        }
        self.complete = !failed && self.shown.all_drawn();
        if self.complete {
            self.last_failure = None;
            self.frames += 1;
        }
        #[cfg(target_arch="x86_64")]
        SHOWN_HEAP_BYTES.store(self.shown.heap_bytes(), Ordering::Relaxed);
        drawn
    }
}
