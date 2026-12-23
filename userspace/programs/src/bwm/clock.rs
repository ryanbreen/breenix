//! UI-clock sampling and compositor progress, adapted from lane 2A (6e0001a6).
#[path = "../clock_text.rs"]
mod clock_text;
pub(super) use clock_text::format_clock;
use libbreenix::{ui_clock, window::abi};

pub(super) struct Clock {
    test: bool,
    epoch: u64,
    now: u64,
    wall: u64,
    drawn_sec: i64,
    presented: u64,
    participant: Option<ui_clock::Participant>,
}

impl Clock {
    pub(super) fn new(test: bool) -> Self {
        let mut clock = Self {
            test,
            epoch: 0,
            now: 0,
            wall: 0,
            drawn_sec: 0,
            presented: 0,
            participant: None,
        };
        clock.begin_epoch();
        clock.drawn_sec = clock.wall_sec();
        clock
    }

    pub(super) fn participate(&mut self) -> Result<(), String> {
        self.participant = ui_clock::Participant::compositor_configured()?;
        Ok(())
    }

    /// Call only after COMPOSITOR_ACK has been accepted by the kernel.
    pub(super) fn acknowledged(&self) {
        if let Some(participant) = &self.participant {
            participant.accepted(ui_clock::Stamp { epoch: self.epoch, now_ns: self.now });
        }
    }

    pub(super) fn begin_epoch(&mut self) {
        loop {
            let epoch = ui_clock::epoch();
            let now = ui_clock::now_ns();
            let wall = ui_clock::wall_ns();
            if epoch == ui_clock::epoch() {
                if epoch != self.epoch {
                    self.presented = 0;
                }
                self.epoch = epoch;
                self.now = now;
                self.wall = wall;
                return;
            }
        }
    }

    pub(super) fn wall_sec(&self) -> i64 {
        (self.wall / 1_000_000_000) as i64
    }

    /// Stepped sessions acknowledge time without scheduling chrome-only composites.
    pub(super) fn due(&self) -> bool {
        !self.test && self.wall_sec() != self.drawn_sec
    }

    pub(super) fn update_clock(&mut self) -> Option<i64> {
        let sec = self.wall_sec();
        if !self.due() {
            return None;
        }
        self.drawn_sec = sec;
        Some(sec)
    }

    /// Absorb time into a scene composite that has already passed input pacing.
    /// A stepped epoch alone leaves scheduling to scene changes.
    pub(super) fn scene_clock(&mut self) -> Option<i64> {
        let sec = self.wall_sec();
        if sec == self.drawn_sec { return None; }
        self.drawn_sec = sec;
        Some(sec)
    }

    pub(super) fn presented(&mut self, serial: u64) {
        self.presented = serial;
    }

    pub(super) fn acknowledgment(&self, claim_epoch: u64) -> abi::CompositorAck {
        abi::CompositorAck {
            claim_epoch,
            epoch: self.epoch,
            handled_serial: 0,
            presented: self.presented,
            next_deadline_ns: if self.test { 0 } else {
                self.now.saturating_add(1_000_000_000 - self.wall % 1_000_000_000)
            },
            flags: if self.test && self.presented == 0 { abi::compositor_ack_flags::NONE_NEEDED } else { 0 },
            reserved: 0,
        }
    }
}
