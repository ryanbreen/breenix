//! What the lab answers to the boot manager, and what the manager then starts (docs/metal/README.md, "The boot
//! manager" and "The lab's answer").
//!
//! The manager starts the newest flashed kernel. The lab can only ask for something else: a test boot, or a slot by
//! name. Whether it answers, and whether it has something to ask for, makes no other difference.

pub const ID_MAX: usize = 40;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Entry {
    Current,
    Previous,
    Rescue,
}

impl Entry {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Current => "current",
            Self::Previous => "previous",
            Self::Rescue => "rescue",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SlotAction {
    None,
    Commit,
    Rollback,
}

/// A boot id from the lab, printable ASCII only.
#[derive(Clone, Copy)]
pub struct BootId {
    pub bytes: [u8; ID_MAX],
    pub len: usize,
}

impl BootId {
    pub fn as_str(&self) -> &str {
        core::str::from_utf8(&self.bytes[..self.len]).unwrap_or("?")
    }
}

#[derive(Clone, Copy)]
pub enum Answer {
    Test(BootId),
    Persistent(BootId, Entry, SlotAction),
    Busy(BootId),
    None(&'static str),
}

/// A rescue answer selects the read-only slot without a commit or rollback.
pub fn parse_answer(body: &[u8]) -> Answer {
    let Ok(text) = core::str::from_utf8(body) else { return Answer::None("the answer is not text") };
    let line = text.strip_suffix('\n').unwrap_or(text);
    if line.contains('\n') {
        return Answer::None("the answer has more than one line");
    }
    let mut words = line.split(' ');
    let kind = words.next().unwrap_or("");
    let Some(id) = words.next().and_then(boot_id) else { return Answer::None("the answer names no boot") };
    let rest: [Option<&str>; 3] = [words.next(), words.next(), words.next()];
    match (kind, rest) {
        ("test", [None, None, None]) => Answer::Test(id),
        ("busy", [None, None, None]) => Answer::Busy(id),
        ("persistent", [entry, action, None]) => {
            let entry = match entry {
                None | Some("current") => Entry::Current,
                Some("previous") => Entry::Previous,
                Some("rescue") if action.is_none() => Entry::Rescue,
                Some(_) => return Answer::None("the answer names an unknown entry"),
            };
            let action = match action {
                None => SlotAction::None,
                Some("commit") => SlotAction::Commit,
                Some("rollback") => SlotAction::Rollback,
                Some(_) => return Answer::None("the answer names an unknown slot action"),
            };
            Answer::Persistent(id, entry, action)
        }
        _ => Answer::None("the answer is not one the manager knows"),
    }
}

fn boot_id(word: &str) -> Option<BootId> {
    if word.is_empty() || word.len() > ID_MAX || !word.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return None;
    }
    let mut bytes = [0u8; ID_MAX];
    bytes[..word.len()].copy_from_slice(word.as_bytes());
    Some(BootId { bytes, len: word.len() })
}

/// What the manager starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Start {
    /// The kernel that was flashed last: a staged one that was not started yet, or else CURRENT.
    Newest,
    TestLoop,
    /// A slot that the lab asks for, after what it wants done with the slots.
    Slot(Entry, SlotAction),
}

impl Answer {
    /// What to start at this answer. `rescue` says whether the read-only rescue can be started.
    pub fn start(&self, rescue: bool) -> Start {
        match *self {
            Self::Test(_) => Start::TestLoop,
            Self::Persistent(_, Entry::Current, SlotAction::None) => Start::Newest,
            Self::Persistent(_, Entry::Rescue, _) if !rescue => Start::Newest,
            Self::Persistent(_, entry, action) => Start::Slot(entry, action),
            Self::Busy(_) | Self::None(_) => Start::Newest,
        }
    }
}
