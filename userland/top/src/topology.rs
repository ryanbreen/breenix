//! top(1) §4b. Fall back to logical CPUs on incomplete topology records.
use super::number;
use bu_proc::Proc;
use std::{collections::BTreeMap, fs};
type Core = (u32, u32);
pub(super) struct Topology {
    pub groups: BTreeMap<Core, Vec<usize>>,
    pub hybrid: bool,
}

impl Topology {
    pub fn read(p: &Proc, shift: Option<u32>, ids: impl Iterator<Item = usize>) -> Option<Self> {
        let raw = fs::read(p.procfs().join("cpuinfo")).ok()?;
        let mut records = BTreeMap::new();
        let mut values = BTreeMap::<&[u8], u32>::new();
        for line in raw.split(|&b| b == b'\n').chain([b"".as_slice()]) {
            if line.trim_ascii().is_empty() {
                if let Some(&id) = values.get(b"processor".as_slice()) {
                    let core = match (values.get(b"apicid".as_slice()), shift) {
                        (Some(&apic), Some(n)) => apic >> n,
                        _ => *values.get(b"core id".as_slice())?,
                    };
                    let socket = *values.get(b"physical id".as_slice())?;
                    records.insert(id as usize, (socket, core));
                }
                values.clear();
            } else if let Some(i) = line.iter().position(|&b| b == b':') {
                if let Some(n) = number::<u32>(line[i + 1..].trim_ascii()) {
                    values.insert(line[..i].trim_ascii(), n);
                }
            }
        }
        let mut groups = BTreeMap::<Core, Vec<usize>>::new();
        for (i, id) in ids.enumerate() {
            groups.entry(*records.get(&id)?).or_default().push(i + 1);
        }
        let hybrid = groups.values().any(|v| v.len() > 1) && groups.values().any(|v| v.len() == 1);
        Some(Self { groups, hybrid })
    }
}
