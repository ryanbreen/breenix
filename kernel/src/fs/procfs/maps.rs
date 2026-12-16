//! proc_pid_maps(5), proc_pid_smaps(5), proc_pid_statm(5).
use super::text::Text;
use crate::ipc::fd::OpenName;
use crate::memory::address_space::{AddressSpace, Mapping};
use alloc::{string::String, sync::Arc, vec::Vec};
use core::fmt::Write;

#[derive(Default)]
struct Row<'a> {
    start: u64,
    end: u64,
    prot: u32,
    shared: bool,
    offset: u64,
    label: &'a [u8],
    file: Option<Arc<OpenName>>,
    rss: u64,
    pss: u64,
    clean: [u64; 2],
    dirty: [u64; 2],
    locked: u64,
    referenced: u64,
}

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
            rows.push(Row {
                start: v.start.as_u64(),
                end: v.end.as_u64(),
                prot: v.prot.bits(),
                shared: v.flags.bits() & 1 != 0,
                file: v.file_name.clone(),
                offset: image.map_or(v.file_offset, |s| s.offset + start - s.start),
                label: if image.is_some() { exe } else { b"" },
                ..Row::default()
            });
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
            if let Some(t) = tables.table.as_ref() {
                t.walk_owned_mapped_pages(|va, pa, flags| {
                    #[cfg(target_arch = "aarch64")]
                    use crate::memory::arch_stub::PhysFrame;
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
                    let refs = crate::memory::frame_allocator::leaf_mapping_refcount(
                        PhysFrame::containing_address(pa),
                    )
                    .max(1);
                    r.rss += 4;
                    r.pss += 4096 / u64::from(refs);
                    let shared = usize::from(refs > 1);
                    #[cfg(target_arch = "x86_64")]
                    let (dirty, accessed) = (
                        flags.contains(PageTableFlags::DIRTY),
                        flags.contains(PageTableFlags::ACCESSED),
                    );
                    #[cfg(target_arch = "aarch64")]
                    let (dirty, accessed) = {
                        let _ = flags;
                        (false, true)
                    };
                    if dirty {
                        r.dirty[shared] += 4;
                    } else {
                        r.clean[shared] += 4;
                    }
                    if accessed {
                        r.referenced += 4;
                    }
                    if tables.memory_locks.overlaps(addr, addr + 4096) {
                        r.locked += 4;
                    }
                });
            }
        }
    }
    // Reconstruct names only after releasing mapping and page-table guards.
    let mut out = Text::default();
    for r in rows {
        if r.start >= r.end {
            continue;
        }
        let (mount, ino, path) = if let Some(f) = &r.file {
            // A removed ancestor or a changed root can hide the name
            // without invalidating the mapping or its accounting.
            let path = match f.path() {
                Err(2) => Vec::new(),
                other => other?,
            };
            (f.mount, f.ino, path)
        } else {
            (0, 0, r.label.to_vec())
        };
        let mut vm = String::new();
        let mut perms = String::new();
        for (bit, c, flag) in [(1, 'r', " rd"), (2, 'w', " wr"), (4, 'x', " ex")] {
            if r.prot & bit != 0 {
                perms.push(c);
                vm.push_str(flag);
            } else {
                perms.push('-');
            }
        }
        perms.push(if r.shared { 's' } else { 'p' });
        if r.shared {
            vm.push_str(" sh");
        }
        if r.locked != 0 {
            vm.push_str(" lo");
        }
        if r.label == b"[stack]" {
            vm.push_str(" gd");
        }
        writeln!(
            out,
            "{:08x}-{:08x} {} {:08x} 00:{:02x} {} {}",
            r.start,
            r.end,
            perms,
            r.offset,
            mount,
            ino,
            String::from_utf8_lossy(&path).replace('\n', "\\012")
        )
        .map_err(|_| 12u64)?;
        if detail {
            let anon = if r.file.is_none() && (r.label.is_empty() || r.label.starts_with(b"[")) {
                r.rss
            } else {
                0
            };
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
                ("Swap", 0),
                ("KernelPageSize", 4),
                ("MMUPageSize", 4),
                ("Locked", r.locked),
            ] {
                writeln!(out, "{key}: {n:>8} kB").map_err(|_| 12u64)?;
            }
            writeln!(out, "VmFlags:{vm}").map_err(|_| 12u64)?;
        }
    }
    Ok(out.finish().into_bytes())
}
