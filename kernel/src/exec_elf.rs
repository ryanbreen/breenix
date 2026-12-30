//! Bounded ELF64 reads for filesystem-backed process images.
//!
//! Exec, spawn and the boot images read the ELF header and program header
//! table into a small kernel buffer, then read each PT_LOAD segment's file
//! bytes straight into the frames mapped for the new image, at most CHUNK
//! bytes per read. Kernel heap use is the header table, independent of the
//! file size.
// The two standalone host harnesses exercise different parts of this module.
#![cfg_attr(test, allow(dead_code))]

use alloc::vec::Vec;
use core::{mem::size_of, ops::Range};
use crate::fs::errno::Errno;
use crate::syscall::errno::{ENOEXEC, ENOMEM};

pub(crate) const CHUNK: usize = 64 * 1024;
pub(crate) const ELF_HEADER: usize = 64;
const PHDR: usize = 56;
const PAGE: usize = 4096;
const ET_EXEC: u16 = 2;
const ET_DYN: u16 = 3;
const EM_X86_64: u16 = 62;
const EM_AARCH64: u16 = 183;
const PT_LOAD: u32 = 1;
const PT_INTERP: u32 = 3;
const PT_PHDR: u32 = 6;
/// Longest interpreter pathname, its NUL included: PATH_MAX (POSIX <limits.h>),
/// which is also the resolver's limit (`fs::path_bytes::PATH_MAX`). Host tests
/// compile this file without the resolver, so the value is repeated here.
const PATH_MAX: u64 = 4096;
// OS-specific auxv entry supplies the bias even without a PT_PHDR segment.
const AT_BREENIX_LOAD_BIAS: u64 = 0x6000_0000;

#[derive(Clone, Copy)]
struct ProgramHeader {
    kind: u32,
    flags: u32,
    offset: u64,
    address: u64,
    filesz: u64,
    memsz: u64,
    align: u64,
}

impl ProgramHeader {
    fn parse(bytes: &[u8]) -> Self {
        let u32_at = |at| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
        let u64_at = |at| u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap());
        Self {
            kind: u32_at(0), flags: u32_at(4), offset: u64_at(8),
            address: u64_at(16), filesz: u64_at(32), memsz: u64_at(40), align: u64_at(48),
        }
    }
}

/// Finds where an image maps its program header table, for AT_PHDR. The file
/// holds the table at `e_phoff`, and memory holds it only if a PT_LOAD's file
/// bytes include it. PT_PHDR names its address, and may be there only for a
/// table that is in memory (gABI ch. 5, "Program Header").
pub(crate) struct HeaderTable {
    file: Range<u64>,
    named: Option<u64>,
    mapped: Option<u64>,
}

impl HeaderTable {
    /// The table of `count` entries at file offset `offset`. None when its end
    /// overflows.
    pub(crate) fn new(offset: u64, count: u16) -> Option<Self> {
        let end = offset.checked_add(u64::from(count) * PHDR as u64)?;
        Some(Self { file: offset..end, named: None, mapped: None })
    }

    /// Note one program header, whose `p_vaddr` the loader maps at `address`.
    /// When two PT_LOADs hold the table, the one PT_PHDR names counts.
    pub(crate) fn note(&mut self, kind: u32, offset: u64, address: u64, filesz: u64) {
        if kind == PT_PHDR {
            self.named = Some(address);
        }
        if kind != PT_LOAD
            || offset > self.file.start
            || offset.checked_add(filesz).is_none_or(|end| end < self.file.end)
        {
            return;
        }
        let Some(at) = address.checked_add(self.file.start - offset) else {
            return;
        };
        if self.mapped.is_none() || self.named == Some(at) {
            self.mapped = Some(at);
        }
    }

    /// The table's address below `user_end`. None when no PT_LOAD holds it, or
    /// PT_PHDR names another place: the file contradicts itself.
    pub(crate) fn address(&self, user_end: u64) -> Option<u64> {
        let at = self.mapped.filter(|&at| self.named.is_none_or(|named| named == at))?;
        let end = at.checked_add(self.file.end - self.file.start)?;
        (end <= user_end).then_some(at)
    }
}

type ReadAt<'a> = dyn FnMut(u64, &mut [u8]) -> Result<(), Errno> + 'a;
/// Read an interpreter: its size, its bytes, and the cache exec may map it
/// from (`Source`, absent for an image that is not a cached file).
pub(crate) type ReadInterpreter<'a> =
    dyn for<'s> FnMut(u64, &mut ReadAt<'_>, Option<Source<'s>>) -> Result<ExecPlan, Errno> + 'a;

/// What the filesystem lends exec for one image: its VNode and the transfer
/// exec holds while it loads it (docs/plans/e3-page-cache.md 10.1).
#[cfg(not(test))]
#[derive(Clone, Copy)]
pub(crate) struct Source<'a> {
    pub(crate) node: &'a alloc::sync::Arc<crate::fs::vfs::VNode>,
    pub(crate) file: &'a dyn crate::fs::vfs::MappingIo,
    /// The mount the image was found through, which its mappings use.
    pub(crate) mount: &'a crate::fs::vfs::mount_table::MountPin,
}
#[cfg(test)]
pub(crate) type Source<'a> = core::marker::PhantomData<&'a ()>;

const PF_X: u32 = 1;
const PF_W: u32 = 2;
const PAGE_MASK: u64 = PAGE as u64 - 1;

/// An image whose loads map at most this many whole file pages has them all
/// read and mapped before it starts. An entry made then costs a small part of
/// a fault, and a program of this size touches much of itself. (The
/// measurements behind both numbers: docs/plans/e3-page-cache.md 22, E3-12.)
const WHOLE_PAGES: u64 = 256;
/// What a larger image has mapped before it starts: the aligned block of this
/// many pages around its entry point, and each writable load of at most as
/// many. Its other pages come with their first faults
/// (docs/plans/e3-page-cache.md 10.2).
const START_PAGES: u64 = 16;

/// The mmap protection bits (PROT_READ 1, PROT_WRITE 2, PROT_EXEC 4) of ELF
/// segment flags (PF_X 1, PF_W 2, PF_R 4): PF_R and PF_X occupy the opposite
/// bits from PROT_READ and PROT_EXEC, and PF_W and PROT_WRITE both bit 1.
pub(crate) fn prot_bits(flags: u32) -> u32 {
    (flags & 4) >> 2 | (flags & PF_W) | (flags & PF_X) << 2
}

/// One page-aligned part of a PT_LOAD that exec maps through the image's
/// file cache (docs/plans/e3-page-cache.md 10.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Piece {
    /// The whole file pages `[start, end)`, from file page `pgoff` on: shared
    /// cache frames, read-only, copy-on-write for a PF_W segment.
    File { start: u64, end: u64, pgoff: u64, flags: u32 },
    /// The page at `address` that holds the segment's last file bytes when
    /// `p_memsz` goes past them: a private page with the first `keep` bytes
    /// of file page `pgoff`, then zeros. The one page exec copies.
    Tail { address: u64, pgoff: u64, keep: usize, flags: u32 },
    /// The rest of `p_memsz`, `[start, end)`: anonymous memory, zero-filled
    /// on demand. It covers the tail page, which exec fills itself.
    Zero { start: u64, end: u64, flags: u32 },
}

/// Where exec puts an image's pages: the new address space, or a host model.
pub(crate) trait ImageTarget {
    /// A fresh zero-filled page at `address` that this image owns, mapped
    /// with ELF `flags`, as exec's copies are.
    fn private_page(&mut self, address: u64, flags: u32) -> Result<*mut u8, Errno>;
    /// Make the bytes just written at ptr, through the kernel's alias,
    /// coherent for instruction fetch.
    fn sync(&mut self, ptr: *mut u8, len: usize);
    /// Whether this image's pages may come from its file cache: the target
    /// has the image's cache and the file had no writer (10.3).
    fn cached(&self) -> bool;
    /// Read file pages `[first, first + count)` into the cache, held until
    /// the load ends.
    fn populate(&mut self, first: u64, count: u64) -> Result<(), Errno>;
    /// Map `[start, end)` from file page `pgoff` on with ELF `flags`. The
    /// pages of `now`, a part of it that `populate` holds, get their entries
    /// here, and the others at their first faults.
    fn map_file(&mut self, start: u64, end: u64, pgoff: u64, flags: u32, now: Range<u64>) -> Result<(), Errno>;
    /// Copy the first `len` bytes of cached file page `index` to `dst`.
    fn copy_file(&mut self, index: u64, dst: *mut u8, len: usize) -> Result<(), Errno>;
    /// Make `[start, end)` anonymous memory with ELF `flags`, its pages
    /// cleared when first touched.
    fn zero(&mut self, start: u64, end: u64, flags: u32) -> Result<(), Errno>;
    /// The image's layout cannot be mapped from the cache: it is copied.
    fn fall_back(&mut self);
}

/// A page-aligned part of an interpreted exec image and its mapped ELF flags.
pub(crate) struct ImageRegion {
    pub(crate) start: u64,
    pub(crate) end: u64,
    pub(crate) flags: u32,
}

/// A validated ELF64 executable's header facts and program header table.
pub(crate) struct Headers {
    kind: u16,
    machine: u16,
    entry: u64,
    table: Vec<u8>,
    interpreter_path: Option<Vec<u8>>,
    /// `HeaderTable::address`: none when the headers are not in memory.
    phdr_vaddr: Option<u64>,
    first_page: u64,
    segments_end: u64,
    load_align: u64,
    program_bias: Option<u64>,
    image_size: u64,
    data_size: u64,
    #[cfg(all(not(test), target_arch = "aarch64"))]
    load_base: u64,
}

impl Headers {
    /// Check the executable with exec's former checks (ENOEXEC for what either
    /// loader cannot run) and read its program header table, which may be
    /// at most CHUNK bytes.
    pub(crate) fn read(
        header: &[u8],
        file_len: u64,
        machine: u16,
        user_end: u64,
        read: &mut ReadAt<'_>,
    ) -> Result<Self, Errno> {
        let bad = Errno(ENOEXEC);
        if header.len() != ELF_HEADER || &header[..7] != b"\x7fELF\x02\x01\x01" {
            return Err(bad);
        }
        let u16_at = |at| u16::from_le_bytes(header[at..at + 2].try_into().unwrap());
        let u64_at = |at| u64::from_le_bytes(header[at..at + 8].try_into().unwrap());
        let kind = u16_at(16);
        let supports_interp = matches!(machine, EM_X86_64 | EM_AARCH64);
        if (kind != ET_EXEC && !(kind == ET_DYN && supports_interp))
            || u16_at(18) != machine
            || u16_at(52) as usize != ELF_HEADER || u16_at(54) as usize != PHDR
        {
            return Err(bad);
        }
        let count = u16_at(56) as usize;
        let table_len = count * PHDR;
        if count == 0 || table_len > CHUNK {
            return Err(bad);
        }
        let phoff = u64_at(32);
        let table_end = phoff.checked_add(table_len as u64).ok_or(Errno(ENOEXEC))?;
        if table_end > file_len {
            return Err(Errno(ENOEXEC));
        }
        let mut table = Vec::new();
        table.try_reserve_exact(table_len).map_err(|_| Errno(ENOMEM))?;
        table.resize(table_len, 0);
        read(phoff, &mut table)?;

        let entry = u64_at(24);
        let mut executable_entry = false;
        let mut interpreter_path = None;
        let mut first_page = u64::MAX;
        let mut max_end = 0;
        let mut load_align = PAGE as u64;
        let mut image_size = 0u64;
        let mut data_size = 0u64;
        let mut header_table = HeaderTable::new(phoff, count as u16).ok_or(Errno(ENOEXEC))?;
        #[cfg(all(not(test), target_arch = "aarch64"))]
        let mut load_base = u64::MAX;
        for ph in table.chunks_exact(PHDR).map(ProgramHeader::parse) {
            header_table.note(ph.kind, ph.offset, ph.address, ph.filesz);
            match ph.kind {
                // gABI ch. 5: PT_INTERP is unique and precedes the loads.
                PT_INTERP => {
                    if !supports_interp || interpreter_path.is_some() || first_page != u64::MAX {
                        return Err(Errno(ENOEXEC));
                    }
                    interpreter_path = Some(read_interpreter_path(ph, file_len, read)?);
                    continue;
                }
                PT_PHDR if ph.address >= user_end => return Err(Errno(ENOEXEC)),
                PT_LOAD => {}
                _ => continue,
            }
            let file_end = ph.offset.checked_add(ph.filesz).ok_or(Errno(ENOEXEC))?;
            let memory_end = ph.address.checked_add(ph.memsz).ok_or(Errno(ENOEXEC))?;
            if ph.filesz > ph.memsz || memory_end > user_end || file_end > file_len {
                return Err(Errno(ENOEXEC));
            }
            first_page = first_page.min(ph.address & !(PAGE as u64 - 1));
            if kind == ET_DYN {
                if ph.offset % PAGE as u64 != ph.address % PAGE as u64
                    || (ph.align > 1 && (!ph.align.is_power_of_two()
                        || ph.offset % ph.align != ph.address % ph.align))
                {
                    return Err(Errno(ENOEXEC));
                }
                load_align = load_align.max(ph.align);
            }
            if ph.flags & 1 != 0 && (ph.address..memory_end).contains(&entry) {
                executable_entry = true;
            }
            let bytes = (((ph.address % PAGE as u64) + ph.memsz + PAGE as u64 - 1)
                / PAGE as u64) * PAGE as u64;
            image_size = image_size.checked_add(bytes).ok_or(Errno(ENOEXEC))?;
            if ph.flags & 2 != 0 {
                data_size = data_size.checked_add(bytes).ok_or(Errno(ENOEXEC))?;
            }
            max_end = max_end.max(memory_end);
            #[cfg(all(not(test), target_arch = "aarch64"))]
            { load_base = load_base.min(ph.address); }
        }
        if !executable_entry {
            return Err(Errno(ENOEXEC));
        }
        // An interpreter finds the program through AT_PHDR (getauxval(3)). A
        // program without one may leave its headers out of memory.
        let phdr_vaddr = header_table.address(user_end);
        if interpreter_path.is_some() && phdr_vaddr.is_none() {
            return Err(Errno(ENOEXEC));
        }
        Ok(Self {
            kind,
            machine,
            entry,
            table,
            interpreter_path,
            phdr_vaddr,
            first_page,
            segments_end: (max_end + PAGE as u64 - 1) & !(PAGE as u64 - 1),
            load_align,
            program_bias: None,
            image_size,
            data_size,
            #[cfg(all(not(test), target_arch = "aarch64"))]
            load_base,
        })
    }

    /// The validated PT_INTERP pathname, without the trailing NUL.
    pub(crate) fn interpreter_path(&self) -> Option<&[u8]> {
        self.interpreter_path.as_deref()
    }

    /// Plan the handoff. For an interpreted program, the caller supplies the
    /// ET_DYN interpreter headers and the address range for its mappings.
    pub(crate) fn exec_plan(
        &self,
        interpreter: Option<(&Self, Range<u64>)>,
    ) -> Result<ExecPlan, Errno> {
        let bad = || Errno(ENOEXEC);
        let mut plan = self.program_plan()?;
        match (self.interpreter_path(), interpreter) {
            (None, None) => {}
            (Some(_), Some((image, region)))
                if image.kind == ET_DYN && image.machine == self.machine
                    && image.interpreter_path().is_none() => {
                // Place the interpreter above the program's last load.
                // Align the bias itself to preserve each PT_LOAD's alignment.
                let start = region.start.max(self.segments_end());
                let bias = image.bias_in(start..region.end)?;
                plan.interpreter_bias = Some(bias);
                plan.program_bias = self.program_bias.unwrap_or(0);
                plan.initial_pc = image.entry + bias;
            }
            _ => return Err(bad()),
        }
        Ok(plan)
    }

    fn program_plan(&self) -> Result<ExecPlan, Errno> {
        if self.kind != ET_EXEC && self.program_bias.is_none() {
            return Err(Errno(ENOEXEC));
        }
        let bias = self.program_bias.unwrap_or(0);
        // Headers that are not in memory have no address to move: AT_PHDR stays 0.
        let phdr_vaddr = self.phdr_vaddr.map_or(0, |at| at + bias);
        let plan = ExecPlan::static_image(
            phdr_vaddr, (self.table.len() / PHDR) as u16, PHDR as u16, self.entry + bias,
        );
        #[cfg(test)]
        let plan = ExecPlan { test_machine: self.machine, ..plan };
        Ok(plan)
    }

    fn bias_in(&self, region: Range<u64>) -> Result<u64, Errno> {
        let bad = || Errno(ENOEXEC);
        let mask = self.load_align - 1;
        let bias = region.start.saturating_sub(self.first_page)
            .checked_add(mask).ok_or_else(bad)? & !mask;
        bias.checked_add(self.segments_end)
            .filter(|&end| end <= region.end)
            .ok_or_else(bad)?;
        Ok(bias)
    }

    /// Choose where a program linked to run at any address (ET_DYN) runs: with
    /// an interpreter, or a static one, which relocates itself.
    pub(crate) fn position_program(mut self, region: Range<u64>) -> Result<Self, Errno> {
        if self.kind == ET_DYN {
            self.program_bias = Some(self.bias_in(region)?);
        }
        Ok(self)
    }

    fn segments_end(&self) -> u64 {
        self.segments_end + self.program_bias.unwrap_or(0)
    }

    /// Collect the page rights that map_image_page installed. If PT_LOADs
    /// share pages, those pages have the union of the segments' permissions.
    fn append_image_regions(&self, bias: u64, regions: &mut Vec<ImageRegion>) -> Result<(), Errno> {
        let page_mask = PAGE as u64 - 1;
        let count = self.table.len() / PHDR;
        let mut loads = Vec::new();
        let mut boundaries = Vec::new();
        loads.try_reserve_exact(count).map_err(|_| Errno(ENOMEM))?;
        boundaries.try_reserve_exact(2 * count).map_err(|_| Errno(ENOMEM))?;
        for ph in self.table.chunks_exact(PHDR).map(ProgramHeader::parse) {
            if ph.kind != PT_LOAD || ph.memsz == 0 {
                continue;
            }
            let start = (ph.address + bias) & !page_mask;
            let end = (ph.address + bias + ph.memsz + page_mask) & !page_mask;
            loads.push((start..end, ph.flags));
            boundaries.extend([start, end]);
        }
        boundaries.sort_unstable();
        boundaries.dedup();
        regions.try_reserve(boundaries.len()).map_err(|_| Errno(ENOMEM))?;
        // Keep the two ARM ELF images distinct even if their loads abut.
        let merge_from = if self.machine == EM_AARCH64 { regions.len() } else { 0 };
        for pair in boundaries.windows(2) {
            let [start, end] = [pair[0], pair[1]];
            let Some(flags) = loads.iter()
                .filter_map(|(range, flags)| range.contains(&start).then_some(*flags))
                .reduce(|combined, flags| combined | flags) else {
                continue;
            };
            if let Some(previous) = regions[merge_from..].last_mut()
                .filter(|previous| previous.end == start && previous.flags == flags)
            {
                previous.end = end;
            } else {
                regions.push(ImageRegion { start, end, flags });
            }
        }
        Ok(())
    }

    /// Put the named interpreter into the program's unpublished table. The
    /// table is dropped if opening, validating or reading the interpreter fails.
    /// `load` places the interpreter's PT_LOADs at the bias exec_plan chose
    /// and says whether its file cache served them. The regions returned are
    /// the copied images' pages: the program's when `program_copied`, and the
    /// interpreter's when `load` copied it.
    ///
    /// # Safety
    /// `load` must place pages only in `table`, as `load_segments` requires
    /// of `map_page`. `open` must retain the interpreter's file lease
    /// across the callback.
    pub(crate) unsafe fn load_interpreter<T>(
        &self,
        mut table: T,
        region: Range<u64>,
        program_copied: bool,
        open: impl FnOnce(&[u8], &mut ReadInterpreter<'_>) -> Result<ExecPlan, Errno>,
        mut load: impl FnMut(&mut T, &Self, u64, &mut ReadAt<'_>, Option<Source<'_>>) -> Result<bool, Errno>,
    ) -> Result<(T, ExecPlan, Vec<ImageRegion>), Errno> {
        let path = self.interpreter_path().ok_or(Errno(ENOEXEC))?;
        let mut regions = Vec::new();
        let plan = open(path, &mut |size, read, source| {
            let mut header = [0; ELF_HEADER];
            let prefix = size.min(ELF_HEADER as u64) as usize;
            read(0, &mut header[..prefix])?;
            let interpreter = Self::read(&header[..prefix], size, self.machine, region.end, read)?;
            let plan = self.exec_plan(Some((&interpreter, region.clone())))?;
            let bias = plan.interpreter_bias().ok_or(Errno(ENOEXEC))?;
            if program_copied {
                self.append_image_regions(self.program_bias.unwrap_or(0), &mut regions)?;
            }
            // exec_plan bounds the biased loads and places them above the program.
            if !load(&mut table, &interpreter, bias, read, source)? {
                interpreter.append_image_regions(bias, &mut regions)?;
            }
            Ok(plan)
        })?;
        Ok((table, plan, regions))
    }

    /// The entry point, program header address, heap start, image size and
    /// writable size the process is built with.
    #[cfg(test)]
    pub(crate) fn summary(&self) -> [u64; 5] {
        [self.entry, self.phdr_vaddr.unwrap_or(0), self.segments_end, self.image_size, self.data_size]
    }

    /// Map pages in PT_LOAD order and read each consecutive physical run into
    /// those pages. A discontinuity or CHUNK bytes ends a read window.
    ///
    /// # Safety
    /// `map_page` must return a writable page-sized range that this image
    /// owns: a fresh zero-filled page, or a page an earlier segment of this
    /// same image mapped.
    pub(crate) unsafe fn load_segments(
        &self,
        read: &mut ReadAt<'_>,
        mut map_page: impl FnMut(u64, u32) -> Result<*mut u8, Errno>,
        mut sync: impl FnMut(*mut u8, usize),
    ) -> Result<(), Errno> {
        let bias = self.program_bias.unwrap_or(0);
        for ph in self.table.chunks_exact(PHDR).map(ProgramHeader::parse) {
            if ph.kind != PT_LOAD || ph.memsz == 0 {
                continue;
            }
            let begin = ph.address + bias;
            let file_end = begin + ph.filesz;
            let memory_end = begin + ph.memsz;
            let first = begin & !(PAGE as u64 - 1);
            let mut run = FrameRun { start: core::ptr::null_mut(), offset: ph.offset, len: 0 };
            for address in (first..memory_end).step_by(PAGE) {
                let ptr = map_page(address, ph.flags)?;
                let start = address.max(begin);
                if start < file_end {
                    let count = (address + PAGE as u64).min(file_end) - start;
                    // SAFETY: map_page provides a writable page, and this
                    // subrange lies within it.
                    let dst = unsafe { ptr.add((start - address) as usize) };
                    if run.len != 0 &&
                        (run.len + count as usize > CHUNK || run.start.wrapping_add(run.len) != dst)
                    {
                        // SAFETY: the run's ranges are adjacent writable parts
                        // of pages belonging to this image.
                        unsafe { run.flush(read, &mut sync)?; }
                    }
                    if run.len == 0 {
                        run.start = dst;
                        run.offset = ph.offset + (start - begin);
                    }
                    run.len += count as usize;
                } else if run.len != 0 {
                    // SAFETY: the run contains only this image's pages.
                    unsafe { run.flush(read, &mut sync)?; }
                }
            }
            if run.len != 0 {
                // SAFETY: the run contains only this image's pages.
                unsafe { run.flush(read, &mut sync)?; }
            }
        }
        Ok(())
    }

    /// The pieces of each PT_LOAD placed at `bias` (gABI ch. 5: file offset
    /// and address congruent modulo the page size, memory past `p_filesz`
    /// reading as 00). The image must be copied instead (no plan) when a segment breaks
    /// congruence, or a virtual page two PT_LOADs share
    /// (docs/plans/e3-page-cache.md 10.1).
    pub(crate) fn cache_plan(&self, bias: u64) -> Result<Option<Vec<Piece>>, Errno> {
        let page = PAGE as u64;
        let count = self.table.len() / PHDR;
        let mut pieces = Vec::new();
        let mut spans: Vec<(u64, u64)> = Vec::new();
        pieces.try_reserve(3 * count).map_err(|_| Errno(ENOMEM))?;
        spans.try_reserve(count).map_err(|_| Errno(ENOMEM))?;
        for ph in self.table.chunks_exact(PHDR).map(ProgramHeader::parse) {
            if ph.kind != PT_LOAD || ph.memsz == 0 {
                continue;
            }
            let begin = ph.address + bias;
            let first = begin & !PAGE_MASK;
            let file_end = begin + ph.filesz;
            let memory_end = (begin + ph.memsz + PAGE_MASK) & !PAGE_MASK;
            spans.push((first, memory_end));
            let mut zero_from = first;
            if ph.filesz != 0 {
                if ph.offset % page != ph.address % page {
                    return Ok(None);
                }
                let pgoff = (ph.offset - (begin - first)) / page;
                // A segment whose file bytes fill its memory maps its last,
                // partial page whole; one with BSS copies that page instead.
                let whole_end = if ph.memsz > ph.filesz {
                    file_end & !PAGE_MASK
                } else {
                    memory_end
                };
                if whole_end > first {
                    pieces.push(Piece::File { start: first, end: whole_end, pgoff, flags: ph.flags });
                }
                zero_from = whole_end.max(first);
                if whole_end < file_end {
                    pieces.push(Piece::Tail {
                        address: whole_end,
                        pgoff: pgoff + (whole_end - first) / page,
                        keep: (file_end - whole_end) as usize,
                        flags: ph.flags,
                    });
                }
            }
            if memory_end > zero_from {
                pieces.push(Piece::Zero { start: zero_from, end: memory_end, flags: ph.flags });
            }
        }
        spans.sort_unstable();
        if spans.windows(2).any(|pair| pair[1].0 < pair[0].1) {
            return Ok(None);
        }
        Ok(Some(pieces))
    }

    /// Load the PT_LOADs, moved by `bias` beyond the program's own, into
    /// `target`: through the image's file cache when the target has it and
    /// the plan allows (E3-3), else by copying its pages (`load_segments`).
    /// Of a large image the cache is asked only for what the start needs
    /// (`WHOLE_PAGES`, `START_PAGES`), so an exec takes as long for a large
    /// file as for a small one.
    /// Returns whether the cache served the image.
    ///
    /// # Safety
    /// `target.private_page` must return a writable page-sized range that
    /// this image owns, as `load_segments` requires of `map_page`.
    pub(crate) unsafe fn load_image(
        &self,
        read: &mut ReadAt<'_>,
        target: &mut dyn ImageTarget,
        bias: u64,
    ) -> Result<bool, Errno> {
        let plan = if target.cached() {
            let plan = self.cache_plan(self.program_bias.unwrap_or(0) + bias)?;
            if plan.is_none() {
                target.fall_back();
            }
            plan
        } else {
            None
        };
        let Some(pieces) = plan else {
            // Both callbacks use the target, one at a time.
            let target = core::cell::RefCell::new(target);
            // SAFETY: the caller's contract on private_page is load_segments'.
            unsafe {
                self.load_segments(
                    read,
                    |address, flags| target.borrow_mut().private_page(address + bias, flags),
                    |ptr, len| target.borrow_mut().sync(ptr, len),
                )?;
            }
            return Ok(false);
        };
        let page = PAGE as u64;
        let entry = self.entry + self.program_bias.unwrap_or(0) + bias;
        let whole = pieces.iter().map(|piece| match *piece {
            Piece::File { start, end, .. } => (end - start) / page,
            _ => 0,
        }).sum::<u64>() <= WHOLE_PAGES;
        // The part of a file piece that has entries before the program runs.
        let now = |start: u64, end: u64, flags: u32| {
            if whole || (flags & PF_W != 0 && (end - start) / page <= START_PAGES) {
                start..end
            } else if (start..end).contains(&entry) {
                let block = entry - entry % (START_PAGES * page);
                block.max(start)..(block + START_PAGES * page).min(end)
            } else {
                start..start
            }
        };
        // Populate only the file pages mapped now or copied, one run per
        // stretch of adjacent pages, so a gap between two loads is not read.
        let mut runs: Vec<(u64, u64)> = Vec::new();
        runs.try_reserve(pieces.len()).map_err(|_| Errno(ENOMEM))?;
        for piece in &pieces {
            match *piece {
                Piece::File { start, end, pgoff, flags } => {
                    let now = now(start, end, flags);
                    if !now.is_empty() {
                        runs.push((pgoff + (now.start - start) / page, pgoff + (now.end - start) / page));
                    }
                }
                Piece::Tail { pgoff, .. } => runs.push((pgoff, pgoff + 1)),
                Piece::Zero { .. } => {}
            }
        }
        runs.sort_unstable();
        let mut merged: Option<(u64, u64)> = None;
        for (from, to) in runs {
            merged = match merged {
                Some((first, last)) if from <= last => Some((first, last.max(to))),
                Some((first, last)) => {
                    target.populate(first, last - first)?;
                    Some((from, to))
                }
                None => Some((from, to)),
            };
        }
        if let Some((first, last)) = merged {
            target.populate(first, last - first)?;
        }
        for piece in pieces {
            match piece {
                Piece::File { start, end, pgoff, flags } => {
                    target.map_file(start, end, pgoff, flags, now(start, end, flags))?;
                }
                Piece::Tail { address, pgoff, keep, flags } => {
                    let ptr = target.private_page(address, flags)?;
                    target.copy_file(pgoff, ptr, keep)?;
                    target.sync(ptr, keep);
                }
                Piece::Zero { start, end, flags } => target.zero(start, end, flags)?,
            }
        }
        Ok(true)
    }
}

/// Read the pathname a PT_INTERP segment holds, without its NUL. The segment
/// is that pathname and its terminating NUL and nothing else (gABI ch. 5,
/// "Program Interpreter"), so a segment outside the file, one with no name, or
/// one whose only NUL is not its last byte is a malformed image, which
/// execve(2) reports as ENOEXEC. No caller could resolve a pathname longer
/// than PATH_MAX, so the length is refused before it sizes an allocation.
fn read_interpreter_path(
    ph: ProgramHeader,
    file_len: u64,
    read: &mut ReadAt<'_>,
) -> Result<Vec<u8>, Errno> {
    let in_file = ph.offset.checked_add(ph.filesz).is_some_and(|end| end <= file_len);
    if !in_file || ph.filesz > PATH_MAX {
        return Err(Errno(ENOEXEC));
    }
    let length = ph.filesz as usize;
    let mut path = Vec::new();
    path.try_reserve_exact(length).map_err(|_| Errno(ENOMEM))?;
    path.resize(length, 0);
    read(ph.offset, &mut path)?;
    let terminated = path.pop() == Some(0);
    if !terminated || path.is_empty() || path.contains(&0) {
        return Err(Errno(ENOEXEC));
    }
    Ok(path)
}

/// The program metadata on the initial stack and the PC it starts at. The
/// auxv describes the program even when the interpreter receives control.
#[derive(Clone, Copy)]
pub(crate) struct ExecPlan {
    phdr_vaddr: u64,
    phnum: u16,
    phentsize: u16,
    program_entry: u64,
    interpreter_bias: Option<u64>,
    program_bias: u64,
    initial_pc: u64,
    clock_page: Option<core::num::NonZeroU64>,
    #[cfg(test)]
    test_machine: u16,
}

#[cfg(test)]
#[path = "../../libs/libbreenix/src/auxv.rs"]
mod test_auxv;

impl ExecPlan {
    const PREFIX_PAIRS: usize = 5;
    const SUFFIX_PAIRS: usize = 11;
    const PAIR_SIZE: usize = size_of::<(u64, u64)>();
    const BASE_AUXV_SIZE: usize =
        (Self::PREFIX_PAIRS + Self::SUFFIX_PAIRS + 1) * Self::PAIR_SIZE; // Includes AT_NULL.
    /// Upper bound for the static-image stack estimate, including the optional clock.
    #[cfg(not(test))]
    pub(crate) const STATIC_AUXV_SIZE: usize = Self::BASE_AUXV_SIZE + Self::PAIR_SIZE;

    pub(crate) fn static_image(phdr_vaddr: u64, phnum: u16, phentsize: u16, entry: u64) -> Self {
        #[cfg(test)]
        let clock_page = None;
        #[cfg(not(test))]
        let clock_page = core::num::NonZeroU64::new(crate::time::user_clock::address());
        Self {
            phdr_vaddr,
            phnum,
            phentsize,
            program_entry: entry,
            interpreter_bias: None,
            program_bias: 0,
            initial_pc: entry,
            clock_page,
            #[cfg(test)]
            test_machine: EM_X86_64,
        }
    }

    pub(crate) fn interpreter_bias(&self) -> Option<u64> {
        self.interpreter_bias
    }

    pub(crate) fn initial_pc(&self) -> u64 {
        self.initial_pc
    }

    pub(crate) fn auxv_size(&self) -> usize {
        let extra_pairs =
            2 * usize::from(self.interpreter_bias().is_some()) + usize::from(self.clock_page.is_some());
        Self::BASE_AUXV_SIZE + extra_pairs * Self::PAIR_SIZE
    }

    pub(crate) fn auxv(
        &self,
        random_addr: u64,
        path_addr: u64,
        [uid, euid, gid, egid, secure]: [u64; 5],
    ) -> impl Iterator<Item = (u64, u64)> {
        let prefix: [_; Self::PREFIX_PAIRS] = [
            (9, self.program_entry),         // AT_ENTRY
            (3, self.phdr_vaddr),            // AT_PHDR
            (5, u64::from(self.phnum)),      // AT_PHNUM
            (4, u64::from(self.phentsize)),  // AT_PHENT
            (6, PAGE as u64),               // AT_PAGESZ
        ];
        #[cfg(test)]
        let ([hwcap, hwcap2], minimum) = ([0, 0], if self.test_machine == EM_AARCH64 { 5120 } else { 2048 });
        #[cfg(test)]
        use self::test_auxv::*;
        #[cfg(not(test))]
        use crate::auxv::*;
        #[cfg(all(not(test), target_arch = "x86_64"))]
        let [hwcap, hwcap2] = crate::arch_impl::x86_64::xstate::hwcap();
        #[cfg(all(not(test), target_arch = "aarch64"))]
        let [hwcap, hwcap2] = crate::arch_impl::aarch64::user_cpu::hwcap();
        #[cfg(not(test))]
        let minimum = crate::signal::minimum_alt_stack() as u64;
        let suffix: [_; Self::SUFFIX_PAIRS] = [
            (25, random_addr), // AT_RANDOM
            (31, path_addr),   // AT_EXECFN
            (11, uid),         // AT_UID
            (12, euid),        // AT_EUID
            (13, gid),         // AT_GID
            (14, egid),        // AT_EGID
            (23, secure),      // AT_SECURE
            (AT_HWCAP, hwcap),
            (AT_HWCAP2, hwcap2),
            (AT_MINSIGSTKSZ, minimum),
            (AT_BREENIX_CLONE, 1),
        ];
        let program_bias = self.program_bias;
        prefix.into_iter()
            .chain(self.interpreter_bias().into_iter().flat_map(move |bias| [
                (7, bias), // AT_BASE
                (AT_BREENIX_LOAD_BIAS, program_bias),
            ]))
            .chain(suffix)
            .chain(self.clock_page.map(|page| (AT_BREENIX_CLOCK, page.get())))
            .chain(core::iter::once((0, 0))) // AT_NULL
    }
}

struct FrameRun {
    start: *mut u8,
    offset: u64,
    len: usize,
}

impl FrameRun {
    /// # Safety
    /// `start..start + len` is writable memory this image owns.
    unsafe fn flush(
        &mut self,
        read: &mut ReadAt<'_>,
        sync: &mut impl FnMut(*mut u8, usize),
    ) -> Result<(), Errno> {
        // SAFETY: the caller supplies this range under the contract above.
        let bytes = unsafe { core::slice::from_raw_parts_mut(self.start, self.len) };
        read(self.offset, bytes)?;
        sync(self.start, self.len);
        self.len = 0;
        Ok(())
    }
}

#[cfg(not(test))]
use crate::memory::process_memory::{ProcessPageTable, UnpublishedPageTable};

#[cfg(all(not(test), target_arch = "x86_64"))]
use crate::elf as arch;
#[cfg(all(not(test), target_arch = "aarch64"))]
use crate::arch_impl::aarch64::elf as arch;
#[cfg(all(not(test), target_arch = "aarch64"))]
use crate::memory::arch_stub::VirtAddr;
#[cfg(all(not(test), target_arch = "x86_64"))]
use x86_64::VirtAddr;

// Keep the permissions of an interpreted image's shared PT_LOAD pages in
// sync with the union recorded in its VMAs.
#[cfg(all(not(test), target_arch = "aarch64"))]
fn map_interpreted_arm_page(
    table: &mut ProcessPageTable,
    address: u64,
    flags: u32,
) -> Result<*mut u8, i32> {
    use crate::memory::arch_stub::{Page, PageTableFlags, Size4KiB};
    let page = Page::<Size4KiB>::containing_address(VirtAddr::new(address));
    if table.owns_image_page(address) {
        let (_, existing) = table.get_page_info(page).ok_or(ENOEXEC)?;
        let mut merged = existing;
        if flags & 2 != 0 {
            merged.insert(PageTableFlags::WRITABLE);
        }
        if flags & 1 != 0 {
            merged.remove(PageTableFlags::NO_EXECUTE);
        }
        if merged != existing {
            table.update_page_flags(page, merged).map_err(|_| ENOMEM)?;
        }
    }
    arch::map_image_page(table, address, flags)
}

/// The page table of an image being loaded, and the image's file cache when
/// exec maps its pages from there (docs/plans/e3-page-cache.md 10.1): the
/// VMAs of the cached pieces collect in `vmas`.
#[cfg(not(test))]
struct KernelImage<'a, 't> {
    table: &'t mut ProcessPageTable,
    map_page: fn(&mut ProcessPageTable, u64, u32) -> Result<*mut u8, i32>,
    exec: Option<crate::memory::file_map::ExecImage<'a>>,
    vmas: &'t mut crate::memory::vma_index::VmaIndex,
}

#[cfg(not(test))]
fn protection(flags: u32) -> crate::memory::vma::Protection {
    crate::memory::vma::Protection::from_bits_truncate(prot_bits(flags))
}

#[cfg(not(test))]
impl ImageTarget for KernelImage<'_, '_> {
    fn private_page(&mut self, address: u64, flags: u32) -> Result<*mut u8, Errno> {
        (self.map_page)(self.table, address, flags).map_err(Errno)
    }

    fn sync(&mut self, ptr: *mut u8, len: usize) {
        arch::sync_image_range(ptr, len);
    }

    fn cached(&self) -> bool {
        self.exec.is_some()
    }

    fn populate(&mut self, first: u64, count: u64) -> Result<(), Errno> {
        let exec = self.exec.as_mut().ok_or(Errno(ENOEXEC))?;
        exec.populate(first, count).map_err(|error| Errno(error.errno()))
    }

    fn map_file(&mut self, start: u64, end: u64, pgoff: u64, flags: u32, now: Range<u64>) -> Result<(), Errno> {
        let exec = self.exec.as_ref().ok_or(Errno(ENOEXEC))?;
        self.vmas.try_reserve(1).map_err(|_| Errno(ENOMEM))?;
        let vma = exec
            .map(self.table, start, end, pgoff, protection(flags), now)
            .map_err(|_| Errno(ENOMEM))?;
        self.vmas.insert(vma);
        Ok(())
    }

    fn copy_file(&mut self, index: u64, dst: *mut u8, len: usize) -> Result<(), Errno> {
        let exec = self.exec.as_ref().ok_or(Errno(ENOEXEC))?;
        // SAFETY: `dst` is the page private_page just gave this image.
        unsafe { exec.copy(index, dst, len) }.map_err(|_| Errno(crate::syscall::errno::EIO))
    }

    fn zero(&mut self, start: u64, end: u64, flags: u32) -> Result<(), Errno> {
        use crate::memory::vma::{MmapFlags, RangeEnd, Vma};
        self.vmas.try_reserve(1).map_err(|_| Errno(ENOMEM))?;
        let anonymous =
            MmapFlags::from_bits_truncate(MmapFlags::PRIVATE.bits() | MmapFlags::ANONYMOUS.bits());
        self.vmas.insert(Vma::new(VirtAddr::new(start), RangeEnd::new(end), protection(flags), anonymous));
        Ok(())
    }

    fn fall_back(&mut self) {
        crate::memory::file_map::note_exec_fallback();
        // A copied image holds no claim on its file.
        self.exec = None;
    }
}

/// How the new image's page table starts out.
#[cfg(not(test))]
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Purpose {
    /// A replacement image: `#!` scripts are allowed, and the table is
    /// cleared by `ProcessManager::clear_exec_table`, as exec's own table is.
    Exec,
    /// A new process (spawn, init, boot programs): an ELF only, in a fresh table.
    Spawn,
}

/// An ELF and its never-installed page table, ready for stack setup and
/// publication. Neither the VNode lease nor the mapping gate escape the read.
#[cfg(not(test))]
pub struct MappedElf {
    table: UnpublishedPageTable,
    elf: arch::LoadedElf,
    interpreter_plan: Option<ExecPlan>,
    /// The VMAs of the image's cached pieces, and of an interpreted exec's
    /// copied images, in descending start order.
    exec_vmas: crate::memory::vma_index::VmaIndex,
    /// The program's pages were copied, not mapped from its cache.
    copied: bool,
    /// The file's length, reported as the process's code size.
    pub file_len: u64,
}

#[cfg(not(test))]
impl MappedElf {
    /// Read the program into a new table: from its file cache (`source`)
    /// when the file has no writer and its layout allows, else by copying.
    pub(crate) fn load(
        header: &[u8],
        file_len: u64,
        read: &mut ReadAt<'_>,
        purpose: Purpose,
        source: Option<Source<'_>>,
    ) -> Result<(Self, Option<Headers>), Errno> {
        #[cfg(target_arch = "x86_64")]
        let machine = arch::EM_X86_64;
        #[cfg(target_arch = "aarch64")]
        let machine = arch::EM_AARCH64;
        // Admitted before the headers are read: from here no writer can
        // change the file under this exec (docs/plans/e3-page-cache.md 10.3).
        let exec = source
            .and_then(|source| crate::memory::file_map::ExecImage::new(source.node, source.file, source.mount));
        let headers = Headers::read(header, file_len, machine,
            crate::memory::layout::USER_STACK_REGION_END, read)?;
        let needs_interpreter = purpose == Purpose::Exec && headers.interpreter_path().is_some();
        use crate::memory::layout::{USERSPACE_BASE, USERSPACE_CODE_DATA_END};
        let headers = headers.position_program(USERSPACE_BASE..USERSPACE_CODE_DATA_END)?;
        let plan = if needs_interpreter {
            headers.program_plan()?
        } else {
            headers.exec_plan(None)?
        };
        // Reserve the Box before allocating a root, so ENOMEM cannot strand it.
        let mut table = alloc::boxed::Box::try_new(core::mem::MaybeUninit::<ProcessPageTable>::uninit())
            .map_err(|_| Errno(ENOMEM))?;
        table.write(ProcessPageTable::new().map_err(|_| Errno(ENOMEM))?);
        // SAFETY: the write above initialized the boxed table, which has the same layout.
        let table = unsafe { table.assume_init() };
        let mut table = UnpublishedPageTable::from_box(table, 0);
        if purpose == Purpose::Exec {
            crate::process::manager::ProcessManager::clear_exec_table(table.as_mut());
        }
        #[cfg(target_arch = "aarch64")]
        let map_page = if needs_interpreter {
            map_interpreted_arm_page
        } else {
            arch::map_image_page
        };
        #[cfg(target_arch = "x86_64")]
        let map_page = arch::map_image_page;
        let mut vmas = crate::memory::vma_index::VmaIndex::new();
        let mut target = KernelImage { table: table.as_mut(), map_page, exec, vmas: &mut vmas };
        // SAFETY: arch::map_image_page yields direct-map pages owned by this
        // unpublished table, which lives until this function returns.
        let cached = unsafe { headers.load_image(read, &mut target, 0)? };
        drop(target);
        arch::finish_image_load();
        // proc_pid_maps(5). Keep the load ranges even when cached VMAs
        // supply the pages, so their split pieces retain the image name.
        let mut segments = Vec::new();
        let bias = headers.program_bias.unwrap_or(0);
        for ph in headers.table.chunks_exact(PHDR).map(ProgramHeader::parse) {
            if ph.kind != PT_LOAD || ph.memsz == 0 {
                continue;
            }
            segments.try_reserve(1).map_err(|_| Errno(ENOMEM))?;
            let start = (ph.address + bias) & !4095;
            segments.push(crate::memory::address_space::Segment {
                start,
                bytes: (ph.address + bias + ph.memsz).next_multiple_of(4096) - start,
                flags: ph.flags,
                offset: ph.offset & !4095,
            });
        }
        let elf = arch::LoadedElf {
            segments: alloc::sync::Arc::try_new(segments).map_err(|_| Errno(ENOMEM))?,
            #[cfg(target_arch = "x86_64")]
            entry_point: x86_64::VirtAddr::new(plan.initial_pc()),
            #[cfg(target_arch = "aarch64")]
            entry_point: plan.initial_pc(),
            #[cfg(target_arch = "x86_64")]
            stack_top: x86_64::VirtAddr::zero(),
            #[cfg(target_arch = "aarch64")]
            load_base: headers.load_base + headers.program_bias.unwrap_or(0),
            segments_end: headers.segments_end(),
            // A cached image's VMAs account for its memory.
            image_size: if cached { 0 } else { headers.image_size },
            data_size: if cached { 0 } else { headers.data_size },
            phdr_vaddr: plan.phdr_vaddr,
            phnum: plan.phnum,
            phentsize: plan.phentsize,
        };
        let image = Self {
            table,
            elf,
            interpreter_plan: None,
            exec_vmas: vmas,
            copied: !cached,
            file_len,
        };
        Ok((image, needs_interpreter.then_some(headers)))
    }

    pub(crate) fn with_interpreter(
        mut self,
        program: &Headers,
        open: impl FnOnce(&[u8], &mut ReadInterpreter<'_>) -> Result<ExecPlan, Errno>,
    ) -> Result<Self, Errno> {
        use crate::memory::layout::{MMAP_REGION_END, MMAP_REGION_START};
        use crate::memory::vma::{MmapFlags, Protection, RangeEnd, Vma};
        #[cfg(target_arch = "aarch64")]
        let map_page = map_interpreted_arm_page;
        #[cfg(target_arch = "x86_64")]
        let map_page = arch::map_image_page;
        let mut vmas = core::mem::take(&mut self.exec_vmas);
        // SAFETY: arch::map_image_page returns the table's own direct-map
        // pages, and the VFS opener pins the file through its reads.
        let (table, plan, regions) = unsafe {
            program.load_interpreter(
                self.table,
                MMAP_REGION_START..MMAP_REGION_END,
                self.copied,
                open,
                |table, interpreter, bias, read, source| {
                    let exec = source.and_then(|source| {
                        crate::memory::file_map::ExecImage::new(source.node, source.file, source.mount)
                    });
                    let mut target = KernelImage { table: table.as_mut(), map_page, exec, vmas: &mut vmas };
                    interpreter.load_image(read, &mut target, bias)
                },
            )?
        };
        vmas.try_reserve(regions.len()).map_err(|_| Errno(ENOMEM))?;
        let flags = MmapFlags::from_bits_truncate(MmapFlags::PRIVATE.bits() | MmapFlags::ANONYMOUS.bits());
        // The copied images' pages, anonymous as before the cache.
        for region in regions {
            vmas.insert(Vma::new(
                VirtAddr::new(region.start),
                RangeEnd::new(region.end),
                Protection::from_bits_truncate(prot_bits(region.flags)),
                flags,
            ));
        }
        self.exec_vmas = vmas;
        arch::finish_image_load();
        self.table = table;
        #[cfg(target_arch = "x86_64")]
        {
            self.elf.entry_point = VirtAddr::new(plan.initial_pc());
        }
        #[cfg(target_arch = "aarch64")]
        {
            self.elf.entry_point = plan.initial_pc();
        }
        // The VMAs now account for both images, including the writable bytes.
        self.elf.image_size = 0;
        self.elf.data_size = 0;
        self.interpreter_plan = Some(plan);
        Ok(self)
    }
}

/// What exec found at a pathname: an ELF already mapped, or a `#!` line.
#[cfg(not(test))]
pub enum Image {
    Elf(MappedElf),
    /// The interpreter line after `#!`, without its surrounding blanks.
    Script(Vec<u8>),
    /// A whole program already in memory, from outside the filesystem (the
    /// x86 test disk).
    Bytes(Vec<u8>),
}

#[cfg(not(test))]
impl Image {
    pub fn into_elf(self) -> Result<MappedElf, Errno> {
        match self {
            Self::Elf(image) => Ok(image),
            Self::Script(_) | Self::Bytes(_) => Err(Errno(ENOEXEC)),
        }
    }
}

/// Read the interpreter line, discarding the script body, and bound the line
/// by the exec argument budget. Blanks before and after the line do not
/// consume that budget.
#[cfg(not(test))]
pub(crate) fn read_shebang(prefix: &[u8], size: u64, read: &mut ReadAt<'_>) -> Result<Vec<u8>, Errno> {
    use crate::syscall::errno::E2BIG;
    let mut line = Vec::new();
    let mut significant = 0usize;
    let mut whitespace = 0usize;
    let mut limit_exceeded = false;
    let mut append = |bytes: &[u8]| -> Result<bool, Errno> {
        for &byte in bytes {
            if byte == b'\n' {
                return Ok(true);
            }
            if matches!(byte, b' ' | b'\t') {
                if significant != 0 {
                    whitespace = whitespace.saturating_add(1);
                }
            } else {
                if limit_exceeded || significant.saturating_add(whitespace) >= crate::syscall::exec::ARG_MAX {
                    return Err(Errno(E2BIG));
                }
                significant += whitespace + 1;
                whitespace = 0;
            }
            if significant != 0 && !limit_exceeded {
                if line.len() == crate::syscall::exec::ARG_MAX {
                    limit_exceeded = true;
                } else {
                    line.try_reserve(1).map_err(|_| Errno(ENOMEM))?;
                    line.push(byte);
                }
            }
        }
        Ok(false)
    };

    if !append(prefix)? {
        let mut offset = 2 + prefix.len() as u64;
        let mut scratch = [0; 1024];
        while offset < size {
            let count = (size - offset).min(scratch.len() as u64) as usize;
            read(offset, &mut scratch[..count])?;
            if append(&scratch[..count])? { break; }
            offset += count as u64;
        }
    }
    line.truncate(significant);
    Ok(line)
}

/// The image a process constructor loads: bytes already in memory (test and
/// built-in programs), or a filesystem ELF already read into its own table,
/// so the process-manager guard taken by the constructor spans no filesystem I/O.
#[cfg(not(test))]
pub enum ProcessImage<'a> {
    Bytes(&'a [u8]),
    Owned(Vec<u8>),
    Mapped(MappedElf),
}

#[cfg(not(test))]
impl<'a> ProcessImage<'a> {
    pub(crate) fn interpreter_plan(&self) -> Option<ExecPlan> {
        match self {
            Self::Mapped(image) => image.interpreter_plan,
            Self::Bytes(_) | Self::Owned(_) => None,
        }
    }

    /// The image's file length, for ARM's process-creation diagnostics.
    #[cfg(target_arch = "aarch64")]
    pub(crate) fn len(&self) -> usize {
        match self {
            Self::Bytes(bytes) => bytes.len(),
            Self::Owned(bytes) => bytes.len(),
            Self::Mapped(image) => image.file_len as usize,
        }
    }

    /// A mapped image's own table (re-keyed to `pid`), loaded ELF, and
    /// VMAs, whose exec bindings now belong to `pid`, or the in-memory
    /// bytes the constructor loads into its own table.
    pub(crate) fn into_loaded(self, pid: u64) -> Loaded<'a> {
        match self {
            Self::Bytes(bytes) => Loaded::Bytes(alloc::borrow::Cow::Borrowed(bytes)),
            Self::Owned(bytes) => Loaded::Bytes(alloc::borrow::Cow::Owned(bytes)),
            Self::Mapped(image) => {
                for binding in image.exec_vmas.iter().filter_map(|vma| vma.backing.as_ref()) {
                    binding.adopt_pid(crate::process::ProcessId::new(pid));
                }
                Loaded::Mapped(
                    UnpublishedPageTable::from_box(image.table.publish(), pid),
                    image.elf,
                    image.exec_vmas,
                )
            }
        }
    }
}

/// What a process constructor starts from: see `ProcessImage::into_loaded`.
#[cfg(not(test))]
pub(crate) enum Loaded<'a> {
    Mapped(UnpublishedPageTable, arch::LoadedElf, crate::memory::vma_index::VmaIndex),
    Bytes(alloc::borrow::Cow<'a, [u8]>),
}

#[cfg(not(test))]
impl<'a> From<&'a [u8]> for ProcessImage<'a> {
    fn from(bytes: &'a [u8]) -> Self { Self::Bytes(bytes) }
}

#[cfg(not(test))]
impl<'a, const N: usize> From<&'a [u8; N]> for ProcessImage<'a> {
    fn from(bytes: &'a [u8; N]) -> Self { Self::Bytes(bytes) }
}

#[cfg(not(test))]
impl<'a> From<&'a Vec<u8>> for ProcessImage<'a> {
    fn from(bytes: &'a Vec<u8>) -> Self { Self::Bytes(bytes) }
}

#[cfg(not(test))]
impl From<MappedElf> for ProcessImage<'_> {
    fn from(image: MappedElf) -> Self { Self::Mapped(image) }
}
