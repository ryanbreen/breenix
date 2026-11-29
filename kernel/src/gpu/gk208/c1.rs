/*
 * Copyright 2012 Red Hat Inc.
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
 * 	    Martin Peres
 */
//! C1 startup measurements. No clock/PLL/voltage/timing writes.
use alloc::string::String;
use core::fmt;
use crate::gpu::text::{Hex, render};
use super::clock::Reading;
use super::Registers;
use crate::drivers::pci;

pub(super) struct Pairs<'a>(pub(super) &'a [(u32, u32)]);
impl fmt::Display for Pairs<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, (address, value)) in self.0.iter().enumerate() {
            if i != 0 { f.write_str(",")?; }
            write!(f, "[{address},{value}]")?;
        }
        Ok(())
    }
}

struct Domains<'a>(&'a [(&'static str, Result<u32, &'static str>)]);
impl fmt::Display for Domains<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, (name, reading)) in self.0.iter().enumerate() {
            if i != 0 { f.write_str(",")?; }
            write!(f, "\"{name}\":{}", Reading(*reading))?;
        }
        Ok(())
    }
}

struct Slot(Option<u32>, bool);
impl fmt::Display for Slot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (self.0, self.1) {
            (Some(slot), true) => write!(f, "{slot:#x}"),
            (Some(slot), false) => write!(f, "{slot}"),
            (None, true) => f.write_str("none"),
            (None, false) => f.write_str("null"),
        }
    }
}

fn publish(kind:&str,row:String)->Result<(),&'static str> {
    let digest=crate::block::install::sha256::sha256(row.as_bytes());let bytes=row.len();
    super::bulk::line(row)?;
    crate::serial_println!("GT710_{}_BULK bytes={} sha256={}",kind,bytes,Hex(&digest));Ok(())
}
fn pcie(device:&pci::Device)->Result<String,&'static str> {
    let read=|o|pci::pci_read_config_dword(device.bus,device.device,device.function,o);
    // Bounded conventional capability walk; configuration reads only.
    let mut at=(read(0x34)&0xfc) as u8;let mut seen=[false;64];let mut found=None;
    while at!=0 {
        if at<0x40 || seen[at as usize/4] {return Err("PCIe capability chain invalid");}
        seen[at as usize/4]=true;let cap=read(at);
        if cap&255==0x10 {found=Some(at);break;}
        at=((cap>>8)&0xfc) as u8;
    }
    let c=found.ok_or("PCIe capability absent")?;
    if c>0xdc {return Err("PCIe capability outside conventional config");}
    let flags=read(c)>>16;let dev=read(c+4);let link=read(c+12);let cs=read(c+16);
    let slot=if flags&0x100!=0 {Some(read(c+20))}else{None};
    crate::serial_println!("GT710_PCIE bdf={:02x}:{:02x}.{} cap={:#x} flags={:#x} device={:#x} link_cap={:#x} link_control={:#x} link_status={:#x} slot={}",
        device.bus,device.device,device.function,c,flags,dev,link,cs&65535,cs>>16,Slot(slot, true));
    render(format_args!("{{\"bdf\":\"{:02x}:{:02x}.{}\",\"cap_offset\":{},\"flags\":{},\"device_cap\":{},\"link_cap\":{},\"link_control\":{},\"link_status\":{},\"slot_cap\":{}}}",device.bus,device.device,device.function,c,flags,dev,link,cs&65535,cs>>16,Slot(slot, false)))
}
pub(super) fn startup(regs:&mut Registers,device:&pci::Device)->Result<(),&'static str> {
    // The full 256 KiB PROM window is private bulk data (docs/gui/gt710-c1.md).
    let rom=super::rom::read_full(regs)?;
    super::c2::initialize(regs,&rom)?;
    let digest = crate::block::install::sha256::sha256(&rom);
    let row = render(format_args!("GT710_VBIOS_V1 {{\"bytes\":{},\"sha256\":\"{}\",\"hex\":\"{}\"}}",
        rom.len(), Hex(&digest), Hex(&rom)))?;
    publish("VBIOS",row)?;
    let (raw,domains)=super::clock::sample_domains(|a|regs.read(a as usize));
    for (n,f) in &domains {
        match f {Ok(v)=>crate::serial_println!("GT710_CLOCK domain={} khz={} status=ok",n,v),Err(e)=>crate::serial_println!("GT710_CLOCK domain={} khz=null status={}",n,e)}
    }
    let mut sensor_raw = [(0, 0); 6];
    let mut samples = 0;
    let temp = super::sensor::temperature(|a| {
        let v = regs.read(a as usize);
        sensor_raw[samples] = (a, v);
        samples += 1;
        v
    });
    crate::serial_println!("GT710_TEMPERATURE reading={} restored={}", Reading(temp.value), temp.restored);
    let voltage_raw: [(u32, u32); 34] = core::array::from_fn(|n| {
        let a = if n < 32 { 0xd610 + n as u32 * 4 } else { 0x20340 + (n as u32 - 32) * 4 };
        (a, regs.read(a as usize))
    });
    let endpoint = pcie(device)?;
    let mut bridges = pci::get_devices().ok_or("PCI inventory absent")?.into_iter().filter(|d| {
        if d.raw_class != 6 || d.subclass != 4 { return false; }
        let buses = pci::pci_read_config_dword(d.bus, d.device, d.function, 0x18);
        (buses >> 8) & 255 == u32::from(device.bus)
    });
    let bridge = bridges.next().ok_or("GPU upstream port ambiguous or absent")?;
    if bridges.next().is_some() { return Err("GPU upstream port ambiguous or absent"); }
    let upstream = pcie(&bridge)?;
    publish("C1", render(format_args!("GT710_CLOCK_C1 {{\"schema\":1,\"phase\":\"startup\",\"raw\":[{}],\"domains\":{{{}}},\"temperature\":{},\"sensor_restored\":{},\"sensor_raw\":[{}],\"sensor_writes\":[],\"voltage_raw\":[{}],\"pcie\":[{},{}]}}",
        Pairs(&raw), Domains(&domains), Reading(temp.value), temp.restored,
        Pairs(&sensor_raw[..samples]), Pairs(&voltage_raw), endpoint, upstream))?)?;
    super::thermal::initialize(regs,&rom);
    Ok(())
}
