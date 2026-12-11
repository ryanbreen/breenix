//! The frame census of `/proc/breenix/frames`: allocated frames by the code
//! that allocated them and by owner, read from the frame metadata. The walk
//! and the frame metadata are the kernel's (`frame_allocator::frame_census`);
//! the counting and the text are here, apart from them, so the kmem host
//! tests run the census as the kernel does (tools/kmem-host-tests span_vmap).

use core::fmt::Write;

use crate::fs::procfs::report::Scratch;

/// Allocation sites the frame metadata names (1-based; 0 is unknown).
pub const SITES: usize = 256;

/// What a process page table holds of an allocated frame.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Refs {
    /// No leaf maps it.
    None,
    /// Owned leaf references.
    Owned,
    /// A registered external leaf.
    External,
}

/// One allocated frame as the census counts it.
#[derive(Clone, Copy)]
pub struct Frame {
    /// Its allocation site, 0 when the site table was full.
    pub site: u16,
    pub refs: Refs,
    /// The owner the allocating call tagged, 0 when it tagged none.
    pub owner: u8,
}

/// What the census reads from the allocator.
pub trait Source {
    /// Visit each allocated frame.
    fn walk(&self, visit: &mut dyn FnMut(Frame));
    /// The file and line of site `slot` (0-based), when it is entered.
    fn site(&self, slot: usize) -> Option<(&'static str, u32)>;
    /// The owner of the frames allocated in `file` (as `short_source_path`
    /// names it) that a process page table maps (`mapped`) or does not;
    /// `None` is the unknown site, whose frames no site names.
    fn site_owner(&self, file: Option<&'static str>, mapped: bool) -> u8;
    /// Each owner's tag and name, in the order the census writes them.
    fn owners(&self) -> &[(u8, &'static str)];
    /// The frames in use (managed less free), and the frames free on a list
    /// or in a page cache.
    fn used_and_free(&self) -> (usize, usize);
}

/// The census text: `used`, `allocated`, `lost` and `free_list`, an `owner`
/// row per owner and a `site` row per allocation site holding frames, most
/// frames first. A location's statics may be duplicated across codegen
/// units, so rows merge by file and line.
pub fn write(source: &impl Source, out: &mut dyn Write, _scratch: &mut Scratch<'_>) -> core::fmt::Result {
    use alloc::vec::Vec;

    // Per site (index 0 = unknown): frames, of which mapped by a process page
    // table (owned leaf references) and registered external leaves.
    let mut frames: Vec<[usize; 3]> = Vec::new();
    frames.try_reserve_exact(SITES + 1).map_err(|_| core::fmt::Error)?;
    frames.resize(SITES + 1, [0; 3]);
    // Per site, the owner of its frames that no process page table maps and
    // of those one does.
    let mut site_owners = [[0u8; 2]; SITES + 1];
    for (index, owners) in site_owners.iter_mut().enumerate() {
        let file = index.checked_sub(1).map(|slot| source.site(slot).map_or("unknown", |(file, _)| short_source_path(file)));
        for (mapped, owner) in owners.iter_mut().enumerate() {
            *owner = source.site_owner(file, mapped == 1);
        }
    }
    let owners = source.owners();
    let mut by_owner = [0usize; 256];
    let mut allocated = 0usize;
    source.walk(&mut |frame| {
        allocated += 1;
        let index = frame.site as usize;
        let site = &mut frames[index];
        site[0] += 1;
        match frame.refs {
            Refs::None => {}
            Refs::External => site[2] += 1,
            Refs::Owned => site[1] += 1,
        }
        let owner = match frame.owner {
            0 => site_owners[index][usize::from(frame.refs != Refs::None)],
            tagged => tagged,
        };
        by_owner[owner as usize] += 1;
    });
    let (used, free_list) = source.used_and_free();

    let mut rows: Vec<(&'static str, u32, [usize; 3])> = Vec::new();
    rows.try_reserve_exact(SITES + 1).map_err(|_| core::fmt::Error)?;
    for (index, counts) in frames.iter().enumerate() {
        if counts[0] == 0 {
            continue;
        }
        let (file, line) = index.checked_sub(1).and_then(|slot| source.site(slot)).unwrap_or(("unknown", 0));
        match rows.iter_mut().find(|row| row.0 == file && row.1 == line) {
            Some(row) => (0..3).for_each(|i| row.2[i] += counts[i]),
            None => rows.push((file, line, *counts)),
        }
    }
    rows.sort_unstable_by(|a, b| b.2[0].cmp(&a.2[0]));

    write!(out, "used {}\nallocated {}\nlost {}\nfree_list {}\n", used, allocated, used.saturating_sub(allocated), free_list)?;
    for &(tag, name) in owners {
        writeln!(out, "owner {} {}", name, by_owner[tag as usize])?;
    }
    for (file, line, counts) in rows {
        writeln!(out, "site {} mapped={} external={} {}:{}", counts[0], counts[1], counts[2], short_source_path(file), line)?;
    }
    Ok(())
}

/// A kernel source path without `kernel/src/`, and a dependency's (absolute,
/// on the build host) as `<crate directory>/src/...`.
pub fn short_source_path(file: &'static str) -> &'static str {
    if let Some(kernel) = file.strip_prefix("kernel/src/") {
        return kernel;
    }
    if !file.starts_with('/') {
        return file;
    }
    let Some(src) = file.rfind("/src/") else {
        return file.rsplit('/').next().unwrap_or(file);
    };
    let crate_start = file[..src].rfind('/').map_or(0, |slash| slash + 1);
    &file[crate_start..]
}
