/*
 * Copyright 2008 Ben Skeggs
 *
 * Permission is hereby granted, free of charge, to any person obtaining a
 * copy of this software and associated documentation files (the "Software"),
 * to deal in the Software without restriction, including without limitation
 * the rights to use, copy, modify, merge, publish, distribute, sublicense,
 * and/or sell copies of the Software, and to permit persons to whom the
 * Software is furnished to do so, subject to the following conditions:
 *
 * The above copyright notice and this permission notice shall be included in
 * all copies or substantial portions of the Software.
 *
 * THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
 * IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
 * FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT.  IN NO EVENT SHALL
 * THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR
 * OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE,
 * ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR
 * OTHER DEALINGS IN THE SOFTWARE.
 */

//! Native resource storage. Layout sizing adapts Mesa 24.3.4 nvc0_miptree.c
//! and nv50_miptree.c (MIT); see THIRD_PARTY_NOTICES. Breenix owns allocation,
//! mappings, pinned guest backing and retirement. No pixels are produced here.
#[path = "present.rs"]
pub mod present;
use alloc::{collections::VecDeque, sync::Arc, vec::Vec};
use super::{memory::allocator::{Allocation, Allocator, Kind, Pin}, vm::{self, Io, Space}};

pub const GOB_WIDTH: u32 = 64;
pub const GOB_HEIGHT: u32 = 8;
pub const GOB_BYTES: u64 = 512;
const MAX_DIMENSION: u32 = 16384;
const FIRST_VA: u64 = 0x1_0000_0000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layout {
    pub width: u32,
    pub height: u32,
    pub texel_bytes: u32,
    pub pitch: u32,
    pub block_height: u32,
    pub tile_mode: u32,
    pub bytes: u64,
}
impl Layout {
    pub fn new(width: u32, height: u32, texel_bytes: u32) -> Result<Self, &'static str> {
        if width == 0 || height == 0 || width > MAX_DIMENSION || height > MAX_DIMENSION
            || !matches!(texel_bytes, 1 | 4) { return Err("invalid native image extent"); }
        // Mesa nv50_tex_choose_tile_dims_helper, non-3D path. Kepler GOBs
        // are 64 bytes by 8 rows; a block contains 1, 2, 4, 8 or 16 GOBs.
        let shift = if height > 64 { 4 } else if height > 32 { 3 }
            else if height > 16 { 2 } else if height > 8 { 1 } else { 0 };
        let block_height = 1 << shift;
        let pitch = (width * texel_bytes).next_multiple_of(GOB_WIDTH);
        let rows = height.next_multiple_of(GOB_HEIGHT * block_height);
        Ok(Self { width, height, texel_bytes, pitch, block_height,
            tile_mode: shift << 4, bytes: u64::from(pitch) * u64::from(rows) })
    }
    pub fn block_bytes(self) -> u64 { GOB_BYTES * u64::from(self.block_height) }
    pub fn allocation_bytes(self) -> u64 { self.bytes.next_multiple_of(4096) }
    /// Byte address inside the uncompressed 2D block-linear surface. Kepler's
    /// GOB interleaves 16-byte sectors in pairs of rows, then 32-byte columns.
    pub fn offset(self, x: u32, y: u32, channel: u32) -> Option<u64> {
        if x >= self.width || y >= self.height || channel >= self.texel_bytes { return None; }
        let xb = x * self.texel_bytes + channel;
        let block_rows = GOB_HEIGHT * self.block_height;
        let block_row = u64::from(y / block_rows) * u64::from(self.pitch) * u64::from(block_rows);
        let block_column = u64::from(xb / GOB_WIDTH) * self.block_bytes();
        let gob = u64::from((y % block_rows) / GOB_HEIGHT) * GOB_BYTES;
        let sector = (xb % 64 / 32) * 256 + (y % 8 / 2) * 64
            + (xb % 32 / 16) * 32 + (y % 2) * 16 + xb % 16;
        Some(block_row + block_column + gob + u64::from(sector))
    }
}

/// Cloned by queued work, readback or scanout owners. An unref cannot unmap
/// or recycle anything while one of these tokens survives.
pub struct Hold { _reference: Arc<()> }
#[derive(Clone, Debug)]
pub struct FrameRegion {
    pub start: u64,
    pub end: u64,
    pub name: &'static str,
    pub command: u32,
}
#[derive(Debug)]
pub struct VaOwner {
    pub resource: u32,
    pub base: u64,
    pub bytes: u64,
    pub offset: u64,
    pub role: &'static str,
    pub region: &'static str,
    pub command: Option<u32>,
    pub mapped: bool,
    pub unref: bool,
    pub released: bool,
}
/// Released resources the address history keeps, newest last.
const RETIRED_ENTRIES: usize = 128;
/// Frame region records the history keeps for its retired frames, oldest
/// evicted first. They live in one reservation made with the history's
/// first entry: a console frame's list is 5-10 KiB, and keeping each list as
/// its own block grew the heap inside the R240 suites that drew frames (#3703).
const RETIRED_REGIONS: usize = 8192;
struct Retired {
    id: u32, va: u64, bytes: u64, backing_va: Option<u64>, backing_bytes: u64,
    role: &'static str,
    /// Its region records in `Resources::retired_regions`: the absolute
    /// index of the first and how many. Evicted records are skipped.
    regions: (u64, usize),
}
fn owner_at<'a>(id: u32, va: u64, bytes: u64, role: &'static str,
    regions: impl IntoIterator<Item = &'a FrameRegion>,
    address: u64, mapped: bool, unref: bool, released: bool,
) -> Option<VaOwner> {
    let offset = address.checked_sub(va).filter(|&off| off < bytes)?;
    let span = regions.into_iter().find(|r| r.start <= offset && offset < r.end);
    Some(VaOwner { resource: id, base: va, bytes, offset, role,
        region: span.map_or(role, |r| r.name), command: span.map(|r| r.command),
        mapped, unref, released })
}
struct Entry<B> {
    role: &'static str,
    regions: Vec<FrameRegion>,
    // The process reservation follows storage, including a failed map/unmap.
    // Only its Drop matters here; the resource owner does not interpret quotas.
    _charge: Option<Arc<dyn Send + Sync>>,
    layout: Option<Layout>,
    scanout: Option<present::Surface>,
    bytes: u64,
    va: u64,
    allocation: Option<Allocation>,
    pin: Option<Pin>,
    backing: Option<Arc<B>>,
    mapped: bool,
    dropped: bool,
    reference: Arc<()>,
    backing_va: Option<u64>,
    backing_bytes: u64,
    backing_mapped: bool,
    backing_pages: Vec<bool>,
}
/// One native storage address space; channel attachment may retain aliases in
/// the channel's private space. No userspace address or method is accepted.
pub struct Resources<B> {
    entries: Vec<(u32, Entry<B>)>,
    contexts: Vec<u32>,
    space: Option<Space>,
    vram_bytes: u64,
    alias: Option<u64>,
    alias_current: bool,
    alias_pdes_valid: bool,
    channel: u64,
    incarnation: Option<(u64,u64)>,
    alias_indices: Vec<u64>,
    temporary: u32,
    retired: VecDeque<Retired>,
    retired_regions: VecDeque<FrameRegion>,
    /// The absolute index of `retired_regions`' front record.
    retired_regions_base: u64,
}
impl<B> Default for Resources<B> { fn default() -> Self { Self::new() } }
impl<B> Resources<B> {
    fn entry_position(&self, id: u32) -> Result<usize, usize> {
        self.entries.binary_search_by_key(&id, |(key, _)| *key)
    }

    fn entry(&self, id: u32) -> Option<&Entry<B>> {
        self.entry_position(id).ok().map(|at| &self.entries[at].1)
    }

    fn entry_mut(&mut self, id: u32) -> Option<&mut Entry<B>> {
        self.entry_position(id).ok().map(|at| &mut self.entries[at].1)
    }

    // The sorted registry reserves an entry before mapping can reach the device.
    // Retirement may run with the heap exhausted, so this also reserves the
    // whole history. Refused, it needs only room for the live entries and the
    // incoming one. Region records are diagnostics: without room for them a
    // retired frame keeps no regions, and the resource is still created.
    fn reserve_entry(&mut self) -> Result<(), &'static str> {
        self.entries.try_reserve(1).map_err(|_| "native resource registry allocation")?;
        if self.retired.capacity() < RETIRED_ENTRIES
            && self.retired.try_reserve_exact(RETIRED_ENTRIES - self.retired.len()).is_err()
        {
            let additional = self.entries.len().saturating_add(1)
                .min(RETIRED_ENTRIES.saturating_sub(self.retired.len()));
            self.retired.try_reserve(additional).map_err(|_| "native retirement history allocation")?;
        }
        if self.retired_regions.capacity() < RETIRED_REGIONS {
            let _ = self.retired_regions.try_reserve_exact(RETIRED_REGIONS - self.retired_regions.len());
        }
        Ok(())
    }

    /// Copy a retiring frame's regions into the history's reserved records,
    /// evicting the oldest. It writes only into the reserved room, so it does
    /// not allocate.
    fn retire_regions(&mut self, regions: &[FrameRegion]) -> (u64, usize) {
        let room = self.retired_regions.capacity().min(RETIRED_REGIONS);
        let kept = regions.len().min(room);
        while self.retired_regions.len() + kept > room {
            self.retired_regions.pop_front();
            self.retired_regions_base += 1;
        }
        let first = self.retired_regions_base + self.retired_regions.len() as u64;
        self.retired_regions.extend(regions[..kept].iter().cloned());
        (first, kept)
    }

    /// The records of a retired entry still in the history.
    fn retired_regions(&self, (first, count): (u64, usize)) -> impl Iterator<Item = &FrameRegion> {
        let len = self.retired_regions.len() as u64;
        let start = first.saturating_sub(self.retired_regions_base).min(len);
        let end = (first + count as u64).saturating_sub(self.retired_regions_base).min(len);
        self.retired_regions.range(start as usize..end.max(start) as usize)
    }

    pub const fn new() -> Self {
        Self { entries: Vec::new(), contexts: Vec::new(), space: None, vram_bytes: 0, alias: None, alias_current: false, alias_pdes_valid: false, channel: 0, incarnation: None, alias_indices: Vec::new(), temporary: u32::MAX - 1, retired: VecDeque::new(), retired_regions: VecDeque::new(), retired_regions_base: 0 }
    }
    #[cfg(target_os="none")]
    pub(in crate::gk208) fn heap_footprint(&self) -> [usize; 7] {
        let region_bytes = |v: &Vec<FrameRegion>| v.capacity() * core::mem::size_of::<FrameRegion>();
        [self.entries.len(), self.retired.len(),
            self.retired.capacity() * core::mem::size_of::<Retired>()
                + self.retired_regions.capacity() * core::mem::size_of::<FrameRegion>(),
            self.entries.iter().map(|(_, entry)| entry).map(|e| region_bytes(&e.regions) + e.backing_pages.capacity()).sum(),
            self.space.as_ref().map_or(0, |s| s.heap_vector_bytes()), self.contexts.len(),
            self.alias_indices.capacity() * core::mem::size_of::<u64>()]
    }
    /// Op 6 (RELEASE_CACHES): keep room for the live entries and no more, so a suite's memory
    /// readings count the entries held, not the most held at once between them.
    /// `reserve_entry` and the insertion it reserves for run in one call, under
    /// the session lock the caller holds, so no entry reservation is outstanding. The
    /// retirement history keeps the room it reserves for retiring with the heap exhausted.
    /// False when the smaller allocation fails; the entries then keep their storage.
    #[cfg(target_os="none")]
    pub(in crate::gk208) fn release_spare(&mut self) -> bool {
        if self.entries.capacity() == self.entries.len() { return true; }
        let mut exact = Vec::new();
        if exact.try_reserve_exact(self.entries.len()).is_err() { return false; }
        exact.append(&mut self.entries);
        self.entries = exact;
        true
    }
    pub fn vram_bytes(&self) -> u64 { self.vram_bytes }
    pub fn layout(&self, id: u32) -> Option<Layout> { self.entry(id)?.layout }
    pub fn address(&self, id: u32) -> Option<u64> { Some(self.entry(id)?.va) }
    pub fn pte_address(&self, va: u64) -> Option<u64> { self.space.as_ref()?.pte_address(va) }
    /// Released-address history stores metadata without backing or allocation pins.
    pub fn owner(&self, address: u64) -> Option<VaOwner> {
        for &(id, ref e) in &self.entries {
            if let Some(o) = owner_at(id,e.va,e.bytes,e.role,&e.regions,address,e.mapped,e.dropped,false) { return Some(o); }
            if let Some(va) = e.backing_va {
                let page = (address.saturating_sub(va)/4096) as usize;
                let mapped = e.backing_mapped && e.backing_pages.get(page).copied().unwrap_or(false);
                if let Some(o) = owner_at(id,va,e.backing_bytes,e.role,core::iter::empty(),address,mapped,e.dropped,false) {
                    return Some(VaOwner { region: "transfer-backing", ..o });
                }
            }
        }
        for e in self.retired.iter().rev() {
            if let Some(o) = owner_at(e.id,e.va,e.bytes,e.role,self.retired_regions(e.regions),address,false,true,true) { return Some(o); }
            if let Some(va) = e.backing_va {
                if let Some(o) = owner_at(e.id,va,e.backing_bytes,e.role,core::iter::empty(),address,false,true,true) {
                    return Some(VaOwner { region: "transfer-backing", ..o });
                }
            }
        }
        None
    }
    pub fn describe_frame(&mut self, id: u32, regions: Vec<FrameRegion>) -> Result<(), &'static str> {
        let e = self.entry_mut(id).ok_or("native frame absent")?;
        if regions.iter().any(|r| r.start >= r.end || r.end > e.bytes) { return Err("native frame region extent"); }
        e.role = "frame";
        e.regions = regions;
        Ok(())
    }
    fn account(&mut self, before: u64, after: u64) {
        if after >= before { self.vram_bytes += after - before; }
        else { self.vram_bytes -= before - after; }
    }
    fn space(&mut self, a: &mut Allocator, io: &mut impl Io) -> Result<&mut Space, &'static str> {
        // A mutable VM publication invalidates the channel's prior binding.
        self.alias_current = false;
        if self.space.is_none() { self.space = Some(Space::new(a, io)?); }
        Ok(self.space.as_mut().unwrap())
    }
    /// Only live or uncertain entries reserve VA. Successfully retired ranges
    /// can be reused even while the imported console keeps the address space alive.
    fn vacant_va(&self, bytes: u64, alignment: u64) -> Result<u64, &'static str> {
        let mut ranges = Vec::new();
        ranges.try_reserve_exact(self.entries.len().checked_mul(2).ok_or("native VA scratch extent")?)
            .map_err(|_| "native VA scratch allocation")?;
        ranges.extend(self.entries.iter().map(|(_, entry)| entry).flat_map(|e| {
            core::iter::once((e.va, e.bytes.next_multiple_of(4096)))
                .chain(e.backing_va.map(|va| (va, e.backing_bytes)))
        }));
        ranges.sort_unstable_by_key(|r| r.0);
        let bytes = bytes.next_multiple_of(4096);
        let mut va = FIRST_VA.next_multiple_of(alignment);
        for (start, size) in ranges {
            let end = va.checked_add(bytes).ok_or("native resource VA exhausted")?;
            if end <= start { break; }
            if va < start + size { va = (start + size).next_multiple_of(alignment); }
        }
        va.checked_add(bytes).filter(|&end| end <= vm::LIMIT)
            .ok_or("native resource VA exhausted")?;
        Ok(va)
    }
    /// Import display-owned pitch-linear storage. The pin protects the original
    /// owner's allocation; collection removes this mapping without releasing it.
    pub fn import_linear(&mut self, a: &mut Allocator, io: &mut impl Io,
        id: u32, allocation: Allocation,
    ) -> Result<u64, &'static str> {
        let position = match self.entry_position(id) {
            Ok(at) => {
                let e = &self.entries[at].1;
                return if e.mapped && !e.dropped && e.bytes == allocation.range.size {
                    Ok(e.va)
                } else { Err("native display mapping uncertain") };
            }
            Err(at) => at,
        };
        let bytes = allocation.range.size;
        let va = self.vacant_va(bytes, 4096)?;
        self.reserve_entry()?;
        let reference = Arc::try_new(()).map_err(|_| "native resource reference allocation")?;
        let pin = a.pin(allocation)?;
        self.entries.insert(position, (id, Entry { role: "display", regions: Vec::new(), layout: None, scanout: None, bytes, va, allocation: None,
            pin: Some(pin), _charge: None, backing: None, mapped: false, dropped: false,
            reference, backing_va: None, backing_bytes: 0, backing_mapped: false, backing_pages: Vec::new() }));
        let before = a.stats().charged;
        let result = (|| self.space(a, io)?.map(a, io, va, allocation.range, vm::Flags::default()))();
        self.account(before, a.stats().charged);
        result?;
        self.entry_mut(id).unwrap().mapped = true;
        Ok(va)
    }
    pub fn create(&mut self, a: &mut Allocator, io: &mut impl Io, id: u32,
        kind: u32, format: u32, width: u32, height: u32,
    ) -> Result<(), &'static str> {
        self.create_aligned(a, io, id, kind, format, width, height, 4096, None, false)
    }
    pub fn scanout_allocation(&self, id: u32) -> Option<super::memory::Range> {
        Some(self.entry(id)?.allocation?.range)
    }
    pub fn scanout(&self, id: u32) -> Option<present::Surface> {
        let e=self.entry(id)?;
        if e.dropped || !e.mapped {return None;}
        e.scanout
    }
    /// Include dropped entries while display/request pins still retain them.
    pub fn scanouts(&self) -> impl Iterator<Item = present::Surface> + '_ {
        self.entries.iter().map(|(_, entry)| entry).filter(|e| e.mapped).filter_map(|e| e.scanout)
    }
    pub fn create_scanout(&mut self, a: &mut Allocator, io: &mut impl Io,
        id:u32, format:u32, width:u32, height:u32,
    ) -> Result<(), &'static str> {
        self.create_aligned(a,io,id,1,format,width,height,65536,None,true)
    }
    fn create_aligned(&mut self, a: &mut Allocator, io: &mut impl Io, id: u32,
        kind: u32, format: u32, width: u32, height: u32, alignment: u64,
        charge: Option<Arc<dyn Send + Sync>>, scanout: bool,
    ) -> Result<(), &'static str> {
        if id == 0 { return Err("duplicate native resource"); }
        let Err(position) = self.entry_position(id) else { return Err("duplicate native resource"); };
        let layout = match (kind, format) {
            (1 | 2, 0 | 1) => Some(Layout::new(width, height, 4)?),
            (2, 2) => Some(Layout::new(width, height, 1)?),
            (3, 0 | 2) if width != 0 && width <= 128 << 20 && height == 1 => None,
            _ => return Err("unsupported native resource format"),
        };
        if scanout && kind!=1 {return Err("scanout requires a target");}
        let bytes = layout.map_or(u64::from(width), Layout::allocation_bytes);
        let va = self.vacant_va(bytes, alignment)?;
        self.reserve_entry()?;
        let reference = Arc::try_new(()).map_err(|_| "native resource reference allocation")?;
        let before = a.stats().charged;
        let result = (|| {
            // Insert before publication so even a partial failed mapping keeps
            // its allocation, backing and charge reachable for retention.
            let allocation = if layout.is_some() { Some(a.allocate(bytes, alignment, Kind::Engine)?) } else { None };
            let scanout = if scanout {
                let l=layout.unwrap();
                Some(present::Surface {resource:id,address:allocation.unwrap().range.start,
                    width,height,pitch:l.pitch,block_height:l.block_height,format,dma:3})
            } else {None};
            let pin = allocation.map(|v| a.pin(v)).transpose()?;
            self.entries.insert(position, (id, Entry { role: match kind { 1 => "target", 2 => "texture", _ => "buffer" }, regions: Vec::new(), layout, scanout, bytes, va, allocation, pin,
                _charge: charge, backing: None, mapped: false, dropped: false, reference, backing_va: None, backing_bytes: 0, backing_mapped: false, backing_pages: Vec::new() }));
            if let Some(allocation) = allocation {
                self.space(a, io)?.map_kind(a, io, va, allocation.range, vm::Flags::default(), 0xfe)?;
                self.entry_mut(id).unwrap().mapped = true;
            }
            Ok(())
        })();
        self.account(before, a.stats().charged);
        result
    }
    pub fn attach(&mut self, a: &mut Allocator, io: &mut impl Io, id: u32,
        backing: Arc<B>, pages: &[u64], bytes: u64,
    ) -> Result<(), &'static str> {
        let entry = self.entry(id).ok_or("native resource absent")?;
        let required = entry.layout.map_or(entry.bytes, |l| u64::from(l.pitch) * u64::from(l.height));
        if entry.dropped || entry.backing.is_some() || bytes < required {
            return Err("invalid native resource backing");
        }
        let buffer = entry.layout.is_none(); let va = entry.va;
        if buffer && (pages.len() as u64 * 4096 != entry.bytes.next_multiple_of(4096)
            || pages.iter().any(|p| *p % 4096 != 0 || *p >= vm::LIMIT)) {
            return Err("invalid pinned native buffer");
        }
        self.entry_mut(id).unwrap().backing = Some(backing);
        let before = a.stats().charged;
        let result = (|| {
            if buffer {
                // The existing VM builder bounds each publication to 256 pages.
                // Keep the full backing pinned before publishing the first band.
                for (i, band) in pages.chunks(256).enumerate() {
                    self.space(a, io)?.map_system(a, io, va + i as u64 * 256 * 4096, band)?;
                }
                self.entry_mut(id).unwrap().mapped = true;
            }
            Ok(())
        })();
        self.account(before, a.stats().charged);
        result
    }
    pub fn hold(&self, id: u32) -> Result<Hold, &'static str> {
        let e = self.entry(id).filter(|e| !e.dropped).ok_or("native resource absent")?;
        Ok(Hold { _reference: e.reference.clone() })
    }
    /// Reuse a confirmed mapping only for the identical retained backing.
    pub fn mapped_backing(&self, id: u32, backing: &Arc<B>) -> Option<u64> {
        let e = self.entry(id).filter(|e| !e.dropped)?;
        if !e.backing.as_ref().is_some_and(|b| Arc::ptr_eq(b, backing)) { return None; }
        if e.layout.is_none() { return e.mapped.then_some(e.va); }
        (e.backing_mapped && e.backing_pages.iter().all(|&mapped| mapped))
            .then_some(e.backing_va).flatten()
    }
    /// Map the complete attached backing for whole-image consumers.
    pub fn map_backing(&mut self, a: &mut Allocator, io: &mut impl Io, id: u32,
        backing: &Arc<B>, pages: &[u64], bytes: u64,
    ) -> Result<u64, &'static str> {
        if pages.len() as u64 * 4096 != bytes {
            return Err("native transfer backing mismatch");
        }
        let row = u32::try_from(bytes).map_err(|_| "native transfer backing extent")?;
        self.map_backing_rows(a, io, id, backing, bytes, |i| pages[i], 0, row, row, 1)
    }
    /// Reserve one backing VA for the resource's life; publish only row pages.
    /// Confirmed row pages are reused for overlapping requests.
    /// On publication failure the entry retains backing and uncertain PTEs.
    #[allow(clippy::too_many_arguments)]
    pub fn map_backing_rows(&mut self, a: &mut Allocator, io: &mut impl Io, id: u32,
        backing: &Arc<B>, bytes: u64, mut page: impl FnMut(usize) -> u64,
        offset: u64, stride: u32, row_bytes: u32, rows: u32,
    ) -> Result<u64, &'static str> {
        let e = self.entry(id).filter(|e| !e.dropped).ok_or("native resource absent")?;
        if !e.backing.as_ref().is_some_and(|b| Arc::ptr_eq(b,backing))
            || bytes == 0 || bytes % 4096 != 0 || rows == 0 || row_bytes == 0
            || row_bytes > stride
            || offset.checked_add(u64::from(rows.saturating_sub(1)) * u64::from(stride))
                .and_then(|v| v.checked_add(u64::from(row_bytes))).is_none_or(|v| v > bytes) {
            return Err("native transfer backing mismatch");
        }
        if e.layout.is_none() {
            return if e.mapped { Ok(e.va) } else { Err("native buffer mapping uncertain") };
        }
        let va = if let Some(va) = e.backing_va {
            if !e.backing_mapped || e.backing_bytes != bytes { return Err("native backing mapping uncertain"); }
            va
        } else {
            let va = self.vacant_va(bytes, 4096)?;
            let mut mapped = Vec::new();
            mapped.try_reserve_exact((bytes/4096) as usize).map_err(|_| "native backing page metadata")?;
            mapped.resize((bytes/4096) as usize, false);
            let e = self.entry_mut(id).unwrap();
            e.backing_pages = mapped;
            e.backing_va = Some(va);
            e.backing_bytes = bytes;
            va
        };
        self.entry_mut(id).unwrap().backing_mapped = false;
        let before = a.stats().charged;
        let result = (|| {
            let mut y = 0;
            while y < rows {
                let start = offset + u64::from(y)*u64::from(stride);
                let mut end = ((start + u64::from(row_bytes)).div_ceil(4096)) as usize;
                let mut at = (start/4096) as usize;
                y += 1;
                // Coalesce adjacent/overlapping row pages so a full image still
                // uses 256-page publications rather than one per row.
                while y < rows {
                    let next = offset + u64::from(y)*u64::from(stride);
                    if (next/4096) as usize > end { break; }
                    end = ((next + u64::from(row_bytes)).div_ceil(4096)) as usize;
                    y += 1;
                }
                while at < end {
                    if self.entry(id).unwrap().backing_pages[at] { at += 1; continue; }
                    // Bound each VM publication as before, without allocating a
                    // page list for the untouched part of a large target.
                    let mut pages = [0;256];
                    let mut n = 0;
                    while at+n < end && n < pages.len() && !self.entry(id).unwrap().backing_pages[at+n] {
                        pages[n] = page(at+n);
                        n += 1;
                    }
                    self.space(a,io)?.map_system(a,io,va+at as u64*4096,&pages[..n])?;
                    self.entry_mut(id).unwrap().backing_pages[at..at+n].fill(true);
                    at += n;
                }
            }
            self.entry_mut(id).unwrap().backing_mapped = true;
            Ok(va)
        })();
        self.account(before,a.stats().charged);
        result
    }
    pub fn channel(&self) -> u64 { self.channel }
    pub fn identity(&self, id: u32) -> Option<u64> {
        self.entry(id).filter(|e| !e.dropped).map(|_| u64::from(id))
    }
    /// Share only this owner's high-VA SPTs with the existing native channel.
    /// Tables stay in this owner; collection invalidates the two directories
    /// before release. Low channel/bootstrap mappings stay private.
    pub fn bind(&mut self, io: &mut impl Io, directory: u64, instance: u64, epoch: u64) -> Result<(), &'static str> {
        if self.alias.is_some_and(|old| old != directory) { return Err("native resource channel changed"); }
        let Some(space) = self.space.as_ref() else { return Err("native resource VM absent"); };
        if !space.usable() { return Err("native resource VM uncertain"); }
        if self.alias_current && self.incarnation == Some((instance, epoch)) { return Ok(()); }
        let retained = self.incarnation == Some((instance, epoch));
        let needed = space.table_ranges()
            .filter(|(index, _)| !retained || !self.alias_indices.contains(index))
            .count();
        let needed = if retained { needed } else { needed.saturating_sub(self.alias_indices.len()) };
        self.alias_indices.try_reserve(needed)
            .map_err(|_| "native PDE alias tracking allocation")?;
        // Cache only a confirmed publication; a failed bind must retry.
        self.alias_current = false;
        self.alias = Some(directory);
        if self.incarnation != Some((instance,epoch)) {
            self.channel = self.channel.checked_add(1).filter(|id| *id < 1<<32)
                .ok_or("native public context namespace exhausted")?;
            self.incarnation = Some((instance,epoch));
            self.alias_indices.clear();
            self.alias_pdes_valid = false;
        }
        let pdes_valid = self.alias_pdes_valid;
        self.alias_pdes_valid = false;
        let mut written = false;
        for (index,_) in space.table_ranges() {
            // A retained SPT keeps its PDE pointer. PTE publications still
            // invalidate below; reclamation removes the owned index before reuse.
            if pdes_valid && self.alias_indices.contains(&index) { continue; }
            let value = io.read(space.directory.range.start + index*8)?;
            let old = io.read(directory+index*8)?;
            if old != 0 && old != value { return Err("native resource PDE alias occupied"); }
            if !self.alias_indices.contains(&index) { self.alias_indices.push(index); }
            io.write(directory+index*8,value)?;
            written = true;
        }
        // Space::publish already drained PTE writes. Only new PDE writes
        // need this additional publication before the channel invalidation.
        if written { io.flush()?; }
        io.invalidate(directory)?;
        self.alias_current = true;
        self.alias_pdes_valid = true;
        Ok(())
    }
    /// Preparation only. Share this owner's high-VA tables with the empty
    /// reserved channel without changing the ordinary identity.
    /// The prepared screen holds its images, commands and VM until terminal stop.
    #[cfg(target_os = "none")]
    pub(crate) fn bind_terminal(&self, io: &mut impl Io, directory: u64) -> Result<(), &'static str> {
        let space = self.space.as_ref().filter(|s| s.usable()).ok_or("terminal VM unavailable")?;
        for (index, _) in space.table_ranges() {
            let value = io.read(space.directory.range.start + index * 8)?;
            let old = io.read(directory + index * 8)?;
            if old != 0 && old != value { return Err("terminal resource PDE occupied"); }
            io.write(directory + index * 8, value)?;
        }
        io.flush()?;
        io.invalidate(directory)?;
        Ok(())
    }
    pub(super) fn draw_buffer(&mut self, a: &mut Allocator, io: &mut impl Io,
        bytes: u32,
    ) -> Result<u32, &'static str> {
        let id = self.temporary;
        self.temporary = id.checked_sub(1).ok_or("native staging IDs exhausted")?;
        self.create_aligned(a,io,id,3,0,bytes,1,1<<17,None,false)?;
        Ok(id)
    }
    pub fn staging(&mut self, a: &mut Allocator, io: &mut impl Io, format: u32,
        width: u32, height: u32,
    ) -> Result<u32, &'static str> {
        let id = self.temporary;
        self.temporary = id.checked_sub(1).ok_or("native staging IDs exhausted")?;
        self.create(a,io,id,2,format,width,height)?;
        Ok(id)
    }
    /// Staging with its submitting process's reservation installed before any
    /// PTE publication. A failed map/collect retains the charge with the entry.
    pub fn charged_staging(&mut self, a: &mut Allocator, io: &mut impl Io, format: u32,
        width: u32, height: u32, charge: Arc<dyn Send + Sync>,
    ) -> Result<u32, &'static str> {
        let id = self.temporary;
        self.temporary = id.checked_sub(1).ok_or("native staging IDs exhausted")?;
        let result = self.create_aligned(a,io,id,2,format,width,height,4096,Some(charge),false);
        if result.is_err() {
            if let Some(e) = self.entry_mut(id) { e.dropped = true; }
        }
        result.map(|()| id)
    }
    /// Reserve the caller-charged tiled span image. Its contents are populated
    /// by span_upload_plan and a completed CE release before it is sampled.
    pub fn upload_spans(&mut self, a: &mut Allocator, io: &mut impl Io,
        width: u32, height: u32, bytes: &[u8], charge: Arc<dyn Send + Sync>,
    ) -> Result<u32, &'static str> {
        Layout::new(width, height, 4)?;
        if !width.is_power_of_two() || bytes.is_empty() || bytes.len() % 4 != 0
            || bytes.len() as u64 > u64::from(width) * u64::from(height) * 4 {
            return Err("invalid native crossing upload");
        }
        match self.charged_staging(a, io, 1, width, height, charge) {
            Ok(id) => Ok(id),
            Err(e) => { let _ = self.reclaim(a, io); Err(e) }
        }
    }
    /// Map the pinned linear source and describe the same tiled image the TIC
    /// samples. No CPU aperture write is used for the image's contents.
    pub fn span_upload_plan(&mut self, a: &mut Allocator, io: &mut impl Io,
        id: u32, backing: Arc<B>, pages: &[u64], bytes: u64,
    ) -> Result<super::copy::Plan, &'static str> {
        let l = self.layout(id).ok_or("native crossing layout absent")?;
        let image = super::copy::Image { address: self.address(id).ok_or("native crossing address absent")?,
            width: l.width, height: l.height, texel_bytes: l.texel_bytes,
            pitch: l.pitch, block_height: l.block_height, bytes: l.bytes };
        self.attach(a, io, id, backing.clone(), pages, bytes)?;
        let address = self.map_backing(a, io, id, &backing, pages, bytes)?;
        super::copy::upload(image, super::copy::Linear { address, bytes, offset: 0, stride: l.pitch },
            [0, 0, l.width, l.height])
    }
    pub fn unref(&mut self, id: u32) -> Result<(), &'static str> {
        self.entry_mut(id).ok_or("native resource absent")?.dropped = true;
        Ok(())
    }
    pub fn reclaim(&mut self, a: &mut Allocator, io: &mut impl Io) -> Result<(), &'static str> {
        let before = a.stats().charged;
        let result = (|| {
            let mut at = 0;
            while let Some((_, e)) = self.entries.get(at) {
                if !e.dropped || Arc::strong_count(&e.reference) != 1 {
                    at += 1;
                    continue;
                }
                self.alias_current = false;
                if e.mapped {
                    self.space.as_mut().ok_or("native resource mapping absent")?
                        .unmap(io, e.va, e.bytes.next_multiple_of(4096))?;
                } else if e.allocation.is_some() || e.backing.is_some() {
                    // A failed map may have published only part of the extent.
                    // Retain the allocation and pinned backing on this uncertain result.
                    return Err("native resource mapping uncertain; storage retained");
                }
                if let Some(va) = e.backing_va {
                    // Arc<B> is retained until both PDB invalidations complete.
                    if !e.backing_mapped { return Err("native backing mapping uncertain; storage retained"); }
                    let mut at = 0;
                    while at < e.backing_pages.len() {
                        if !e.backing_pages[at] { at += 1; continue; }
                        let start = at;
                        while at < e.backing_pages.len() && e.backing_pages[at] { at += 1; }
                        self.space.as_mut().unwrap().unmap(io,va+start as u64*4096,(at-start) as u64*4096)?;
                    }
                }
                if let Some(directory) = self.alias { io.invalidate(directory)?; }
                let (id, mut e) = self.entries.remove(at);
                e.pin.take();
                if let Some(allocation) = e.allocation { a.release(allocation)?; }
                // Keep a bounded address history after successful invalidation
                // and release, including subregions of transient draw storage.
                if self.retired.len() == RETIRED_ENTRIES { self.retired.pop_front(); }
                let regions = self.retire_regions(&e.regions);
                self.retired.push_back(Retired { id, va: e.va, bytes: e.bytes,
                    backing_va: e.backing_va, backing_bytes: e.backing_bytes,
                    role: e.role, regions });
            }
            if let Some(space) = self.space.as_mut() {
                space.reclaim_empty(a, io, self.alias)?;
                self.alias_indices.retain(|index| space.table_ranges().any(|(live, _)| live == *index));
            }
            if self.entries.is_empty() {
                if let Some(directory) = self.alias {
                    for &index in &self.alias_indices { io.write(directory+index*8,0)?; }
                    io.flush()?;
                    io.invalidate(directory)?;
                    self.alias = None;
                    self.alias_indices.clear();
                }
                if let Some(space) = self.space.as_mut() { space.detach(io)?; }
                if let Some(space) = self.space.take() { space.reclaim(a)?; }
            }
            Ok(())
        })();
        self.account(before, a.stats().charged);
        result
    }
}
impl<B> Drop for Resources<B> {
    fn drop(&mut self) {
        // Owner destruction is not a hardware drain. Preserve pinned system
        // backing and allocation pins if explicit collection did not retire it.
        if !self.entries.is_empty() || self.space.is_some() {
            core::mem::forget(core::mem::take(&mut self.entries));
        }
    }
}


#[cfg(target_os = "none")]
mod native {
    use alloc::sync::Arc;
    use crate::gpu::{dev::Tag, dma::Pages};
    use super::super::{adapter::Request, ce};

    // These are logical core contexts on the installed native channel. Each draw
    // restores its complete pipeline state; per-context hardware residency is
    // still the isolation step's responsibility. These receipts acknowledge only
    // registry mutations; engine work uses the separate release receipts.
    pub fn ctx_create(tag: Tag, ctx: u32) -> Option<Request> {
        ce::with_resources(|r, _, _| {
            if ctx == 0 { return Err("native context already registered"); }
            let Err(at) = r.contexts.binary_search(&ctx) else { return Err("native context already registered"); };
            r.contexts.try_reserve(1).map_err(|_| "native context registry allocation")?;
            r.contexts.insert(at, ctx);
            Ok(())
        }).ok()?;
        Some(Request::storage(tag, None))
    }
    pub fn ctx_destroy(tag: Tag, ctx: u32) -> Option<Request> {
        ce::with_resources(|r, _, _| {
            if let Ok(at) = r.contexts.binary_search(&ctx) { r.contexts.remove(at); }
            Ok(())
        }).ok()?;
        Some(Request::storage(tag, None))
    }
    pub fn ctx_attach(tag: Tag, ctx: u32, id: u32) -> Option<Request> {
        ce::with_resources(|r, _, _| {
            if r.contexts.binary_search(&ctx).is_err() || r.identity(id).is_none() { return Err("native context attachment absent"); }
            if let Some(backing) = r.entry(id).and_then(|e| e.backing.as_ref()) {
                backing.identify("native-resource", id, ctx);
            }
            Ok(())
        }).ok()?;
        Some(Request::storage(tag, None))
    }
    pub fn context_id(ctx: u32) -> Option<u32> {
        ce::with_resources(|r, _, _| {
            if r.contexts.binary_search(&ctx).is_err() || r.channel == 0 { return Err("native context identity absent"); }
            u32::try_from(r.channel).map_err(|_| "native channel identity overflow")
        }).ok()
    }
    /// The native registry's rows for `/proc/breenix/frames`, written into `text` under the
    /// session lock, at most `CENSUS_ROWS` of them (the `entries` count is the total), so
    /// the frames report takes no heap block (#3714).
    pub(crate) fn write_ownership_census(text: &mut dyn core::fmt::Write) -> core::fmt::Result {
        const CENSUS_ROWS: usize = 256;
        let written = ce::with_resources(|r, _, _| {
            Ok((|| {
                writeln!(text, "native-registry entries={} contexts={} channel={} vram_bytes={}",
                    r.entries.len(), r.contexts.len(), r.channel, r.vram_bytes())?;
                for &(id, ref e) in r.entries.iter().take(CENSUS_ROWS) {
                    writeln!(text, "native-registry resource={} role={} pages={} backing_refs={} device_refs={} dropped={} mapped={} backing_mapped={}",
                        id, e.role, e.backing.as_ref().map_or(0, |b| b.count()),
                        e.backing.as_ref().map_or(0, Arc::strong_count),
                        Arc::strong_count(&e.reference), e.dropped, e.mapped, e.backing_mapped)?;
                }
                Ok(())
            })())
        });
        match written {
            Ok(result) => result,
            Err(e) => writeln!(text, "native-registry unavailable={}", e),
        }
    }
    pub fn resource_id(id: u32) -> Option<u32> {
        ce::with_resources(|r, _, _| {
            u32::try_from(r.identity(id).ok_or("native resource identity absent")?)
                .map_err(|_| "native resource identity overflow")
        }).ok()
    }

    pub fn resource_create(tag: Tag, id: u32, kind: u32, format: u32,
        width: u32, height: u32, scanout: bool,
    ) -> Option<Request> {
        ce::with_resources(|r, a, io| if scanout && kind==1 {
            r.create_scanout(a,io,id,format,width,height)
        } else if scanout {Err("scanout requires a target")}
        else {r.create(a, io, id, kind, format, width, height)}).ok()?;
        Some(Request::storage(tag, None))
    }
    pub fn attach_backing(tag: Tag, id: u32, backing: Arc<Pages>) -> Option<Request> {
        backing.identify("native-resource", id, 0);
        let mut pages = alloc::vec::Vec::new();
        pages.try_reserve_exact(backing.count()).ok()?;
        pages.extend((0..backing.count()).map(|i| backing.page_addr(i)));
        ce::with_resources(|r, a, io| r.attach(a, io, id, backing.clone(), &pages, backing.bytes() as u64)).ok()?;
        Some(Request::storage(tag, Some(backing)))
    }
    pub fn resource_unref(tag: Tag, id: u32, backing: Option<Arc<Pages>>) -> Option<Request> {
        ce::with_resources(|r, a, io| {
            // Creation can have failed before a native entry was allocated.
            if r.address(id).is_some() { r.unref(id)?; }
            r.reclaim(a, io)
        }).ok()?;
        Some(Request::storage(tag, backing))
    }
}
#[cfg(target_os = "none")]
pub use native::{resource_create, attach_backing, resource_unref, ctx_create, ctx_destroy, ctx_attach, context_id, resource_id};

#[cfg(target_os = "none")]
pub(crate) use native::write_ownership_census;

/// Provision a caller-charged destination snapshot through the native owner.
#[cfg(target_os = "none")]
pub(crate) fn blend_staging(format: u32, width: u32, height: u32,
    charge: Arc<dyn Send + Sync>,
) -> Result<(super::encode::Target, Hold), &'static str> {
    super::ce::with_resources(|r, a, io| {
        let id = r.charged_staging(a, io, format, width, height, charge)?;
        let layout = r.layout(id).ok_or("native scratch layout absent")?;
        let target = super::encode::Target { id,
            address: r.address(id).ok_or("native scratch address absent")?,
            width, height, format, tile_mode: layout.tile_mode };
        Ok((target, r.hold(id)?))
    })
}

/// Stop retaining a submission's snapshots. Device chunks still hold them if
/// DMA has not ended; a failed collection keeps each entry and its reservation.
#[cfg(target_os = "none")]
pub(crate) fn retire_blend_staging(ids: impl IntoIterator<Item = Option<u32>>, holds: &mut Vec<Hold>) {
    let _ = super::ce::with_resources(|r, a, io| {
        for id in ids.into_iter().flatten() { r.unref(id)?; }
        holds.clear();
        r.reclaim(a, io)
    });
}

/// Allocate and finish the crossing upload before exposing a sampleable target.
#[cfg(target_os = "none")]
pub(crate) fn span_staging(data: &super::encode::Spans, charge: Arc<dyn Send + Sync>)
    -> Result<(super::encode::Target, Hold), &'static str> {
    let preparing = super::timing::phase(101);
    let cost_prepare = super::cost::phase(super::cost::Slot::SpanPrepare);
    let bytes = data.width as usize * data.height as usize * 4;
    if data.bytes.len() > bytes { return Err("oversized native packed spans"); }
    let layout = Layout::new(data.width, data.height, 4)?;
    let backing_bytes = layout.pitch as usize * data.height as usize;
    let backing = Arc::try_new(crate::gpu::dma::Pages::new(backing_bytes.div_ceil(4096))
        .ok_or("native crossing upload backing allocation")?)
        .map_err(|_| "native crossing upload reference allocation")?;
    backing.identify("native-spans-upload", 0, 0);
    let row_bytes = data.width as usize * 4;
    for (y, row) in data.bytes.chunks(row_bytes).enumerate() {
        backing.write(y * layout.pitch as usize, row);
    }
    backing.maintain(0, backing_bytes, false);
    let mut pages = Vec::new();
    pages.try_reserve_exact(backing.count()).map_err(|_| "native crossing page vector allocation")?;
    pages.extend((0..backing.count()).map(|i| backing.page_addr(i)));
    drop(preparing);
    drop(cost_prepare);
    let cost_mapping = super::cost::phase(super::cost::Slot::SpanMap);
    let mapping = super::timing::phase(102);
    let (target, hold, plan) = super::ce::with_resources(|r, a, io| {
        let id = r.upload_spans(a, io, data.width, data.height, &data.bytes, charge)?;
        let layout = r.layout(id).ok_or("native crossing layout absent")?;
        let target = super::encode::Target { id,
            address: r.address(id).ok_or("native crossing address absent")?,
            width: data.width, height: data.height, format: 1, tile_mode: layout.tile_mode };
        match r.span_upload_plan(a, io, id, backing.clone(), &pages, backing.bytes() as u64) {
            Ok(plan) => Ok((target, r.hold(id)?, plan)),
            Err(error) => {
                r.unref(id)?;
                let _ = r.reclaim(a, io);
                Err(error)
            }
        }
    })?;
    drop(mapping);
    drop(cost_mapping);
    let result = (|| {
        let _timing = super::timing::phase(103);
        let _cost = super::cost::phase(super::cost::Slot::SpanUpload);
        crate::gpu::native_spans_upload(target.id, plan, backing.clone())?;
        #[cfg(feature = "gt710_core_probe")]
        {
        let expected = &data.bytes;
        let images = crate::gpu::native_spans_readback(target.id, data.width, data.height, backing)?;
        let mismatch = super::spans_diagnostic::compare(&expected, &images[0], &images[1])?;
        use core::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        struct Nullable<T>(Option<T>);
        impl<T: core::fmt::Display> core::fmt::Display for Nullable<T> {
            fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                match &self.0 {
                    Some(value) => core::fmt::Display::fmt(value, f),
                    None => f.write_str("null"),
                }
            }
        }
        let (offset, expected_byte, actual) = mismatch.map_or((None, None, None),
            |(at, expected, actual)| (Some(at), Some(expected), Some(actual)));
        let text = crate::gpu::text::render(format_args!("GT710_SPANS_V1 {{\"id\":{},\"resource\":{},\"width\":{},\"height\":{},\"bytes\":{},\"first_mismatch\":{},\"expected\":{},\"actual\":{},\"expected_sha256\":\"{}\",\"first_sha256\":\"{}\",\"second_sha256\":\"{}\"}}",
            id,target.id,data.width,data.height,images[0].len(),Nullable(offset),Nullable(expected_byte),Nullable(actual),
            super::hash(&expected),super::hash(&images[0]),super::hash(&images[1])))?;
        let digest = super::hash(text.as_bytes());
        let bytes = text.len();
        super::bulk::line(text)?;
        crate::serial_println!("GT710_SPANS_BULK id={} bytes={} sha256={}",id,bytes,digest);
        }
        Ok(())
    })();
    if let Err(error) = result {
        let mut holds = Vec::new();
        if holds.try_reserve_exact(1).is_err() {
            // Preserve uncertain DMA ownership when cleanup metadata is unavailable.
            core::mem::forget(hold);
            return Err(error);
        }
        holds.push(hold);
        retire_blend_staging([Some(target.id)], &mut holds);
        return Err(error);
    }
    Ok((target, hold))
}
