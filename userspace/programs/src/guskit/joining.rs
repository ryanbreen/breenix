//! A join on its way: another's drawing, of a member (`tabs::Visit`) or by the address of its host. The window shows what it
//! did until all of it is here, and then has it in a tab. One that is all here is shown also when its session has ended by
//! then.
use super::{collab::{plain, Session}, tabs::Visit};
use std::time::{Duration, Instant};

/// A join is given up after this long without a byte from the host. A drawing that comes slowly takes
/// as long as it takes.
pub const PATIENCE: Duration = Duration::from_secs(15);

pub struct Joining {
    pub session: Session,
    /// Which member's drawing it is, unless it comes from an address that somebody typed.
    pub visit: Option<Visit>,
    /// What the status line says of it.
    pub status: String,
    /// When the host was last heard, and how many bytes it had sent by then.
    heard: Instant,
    arrived: usize,
}
#[derive(Debug, PartialEq, Eq)]
pub enum Step { Wait, Joined, Failed(String) }

impl Joining {
    pub fn new(session: Session, now: Instant) -> Self { Self { session, visit: None, status: "Joining: waiting for the host".into(), heard: now, arrived: 0 } }
    pub fn visit(session: Session, visit: Visit, now: Instant) -> Self { Self { status: format!("Opening \u{201c}{}\u{201d}", visit.drawing), visit: Some(visit), ..Self::new(session, now) } }
    /// What has become of the join, once the session took in all that is there by `now`.
    pub fn step(&mut self, now: Instant) -> Step {
        let (model, arrived) = (&self.session.core.model, self.session.core.arrived);
        if arrived != self.arrived { (self.heard, self.arrived) = (now, arrived); }
        if let Some(percent) = self.session.core.share() { self.status = match &self.visit {
            Some(visit) => format!("Opening \u{201c}{}\u{201d}: {percent}% is here", visit.drawing),
            None => format!("Joining: {percent}% of the drawing is here"),
        }; }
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
        Step::Failed(match (&self.visit, model.reason.as_deref()) {
            // The list can be a moment behind.
            (Some(visit), Some("disconnected")) => format!("{} closed \u{201c}{}\u{201d} just now", visit.member, visit.drawing),
            (Some(visit), _) => format!("Could not open \u{201c}{}\u{201d}: {why}", visit.drawing),
            (None, _) => format!("Could not join: {why}"),
        })
    }
}
