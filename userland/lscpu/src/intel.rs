//! Intel SDM vol. 2A, CPUID 0BH (topology) and 04H (deterministic cache).
use super::Cpu;
use bu_machine::{
    cpuid,
    process::{sched_getaffinity, sched_setaffinity},
};
use std::io;
pub(super) fn probe(cpus: &mut [Cpu]) -> io::Result<()> {
    let mut original = [0; 8];
    sched_getaffinity(0, &mut original)?;
    let result = cpus.iter_mut().try_for_each(|cpu| {
        let bit = 1u64
            .checked_shl(cpu.id)
            .ok_or_else(|| io::Error::other("CPU outside affinity mask"))?;
        sched_setaffinity(0, &bit.to_ne_bytes())?;
        decode(cpu);
        Ok(())
    });
    let restore = sched_setaffinity(0, &original);
    result.and(restore)
}
fn decode(cpu: &mut Cpu) {
    let max = cpuid(0, 0).eax;
    if max < 0x0b {
        return;
    }
    let mut smt = 0;
    let mut package = 0;
    let mut apic = 0;
    for index in 0..32 {
        let r = cpuid(0x0b, index);
        if r.ebx & 0xffff == 0 {
            break;
        }
        apic = r.edx;
        match (r.ecx >> 8) & 0xff {
            1 => smt = r.eax & 31,
            2 => package = r.eax & 31,
            _ => (),
        }
    }
    if package == 0 || package < smt {
        return;
    }
    cpu.socket = apic >> package;
    cpu.core = (apic & ((1 << package) - 1)) >> smt;
    for index in 0..32 {
        let r = cpuid(4, index);
        let suffix = match r.eax & 31 {
            1 => "d",
            2 => "i",
            3 => "",
            _ => break,
        };
        let level = (r.eax >> 5) & 7;
        let sharing = ((r.eax >> 14) & 0xfff) + 1;
        let id = apic / sharing.next_power_of_two();
        let line = u64::from((r.ebx & 0xfff) + 1);
        let partitions = u64::from(((r.ebx >> 12) & 0x3ff) + 1);
        let ways = u64::from((r.ebx >> 22) + 1);
        let sets = u64::from(r.ecx) + 1;
        if let Some(size) = (line * partitions * ways).checked_mul(sets) {
            cpu.caches.insert(format!("L{level}{suffix}"), (id, size));
        }
    }
}
