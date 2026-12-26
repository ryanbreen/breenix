impl Screen {
    /// Coalesce producer changes and elapsed time to at most four panel refreshes per second.
    /// A full repaint bypasses the deadline to restore the display, including point 15.
    fn refresh_panel(&mut self, fg: usize) {
        if fg != 0 {
            // The switch's full clear leaves this VT's reserved band blank. Keep
            // its shadow and scanout stable while tty1's serial producer advances.
            self.panel = None;
            self.panel_dirty = false;
            self.panel_updated_ms = None;
            return;
        }
        boot_ribbon::drain();
        if !self.layout.suite_panel { return; }
        let (seconds, nanos) = crate::time::get_monotonic_time_ns();
        let now = seconds.saturating_mul(1000).saturating_add(nanos / 1_000_000);
        if self.panel_updated_ms.is_some_and(|last| now.saturating_sub(last) < 250) { return; }
        let Some(reached) = boot_ribbon::reached() else { return; };
        let Some(suite) = boot_ribbon::suite_status() else { return; };
        let Some(wanted) = panel::Panel::new(&self.layout, suite, reached, self.ribbon_drop, now)
            else { return; };
        self.panel_updated_ms = Some(now);
        let wanted = Some(wanted);
        if wanted != self.panel {
            self.panel = wanted;
            self.panel_dirty = true;
        }
    }
}
