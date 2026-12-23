//! A drag between windows (`docs/gui/breengel.md` section 19.5): what each window hears of it,
//! and which window gets the drop. The caller finds the window under the pointer and delivers the
//! notices.
use breengel::drag::{Answer, Offer};
use super::pointer_route::Content;

/// How long a released drag waits for a window that has not said whether it takes it.
pub(super) const ANSWER_NS: u64 = 1_000_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Heard {
    /// The drag is over the window, or was dropped on it, at a point of its content.
    Over { x: i32, y: i32, modifiers: u32 },
    /// `released` is when the button came up. The window may hear of it later, and drops into
    /// what was at the point then.
    Drop { x: i32, y: i32, modifiers: u32, released: u64 },
    Leave,
    Ended,
}

/// What a window hears, by its id.
pub(super) type Notice = (u64, Heard);

/// The window under the drag: what it last heard, and what it said.
#[derive(Clone, Copy)]
struct Target {
    window: u64,
    x: i32,
    y: i32,
    modifiers: u32,
    /// What it said last, and the point it said it of.
    answer: Option<(Answer, (i32, i32))>,
}

#[derive(Clone, Copy)]
struct Released {
    /// When the button came up.
    at: u64,
    /// When the wait for the answer ends.
    until: u64,
}

struct Active {
    source: u64,
    device: u32,
    offer: Offer,
    target: Option<Target>,
    /// Released over a window that has not answered.
    released: Option<Released>,
}

/// A drop its window has not finished with.
struct Dropped {
    source: u64,
    window: u64,
    data: Vec<u8>,
}

#[derive(Default)]
pub(super) struct Drags {
    active: Option<Active>,
    dropped: Vec<Dropped>,
}

impl Drags {
    /// Whether a drag follows the pointer.
    pub(super) fn active(&self) -> bool {
        self.active.as_ref().is_some_and(|a| a.released.is_none())
    }

    /// The device whose button holds the drag.
    pub(super) fn device(&self) -> Option<u32> {
        self.active.as_ref().filter(|a| a.released.is_none()).map(|a| a.device)
    }

    /// What the label by the pointer shows, and whether a release would copy.
    pub(super) fn label(&self) -> Option<(&Offer, bool)> {
        let active = self.active.as_ref().filter(|a| a.released.is_none())?;
        Some((&active.offer, active.target.is_some_and(|t| matches!(t.answer, Some((Answer::Copy, _))))))
    }

    pub(super) fn deadline(&self) -> Option<u64> {
        self.active.as_ref().and_then(|a| a.released).map(|r| r.until)
    }

    /// `source` drags `offer` with the button of `device`, which it held until now.
    pub(super) fn start(&mut self, source: u64, device: u32, offer: Offer) -> Vec<Notice> {
        let notices = self.cancel();
        self.active = Some(Active { source, device, offer, target: None, released: None });
        notices
    }

    /// The pointer is over `under` with `modifiers` held. Asking again with the same three
    /// gives no notices, so the caller asks whenever the pointer, the keys, or the windows may have.
    pub(super) fn aim(&mut self, under: Option<Content>, (px, py): (i32, i32), modifiers: u32) -> Vec<Notice> {
        let Some(active) = self.active.as_mut().filter(|a| a.released.is_none()) else { return Vec::new() };
        let mut notices = Vec::new();
        let old = active.target;
        if let Some(left) = old.filter(|t| under.is_none_or(|c| c.id != t.window)) {
            notices.push((left.window, Heard::Leave));
        }
        active.target = under.map(|c| {
            let (x, y) = (px.saturating_sub(c.x), py.saturating_sub(c.y));
            let same = old.filter(|t| t.window == c.id);
            if same.is_none_or(|t| (t.x, t.y, t.modifiers) != (x, y, modifiers)) {
                notices.push((c.id, Heard::Over { x, y, modifiers }));
            }
            Target { window: c.id, x, y, modifiers, answer: same.and_then(|t| t.answer) }
        });
        notices
    }

    /// The button came up at `at`, and the caller got to it `now`, which can be later: the drop
    /// tells the first. A window that has not answered yet may still do so until `ANSWER_NS`
    /// from `now`, and so may one whose `No` was for a point the pointer has left:
    /// it may take the drag here. A yes stands, since the window looks for the target itself as it drops.
    pub(super) fn release(&mut self, at: u64, now: u64) -> Vec<Notice> {
        let Some(active) = self.active.as_mut() else { return Vec::new() };
        match active.target {
            Some(Target { answer: Some((Answer::Move | Answer::Copy, _)), .. }) => self.land(at),
            Some(t) if t.answer != Some((Answer::No, (t.x, t.y))) => {
                active.released = Some(Released { at, until: now.saturating_add(ANSWER_NS) });
                Vec::new()
            }
            _ => self.cancel(),
        }
    }

    fn land(&mut self, released: u64) -> Vec<Notice> {
        let Some(Active { source, offer, target: Some(target), .. }) = self.active.take() else { return Vec::new() };
        let Target { window, x, y, modifiers, .. } = target;
        self.dropped.push(Dropped { source, window, data: offer.data });
        vec![(window, Heard::Drop { x, y, modifiers, released })]
    }

    /// `window` says what a release at `at` in it would do. Ignored from a window the drag is not over.
    pub(super) fn answer(&mut self, window: u64, answer: Answer, at: (i32, i32)) -> Vec<Notice> {
        let Some(active) = self.active.as_mut() else { return Vec::new() };
        let Some(target) = active.target.as_mut().filter(|t| t.window == window) else { return Vec::new() };
        target.answer = Some((answer, at));
        match (active.released, answer) {
            (None, _) => Vec::new(),
            (Some(_), Answer::No) if at != (target.x, target.y) => Vec::new(),
            (Some(_), Answer::No) => self.cancel(),
            (Some(released), _) => self.land(released.at),
        }
    }

    /// The data for `window`: the drag over it, or else the last one dropped on it.
    pub(super) fn read(&self, window: u64) -> Option<&[u8]> {
        self.active.as_ref().filter(|a| a.target.is_some_and(|t| t.window == window)).map(|a| &a.offer.data[..])
            .or_else(|| self.dropped.iter().rev().find(|d| d.window == window).map(|d| &d.data[..]))
    }

    /// `window` has done what its oldest drop asked.
    pub(super) fn finish(&mut self, window: u64) -> Vec<Notice> {
        let Some(i) = self.dropped.iter().position(|d| d.window == window) else { return Vec::new() };
        vec![(self.dropped.remove(i).source, Heard::Ended)]
    }

    /// End the drag without a drop.
    pub(super) fn cancel(&mut self) -> Vec<Notice> {
        let Some(active) = self.active.take() else { return Vec::new() };
        active.target.map(|t| (t.window, Heard::Leave)).into_iter().chain([(active.source, Heard::Ended)]).collect()
    }

    /// Time passed, or windows closed or were minimized: `open` and `shown` say which are left. A
    /// drag whose source closed or whose target went away ends there, rather than fall to the
    /// window behind.
    pub(super) fn settle(&mut self, open: impl Fn(u64) -> bool, shown: impl Fn(u64) -> bool, now: u64) -> Vec<Notice> {
        let mut notices = Vec::new();
        let late = self.deadline().is_some_and(|end| now >= end);
        if self.active.as_ref().is_some_and(|a| late
            || !open(a.source) || a.target.is_some_and(|t| !shown(t.window))) {
            notices = self.cancel();
        }
        self.dropped.retain(|d| {
            let open = open(d.window);
            if !open { notices.push((d.source, Heard::Ended)); }
            open
        });
        notices
    }
}
