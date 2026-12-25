/// Whether the machine would stop with this process. Any other runner ends when it is
/// done, for whoever started it.
fn is_pid_one() -> bool { process::getpid().is_ok_and(|pid| pid.raw() == 1) }

impl Suite {
    fn records_memory(&self, scoped: bool, only: Option<&str>) -> bool {
        scoped && self.id == "gui-apps" || only.is_none() && process::getpid().is_ok_and(|pid| pid.raw() == 1)
    }

    fn finish_run(
        &self, suite_start: Option<i128>, scoped: bool, sequenced: bool, failed: usize,
        reclaimed: bool, finalize: impl FnOnce(), title: &str, subtitle: &str,
        states: &[Vec<State>], verdict: Verdict<'_>, only: Option<&str>,
        feed: &mut Feed, screen: &mut Screen, evidence: &mut Option<evidence::Upload>,
    ) {
        let ms = ms_since(suite_start);
        emit(&std::format!("SUITE {} ELAPSED ms={}", self.id, ms));
        finalize();
        feed.finish(std::format!("DONE {}.{} s", ms / 1000, ms % 1000 / 100));
        // A nested runner leaves the outer suite's display alone. The desktop
        // gui-apps child owns the final panel because init only supervises it.
        if !scoped || self.id == "gui-apps" {
            if self.defer_display { *screen = Screen::open(false, self.id == "gpu"); }
            if !screen.gui { screen.draw(self, title, subtitle, states, verdict, feed, only); }
            if let Some(upload) = evidence {
                emit(&upload.capture("suite-final-panel", evidence_scanout, evidence_transfer));
            }
        }
        if scoped {
            if sequenced && !sequence::is_member() {
                emit(&std::format!("SUITE_SEQUENCE READY {}", self.id));
                sequence::finish();
            }
            process::exit(if failed == 0 && reclaimed { 0 } else { 1 });
        }
        // Another suite of the sequence still replaces this one.
        if !is_pid_one() && (only.is_some() || !sequenced) {
            process::exit(if failed == 0 && reclaimed { 0 } else { 1 });
        }
    }
}
