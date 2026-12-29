//! `/proc/swaps` (proc_swaps(5)). Compiled unchanged by `tools/swap-host-tests`.
//!
//! The man page shows the columns. Their separators were observed on a Linux
//! 7.0 system: the name is padded to 40, and a value shorter than 8 characters
//! is followed by two tabs.

use core::fmt::{Display, Formatter, Result, Write};

pub fn heading(out: &mut impl Write) -> Result {
    out.write_str("Filename\t\t\t\tType\t\tSize\t\tUsed\t\tPriority\n")
}

/// A number of 1024-byte units, and the tabs after it.
struct Kib(u32);

impl Display for Kib {
    fn fmt(&self, out: &mut Formatter<'_>) -> Result {
        let kib = u64::from(self.0) * 4;
        write!(out, "{kib}{}", if kib < 10_000_000 { "\t\t" } else { "\t" })
    }
}

/// One area, whose sizes are in pages. A block device of any kind is called a
/// partition.
pub fn line(out: &mut impl Write, name: &str, file: bool, total: u32, used: u32, priority: i32) -> Result {
    let kind = if file { "file\t" } else { "partition" };
    writeln!(out, "{name:<40}{kind}\t{}{}{priority}", Kib(total), Kib(used))
}
