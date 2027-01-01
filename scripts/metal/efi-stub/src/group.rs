//! The manager's one port as a member of a group (docs/metal/README.md, "A grouped port"): a switch that groups the
//! machine's ports by LACP passes nothing on a port until the other end speaks the protocol. The protocol itself is
//! the kernel's (`lacp.rs`, IEEE 802.1AX-2008 section 5.4). This is when the manager may go on to DHCP.
//!
//! Pure state: `manager/link.rs` tells it what came, whether there is a link, and what time it is in milliseconds.
use crate::lacp::{Mac, Port, FRAME};

/// How long a link may be silent before its port is a plain one.
pub const SILENCE: u64 = 3_000;
/// How long the manager waits for a link that comes late, or for a partner that speaks and does not agree.
pub const PATIENCE: u64 = 9_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Waiting,
    /// The other end does not speak LACP, or there is no agreement in time. The port works as it is, or does not.
    Plain,
    /// The port is in sync with its partner, and frames go both ways.
    Grouped,
}

pub struct Member {
    port: Port,
    from: Mac,
    started: u64,
    /// Since when there is a link.
    link: Option<u64>,
}

impl Member {
    pub fn new(from: Mac, now: u64) -> Self {
        let mut port = Port::new(from, 1, true);
        port.enable(true, now);
        Self { port, from, started: now, link: None }
    }

    /// Do what is due, and give the next frame to send. A port whose firmware cannot tell about its link counts as
    /// one with a link. It speaks without one too, because what the firmware says can be late.
    pub fn tick(&mut self, link: bool, now: u64) -> Option<[u8; FRAME]> {
        match (link, self.link) {
            (true, None) => {
                self.link = Some(now);
                if now > self.started && !self.heard() {
                    // Ask at once and often again: nobody was there to hear the first ones.
                    self.port.enable(false, now);
                    self.port.enable(true, now);
                }
            }
            (false, Some(_)) => self.link = None,
            _ => {}
        }
        self.port.poll(&self.from, now)
    }

    pub fn received(&mut self, frame: &[u8], now: u64) {
        self.port.received(frame, now);
    }

    /// Whether a partner speaks. One that never did has no address.
    fn heard(&self) -> bool {
        self.port.group().is_some_and(|group| group.partner != [0; 6])
    }

    pub fn state(&self, now: u64) -> State {
        let heard = self.heard();
        if heard && self.port.distributes() {
            State::Grouped
        } else if now >= self.started + PATIENCE || !heard && self.link.is_some_and(|since| now >= since + SILENCE) {
            State::Plain
        } else {
            State::Waiting
        }
    }
}
