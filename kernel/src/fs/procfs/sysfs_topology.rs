//! What the processors say of how they belong together: packages, cores, and caches.
//!
//! Sources: the Intel Architectures Software Developer's Manual, volume 2A, CPUID leaves 01H, 04H,
//! 0BH, and 1FH; the AMD64 Architecture Programmer's Manual, volume 3, CPUID functions 8000_0008h and
//! 8000_001Dh; and the Arm Architecture Reference Manual, CLIDR_EL1 and MPIDR_EL1. Arm's manual says
//! that the sizes in CCSIDR_EL1 are for cache maintenance by set and way, and not what the cache has, so
//! those caches have a level and a type, and no size.

/// The place of a processor.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Place {
    pub package: u32,
    /// The core in its package
    pub core: u32,
    /// Its cluster: on x86 the processors that share a second-level cache, by the least number
    /// that the hardware can have for one, and on Arm, where nothing tells of clusters, the package.
    /// An Intel server and an ARM64 virtual machine without clusters have the same on Linux.
    pub cluster: u32,
    /// The number by which the hardware knows it, whose upper bits are those of its groups
    pub hardware: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Kind {
    Data,
    Instruction,
    Unified,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Shape {
    pub line: u32,
    pub partitions: u32,
    pub ways: u32,
    pub sets: u32,
}

impl Shape {
    pub fn bytes(&self) -> u64 {
        [self.partitions, self.ways, self.sets].iter().fold(self.line.into(), |bytes: u64, &by| bytes.saturating_mul(by.into()))
    }
}

/// One cache of a processor.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Cache {
    pub level: u8,
    pub kind: Kind,
    /// Processors whose hardware numbers are the same above this many bits have the one
    /// cache. Absent when the processor does not tell who has it.
    pub shared: Option<u32>,
    pub shape: Option<Shape>,
}

/// Cache `index` of an Arm processor whose CLIDR_EL1 is `clidr`: for each level, its data cache, and
/// then its instruction cache. A level at or below the level of unification for the Inner Shareable
/// domain is not one that all of the processors share, and one above it is.
#[cfg(any(test, target_arch = "aarch64"))]
pub fn arm_cache(clidr: u64, index: u8) -> Option<Cache> {
    let unification = (clidr >> 21 & 7) as u8;
    let mut left = index;
    for level in 1..=7u8 {
        let kinds: &[Kind] = match clidr >> (3 * (level - 1)) & 7 {
            1 => &[Kind::Instruction],
            2 => &[Kind::Data],
            3 => &[Kind::Data, Kind::Instruction],
            4 => &[Kind::Unified],
            _ => return None,
        };
        if let Some(&kind) = kinds.get(usize::from(left)) {
            let shared = (unification != 0).then_some(if level <= unification { 0 } else { 8 });
            return Some(Cache { level, kind, shared, shape: None });
        }
        left -= kinds.len() as u8;
    }
    None
}

/// The place of the Arm processor numbered `cpu`, which is its lowest affinity. With `threads`, MPIDR_EL1's
/// MT bit, those of one group are the threads of one core. Nothing tells of more packages than one.
#[cfg(any(test, target_arch = "aarch64"))]
pub fn arm_place(cpu: u32, threads: bool) -> Place {
    Place { package: 0, core: if threads { 0 } else { cpu }, cluster: 0, hardware: cpu }
}

/// CPUID's EAX, EBX, ECX, and EDX for a leaf and a subleaf.
#[cfg(any(test, target_arch = "x86_64"))]
pub type Cpuid<'a> = &'a dyn Fn(u32, u32) -> [u32; 4];

/// The bits of a number that `count` processors need.
#[cfg(any(test, target_arch = "x86_64"))]
fn bits(count: u32) -> u32 {
    count.max(1).next_power_of_two().trailing_zeros()
}

/// How many low bits of an APIC ID tell the threads of a core apart, and how many the processors of a
/// package.
#[cfg(any(test, target_arch = "x86_64"))]
fn x86_shifts(cpuid: Cpuid<'_>) -> (u32, u32) {
    let most = cpuid(0, 0)[0];
    for leaf in [0x1f, 0xb] {
        if most < leaf || cpuid(leaf, 0)[1] == 0 {
            continue;
        }
        let (mut threads, mut package) = (0, 0);
        for level in 0..8 {
            let [shift, processors, kind, _] = cpuid(leaf, level);
            let (shift, kind) = (shift & 0x1f, kind >> 8 & 0xff);
            if kind == 0 || processors & 0xffff == 0 {
                break;
            }
            if kind == 1 {
                threads = shift;
            }
            package = shift;
        }
        return (threads, package);
    }
    let [_, one, _, features] = cpuid(1, 0);
    // Without the HTT bit there is one processor in the package.
    let processors = if features & 1 << 28 != 0 { one >> 16 & 0xff } else { 1 };
    let package = bits(processors);
    let extended = cpuid(0x8000_0000, 0)[0];
    let cores = if most >= 4 && cpuid(4, 0)[0] & 0x1f != 0 {
        (cpuid(4, 0)[0] >> 26) + 1
    } else if extended >= 0x8000_0008 && extended < 0x9000_0000 {
        (cpuid(0x8000_0008, 0)[2] & 0xff) + 1
    } else {
        1
    };
    (package.saturating_sub(bits(cores)), package)
}

#[cfg(any(test, target_arch = "x86_64"))]
pub fn x86_place(apic: u32, cpuid: Cpuid<'_>) -> Place {
    let (threads, package) = x86_shifts(cpuid);
    let mut caches = (0..8).map_while(|index| x86_cache(index, cpuid));
    // Without such a cache a core is one.
    let cluster = caches.find(|cache| cache.level == 2).and_then(|cache| cache.shared).unwrap_or(threads);
    Place {
        package: apic >> package,
        core: (apic & ((1 << package) - 1)) >> threads,
        cluster: apic & !((1 << cluster) - 1),
        hardware: apic,
    }
}

/// Cache `index` of an x86 processor: leaf 4, or the same table of an AMD processor.
#[cfg(any(test, target_arch = "x86_64"))]
pub fn x86_cache(index: u8, cpuid: Cpuid<'_>) -> Option<Cache> {
    let table = |leaf| {
        let [about, shape, sets, _] = cpuid(leaf, index.into());
        let kind = match about & 0x1f {
            1 => Kind::Data,
            2 => Kind::Instruction,
            3 => Kind::Unified,
            _ => return None,
        };
        Some(Cache {
            level: (about >> 5 & 7) as u8,
            kind,
            shared: Some(bits((about >> 14 & 0xfff) + 1)),
            shape: Some(Shape {
                line: (shape & 0xfff) + 1,
                partitions: (shape >> 12 & 0x3ff) + 1,
                ways: (shape >> 22) + 1,
                sets: sets.saturating_add(1),
            }),
        })
    };
    // Function 8000_001Dh is there with the topology extensions, bit 22.
    let amd = || {
        let extended = cpuid(0x8000_0000, 0)[0];
        (extended >= 0x8000_001d && extended < 0x9000_0000 && cpuid(0x8000_0001, 0)[2] & 1 << 22 != 0)
            .then(|| table(0x8000_001d))?
    };
    let intel = || (cpuid(0, 0)[0] >= 4).then(|| table(4))?;
    intel().or_else(amd)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_arm_processor_has_the_caches_of_clidr_without_a_size() {
        // Two caches at level 1, one at level 2, and unification at level 1.
        let clidr = 1 << 21 | 4 << 3 | 3;
        let caches: Vec<_> = (0..4).map_while(|index| arm_cache(clidr, index)).collect();
        let of = |level, kind, shared| Cache { level, kind, shared: Some(shared), shape: None };
        assert_eq!(caches, [of(1, Kind::Data, 0), of(1, Kind::Instruction, 0), of(2, Kind::Unified, 8)]);
        // A processor that names no level of unification does not say who shares what.
        assert_eq!(arm_cache(3, 1).unwrap().shared, None);
        assert_eq!(arm_cache(0, 0), None);
        assert_eq!([arm_place(3, false).core, arm_place(3, true).core], [3, 0]);
    }

    #[test]
    fn an_x86_processor_is_placed_by_the_bits_of_its_number() {
        // Leaf 0BH: two threads a core, and 16 numbers a package.
        let newer = |leaf, sub| match (leaf, sub) {
            (0, _) => [0xb, 0, 0, 0],
            (0xb, 0) => [1, 2, 1 << 8, 0],
            (0xb, 1) => [4, 12, 2 << 8 | 1, 0],
            (0xb, 2) => [0, 0, 2, 0],
            (4, 0) => [1 << 14 | 1 << 5 | 1, 7 << 22 | 63, 63, 0],
            (4, 1) => [15 << 14 | 3 << 5 | 3, 11 << 22 | 63, 16383, 0],
            // At level 2 four numbers share a cache.
            (4, 2) => [3 << 14 | 2 << 5 | 3, 7 << 22 | 63, 1023, 0],
            _ => [0; 4],
        };
        assert_eq!(x86_place(0x1b, &newer), Place { package: 1, core: 5, cluster: 0x18, hardware: 0x1b });
        let first = x86_cache(0, &newer).unwrap();
        assert_eq!((first.level, first.kind, first.shared, first.shape.unwrap().bytes()), (1, Kind::Data, Some(1), 32 << 10));
        let last = x86_cache(1, &newer).unwrap();
        assert_eq!((last.level, last.shared, last.shape.unwrap().bytes()), (3, Some(4), 12 << 20));
        assert_eq!(x86_cache(3, &newer), None);
        // Without the leaf: eight processors in a package, of four cores.
        let older = |leaf, _| match leaf {
            0 => [4, 0, 0, 0],
            1 => [0, 8 << 16, 0, 1 << 28],
            4 => [3 << 26 | 1, 0, 0, 0],
            _ => [0; 4],
        };
        assert_eq!(x86_place(7, &older), Place { package: 0, core: 3, cluster: 6, hardware: 7 });
        // A processor that says nothing is one core of one package.
        assert_eq!(x86_place(2, &|_, _| [0; 4]), Place { package: 2, core: 0, cluster: 2, hardware: 2 });
        assert_eq!(x86_cache(0, &|_, _| [0; 4]), None);
    }
}
