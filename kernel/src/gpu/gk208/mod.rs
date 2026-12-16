/*
 * Copyright 2012 Red Hat Inc.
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
 * THE COPYRIGHT HOLDER(S) OR AUTHOR(S) BE LIABLE FOR ANY CLAIM, DAMAGES OR
 * OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE,
 * ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR
 * OTHER DEALINGS IN THE SOFTWARE.
 *
 * Authors: Ben Skeggs
 */
/*
 * Copyright 2015 Red Hat Inc.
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
 * THE COPYRIGHT HOLDER(S) OR AUTHOR(S) BE LIABLE FOR ANY CLAIM, DAMAGES OR
 * OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE,
 * ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR
 * OTHER DEALINGS IN THE SOFTWARE.
 *
 * Authors: Ben Skeggs <bskeggs@redhat.com>
 */
/*
 * Copyright 2014 Red Hat Inc.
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
 * THE COPYRIGHT HOLDER(S) OR AUTHOR(S) BE LIABLE FOR ANY CLAIM, DAMAGES OR
 * OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE,
 * ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR
 * OTHER DEALINGS IN THE SOFTWARE.
 *
 * Authors: Ben Skeggs
 */
/*
 * Copyright 2013 Red Hat Inc.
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
 * THE COPYRIGHT HOLDER(S) OR AUTHOR(S) BE LIABLE FOR ANY CLAIM, DAMAGES OR
 * OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE,
 * ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR
 * OTHER DEALINGS IN THE SOFTWARE.
 *
 * Authors: Ben Skeggs
 */
//! GK208B board inventory, before native display ownership (E19 PR 4.1).
//! Runs once on the boot CPU before secondary CPUs and GPU clients exist.
pub mod gr;
pub use gr::tables as gr_tables;
mod board;
mod ddc;
mod edid;
mod bulk;
mod clock;
mod display_evidence;
mod history;
pub mod display_crc;
pub(crate) mod timing;
pub(crate) use timing::gpu_clock as gpu_time;
pub(crate) mod cost;
mod memory;
mod lock;
mod inventory;
mod vm;
mod lifetime;
mod vm_control;
mod vm_probe;
mod aperture;
use crate::gpu::dma_policy;
pub(crate) mod system_dma;
mod aperture_probe;
mod channel;
pub(crate) mod copy;
mod ce;
pub(crate) use ce::readback::{initialize_image,transfer,region as copy_region,identities as transfer_identities};
pub(crate) use ce::readback::console as console_readback;
pub(crate) use ce::readback::span_upload;
pub(crate) use ce::readback::{set_scanout,flush_resource,flush_rect};
mod queue;
pub(crate) mod emergency;
pub(crate) mod prepared;
mod recovery_policy;
pub use system_dma::set_platform as set_dma_platform;
mod modeset;
mod native;
mod mode_attempt;
pub(crate) use mode_attempt::ModeAttempt;
pub(crate) use resource::present;
mod core_record;
pub use native::{ConsoleSurface,console_binding,takeover_started,caps_scanout};
pub(crate) use ce::{console_state,set_mode,console_receipt,observed_scanout};
pub(crate) fn console_surface() -> Option<ConsoleSurface> {
    ce::console_allocation().map(|(surface, _)| surface)
}
mod rom;
pub(crate) fn console_sample(stage: usize, offset: usize, expected: u32, actual: u32) {
    display_evidence::sample(stage, offset, expected, actual);
}
/// A live, read-only observation, independent of the boot artifact stream.
pub fn proc_clocks() -> Result<Vec<u8>, i32> {
    let Some(mut row) = clock::observe().map_err(|_| -12)? else {
        return Ok(Vec::new());
    };
    row.try_reserve(1).map_err(|_| -12)?;
    row.push('\n');
    Ok(row.into_bytes())
}
pub fn proc_pixels() -> Result<Vec<u8>, i32> {
    let modes = crate::gpu::evidence_modes().map_err(|errno| -errno)?;
    bulk::take(modes.as_deref())
}
pub fn proc_ce(op:u8)->Result<Vec<u8>,i32> {ce::proc_read(op)}
use crate::arch_impl::x86_64::timer;
use crate::drivers::pci;
use alloc::{string::String, vec::Vec};
use crate::gpu::text::{Hex, Text, render};
use core::fmt::Write;

struct Registers(usize);
impl Registers {
    fn read(&self, reg: usize) -> u32 {
        // SAFETY: offsets used here fit the checked, uncached 16 MiB BAR0 mapping.
        unsafe { ((self.0 + reg) as *const u32).read_volatile() }
    }
    fn write(&self, reg: usize, value: u32) {
        // SAFETY: checked BAR0 mapping; board access and native display/MMU bootstrap.
        unsafe {
            ((self.0 + reg) as *mut u32).write_volatile(value);
        }
        let _ = self.read(reg); // drain the posted MMIO write
    }
    fn mask(&self, reg: usize, mask: u32, value: u32) {
        // Only this read/modify/write is indivisible; uploads and polls stay IRQ-on.
        crate::arch_without_interrupts(|| self.write(reg, (self.read(reg) & !mask) | value));
    }
}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct Digest([u8; 32]);

impl Digest {
    fn matches_hex(self, expected: &str) -> bool {
        let digits = b"0123456789abcdef";
        let mut actual = [0; 64];
        for (byte, pair) in self.0.into_iter().zip(actual.chunks_exact_mut(2)) {
            pair[0] = digits[(byte >> 4) as usize];
            pair[1] = digits[(byte & 15) as usize];
        }
        actual == expected.as_bytes()
    }
}

impl core::fmt::Display for Digest {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        core::fmt::Display::fmt(&Hex(&self.0), f)
    }
}

fn hash(data: &[u8]) -> Digest {
    Digest(crate::block::install::sha256::sha256(data))
}

struct Rows<'a, T>(&'a [T]);

impl<T: core::fmt::Display> core::fmt::Display for Rows<'_, T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        for (i, row) in self.0.iter().enumerate() {
            if i != 0 { f.write_str(",")?; }
            core::fmt::Display::fmt(row, f)?;
        }
        Ok(())
    }
}

// Command publication, VM access and display work have different owners but
// share one physical PRAMIN selector. Keep interrupts enabled while serialized.
static PRAMIN_LOCK: lock::Mutex<()> = lock::Mutex::new(());
impl memory::Access for Registers {
    fn with_pramin<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        let _guard = PRAMIN_LOCK.lock();
        let saved = self.read(0x1700);
        let result = f(self);
        self.write(0x1700, saved);
        let _ = self.read(0x1700);
        result
    }
    fn read(&mut self, reg: usize) -> u32 {
        Registers::read(self, reg)
    }
    fn write(&mut self, reg: usize, value: u32) {
        Registers::write(self, reg, value)
    }
    fn write_words(&mut self, reg: usize, words: &[u32]) {
        for (i, &word) in words.iter().enumerate() {
            // SAFETY: Pramin validated this contiguous span inside BAR0's aperture.
            unsafe { ((self.0 + reg + i * 4) as *mut u32).write_volatile(word); }
        }
        // Drain the posted data before with_pramin restores the selector, and
        // before the publisher flushes BAR traffic and rings USERD GP_PUT.
        if !words.is_empty() { let _ = self.read(reg + (words.len() - 1) * 4); }
    }
}
impl rom::Access for Registers {
    fn read(&self, reg: usize) -> u32 {
        Registers::read(self, reg)
    }
    fn write(&mut self, reg: usize, value: u32) {
        Registers::write(self, reg, value);
    }
}
struct Bus<'a> {
    regs: &'a Registers,
    reg: usize,
    saved: u32,
    pad: Option<(usize, u32, u32)>,
    ticks: u64,
}
impl<'a> Bus<'a> {
    fn new(regs: &'a Registers, route: &board::Route) -> Result<Self, &'static str> {
        let frequency = timer::frequency_hz();
        if frequency < 1_000_000 {
            return Err("DDC requires calibrated TSC");
        }
        let aux = route.share as usize;
        let pad = if aux != 31 {
            if aux >= 4 {
                return Err("unsupported shared DDC pad");
            }
            let p = 0xe500 + aux * 0x50;
            let saved = (p, regs.read(p), regs.read(p + 12));
            regs.mask(p, 0xc003, 0xc001);
            regs.mask(p + 12, 1, 0);
            Some(saved)
        } else {
            None
        };
        let reg = 0xd014 + route.drive as usize * 0x20;
        let saved = regs.read(reg) & 7;
        regs.write(reg, 7);
        Ok(Self {
            regs,
            reg,
            saved,
            pad,
            ticks: frequency / 100_000,
        }) // 10 us per half-cycle
    }
}
impl ddc::Pins for Bus<'_> {
    fn drive(&mut self, scl: bool, sda: bool) {
        self.regs
            .mask(self.reg, 3, u32::from(scl) | (u32::from(sda) << 1));
    }
    fn sense(&mut self) -> (bool, bool) {
        let value = self.regs.read(self.reg);
        (value & 16 != 0, value & 32 != 0)
    }
    fn delay(&mut self) {
        let begin = timer::rdtsc();
        while timer::rdtsc().wrapping_sub(begin) < self.ticks {
            core::hint::spin_loop();
        }
    }
}
impl Drop for Bus<'_> {
    fn drop(&mut self) {
        self.regs.write(self.reg, self.saved);
        if let Some((p, mode, power)) = self.pad {
            self.regs.mask(p, 0xc003, mode & 0xc003);
            self.regs.mask(p + 12, 1, power & 1);
        }
    }
}
fn sink(
    regs: &Registers,
    route: &board::Route,
) -> Result<(Vec<u8>, Vec<edid::Timing>), &'static str> {
    let mut bus = Bus::new(regs, route)?;
    let mut block = [0u8; 128];
    ddc::read_block(&mut bus, 0, &mut block)?;
    if block[126] > 3 {
        return Err("EDID extensions exceed supported bound");
    }
    let mut data = Vec::new();
    data.try_reserve_exact((usize::from(block[126]) + 1) * block.len())
        .map_err(|_| "EDID block allocation")?;
    data.extend_from_slice(&block);
    for n in 1..=block[126] {
        let mut next = [0; 128];
        ddc::read_block(&mut bus, n, &mut next)?;
        data.extend_from_slice(&next);
    }
    let modes = edid::parse(&data)?;
    Ok((data, modes))
}
fn inventory(device: pci::Device) -> Result<ConsoleSurface, &'static str> {
    ce::test_ownership()?;
    let bar = device.bars[0];
    if bar.address == 0 || bar.size < 0x1000000 || bar.is_io || bar.prefetchable {
        return Err("BAR0 is not an assigned register aperture");
    }
    let mut regs = Registers(crate::memory::map_mmio(bar.address, 0x1000000)?);
    let boot0 = regs.read(0);
    let chipset = (boot0 >> 20) & 0x1ff;
    let post = regs.read(0x2240c);
    crate::serial_println!(
        "GT710_PROBE boot0={:#x} chipset={:#x} post={:#x}",
        boot0,
        chipset,
        post
    );
    if chipset != 0x106 || post & 2 == 0 {
        return Err("GK208B must be POSTed before inventory");
    }
    clock::initialize(regs.0);
    let rom = rom::read(&mut regs)?;
    let board = board::parse(&rom)?;
    clock::initialize_performance(&rom);
    #[cfg(feature = "gt710_clock_probe")]
    c1::startup(&mut regs,&device)?;
    for route in &board.routes {
        let state = regs.read(0x640200 + route.sor as usize * 0x20);
        if !matches!((state >> 8) & 15, 1 | 2 | 5)
            || state & 15 == 0
            || state & 15 & !(route.heads as u32) != 0
        {
            continue;
        }
        let head = (state & 15).trailing_zeros();
        if (state & 15).count_ones() != 1 {
            return Err("ambiguous active TMDS head");
        }
        let (data, modes) = match sink(&regs, route) {
            Ok(s) => s,
            Err(e) => {
                crate::serial_println!(
                    "GT710_PROBE connector={} drive={} error={}",
                    route.connector,
                    route.drive,
                    e
                );
                continue;
            }
        };
        let mut timings = Text::default();
        for (index, t) in modes.iter().enumerate() {
            if index != 0 {
                timings.write_char(',').map_err(|_| "mode timing evidence allocation")?;
            }
            write!(timings,"{{\"width\":{},\"height\":{},\"clock_khz\":{},\"hsync_start\":{},\"hsync_end\":{},\"htotal\":{},\"vsync_start\":{},\"vsync_end\":{},\"vtotal\":{},\"flags\":{}}}",t.width,t.height,t.clock_khz,t.hsync_start,t.hsync_end,t.htotal,t.vsync_start,t.vsync_end,t.vtotal,t.flags).map_err(|_| "mode timing evidence allocation")?;
        }
        let evidence=render(format_args!(concat!("{{\"schema\":1,\"phase\":\"board\",\"bdf\":\"{:02x}:{:02x}.{}\",",
            "\"boot0\":{},\"chipset\":{},\"revision\":{},\"post\":{},\"rom_bytes\":{},\"rom_sha256\":\"{}\",",
            "\"bit_version\":{},\"dcb_version\":{},\"i2c_version\":{},\"connector_version\":{},\"pll_version\":{},",
            "\"dcb_entry\":{},\"dcb_conf\":{},\"i2c_entry\":{},\"connector\":{},\"connector_type\":{},\"drive\":{},\"sor\":{},",
            "\"sor_state\":{},\"head\":{},\"head_total\":{},\"head_clock\":{},\"ddc\":\"live\",",
            "\"edid\":\"{}\",\"edid_sha256\":\"{}\",\"modes\":[{}]}}"),
            device.bus,device.device,device.function,boot0,chipset,boot0&255,post,rom.len(),hash(&rom),
            board.bit_version,board.dcb_version,board.i2c_version,board.connector_version,board.pll_version,
            route.entry,route.conf,route.i2c_entry,route.connector,route.kind,route.drive,route.sor,state,head,
            regs.read(0x640414+head as usize*0x300),regs.read(0x640450+head as usize*0x300),Hex(&data),hash(&data),timings.finish()))?;
        crate::serial_println!("GT710_NATIVE {}", evidence);
        let rasters = native::runtime_rasters(&rom,&modes,route,head)?;
        let mut modes = Vec::new();
        modes.try_reserve_exact(rasters.len()).map_err(|_| "native raster timing allocation")?;
        modes.extend(rasters.iter().map(|r| r.timing));
        let advertised = modeset::display_modes(&modes)?;
        let mut display_modes = Vec::new();
        display_modes.try_reserve_exact(advertised.len()).map_err(|_| "GPU mode allocation")?;
        display_modes.extend(advertised.into_iter().map(|(width, height, scale)|
            gpu_abi::Mode { width, height, scale, reserved: 0 }));
        if display_modes.len()>10 {return Err("EDID modes exceed MODES wire capacity");}
        let preferred = modes.first().ok_or("no preferred sink timing")?;
        let mut layout=display_memory(
            &mut regs,
            &device,
            preferred.width.into(),
            preferred.height.into(),
        )?;
        let result=native::takeover(&mut regs,&device,&rom,&modes,route,head,&layout,rasters);
        if result.is_err() {
            crate::serial_println!("GT710_MODE_STATE ctrl={:#x} error={:#x} stat={:#x} data={:#x} code={:#x} put={} get={} super={:#x} head-super={:#x}",
                regs.read(0x610490),regs.read(0x61009c),regs.read(0x6101f0),regs.read(0x6101f4),regs.read(0x6101f8),
                regs.read(0x640000),regs.read(0x640004),regs.read(0x6100ac),regs.read(0x6101d4+head as usize*0x800));
        }
        let (console,mut evo)=result?;
        if native::memory_requested() {
            // G34: one full protected envelope brackets the three diagnostics.
            // Their scratch guards, faults and stage-specific checks stay local.
            let baseline=layout.allocator.stats();
            let total=baseline.reserved+baseline.charged+baseline.free;
            let mut protected = Vec::new();
            protected.try_reserve_exact(layout.allocator.reserved().len() + layout.objects.len())
                .map_err(|_| "VRAM protected range allocation")?;
            protected.extend_from_slice(layout.allocator.reserved());
            protected.extend(layout.objects.iter().map(memory::Object::guarded));
            let start=timer::rdtsc();
            crate::serial_println!("GT710_VRAM_STAGE snapshot-reserved-before bytes={}",protected.iter().map(|r|r.size).sum::<u64>());
            let (protected_bytes,protected_before)=inventory::digest(&mut regs,total,&protected)?;
            crate::serial_println!("GT710_PROBE_TIME protected-before us={}",channel::elapsed(start));
            let start=timer::rdtsc();
            let inventory=inventory::probe(&mut regs,&device,&mut layout,&console)?;
            crate::serial_println!("GT710_VRAM_STAGE probe-complete shared-window=pending");
            crate::serial_println!("GT710_PROBE_TIME inventory us={}",channel::elapsed(start));
            let start=timer::rdtsc();
            crate::serial_println!("GT710_VM_STAGE reserved-before shared-window=inventory,vm-lifetime,aperture");
            let (vm,lifetime)=vm_probe::probe(&mut regs,&device,&mut layout,&console)?;
            crate::serial_println!("GT710_VM_STAGE probe-complete shared-window=pending");
            crate::serial_println!("GT710_PROBE_TIME vm-lifetime us={}",channel::elapsed(start));
            let start=timer::rdtsc();
            crate::serial_println!("GT710_APERTURE_STAGE reserved-before shared-window=inventory,vm-lifetime,aperture");
            let aperture=aperture_probe::probe(&mut regs,&device,&mut layout,&console)?;
            crate::serial_println!("GT710_APERTURE_STAGE probe-complete shared-window=pending");
            crate::serial_println!("GT710_PROBE_TIME aperture us={}",channel::elapsed(start));
            let start=timer::rdtsc();
            let (after_bytes,protected_after)=inventory::digest(&mut regs,total,&protected)?;
            crate::serial_println!("GT710_PROBE_TIME protected-after us={}",channel::elapsed(start));
            if after_bytes!=protected_bytes || protected_after!=protected_before {
                crate::serial_println!("GT710_PROTECTED mismatch diagnostics=inventory,vm-lifetime,aperture before={} after={} attribution=per-stage-snapshots-required",protected_before,protected_after);
                return Err("memory diagnostics changed protected VRAM");
            }
            crate::serial_println!("GT710_LIFETIME {}",lifetime);
            // Publish the original per-stage evidence with the measured window's
            // hashes only after its closing comparison succeeds.
            for (name,fields) in [("GT710_VRAM",inventory),("GT710_VM",vm),("GT710_APERTURE",aperture)] {
                crate::serial_println!("{} {},\"protected_bytes\":{},\"protected_before\":\"{}\",\"protected_after\":\"{}\",\"protected_window\":\"inventory,vm-lifetime,aperture\"}}",name,fields,protected_bytes,protected_before,protected_after);
            }
        }
        if native::suite_requested() {
            let start=timer::rdtsc();
            channel::probe(&mut regs,&device,&mut layout,&console)?;
            crate::serial_println!("GT710_PROBE_TIME channel us={}",channel::elapsed(start));
            let start=timer::rdtsc();
            ce::probe(&mut regs,&device,&mut layout,&console)?;
            crate::serial_println!("GT710_PROBE_TIME ce-completion us={}",channel::elapsed(start));
            let start=timer::rdtsc();
            // GR is independent of the native display. Its refused probe must
            // not discard the surface that takeover has already made active.
            gr::interrupt_snapshot(&mut regs,&device,"before");
            let gr_enabled=regs.read(0x200)&0x1000;
            if let Err(error)=gr::probe(&mut regs,&device,&mut layout,&console,&mut evo) {
                // A refused probe may retain a live channel and pinned backing.
                // Do not power-cycle its GR state in the outer display owner.
                if regs.read(0x800000) & 0x80000000 == 0 && regs.read(0x409b00) & 0x80000000 == 0 {
                    regs.mask(0x200,0x1000,gr_enabled);
                }
                crate::serial_println!("GT710_GR_REFUSAL {}",error);
            }
            gr::interrupt_snapshot(&mut regs,&device,"after");
            crate::serial_println!("GT710_PROBE_TIME graphics us={}",channel::elapsed(start));
        }
        let (_,displacement,_)=modeset::bar1_view(layout.objects[0].range.start,layout.objects[0].range.size,device.bars[1].size,17)?;
        let console=ce::retain(layout,regs.0,console.pointer-displacement,console,evo,display_modes)?;
        device.claim("gk208");
        return Ok(console);
    }
    Err("no active board-routed TMDS sink responded to live DDC")
}
pub fn identify() -> Result<Option<ConsoleSurface>, &'static str> {
    let Some(device)=pci::find_device(0x10de,0x128b) else {return Ok(None);};
    match inventory(device) {
        Ok(surface)=>Ok(Some(surface)),
        Err(e)=>{crate::serial_println!("GT710_PROBE failed: {}",e);Err(e)},
    }
}

fn display_memory(
    regs: &mut Registers,
    device: &pci::Device,
    width: u32,
    height: u32,
) -> Result<memory::Layout, &'static str> {
    let bar = device.bars[1];
    if bar.address == 0 || bar.is_io || !bar.prefetchable {
        return Err("missing display BAR1");
    }
    crate::serial_println!(
        "GT710_PROBE memory-instances display={:#x} bar1={:#x} bar2={:#x} fbp={} fbpa={}",
        regs.read(0x610010),
        regs.read(0x1704),
        regs.read(0x1714),
        regs.read(0x22438),
        regs.read(0x2243c)
    );
    // Retain the inherited DMA controls even when reservation discovery refuses
    // them, so an unsupported POST state can be resolved without GPU writes.
    for channel in 0..9 {
        crate::serial_println!(
            "GT710_PROBE memory-channel index={} control={:#x} push={:#x}",
            channel,
            regs.read(0x610490 + channel * 16),
            regs.read(0x610494 + channel * 16)
        );
    }
    let inventory = memory::discover(regs, bar.size)?;
    let layout = memory::Layout::new(inventory.total, &inventory.reserved, width, height)?;
    if !native::measuring() {
        return Ok(layout);
    }
    let before_window = regs.read(0x1700);
    let seed = (timer::rdtsc() as u32) | 1;
    let mut p = memory::Pramin::new(regs, inventory.total);
    // Small actual inherited objects are snapshotted; the allocator additionally
    // excludes their entire upper envelope and the whole low BAR aperture.
    let mut protected = Vec::new();
    protected.try_reserve_exact(inventory.references.len() + 2)
        .map_err(|_| "VRAM protected range allocation")?;
    protected.extend_from_slice(&inventory.references);
    protected.extend([
        memory::Range {
            start: 0,
            size: 256 << 10,
        },
        memory::Range {
            start: inventory.total - (1 << 20),
            size: 1 << 20,
        },
    ]);
    protected.sort_unstable_by_key(|r| (r.start, r.size));
    protected.dedup();
    use crate::block::install::sha256::Sha256;
    let mut snapshots = Vec::new();
    snapshots.try_reserve_exact(protected.len()).map_err(|_| "VRAM snapshots allocation")?;
    let mut before_digest = Sha256::new();
    let mut protected_bytes = 0;
    for range in &protected {
        let bytes = p.bytes(*range)?;
        protected_bytes += bytes.len();
        before_digest.update(&bytes);
        snapshots.push(bytes);
    }
    let protected_before = Digest(before_digest.finalize());
    let mut guards = Vec::new();
    guards.try_reserve_exact(layout.objects.len() * 2).map_err(|_| "VRAM guard allocation")?;
    for o in &layout.objects {
        guards.extend([
            memory::Range { start: o.range.start - 4096, size: 4096 },
            memory::Range { start: o.range.start + o.range.size, size: 4096 },
        ]);
    }
    let guard_digest = |p: &mut memory::Pramin<'_, Registers>| -> Result<Digest, &'static str> {
        let mut digest = Sha256::new();
        for range in &guards { digest.update(&p.bytes(*range)?); }
        Ok(Digest(digest.finalize()))
    };
    let guard_before = guard_digest(&mut p)?;
    let guard_bytes = guards.len() * 4096;
    let mut hashes = Vec::new();
    hashes.try_reserve_exact(layout.objects.len()).map_err(|_| "VRAM object digest allocation")?;
    hashes.extend(layout.objects.iter().map(|_| [Sha256::new(), Sha256::new()]));
    crate::serial_println!(
        "GT710_PROBE memory total={} reserved-low={} owned-objects={}",
        inventory.total,
        bar.size,
        layout.objects.len()
    );
    let verified = memory::exercise(&mut p, &layout, seed, |phase, index, data| {
        hashes[index][phase].update(data);
    })?;
    let mut after_digest = Sha256::new();
    for (range, before) in protected.iter().zip(&snapshots) {
        let after = p.bytes(*range)?;
        if after != *before { return Err("inherited VRAM storage changed"); }
        after_digest.update(&after);
    }
    let protected_after = Digest(after_digest.finalize());
    let guard_after = guard_digest(&mut p)?;
    drop(p);
    let after_window = regs.read(0x1700);
    if before_window != after_window {
        return Err("PRAMIN control was not restored");
    }
    let mut objects = Text::default();
    for (index, (object, [first, second])) in layout.objects.iter().zip(hashes).enumerate() {
        if index != 0 { objects.write_char(',').map_err(|_| "VRAM object evidence allocation")?; }
        write!(objects,
            "{{\"name\":\"{}\",\"start\":{},\"size\":{},\"align\":{},\"sha256\":[\"{}\",\"{}\"]}}",
            object.name, object.range.start, object.range.size, object.align,
            Hex(&first.finalize()), Hex(&second.finalize())).map_err(|_| "VRAM object evidence allocation")?;
    }
    let pairs = |ranges: &[memory::Range]| -> Result<String, &'static str> {
        let mut rows = Text::default();
        for (index, range) in ranges.iter().enumerate() {
            if index != 0 { rows.write_char(',').map_err(|_| "VRAM range evidence allocation")?; }
            write!(rows, "[{},{}]", range.start, range.size).map_err(|_| "VRAM range evidence allocation")?;
        }
        Ok(rows.finish())
    };
    let mut registers = Text::default();
    for (index, (register, value)) in inventory.registers.iter().enumerate() {
        if index != 0 { registers.write_char(',').map_err(|_| "VRAM register evidence allocation")?; }
        write!(registers, "[{register},{value}]").map_err(|_| "VRAM register evidence allocation")?;
    }
    let report=render(format_args!(concat!("{{\"schema\":1,\"phase\":\"memory\",\"bdf\":\"{:02x}:{:02x}.{}\",",
        "\"total\":{},\"aperture\":{},\"pitch\":{},\"width\":{},\"height\":{},\"seed\":{},",
        "\"reserved\":[{}],\"references\":[{}],\"registers\":[{}],",
        "\"pramin_before\":{},\"pramin_after\":{},\"protected_bytes\":{},\"protected_before\":\"{}\",\"protected_after\":\"{}\",",
        "\"guard_bytes\":{},\"guard_before\":\"{}\",\"guard_after\":\"{}\",\"objects\":[{}],\"verified_bytes\":{}}}"),
        device.bus,device.device,device.function,inventory.total,bar.size,layout.pitch,width,height,seed,
        pairs(&inventory.reserved)?,pairs(&inventory.references)?,registers.finish(),before_window,after_window,
        protected_bytes,protected_before,protected_after,guard_bytes,guard_before,guard_after,objects.finish(),verified))?;
    crate::serial_println!("GT710_MEMORY {}", report);
    Ok(layout)
}

#[cfg(feature = "gt710_clock_probe")]
mod sensor;
mod thermal;
#[cfg(feature = "gt710_clock_probe")]
mod c1;
pub(crate) mod c2;
mod pmu;
#[cfg(feature = "gt710_clock_probe")]
mod memx_inputs;
mod memx;
mod memx_display;
mod ram_init;
#[cfg(not(feature = "gt710_clock_probe"))]
mod production;
#[cfg(not(feature = "gt710_clock_probe"))]
mod production_rom;
#[cfg(not(feature = "gt710_clock_probe"))]
mod production_policy;
pub mod resource;
#[cfg(feature = "gt710_core_probe")]
mod spans_diagnostic;
mod vblank_clock;
mod presentation_trace;
pub mod adapter;
pub mod caps;

/// Read-only counter sample from the retained native display head.
pub(crate) fn proc_vblank() -> Result<Vec<u8>, i32> {
    let (at, count)=ce::with_clock_owner(|regs, evo, _| native::vblank_counter(regs, evo.head))
        .map_err(|_| -5)?;
    timing::vblank_sample(at,count);
    crate::gpu::text::render(format_args!("{at} {count}\n"))
        .map(String::into_bytes).map_err(|_| -12)
}

pub fn thermal_halted()->bool {
    #[cfg(not(feature = "gt710_clock_probe"))]
    { production::halted() }
    #[cfg(feature = "gt710_clock_probe")]
    { false }
}

/// Complete clock startup independently of GPU admission, after native handoff.
pub fn initialize_clocks() {
    #[cfg(not(feature = "gt710_clock_probe"))]
    if takeover_started() {
        let _canvas=crate::console::hold_canvas();
        production::initialize();
    }
}

/// Serialize first-use native startup with the existing allocator/CE owner.
pub(crate) fn initialize_core() -> Result<(), crate::gpu::CoreFailure> {
    if thermal_halted() {return Err("GPU thermal critical stop".into());}
    #[cfg(not(feature = "gt710_clock_probe"))]
    production::core_decision()?;
    let result = ce::initialize_core();
    #[cfg(feature = "gt710_clock_probe")]
    if let Err(e)=result {crate::serial_println!("GT710_C1_ERROR {}",e);}
    let longest = crate::tracing::providers::gpu::GPU_IRQ_MASKED_MAX_US.per_cpu[0].value.load(core::sync::atomic::Ordering::Relaxed);
    let row = core_record::startup(longest, result.is_ok())?;
    let anchor = core_record::startup_anchor(row.as_bytes())?;
    // Keep the measured startup row with bulk evidence, only its digest on serial.
    bulk::line_text(row.trim_end_matches('\n'))?;
    crate::serial_println!("{}", anchor);
    result.map_err(Into::into)
}

use gr::shaders;
pub mod encode;

pub(crate) fn ce_terminal_display(id:u32)->Result<emergency::Display, &'static str> {
    let surface=ce::with_resources(|r,_,_|r.scanout(id).ok_or("terminal scanout absent"))?;
    emergency::Display::prepare(surface)
}

#[cfg(target_os="none")]
pub(crate) fn heap_footprint() -> [usize; 8] {
    let mut values = [0; 8];
    values[..7].copy_from_slice(&ce::with_resources(|r,_,_| Ok(r.heap_footprint())).unwrap_or([0;7]));
    values[7] = bulk::capacity();
    values
}

/// Op 6's release of the native registry's and the upload rows' spare room. A registry
/// whose session the core does not own (`with_resources` refuses) is left as it is.
#[cfg(target_os="none")]
pub(crate) fn release_spare() -> bool {
    let registry = ce::with_resources(|r, _, _| Ok(r.release_spare())).unwrap_or(true);
    bulk::release_spare() && registry
}

/// Physical scheduling hints. ARM's virtual counterpart completes its present
/// through the completion-driven branch of gpu::dev::presentation_schedule.
pub(crate) fn presentation_schedule() -> Result<(u64,u64), &'static str> {
    ce::with_clock_owner(|regs,evo,_| evo.presentation_schedule(regs))
}

/// Wake hint only; the raster/notifier still decides completion.
pub(crate) fn presentation_probe(include_acknowledged: bool) -> Option<u64> {
    ce::with_clock_owner(|_, evo, _| Ok(evo.presentation_probe(include_acknowledged))).ok().flatten()
}

/// G33a: the completed native binding, in the scanout clock domain.
pub(crate) fn completed_present_time(resource: u32, not_before: u64) -> Result<Option<u64>, &'static str> {
    ce::with_clock_owner(|regs, evo, _| {
        // A retained surface's capabilities acknowledgement consumes no latch.
        // COMPOSITE must observe an edge after its render release, while ordinary
        // PRESENT keeps its GET-acceptance semantics (G26 amendment 2).
        evo.content_presentation(regs, resource, not_before)
    })
}
