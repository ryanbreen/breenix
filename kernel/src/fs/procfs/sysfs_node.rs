//! The memory nodes in sysfs, `/sys/devices/system/node`. All memory is as near to one processor as
//! to another, so there is node 0 alone, with all of both.
//!
//! Sources (interface facts): the kernel's stable ABI document (sysfs-devices-node), its hugetlbpage
//! administration guide for a node's pools, cpuset(7) for the formats of `cpulist` and `cpumap`, and
//! ACPI's System Locality Information Table, in which a node is at distance 10 from itself.
use super::{present, render, CpuList, Facts, EISDIR, ENOENT, ENOMEM, ENOTDIR, HUGE_DIR};
use alloc::string::String;
use core::fmt::{self, Write};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Numa {
    /// `/sys/devices/system/node`, and a list of nodes in it
    Nodes,
    List(u8),
    /// `node0`, and the link there to a processor
    Node,
    Cpu(u32),
    File(NodeFile),
    Pools,
    Pool,
    PoolFile(u8),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NodeFile {
    CpuList,
    CpuMap,
    Distance,
    MemInfo,
}

const LISTS: [&str; 5] = ["possible", "online", "has_cpu", "has_memory", "has_normal_memory"];
const FILES: [(&str, NodeFile); 4] = [
    ("cpulist", NodeFile::CpuList),
    ("cpumap", NodeFile::CpuMap),
    ("distance", NodeFile::Distance),
    ("meminfo", NodeFile::MemInfo),
];
const POOL_FILES: [&str; 3] = ["nr_hugepages", "free_hugepages", "surplus_hugepages"];

fn place(names: &[&str], name: &str) -> Option<u8> {
    names.iter().position(|each| *each == name).map(|at| at as u8)
}

impl Numa {
    pub fn directory(self) -> bool {
        matches!(self, Self::Nodes | Self::Node | Self::Pools | Self::Pool)
    }

    pub fn link(self) -> bool {
        matches!(self, Self::Cpu(_))
    }

    /// The size of a pool, which is 0 for good.
    pub fn writable(self) -> bool {
        self == Self::PoolFile(0)
    }

    pub fn inode(self) -> u64 {
        match self {
            Self::Nodes => 0x800,
            Self::Node => 0x801,
            Self::Pools => 0x802,
            Self::Pool => 0x803,
            Self::List(list) => 0x810 + u64::from(list),
            Self::File(file) => 0x820 + file as u64,
            Self::PoolFile(file) => 0x830 + u64::from(file),
            Self::Cpu(cpu) => 0x2_0000 + u64::from(cpu),
        }
    }

    pub fn child(self, name: &str, facts: &dyn Facts) -> Option<Self> {
        match self {
            Self::Nodes if name == "node0" => Some(Self::Node),
            Self::Nodes => place(&LISTS, name).map(Self::List),
            Self::Node if name == "hugepages" => Some(Self::Pools),
            Self::Node => match FILES.iter().find(|(each, _)| *each == name) {
                Some(&(_, file)) => Some(Self::File(file)),
                None => {
                    let cpu = super::number(name.strip_prefix("cpu")?)?;
                    (cpu < present(facts).into()).then_some(Self::Cpu(cpu as u32))
                }
            },
            Self::Pools => (name == HUGE_DIR).then_some(Self::Pool),
            Self::Pool => place(&POOL_FILES, name).map(Self::PoolFile),
            _ => None,
        }
    }

    pub fn list(
        self, facts: &dyn Facts, push: &mut dyn FnMut(fmt::Arguments<'_>) -> Result<(), i32>,
    ) -> Result<(), i32> {
        match self {
            Self::Nodes => {
                push(format_args!("node0"))?;
                LISTS.iter().try_for_each(|name| push(format_args!("{name}")))
            }
            Self::Node => {
                FILES.iter().try_for_each(|(name, _)| push(format_args!("{name}")))?;
                push(format_args!("hugepages"))?;
                (0..present(facts)).try_for_each(|cpu| push(format_args!("cpu{cpu}")))
            }
            Self::Pools => push(format_args!("{HUGE_DIR}")),
            Self::Pool => POOL_FILES.iter().try_for_each(|name| push(format_args!("{name}"))),
            _ => Err(ENOTDIR),
        }
    }

    /// Where a link leads, from the directory it is in.
    pub fn target(self) -> Result<String, i32> {
        let Self::Cpu(cpu) = self else { return Err(ENOENT) };
        render(format_args!("../../cpu/cpu{cpu}"))
    }

    pub fn read(self, facts: &dyn Facts, out: &mut dyn Write) -> Result<(), i32> {
        let written = match self {
            Self::List(_) | Self::PoolFile(_) => writeln!(out, "0"),
            Self::File(NodeFile::Distance) => writeln!(out, "10"),
            Self::File(NodeFile::CpuList) => return super::Node::CpuList(CpuList::Online).read(facts, out),
            Self::File(NodeFile::CpuMap) => cpu_map(facts, out),
            Self::File(NodeFile::MemInfo) => meminfo(&facts.meminfo()?, out),
            _ => return Err(EISDIR),
        };
        written.map_err(|_| ENOMEM)
    }
}

/// The processors that are online, a bit for each, in words of 32 from the highest on.
fn cpu_map(facts: &dyn Facts, out: &mut dyn Write) -> fmt::Result {
    let words = facts.cpu_max().div_ceil(32).max(1);
    for word in (0..words).rev() {
        let bits = (0..32).filter(|bit| facts.cpu_online(word * 32 + bit)).fold(0u32, |bits, bit| bits | 1 << bit);
        write!(out, "{bits:08x}{}", if word == 0 { '\n' } else { ',' })?;
    }
    Ok(())
}

/// The lines of `/proc/meminfo` that are about memory of the node, and MemUsed.
fn meminfo(all: &str, out: &mut dyn Write) -> fmt::Result {
    let value = |line: &str| line.split_whitespace().nth(1).and_then(|kb| kb.parse().ok()).unwrap_or(0u64);
    let mut total = 0;
    for line in all.lines() {
        if ["Swap", "Commit", "Vmalloc"].iter().any(|other| line.starts_with(other)) {
            continue;
        }
        writeln!(out, "Node 0 {line}")?;
        if line.starts_with("MemTotal:") {
            total = value(line);
        } else if line.starts_with("MemFree:") {
            writeln!(out, "Node 0 {:<16}{:>8} kB", "MemUsed:", total.saturating_sub(value(line)))?;
        }
    }
    Ok(())
}
