//! A join on its way. The window keeps its own drawing until the host's is here, so a join that fails has
//! nothing to put back. A drawing that is all here is shown, also when its session has ended by then.
use super::collab::{plain, Session};
use std::time::{Duration, Instant};

/// A join is given up after this long without a byte from the host. A drawing that comes slowly takes
/// as long as it takes.
pub const PATIENCE: Duration = Duration::from_secs(15);

pub struct Joining {
    pub session: Session,
    /// What the status line says of it.
    pub status: String,
    /// When the host was last heard, and how many bytes it had sent by then.
    heard: Instant,
    arrived: usize,
}
#[derive(Debug, PartialEq, Eq)]
pub enum Step { Wait, Joined, Failed(String) }

impl Joining {
    pub fn new(session: Session, now: Instant) -> Self { Self { session, status: "Joining: waiting for the host".into(), heard: now, arrived: 0 } }
    /// What has become of the join, once the session took in all that is there by `now`.
    pub fn step(&mut self, now: Instant) -> Step {
        let (model, arrived) = (&self.session.core.model, self.session.core.arrived);
        if arrived != self.arrived { (self.heard, self.arrived) = (now, arrived); }
        if let Some(percent) = self.session.core.share() { self.status = format!("Joining: {percent}% of the drawing is here"); }
        // The host can close the session right behind its drawing, or while a dialog keeps that waiting here.
        if model.complete { return Step::Joined; }
        let why = match model.state {
            "disconnected" => match (model.reason.as_deref().unwrap_or_default(), arrived) {
                ("receive" | "send", 0) => "nobody answers at that address",
                ("disconnected", 0) => "nobody hosts a session there",
                (reason, _) => plain(reason),
            },
            _ if now.duration_since(self.heard) < PATIENCE => return Step::Wait,
            "connecting" => "no answer for 15 seconds",
            _ => "the drawing stopped coming 15 seconds ago",
        };
        Step::Failed(format!("Could not join: {why}"))
    }
}
