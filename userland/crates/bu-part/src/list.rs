//! Read-only partition listing for partx and resizepart: the classic MBR with
//! its extended partition's chain of extended boot records, and GPT (UEFI
//! 2.10 chapter 5, through [`crate::Table::load`]). Logical partitions are
//! numbered from 5 in chain order, each starting at its record's sector plus
//! the record's relative start, as partx(8) lists them.
use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scheme {
    Dos,
    Gpt,
}

impl Scheme {
    pub fn name(self) -> &'static str {
        match self {
            Self::Dos => "dos",
            Self::Gpt => "gpt",
        }
    }
}

/// One partition in the units of the table's sectors.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub number: u32,
    pub start: u64,
    pub sectors: u64,
    /// "0x83" for MBR, the type GUID in lowercase for GPT.
    pub kind: String,
    /// The disk signature and number ("12345678-01") or the GPT unique GUID.
    pub uuid: String,
    pub name: String,
    /// The MBR boot indicator byte, or the GPT attribute bits.
    pub flags: u64,
}

pub struct Listing {
    pub scheme: Scheme,
    pub entries: Vec<Entry>,
}

fn sector(f: &mut File, size: u64, number: u64) -> io::Result<Vec<u8>> {
    let mut b = vec![0; size as usize];
    f.seek(SeekFrom::Start(number.checked_mul(size).ok_or_else(invalid)?))?;
    f.read_exact(&mut b)?;
    Ok(b)
}

fn invalid() -> io::Error {
    io::Error::other("failed to read partition table")
}

fn long(b: &[u8], at: usize) -> u64 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap()).into()
}

/// The table on `f`, `sectors` long in sectors of `size` bytes, or None when
/// it carries no MBR signature. `only` restricts the scheme, as partx -t does.
pub fn read(f: &mut File, size: u64, sectors: u64, only: Option<Scheme>) -> io::Result<Option<Listing>> {
    if sectors < 2 {
        return Ok(None);
    }
    let mbr = sector(f, size, 0)?;
    if mbr[510..512] != [0x55, 0xaa] {
        return Ok(None);
    }
    let protective = mbr[446..510].chunks_exact(16).any(|e| e[4] == 0xee);
    if protective {
        if only == Some(Scheme::Dos) || size != 512 {
            return Ok(None);
        }
        f.seek(SeekFrom::Start(0))?;
        let table = crate::Table::load(f)?.ok_or_else(invalid)?;
        let entries = table
            .parts()
            .map(|(number, p)| Entry {
                number: number as u32,
                start: p.start as u64,
                sectors: p.size as u64,
                kind: p.kind.to_ascii_lowercase(),
                uuid: p.uuid.to_string().to_ascii_lowercase(),
                name: p.name.clone(),
                flags: p.attributes as u64,
            })
            .collect();
        return Ok(Some(Listing {
            scheme: Scheme::Gpt,
            entries,
        }));
    }
    if only == Some(Scheme::Gpt) {
        return Ok(None);
    }
    let signature = long(&mbr, 440);
    let entry = |number: u32, start: u64, sectors: u64, kind: u8, boot: u8| Entry {
        number,
        start,
        sectors,
        kind: format!("{kind:#x}"),
        // A zero disk signature gives no UUID, as the reference prints it.
        uuid: if signature == 0 { String::new() } else { format!("{signature:08x}-{number:02x}") },
        name: String::new(),
        flags: boot.into(),
    };
    let mut entries = Vec::new();
    let mut extended = None;
    for (i, e) in mbr[446..510].chunks_exact(16).enumerate() {
        let (kind, start, count) = (e[4], long(e, 8), long(e, 12));
        if kind == 0 || count == 0 {
            continue;
        }
        // The reference lists primary partitions wherever they lie, even past
        // the end of the disk (observed with partx -s on a 4096-sector image).
        if !matches!(e[0], 0 | 0x80) {
            return Err(invalid());
        }
        entries.push(entry(i as u32 + 1, start, count, kind, e[0]));
        if matches!(kind, 0x05 | 0x0f | 0x85) && extended.is_none() {
            extended = Some((start, count));
        }
    }
    if let Some((base, count)) = extended {
        // Each record holds a logical partition relative to itself and a link
        // to the next record relative to the extended partition's start.
        let mut at = base;
        let mut seen = 0;
        while seen < 256 {
            let ebr = sector(f, size, at)?;
            if ebr[510..512] != [0x55, 0xaa] {
                break;
            }
            let (data, link) = (&ebr[446..462], &ebr[462..478]);
            if data[4] != 0 && long(data, 12) != 0 {
                let start = at + long(data, 8);
                let length = long(data, 12);
                if start + length > base + count {
                    return Err(invalid());
                }
                entries.push(entry(5 + seen, start, length, data[4], data[0]));
            }
            seen += 1;
            if link[4] == 0 || long(link, 12) == 0 {
                break;
            }
            let next = base + long(link, 8);
            if next <= at || next >= base + count {
                return Err(invalid());
            }
            at = next;
        }
    }
    Ok(Some(Listing {
        scheme: Scheme::Dos,
        entries,
    }))
}

/// The whole disk that may hold partition node `path`, and the partition's
/// number, from the name alone: `sda3` is `sda` and 3, and a name whose disk
/// part ends in a digit takes a `p` before the number (`disk0p2`, `nvme0n1p1`,
/// `loop0p1`), as Breenix's devfs and Linux name them. A name alone cannot
/// tell `disk1` (a Breenix disk) from `sda1`, so the caller checks that the
/// disk it names exists.
pub fn split_partition(path: &[u8]) -> Option<(Vec<u8>, u32)> {
    let digits = path.iter().rev().take_while(|b| b.is_ascii_digit()).count();
    if digits == 0 || digits == path.len() {
        return None;
    }
    let (head, number) = path.split_at(path.len() - digits);
    let number: u32 = std::str::from_utf8(number).ok()?.parse().ok()?;
    if number == 0 {
        return None;
    }
    let disk = match head.split_last() {
        Some((b'p', rest)) if rest.last().is_some_and(u8::is_ascii_digit) => rest,
        Some((last, _)) if last.is_ascii_digit() => return None,
        _ => head,
    };
    (!disk.is_empty() && disk.last() != Some(&b'/')).then(|| (disk.to_vec(), number))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn image(name: &str, sectors: u64, write: impl FnOnce(&mut File)) -> File {
        let path = std::env::temp_dir().join(format!("bu-part-{name}-{}", std::process::id()));
        let mut f = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)
            .unwrap();
        f.set_len(sectors * 512).unwrap();
        write(&mut f);
        std::fs::remove_file(&path).unwrap();
        f
    }

    fn put(f: &mut File, sector: u64, at: usize, bytes: &[u8]) {
        f.seek(SeekFrom::Start(sector * 512 + at as u64)).unwrap();
        f.write_all(bytes).unwrap();
    }

    fn slot(boot: u8, kind: u8, start: u32, count: u32) -> Vec<u8> {
        let mut e = vec![0; 16];
        e[0] = boot;
        e[4] = kind;
        e[8..12].copy_from_slice(&start.to_le_bytes());
        e[12..16].copy_from_slice(&count.to_le_bytes());
        e
    }

    // The layout partx listed as 1, 2, 5, and 6 in the capture image.
    #[test]
    fn logical_partitions_follow_the_chain() {
        let mut f = image("ebr", 32768, |f| {
            put(f, 0, 440, &0xdeadbeefu32.to_le_bytes());
            put(f, 0, 446, &slot(0, 0x83, 2048, 4096));
            put(f, 0, 462, &slot(0, 0x05, 6144, 20000));
            put(f, 0, 510, &[0x55, 0xaa]);
            put(f, 6144, 446, &slot(0, 0x83, 2048, 3000));
            put(f, 6144, 462, &slot(0, 0x05, 5120, 6144));
            put(f, 6144, 510, &[0x55, 0xaa]);
            put(f, 11264, 446, &slot(0, 0x82, 2048, 4000));
            put(f, 11264, 510, &[0x55, 0xaa]);
        });
        let listing = read(&mut f, 512, 32768, None).unwrap().unwrap();
        assert_eq!(listing.scheme, Scheme::Dos);
        let found: Vec<_> = listing
            .entries
            .iter()
            .map(|e| (e.number, e.start, e.sectors, e.kind.as_str(), e.uuid.as_str()))
            .collect();
        assert_eq!(
            found,
            [
                (1, 2048, 4096, "0x83", "deadbeef-01"),
                (2, 6144, 20000, "0x5", "deadbeef-02"),
                (5, 8192, 3000, "0x83", "deadbeef-05"),
                (6, 13312, 4000, "0x82", "deadbeef-06"),
            ]
        );
        assert!(read(&mut f, 512, 32768, Some(Scheme::Gpt)).unwrap().is_none());
    }

    #[test]
    fn partitions_past_the_end_are_listed() {
        // The reference listed both, with an empty UUID for signature 0.
        let mut f = image("past", 4096, |f| {
            put(f, 0, 446, &slot(0x80, 0x83, 2048, 4096));
            put(f, 0, 462, &slot(0, 0x83, 5000, 100));
            put(f, 0, 510, &[0x55, 0xaa]);
        });
        let listing = read(&mut f, 512, 4096, None).unwrap().unwrap();
        let spans: Vec<_> = listing.entries.iter().map(|e| (e.start, e.sectors, e.uuid.as_str())).collect();
        assert_eq!(spans, [(2048, 4096, ""), (5000, 100, "")]);
    }

    #[test]
    fn partition_names_split_from_their_disk() {
        let split = |s: &str| split_partition(s.as_bytes()).map(|(d, n)| (String::from_utf8(d).unwrap(), n));
        assert_eq!(split("/dev/sda3"), Some(("/dev/sda".into(), 3)));
        assert_eq!(split("/dev/disk0p2"), Some(("/dev/disk0".into(), 2)));
        assert_eq!(split("/dev/nvme0n1p12"), Some(("/dev/nvme0n1".into(), 12)));
        assert_eq!(split("/dev/loop0"), None);
        assert_eq!(split("/dev/disk0"), None);
        assert_eq!(split("/dev/disk1"), Some(("/dev/disk".into(), 1)));
        assert_eq!(split("/dev/sda"), None);
        assert_eq!(split("7"), None);
    }
}
