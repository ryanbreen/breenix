//! DEV-357(3a): f_bavail on a BreenFS mount, computed from the inputs its
//! state row in /proc/breenix/filesystems reports. Shared by files-io's statfs
//! cases and the host oracle (tools/vfs-host-tests/tests/journal_space.rs).
//!
//! f_bfree is FREE and what two commits bring back from PENDING. The available
//! count is that less the grants charged and the room kept back, which is the
//! reserve, or 4 * H on a volume holding one ROOT, where the free blocks that
//! hold no COW node do not count either (docs/fs/breenfs-design.md 2.8). Each
//! subtraction here is checked: a count below its reserve, hold, or charge is
//! a failure, not a clamped count. What the next small change needs beside its data
//! comes off too, down to 0.

/// The state row's inputs to statfs's available count.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SpaceInputs {
    pub durable_generation: u64,
    pub free: u64,
    pub pending: u64,
    pub reserve: u64,
    pub charged: u64,
    /// The cleanup service's part of `charged`, counted apart from it.
    pub service: u64,
    /// What the next small change reserves beside its data, and what the two
    /// commits take of the PENDING that they bring back.
    pub beside: u64,
    /// The open transaction's FREE blocks, its FREE COW units and the hold H,
    /// on a volume holding one ROOT.
    pub single_root: Option<SingleRoot>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SingleRoot {
    pub live_free: u64,
    pub units: u64,
    pub hold: u64,
}

impl SpaceInputs {
    /// Parse one BreenFS state row.
    pub fn parse(row: &str) -> Result<Self, String> {
        let field = |key: &str| -> Result<u64, String> {
            let mut values = row.split_whitespace().filter_map(|word| word.strip_prefix(key));
            let value = values.next().ok_or_else(|| format!("state row has no {key}: {row}"))?;
            if values.next().is_some() {
                return Err(format!("state row repeats {key}: {row}"));
            }
            value.parse().map_err(|_| format!("state row {key} is not a count: {row}"))
        };
        let single_root = match field("single_root=")? {
            0 => None,
            1 => Some(SingleRoot {
                live_free: field("live_free_blocks=")?,
                units: field("free_units=")?,
                hold: field("hold_units=")?,
            }),
            _ => return Err(format!("state row single_root is not 0 or 1: {row}")),
        };
        Ok(Self {
            durable_generation: field("durable_generation=")?,
            free: field("free_blocks=")?,
            pending: field("pending_blocks=")?,
            reserve: field("reserve_blocks=")?,
            charged: field("charged_blocks=")?,
            service: field("service_blocks=")?,
            beside: field("beside_blocks=")?,
            single_root,
        })
    }

    /// DEV-363(3b): after sync(2) on an idle mount an operation's grants have
    /// been released or retired with its installed generation, so the
    /// charge is 0, or the grant the cleanup service holds for its next step.
    /// `available` takes the charge from the same row, so it alone accepts a
    /// leaked grant; this pins the charge itself.
    pub fn idle_charge(self) -> Result<(), String> {
        if self.charged == 0 || self.charged == self.service {
            Ok(())
        } else {
            Err(format!("an idle mount after sync(2) charges {} blocks beyond the cleanup service's {}: {self:?}",
                self.charged - self.service.min(self.charged), self.service))
        }
    }

    /// The exact available count these inputs give.
    pub fn available(self) -> Result<u64, String> {
        let (kept, pieces) = match self.single_root {
            Some(root) => (4 * root.hold, root.live_free.checked_sub(4 * root.units)
                .ok_or_else(|| format!("more free units than free blocks: {self:?}"))?),
            None => (self.reserve, 0),
        };
        (self.free + self.pending).checked_sub(kept)
            .and_then(|left| left.checked_sub(self.charged))
            .and_then(|left| left.checked_sub(pieces))
            .map(|left| left.saturating_sub(self.beside))
            .ok_or_else(|| format!("free blocks are below the room kept back and charge: {self:?}"))
    }
}

/// The root's BreenFS state row from /proc/breenix/filesystems text: the one
/// row named `root` or `/`.
pub fn root_row(text: &str) -> Result<&str, String> {
    let mut rows = text.lines()
        .filter(|line| line.starts_with("root breenfs ") || line.starts_with("/ breenfs "));
    let row = rows.next().ok_or("no BreenFS root state row")?;
    if rows.next().is_some() {
        return Err(String::from("more than one BreenFS root state row"));
    }
    Ok(row)
}
