/*
 * Copyright 2012 Red Hat Inc.
 * Copyright 2013 Red Hat Inc.
 * Copyright 2014 Martin Peres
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
 * claim-lint:ok: MIT license condition; source paths in docs/gui/gt710-clock-record.md.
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
//! Read-only GK104 clock and thermal observations (G1, M8 PR 8.7).
//! Adapted from MIT nouveau at Linux v6.8 e8f897f4afef0031fe618a8e94127a0934896aba:
//! clk/gk104.c:46-220, engine/device/base.c:3344-3359,
//! therm/g84.c:29-38 and fuse/gf100.c:27-45. Full paths in THIRD_PARTY_NOTICES.
//! Host means nv_clk_src_href (host reference), not an inferred hub clock.
use core::{fmt, ops::Deref};
#[cfg(target_os = "none")]
#[path = "perf.rs"]
pub(super) mod perf;

pub struct Sample {
    pub raw: Readings,
    pub gpc_khz: Result<u32, &'static str>,
    pub memory_khz: Result<u32, &'static str>,
    pub host_khz: Result<u32, &'static str>,
    pub temperature_c: Result<u32, &'static str>,
}

// The fixed reader visits one strap, at most eight register paths of up to
// twelve words, and the shared memory and sensor registers. The decoder has no
// loops over device-supplied addresses.
pub struct Readings {
    words: [(u32, u32); 128],
    len: usize,
}

impl Readings {
    const fn new() -> Self { Self { words: [(0, 0); 128], len: 0 } }
}

impl Deref for Readings {
    type Target = [(u32, u32)];

    fn deref(&self) -> &Self::Target { &self.words[..self.len] }
}

impl fmt::Debug for Readings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&**self, f)
    }
}

// Memoize each word: the raw evidence and the decoder see the same observation.
struct Reader<F> { read: F, raw: Readings, crystal: u32 }
impl<F: FnMut(u32) -> u32> Reader<F> {
    fn reg(&mut self, address: u32) -> u32 {
        if let Some((_, value)) = self.raw.iter().find(|(a, _)| *a == address) { return *value; }
        let value = (self.read)(address);
        self.raw.words[self.raw.len] = (address, value);
        self.raw.len += 1;
        value
    }
    fn vco(&mut self, source: u32) -> Result<u32, &'static str> {
        let pll = if self.reg(source) & 0x100 == 0 { 0xe800 } else { 0xe820 };
        self.pll(pll)
    }
    fn pll(&mut self, address: u32) -> Result<u32, &'static str> {
        if !matches!(address, 0xe800 | 0xe820 | 0x132000 | 0x132020 | 0x137000 | 0x137020 | 0x137040 | 0x1370e0) {
            return Err("unknown-pll");
        }
        let ctrl = self.reg(address);
        let coef = self.reg(address + 4);
        if ctrl & 1 == 0 { return Err("pll-disabled"); }
        let mut p = (coef >> 16) & 0x3f;
        let n = (coef >> 8) & 0xff;
        let m = coef & 0xff;
        if m == 0 { return Err("zero-pll-divisor"); }
        let mut fractional = 0xf000u16;
        let source = match address {
            0xe800 | 0xe820 => { p = 1; self.crystal }
            0x132000 => { p = if coef & 0x10000000 != 0 { 2 } else { 1 }; self.pll(0x132020)? }
            0x132020 => {
                let source = self.div(0, 0x137320, 0x137330)?;
                fractional = (self.reg(address + 0x10) >> 16) as u16;
                source
            }
            0x137000 | 0x137020 | 0x137040 | 0x1370e0 => self.div((address & 0xff) / 0x20, 0x137120, 0x137140)?,
            _ => return Err("unknown-pll"),
        };
        if p == 0 { p = 1; }
        // Match nouveau's u16 wrap before the fractional multiply and its
        // integer truncation at each divider. u64 avoids overflowing the host.
        let numerator = u64::from(source) * u64::from(n)
            + ((u64::from(fractional.wrapping_add(4096)) * u64::from(source)) >> 13);
        u32::try_from(numerator / u64::from(m * p)).map_err(|_| "clock-overflow")
    }
    fn div(&mut self, index: u32, source: u32, control: u32) -> Result<u32, &'static str> {
        let source_address = source + index * 4;
        let src = self.reg(source_address);
        let ctl = self.reg(control + index * 4);
        match src & 3 {
            0 => Ok(if src & 0x30000 == 0x30000 { 108000 } else { self.crystal }),
            2 => Ok(100000),
            3 => {
                let frequency = self.vco(source_address)?;
                Ok(if ctl & 0x80000000 != 0 { frequency * 2 / ((ctl & 0x3f) + 2) } else { frequency })
            }
            _ => Err("unknown-divider-source"),
        }
    }
    fn clk(&mut self, index: u32) -> Result<u32, &'static str> {
        let control = self.reg(0x137250 + index * 4);
        let (frequency, high) = if index < 7 {
            let selected = self.reg(0x137100) & (1 << index) != 0;
            (if selected { self.pll(0x137000 + index * 0x20)? }
                else { self.div(index, 0x137160, 0x1371d0)? }, selected)
        } else {
            let source = self.reg(0x137160 + index * 4);
            let mut frequency = self.div(index, 0x137160, 0x1371d0)?;
            let high = source & 3 == 3 && source & 0x100 != 0;
            if high && source & 0x40000000 != 0 { frequency = self.pll(0x1370e0)?; }
            (frequency, high)
        };
        Ok(if control & 0x80000000 != 0 {
            let divisor = if high { (control >> 8) & 0x3f } else { control & 0x3f };
            frequency * 2 / (divisor + 2)
        } else { frequency })
    }
    fn memory(&mut self) -> Result<u32, &'static str> {
        match self.reg(0x1373f4) & 15 {
            1 => self.pll(0x132020),
            2 => self.pll(0x132000),
            _ => Err("unknown-memory-mode"),
        }
    }
    fn temperature(&mut self) -> Result<u32, &'static str> {
        // gf100_fuse_read enables these bits before reading 0x21100+0x1a8.
        // Observe only: if POST did not leave both set, do not touch the fuse
        // aperture or run g84_sensor_setup. No gate or sensor writes are needed.
        let enable = self.reg(0x22400);
        let access = self.reg(0x21000);
        if enable & 0x800 == 0 || access & 1 == 0 { return Err("fuse-access-disabled"); }
        if self.reg(0x212a8) != 1 { return Err("sensor-unavailable"); }
        let value = self.reg(0x20400);
        if value > i32::MAX as u32 { return Err("sensor-read-error"); }
        Ok(value)
    }
}

pub fn sample(read: impl FnMut(u32) -> u32) -> Sample {
    let mut reader = Reader { read, raw: Readings::new(), crystal: 0 };
    reader.crystal = match reader.reg(0x101000) & 0x400040 {
        0 => 13500, 0x40 => 14318, 0x400000 => 27000, _ => 25000,
    };
    let gpc_khz = reader.clk(0);
    let memory_khz = reader.memory();
    let temperature_c = reader.temperature();
    Sample { raw: reader.raw, gpc_khz, memory_khz, host_khz: Ok(100000), temperature_c }
}

/// C1: sources exposed by gk104_clk_read plus both memory PLLs.
/// MIT clk/gk104.c:46-220; raw words and computed kHz share one snapshot.
#[cfg(any(feature = "gt710_clock_probe", test))]
pub fn sample_domains(read: impl FnMut(u32) -> u32)
    -> (Readings, [(&'static str, Result<u32, &'static str>); 12]) {
    let mut r = Reader { read, raw: Readings::new(), crystal: 0 };
    r.crystal = match r.reg(0x101000) & 0x400040 {
        0 => 13500, 0x40 => 14318, 0x400000 => 27000, _ => 25000,
    };
    let domains = [
        ("crystal", Ok(r.crystal)), ("href", Ok(100000)),
        ("gpc", r.clk(0)), ("rop", r.clk(1)), ("hubk07", r.clk(2)), ("hubk06", r.clk(7)),
        ("hubk01", r.clk(8)), ("pmu", r.clk(12)), ("vdec", r.clk(14)),
        ("memory", r.memory()), ("mpll", r.pll(0x132000)), ("mpll_ref", r.pll(0x132020)),
    ];
    (r.raw, domains)
}

// These helpers decode register observations through C1's reader.
fn probe_reader(read:impl FnMut(u32)->u32)->Reader<impl FnMut(u32)->u32> {
    let mut r=Reader {read,raw:Readings::new(),crystal:0};
    r.crystal=match r.reg(0x101000)&0x400040 {0=>13500,0x40=>14318,0x400000=>27000,_=>25000};r
}
pub fn gpc_reference(read:impl FnMut(u32)->u32)->Result<u32,&'static str> {
    probe_reader(read).div(0,0x137120,0x137140)
}
#[cfg(feature = "gt710_clock_probe")]
pub fn gpc_vco(read:impl FnMut(u32)->u32)->Result<u32,&'static str> {
    probe_reader(read).vco(0x137160)
}
#[cfg(feature = "gt710_clock_probe")]
pub fn gpc_pll_step(read:impl FnMut(u32)->u32)->Result<u32,&'static str> {
    let mut r=probe_reader(read);let c=r.reg(0x137004);
    let denominator=(c&255)*((c>>16)&63).max(1);
    if denominator==0 {return Err("zero PLL step divisor");}
    Ok(r.div(0,0x137120,0x137140)?.div_ceil(denominator).max(1))
}

#[cfg(target_os = "none")]
mod runtime {
    use super::*;
    use alloc::{boxed::Box, string::String};
    use crate::gpu::text::{Text, Hex, render};
    use core::fmt::Write;
    use core::sync::atomic::{AtomicPtr, AtomicUsize, Ordering};
    static BAR: AtomicUsize = AtomicUsize::new(0);
    static SLOT: AtomicUsize = AtomicUsize::new(0);

    // One immutable bounded decode, published once; the ROM image is not retained.
    static PERFORMANCE: AtomicPtr<Result<perf::Table, &'static str>> = AtomicPtr::new(core::ptr::null_mut());
    pub fn initialize_performance(rom: &[u8]) {
        let Ok(table) = Box::try_new(perf::decode(rom)) else { return };
        let table = Box::into_raw(table);
        if PERFORMANCE.compare_exchange(core::ptr::null_mut(), table, Ordering::Release, Ordering::Relaxed).is_err() {
            // SAFETY: compare_exchange refused publication; this run retains sole ownership.
            unsafe { drop(Box::from_raw(table)); }
        }
    }
    pub fn initialize(base: usize) { BAR.store(base, Ordering::Release); }
    pub(crate) struct Reading(pub(crate) Result<u32, &'static str>);
    impl fmt::Display for Reading {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            match self.0 {
                Ok(value) => write!(f, "{{\"value\":{},\"status\":\"ok\"}}", value),
                Err(reason) => write!(f, "{{\"value\":null,\"status\":\"{}\"}}", reason),
            }
        }
    }
    pub fn export() -> Option<(String, String)> {
        let base = BAR.load(Ordering::Acquire);
        if base == 0 { return None; }
        loop {
            let slot = SLOT.load(Ordering::Relaxed);
            let phase = match slot { 0 => "startup", 1 => "final", _ => return None };
            let row = record(base, "GT710_CLOCK_V1", phase).ok()?;
            let digest = crate::block::install::sha256::sha256(row.as_bytes());
            let anchor = render(format_args!("GT710_CLOCK_BULK phase={} bytes={} sha256={}", phase, row.len(), Hex(&digest))).ok()?;
            if SLOT.compare_exchange(slot, slot + 1, Ordering::Relaxed, Ordering::Relaxed).is_ok() {
                return Some((row, anchor));
            }
        }
    }
    /// Read current clocks without consuming either boot upload slot.
    pub fn observe() -> Result<Option<String>, &'static str> {
        let base = BAR.load(Ordering::Acquire);
        (base != 0).then(|| record(base, "GT710_CLOCK_SAMPLE_V1", "live")).transpose()
    }
    fn record(base: usize, prefix: &str, phase: &str) -> Result<String, &'static str> {
        let sample = sample(|address| {
            // SAFETY: inventory retains the checked uncached 16 MiB BAR0
            // mapping; source-defined offsets above lie inside it. Reads only.
            unsafe { core::ptr::read_volatile((base + address as usize) as *const u32) }
        });
        let table = PERFORMANCE.load(Ordering::Acquire);
        let table = if table.is_null() { Err("not-initialized") } else {
            // SAFETY: the successful publication retains its immutable allocation
            // for the device lifetime. No path mutates or releases it.
            unsafe { (&*table).as_ref().map_err(|e| *e) }
        };
        let performance = perf::record(table, sample.gpc_khz, sample.memory_khz)?;
        let mut text = Text::default();
        let mut write = || -> fmt::Result {
            write!(text, "{} {{\"schema\":1,\"phase\":\"{}\",\"host_source\":\"href\",\"raw\":[", prefix, phase)?;
            for (i, (a, value)) in sample.raw.iter().enumerate() {
                if i != 0 { text.write_char(',')?; }
                write!(text, "[{a},{value}]")?;
            }
            write!(text, "],\"gpc_khz\":{},\"memory_khz\":{},\"host_khz\":{},\"temperature_c\":{},\"performance\":{}}}",
                Reading(sample.gpc_khz), Reading(sample.memory_khz), Reading(sample.host_khz), Reading(sample.temperature_c), performance)
        };
        write().map_err(|_| "clock record allocation")?;
        Ok(text.finish())
    }
}
#[cfg(target_os = "none")]
pub use runtime::{initialize, initialize_performance, export, observe};
#[cfg(all(target_os = "none", feature = "gt710_clock_probe"))]
pub(super) use runtime::Reading;
