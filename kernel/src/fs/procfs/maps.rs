//! proc_pid_maps(5), proc_pid_smaps(5), proc_pid_statm(5).
use crate::memory::address_space::{AddressSpace, Mapping};
use crate::memory::frame_allocator::{in_file_cache, leaf_mapping_refcount};
use crate::memory::process_memory::is_cow_page;
use alloc::vec::Vec;

include!("maps_render.rs");

pub(super) fn file_pages(m: &Mapping, space: &AddressSpace) -> u64 {
    let mut count = 0;
    if let Some(t) = space.tables().table.as_ref() {
        t.walk_owned_mapped_pages(|va, _, _| {
            let a = va.as_u64();
            if m.vma_at(a)
                .is_some_and(|v| v.backing.is_some() || v.shm.is_some())
                || m.segments
                    .as_ref()
                    .is_some_and(|s| s.iter().any(|r| a >= r.start && a < r.start + r.bytes))
            {
                count += 1;
            }
        });
    }
    count
}

pub(super) fn report(space: &AddressSpace, exe: &[u8], detail: bool) -> Result<Vec<u8>, u64> {
    let mut rows = Vec::new();
    {
        let m = space.read();
        let segments = m.segments.as_ref().map_or(&[][..], |v| v.as_slice());
        rows.try_reserve_exact(segments.len() + 2 + m.vmas.len())
            .map_err(|_| 12u64)?;
        for s in segments {
            if m.image_size == 0 {
                break;
            }
            // ELF PT_LOAD PF_R/W/X to mmap(2) PROT_READ/WRITE/EXEC.
            let prot = (s.flags & 4) >> 2 | s.flags & 2 | (s.flags & 1) << 2;
            rows.push(Row {
                start: s.start,
                end: s.start + s.bytes,
                prot,
                offset: s.offset,
                label: exe,
                ..Row::default()
            });
        }
        if m.heap_end > m.heap_start {
            rows.push(Row {
                start: m.heap_start,
                end: m.heap_end.next_multiple_of(4096),
                prot: 3,
                label: b"[heap]",
                ..Row::default()
            });
        }
        for v in m.vmas.iter() {
            let start = v.start.as_u64();
            let image = segments
                .iter()
                .find(|s| s.start <= start && start < s.start + s.bytes);
            let mut row = Row {
                start: v.start.as_u64(),
                end: v.end.as_u64(),
                prot: v.prot.bits(),
                shared: v.flags.bits() & 1 != 0,
                file: v.file_name.clone(),
                offset: image.map_or(v.file_offset, |s| s.offset + start - s.start),
                label: if image.is_some() { exe } else { b"" },
                ..Row::default()
            };
            // Private copies of a file's pages, which mprotect(2) has taken out
            // of the page table until the next access. A process that keeps one
            // holds a reference to its frame, as one that maps it does.
            if let Some(binding) = v.backing.as_ref() {
                binding.kept_copies(|frame| row.count(leaf_mapping_refcount(frame), true, false));
            }
            rows.push(row);
        }
        let tables = space.tables();
        if tables.stack_top > tables.stack_bottom {
            rows.push(Row {
                start: tables.stack_bottom,
                end: tables.stack_top,
                prot: 3,
                label: b"[stack]",
                ..Row::default()
            });
        }
        rows.sort_unstable_by_key(|r| r.start);
        if detail {
            for r in &mut rows {
                r.marked = tables.memory_locks.overlaps(r.start, r.end);
            }
            if let Some(t) = tables.table.as_ref() {
                t.walk_owned_mapped_pages(|va, pa, flags| {
                    #[cfg(target_arch = "aarch64")]
                    use crate::memory::arch_stub::{PageTableFlags, PhysFrame};
                    #[cfg(target_arch = "x86_64")]
                    use x86_64::structures::paging::{PageTableFlags, PhysFrame};
                    let addr = va.as_u64();
                    let i = rows.partition_point(|r| r.start <= addr);
                    if i == 0 {
                        return;
                    }
                    let r = &mut rows[i - 1];
                    if addr >= r.end {
                        return;
                    }
                    let frame = PhysFrame::containing_address(pa);
                    #[cfg(target_arch = "x86_64")]
                    let (dirty, accessed) = (
                        flags.contains(PageTableFlags::DIRTY),
                        flags.contains(PageTableFlags::ACCESSED),
                    );
                    #[cfg(target_arch = "aarch64")]
                    let (dirty, accessed) = (false, true);
                    // Memory of no file has no clean copy, nor has a private
                    // page of one that is not its cache's. A program's image is
                    // read into pages of its own, and those that it may not
                    // write are counted as the file's. After a fork a page that
                    // it may write waits for the copy that a write makes.
                    let own = r.anonymous()
                        || !r.shared
                            && !in_file_cache(frame)
                            && (r.file.is_some() || flags.contains(PageTableFlags::WRITABLE) || is_cow_page(flags));
                    let locked = r.marked && tables.memory_locks.overlaps(addr, addr + 4096);
                    r.count(leaf_mapping_refcount(frame), dirty || own, locked);
                    if accessed {
                        r.referenced += 4;
                    }
                });
                for r in &mut rows {
                    r.swap = t.swapped.pages_in(r.start, r.end) * 4;
                }
            }
        }
    }
    // Reconstruct names only after releasing mapping and page-table guards.
    render(rows, detail)
}
