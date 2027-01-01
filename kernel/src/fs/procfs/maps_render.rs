use crate::fs::vfs::held_names::HeldName;
use alloc::sync::Arc;
use core::fmt::{self, Write};

/// Formatting writes UTF-8, but proc_pid_maps(5) pathnames are byte strings.
/// Keep allocation fallible for the entire maps or smaps report.
#[derive(Default)]
struct Report(Vec<u8>);

impl Report {
    fn append(&mut self, bytes: &[u8]) -> fmt::Result {
        self.0.try_reserve(bytes.len()).map_err(|_| fmt::Error)?;
        self.0.extend_from_slice(bytes);
        Ok(())
    }

    fn pathname(&mut self, path: &[u8]) -> fmt::Result {
        for (i, line) in path.split(|b| *b == b'\n').enumerate() {
            if i != 0 {
                self.append(b"\\012")?;
            }
            self.append(line)?;
        }
        self.append(b"\n")
    }
}

impl Write for Report {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        self.append(s.as_bytes())
    }
}

#[derive(Default)]
struct Row<'a> {
    start: u64,
    end: u64,
    prot: u32,
    shared: bool,
    offset: u64,
    label: &'a [u8],
    file: Option<Arc<HeldName>>,
    rss: u64,
    pss: u64,
    clean: [u64; 2],
    dirty: [u64; 2],
    /// Its share of the locked pages, as in `pss`, and whether any page is to be locked.
    locked: u64,
    marked: bool,
    referenced: u64,
    swap: u64,
}

impl Row<'_> {
    /// Memory of no file: the program's own, the heap's, or a stack's.
    fn anonymous(&self) -> bool {
        self.file.is_none() && (self.label.is_empty() || self.label.starts_with(b"["))
    }

    /// Count a page that `holders` processes have, this one among them. Each
    /// has its share of the page in Pss.
    fn count(&mut self, holders: u32, dirty: bool, locked: bool) {
        let shared = usize::from(holders > 1);
        self.rss += 4;
        let share = 4096 / u64::from(holders.max(1));
        self.pss += share;
        self.locked += if locked { share } else { 0 };
        let kind = if dirty { &mut self.dirty } else { &mut self.clean };
        kind[shared] += 4;
    }
}

fn render(rows: Vec<Row<'_>>, detail: bool) -> Result<Vec<u8>, u64> {
    let mut out = Report::default();
    // The parts of one file stand together, and its pathname is found once.
    let mut last: Option<(Arc<HeldName>, Vec<u8>)> = None;
    for r in rows {
        if r.start >= r.end {
            continue;
        }
        if let Some(file) = r.file.as_ref().filter(|file| last.as_ref().is_none_or(|(last, _)| !Arc::ptr_eq(last, file))) {
            last = Some((file.clone(), file.listed()?));
        }
        let (mount, ino) = r.file.as_ref().map_or((0, 0), |f| (f.mount, f.ino));
        let path = match (&r.file, &last) {
            (Some(_), Some((_, path))) => path,
            _ => r.label,
        };
        let set = |bit, c| if r.prot & bit != 0 { c } else { '-' };
        let (read, write, exec) = (set(1, 'r'), set(2, 'w'), set(4, 'x'));
        let shared = if r.shared { 's' } else { 'p' };
        write!(
            out,
            "{:08x}-{:08x} {read}{write}{exec}{shared} {:08x} 00:{mount:02x} {ino} ",
            r.start, r.end, r.offset,
        )
        .map_err(|_| 12u64)?;
        out.pathname(path).map_err(|_| 12u64)?;
        if detail {
            let anon = if r.anonymous() { r.rss } else { 0 };
            for (key, n) in [
                ("Size", (r.end - r.start) / 1024),
                ("Rss", r.rss),
                ("Pss", r.pss / 1024),
                ("Shared_Clean", r.clean[1]),
                ("Shared_Dirty", r.dirty[1]),
                ("Private_Clean", r.clean[0]),
                ("Private_Dirty", r.dirty[0]),
                ("Referenced", r.referenced),
                ("Anonymous", anon),
                ("Swap", r.swap),
                ("KernelPageSize", 4),
                ("MMUPageSize", 4),
                ("Locked", r.locked / 1024),
            ] {
                writeln!(out, "{key}: {n:>8} kB").map_err(|_| 12u64)?;
            }
            out.write_str("VmFlags:").map_err(|_| 12u64)?;
            for (on, flag) in [
                (r.prot & 1 != 0, " rd"),
                (r.prot & 2 != 0, " wr"),
                (r.prot & 4 != 0, " ex"),
                (r.shared, " sh"),
                (r.marked, " lo"),
                (r.label == b"[stack]", " gd"),
            ] {
                out.write_str(if on { flag } else { "" })
                    .map_err(|_| 12u64)?;
            }
            out.write_str("\n").map_err(|_| 12u64)?;
        }
    }
    Ok(out.0)
}
