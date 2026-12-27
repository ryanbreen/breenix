//! Pure transfer and Linux dirent64 packing helpers.
pub struct Transfer {
    remaining: usize,
    limit: usize,
    requested: usize,
    stopped: bool,
}
impl Transfer {
    pub fn new(remaining: usize, limit: usize) -> Self {
        Self { remaining, limit, requested: 0, stopped: false }
    }
    pub fn next(&mut self) -> Option<usize> {
        if self.stopped || self.remaining == 0 || self.limit == 0 { return None; }
        self.requested = self.remaining.min(self.limit);
        Some(self.requested)
    }
    pub fn complete(&mut self, actual: usize) -> Result<bool, ()> {
        if self.requested == 0 || actual > self.requested { return Err(()); }
        self.remaining -= actual;
        self.stopped = actual < self.requested;
        self.requested = 0;
        Ok(!self.stopped && self.remaining != 0)
    }
}

/// A place in a directory's listing: how many of the dot records are behind
/// it, and the daemon's cookie for the names after them. As a file position,
/// and as a record's d_off, it is the daemon's cookie, or one of two values
/// that no daemon may give: after `.`, and after `..` with no name read yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Place {
    pub dots: u8,
    pub cookie: u64,
}
/// lseek(2) takes a signed offset, so these are its last two.
const AFTER_DOT: u64 = i64::MAX as u64 - 1;
const AFTER_DOTS: u64 = i64::MAX as u64;

impl Place {
    pub fn at(position: u64) -> Self {
        match position {
            0 => Self { dots: 0, cookie: 0 },
            AFTER_DOT => Self { dots: 1, cookie: 0 },
            AFTER_DOTS => Self { dots: 2, cookie: 0 },
            cookie => Self { dots: 2, cookie },
        }
    }
    pub fn position(self) -> u64 {
        match self {
            Self { dots: 0, .. } => 0,
            Self { dots: 1, .. } => AFTER_DOT,
            Self { cookie: 0, .. } => AFTER_DOTS,
            Self { cookie, .. } => cookie,
        }
    }
    /// The place after a name whose record has the daemon's cookie `next`.
    pub fn after(self, next: u64) -> Option<Self> {
        (next != self.cookie && next != 0 && next < AFTER_DOT).then_some(Self { dots: 2, cookie: next })
    }
}

pub fn pack_dirent(out: &mut [u8], ino: u64, cookie: u64, kind: u8, name: &[u8]) -> Option<usize> {
    let len = 19usize.checked_add(name.len())?.checked_add(1)?.checked_add(7)? & !7;
    if len > out.len() || len > u16::MAX as usize || name.contains(&0) { return None; }
    out[..len].fill(0);
    out[..8].copy_from_slice(&ino.to_ne_bytes());
    out[8..16].copy_from_slice(&cookie.to_ne_bytes());
    out[16..18].copy_from_slice(&(len as u16).to_ne_bytes());
    out[18] = kind;
    out[19..19 + name.len()].copy_from_slice(name);
    Some(len)
}
