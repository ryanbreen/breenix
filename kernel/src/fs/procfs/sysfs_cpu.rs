//! How the processors belong together, in sysfs: `topology` and `cache` in each
//! `/sys/devices/system/cpu/cpuN`.
//!
//! Sources (interface facts): the kernel's cputopology administration guide and its ABI document
//! sysfs-devices-system-cpu for the names and what they mean; cpuset(7) for the lists and the masks;
//! and black-box reads of an ARM64 Linux without a description of its caches, which has the level and
//! the type of each and nothing of its size, and of an Intel one for the clusters. `sysfs_topology`
//! finds the facts. What they do not tell has no file.
use super::topology::{Cache, Kind, Place};
use super::{cpu_list, present, Facts, EISDIR, ENOENT, ENOMEM, ENOTDIR};
use core::fmt::{self, Write};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Cpu {
    Topology(u32),
    TopologyFile(u32, TopologyFile),
    Caches(u32),
    Cache(u32, u8),
    CacheFile(u32, u8, CacheFile),
}

/// A group of processors, as a mask and as a list, or the number of one.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TopologyFile {
    Package,
    Cluster,
    Core,
    PackageMap,
    PackageList,
    ClusterMap,
    ClusterList,
    CoreMap,
    CoreList,
    /// The older names of the same
    SiblingsMap,
    SiblingsList,
    ThreadsMap,
    ThreadsList,
}

const TOPOLOGY_FILES: [(&str, TopologyFile); 13] = [
    ("physical_package_id", TopologyFile::Package),
    ("cluster_id", TopologyFile::Cluster),
    ("core_id", TopologyFile::Core),
    ("package_cpus", TopologyFile::PackageMap),
    ("package_cpus_list", TopologyFile::PackageList),
    ("cluster_cpus", TopologyFile::ClusterMap),
    ("cluster_cpus_list", TopologyFile::ClusterList),
    ("core_cpus", TopologyFile::CoreMap),
    ("core_cpus_list", TopologyFile::CoreList),
    ("core_siblings", TopologyFile::SiblingsMap),
    ("core_siblings_list", TopologyFile::SiblingsList),
    ("thread_siblings", TopologyFile::ThreadsMap),
    ("thread_siblings_list", TopologyFile::ThreadsList),
];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CacheFile {
    Level,
    Type,
    Map,
    List,
    Id,
    Size,
    Ways,
    Sets,
    Line,
    Partitions,
}

const CACHE_FILES: [(&str, CacheFile); 10] = [
    ("level", CacheFile::Level),
    ("type", CacheFile::Type),
    ("shared_cpu_map", CacheFile::Map),
    ("shared_cpu_list", CacheFile::List),
    ("id", CacheFile::Id),
    ("size", CacheFile::Size),
    ("ways_of_associativity", CacheFile::Ways),
    ("number_of_sets", CacheFile::Sets),
    ("coherency_line_size", CacheFile::Line),
    ("physical_line_partition", CacheFile::Partitions),
];

impl CacheFile {
    fn of(self, cache: &Cache) -> bool {
        match self {
            Self::Level | Self::Type => true,
            Self::Map | Self::List | Self::Id => cache.shared.is_some(),
            _ => cache.shape.is_some(),
        }
    }
}

/// A mask of processors as sysfs has it: as many digits as there are processors for, and a
/// comma at each 32.
fn cpu_mask(out: &mut dyn Write, count: u32, member: impl Fn(u32) -> bool) -> Result<(), i32> {
    for digit in (0..count.div_ceil(4).max(1)).rev() {
        let bits = (0..4).filter(|bit| digit * 4 + bit < count && member(digit * 4 + bit)).fold(0, |bits, bit| bits | 1 << bit);
        let comma = if digit % 8 == 0 && digit > 0 { "," } else { "" };
        write!(out, "{bits:x}{comma}").map_err(|_| ENOMEM)?;
    }
    Ok(())
}

/// The processors that `member` takes, with the end of the line.
fn group(out: &mut dyn Write, facts: &dyn Facts, list: bool, member: impl Fn(u32) -> bool) -> Result<(), i32> {
    let count = present(facts);
    let member = |cpu| facts.cpu_online(cpu) && member(cpu);
    if list { cpu_list(out, count, member)? } else { cpu_mask(out, count, member)? }
    out.write_char('\n').map_err(|_| ENOMEM)
}

impl Cpu {
    /// `topology` or `cache` of processor `cpu`, which is there once the processor runs.
    pub fn of(cpu: u32, name: &str, facts: &dyn Facts) -> Option<Self> {
        match name {
            "topology" => facts.place(cpu).map(|_| Self::Topology(cpu)),
            "cache" => facts.place(cpu).and(facts.cache(0)).map(|_| Self::Caches(cpu)),
            _ => None,
        }
    }

    pub fn directory(self) -> bool {
        matches!(self, Self::Topology(_) | Self::Caches(_) | Self::Cache(..))
    }

    pub fn inode(self) -> u64 {
        let of = |cpu: u32, slot: u64| (1 << 36) + u64::from(cpu) * 1024 + slot;
        match self {
            Self::Topology(cpu) => of(cpu, 0),
            Self::TopologyFile(cpu, file) => of(cpu, 1 + file as u64),
            Self::Caches(cpu) => of(cpu, 15),
            Self::Cache(cpu, index) => of(cpu, 16 + 16 * u64::from(index)),
            Self::CacheFile(cpu, index, file) => of(cpu, 17 + 16 * u64::from(index) + file as u64),
        }
    }

    pub fn child(self, name: &str, facts: &dyn Facts) -> Option<Self> {
        match self {
            Self::Topology(cpu) => {
                TOPOLOGY_FILES.iter().find(|(n, _)| *n == name).map(|&(_, file)| Self::TopologyFile(cpu, file))
            }
            Self::Caches(cpu) => {
                let index = u8::try_from(super::number(name.strip_prefix("index")?)?).ok()?;
                facts.cache(index).map(|_| Self::Cache(cpu, index))
            }
            Self::Cache(cpu, index) => {
                let cache = facts.cache(index)?;
                CACHE_FILES
                    .iter()
                    .find(|(n, file)| *n == name && file.of(&cache))
                    .map(|&(_, file)| Self::CacheFile(cpu, index, file))
            }
            _ => None,
        }
    }

    pub fn list(
        self, facts: &dyn Facts, push: &mut dyn FnMut(fmt::Arguments<'_>) -> Result<(), i32>,
    ) -> Result<(), i32> {
        match self {
            Self::Topology(_) => TOPOLOGY_FILES.iter().try_for_each(|(name, _)| push(format_args!("{name}"))),
            Self::Caches(_) => {
                (0..).take_while(|&index| facts.cache(index).is_some()).try_for_each(|index| push(format_args!("index{index}")))
            }
            Self::Cache(_, index) => {
                let cache = facts.cache(index).ok_or(ENOENT)?;
                let mut files = CACHE_FILES.iter().filter(|(_, file)| file.of(&cache));
                files.try_for_each(|(name, _)| push(format_args!("{name}")))
            }
            _ => Err(ENOTDIR),
        }
    }

    pub fn read(self, facts: &dyn Facts, out: &mut dyn Write) -> Result<(), i32> {
        match self {
            Self::TopologyFile(cpu, file) => {
                let own = facts.place(cpu).ok_or(ENOENT)?;
                let with = |same: fn(&Place, &Place) -> bool| move |other| facts.place(other).is_some_and(|other| same(&own, &other));
                let package = with(|own, other| own.package == other.package);
                let core = with(|own, other| (own.package, own.core) == (other.package, other.core));
                let cluster = with(|own, other| (own.package, own.cluster) == (other.package, other.cluster));
                let written = match file {
                    TopologyFile::Package => writeln!(out, "{}", own.package),
                    TopologyFile::Core => writeln!(out, "{}", own.core),
                    TopologyFile::Cluster => writeln!(out, "{}", own.cluster),
                    TopologyFile::PackageMap | TopologyFile::SiblingsMap => return group(out, facts, false, package),
                    TopologyFile::PackageList | TopologyFile::SiblingsList => return group(out, facts, true, package),
                    TopologyFile::ClusterMap => return group(out, facts, false, cluster),
                    TopologyFile::ClusterList => return group(out, facts, true, cluster),
                    TopologyFile::CoreMap | TopologyFile::ThreadsMap => return group(out, facts, false, core),
                    TopologyFile::CoreList | TopologyFile::ThreadsList => return group(out, facts, true, core),
                };
                written.map_err(|_| ENOMEM)
            }
            Self::CacheFile(cpu, index, file) => {
                let cache = facts.cache(index).ok_or(ENOENT)?;
                let id = |cpu| Some(facts.place(cpu)?.hardware.checked_shr(cache.shared?).unwrap_or(0));
                let own = id(cpu);
                let shape = cache.shape.unwrap_or_default();
                let written = match file {
                    CacheFile::Level => writeln!(out, "{}", cache.level),
                    CacheFile::Type => writeln!(out, "{}", match cache.kind {
                        Kind::Data => "Data",
                        Kind::Instruction => "Instruction",
                        Kind::Unified => "Unified",
                    }),
                    CacheFile::Map => return group(out, facts, false, |other| id(other) == own),
                    CacheFile::List => return group(out, facts, true, |other| id(other) == own),
                    CacheFile::Id => writeln!(out, "{}", own.ok_or(ENOENT)?),
                    CacheFile::Size => writeln!(out, "{}K", shape.bytes() / 1024),
                    CacheFile::Ways => writeln!(out, "{}", shape.ways),
                    CacheFile::Sets => writeln!(out, "{}", shape.sets),
                    CacheFile::Line => writeln!(out, "{}", shape.line),
                    CacheFile::Partitions => writeln!(out, "{}", shape.partitions),
                };
                written.map_err(|_| ENOMEM)
            }
            _ => Err(EISDIR),
        }
    }
}
