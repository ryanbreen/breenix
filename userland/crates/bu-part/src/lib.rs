//! UEFI 2.10 chapter 5. Classic four-slot MBR and mirrored GPT with
//! 128 entries. Validate both copies before editing. Sectors are 512 bytes.
#![forbid(unsafe_code)]
pub mod list;
pub mod units;
use bu_crc::crc32;
use bu_uuid::Uuid;
use std::{
    fs::File,
    io::{Error, Read, Result, Seek, SeekFrom, Write},
};
fn long(b: &[u8], p: usize) -> usize {
    u32::from_le_bytes(b[p..p + 4].try_into().unwrap()) as usize
}
fn put32(b: &mut [u8], p: usize, v: usize) {
    b[p..p + 4].copy_from_slice(&(v as u32).to_le_bytes())
}
fn write(f: &mut File, pos: usize, b: &[u8]) -> Result<()> {
    f.seek(SeekFrom::Start(pos as u64))?;
    f.write_all(b)
}
fn read(f: &mut File, pos: usize, n: usize) -> Result<Vec<u8>> {
    let mut b = vec![0; n];
    f.seek(SeekFrom::Start(pos as u64))?;
    f.read_exact(&mut b)?;
    Ok(b)
}

fn quad(b: &[u8], p: usize) -> usize {
    u64::from_le_bytes(b[p..p + 8].try_into().unwrap()) as usize
}
fn set(b: &mut [u8], p: usize, v: usize) {
    b[p..p + 8].copy_from_slice(&(v as u64).to_le_bytes())
}
fn guid(b: &[u8]) -> Uuid {
    let mut id: [u8; 16] = b[..16].try_into().unwrap();
    id[..4].reverse();
    id[4..6].reverse();
    id[6..8].reverse();
    Uuid(id)
}
pub fn random() -> Result<Uuid> {
    let mut b = [0; 16];
    if bu_sys::random_bytes(&mut b)? != 16 {
        return Err(Error::other("short random read"));
    }
    Ok(Uuid::v4(b))
}
fn invalid() -> Error {
    Error::other("invalid or unsupported partition table")
}
#[derive(Clone)]
pub struct Partition {
    pub start: usize,
    pub size: usize,
    pub kind: String,
    pub boot: bool,
    pub uuid: Uuid,
    pub name: String,
    pub attributes: usize,
}
pub struct Table {
    pub sectors: usize,
    pub gpt: bool,
    pub id: String,
    pub first: usize,
    pub last: usize,
    pub slots: Vec<Option<Partition>>,
}
impl Table {
    pub fn new(sectors: usize, gpt: bool) -> Result<Self> {
        let mut table = Self::empty(sectors, gpt)?;
        let id = random()?;
        table.id = if gpt {
            id.to_string().to_ascii_uppercase()
        } else {
            format!("0x{:08x}", long(&id.0, 0))
        };
        Ok(table)
    }
    fn empty(sectors: usize, gpt: bool) -> Result<Self> {
        if sectors < if gpt { 68 } else { 2 } {
            return Err(invalid());
        }
        Ok(Self {
            sectors,
            gpt,
            id: String::new(),
            first: if gpt {
                if sectors >= 8192 {
                    2048
                } else {
                    34
                }
            } else {
                1
            },
            last: sectors - if gpt { 34 } else { 1 },
            slots: vec![None; if gpt { 128 } else { 4 }],
        })
    }
    pub fn label(&self) -> &'static str {
        if self.gpt {
            "gpt"
        } else {
            "dos"
        }
    }
    pub fn parts(&self) -> impl Iterator<Item = (usize, &Partition)> {
        self.slots
            .iter()
            .enumerate()
            .filter_map(|(i, p)| p.as_ref().map(|p| (i + 1, p)))
    }
    pub fn validate(&self) -> Result<()> {
        if self.first < if self.gpt { 34 } else { 1 }
            || self.last > self.sectors - if self.gpt { 34 } else { 1 }
            || self.last < self.first
        {
            return Err(invalid());
        }
        for (i, p) in self.parts() {
            if p.size == 0
                || p.start < self.first
                || p.start > self.last
                || p.size > self.last - p.start + 1
            {
                return Err(invalid());
            }
            if self.gpt {
                if p.name.encode_utf16().count() > 36
                    || p.name.contains('\0')
                    || p.uuid.0 == [0; 16]
                    || Uuid::parse(p.kind.as_bytes()).is_none_or(|id| id.0 == [0; 16])
                {
                    return Err(invalid());
                }
            } else if p.start.max(p.size) > u32::MAX as usize
                || matches!(
                    u8::from_str_radix(&p.kind, 16),
                    Err(_) | Ok(0 | 15 | 0x85 | 0xee)
                )
            {
                return Err(invalid());
            }
            for (_, q) in self.parts().take_while(|(j, _)| *j < i) {
                if (!self.gpt && p.kind == "5" && q.kind == "5")
                    || (self.gpt && p.uuid == q.uuid)
                    || (q.start < p.start + p.size && p.start < q.start + q.size)
                {
                    return Err(Error::other("overlapping partitions or duplicate UUID"));
                }
            }
        }
        Ok(())
    }
    pub fn load(f: &mut File) -> Result<Option<Self>> {
        let meta = f.metadata()?;
        let bytes = meta.len();
        #[cfg(any(target_os = "breenix", target_os = "linux"))]
        let bytes = {
            use std::os::{fd::AsFd, unix::fs::FileTypeExt};
            if meta.file_type().is_block_device() {
                bu_sys::disk::Block::Size.apply(f.as_fd())?
            } else {
                bytes
            }
        };
        let sectors = (bytes / 512) as usize;
        if sectors < 2 {
            return Err(invalid());
        }
        let m = read(f, 0, 512)?;
        let h = read(f, 512, 512)?;
        let gpt = &h[..8] == b"EFI PART";
        if m[510..] != [85, 170] {
            return if gpt { Err(invalid()) } else { Ok(None) };
        }
        let mut t = Self::empty(sectors, gpt)?;
        if !gpt {
            t.id = format!("0x{:08x}", long(&m, 440));
            for (slot, e) in t.slots.iter_mut().zip(m[446..510].chunks_exact(16)) {
                if e[4] == 0 {
                    continue;
                }
                if !matches!(e[0], 0 | 128) {
                    return Err(invalid());
                }
                *slot = Some(Partition {
                    start: long(e, 8),
                    size: long(e, 12),
                    kind: format!("{:x}", e[4]),
                    boot: e[0] == 128,
                    uuid: Uuid([0; 16]),
                    name: String::new(),
                    attributes: 0,
                })
            }
        } else {
            // Replacing a hybrid MBR would silently discard its other slots.
            if m[450] != 238 || m[462..510].iter().any(|&v| v != 0) {
                return Err(invalid());
            }
            // Validate both copies against the geometry recorded before growth.
            let end = quad(&h, 32);
            if end < 67 || end >= sectors {
                return Err(invalid());
            }
            let sectors = end + 1;
            t.sectors = sectors;
            let backup = read(f, (sectors - 1) * 512, 512)?;
            let entries = read(f, 1024, 16384)?;
            if entries != read(f, (sectors - 33) * 512, 16384)? || h[40..72] != backup[40..72] {
                return Err(invalid());
            }
            for (mut header, here, other, pos) in [
                (h.clone(), 1, sectors - 1, 2),
                (backup, sectors - 1, 1, sectors - 33),
            ] {
                let check = long(&header, 16);
                put32(&mut header, 16, 0);
                if &header[..8] != b"EFI PART"
                    || long(&header, 12) != 92
                    || crc32(0, &header[..92]) as usize != check
                    || quad(&header, 24) != here
                    || quad(&header, 32) != other
                    || quad(&header, 72) != pos
                    || long(&header, 80) != 128
                    || long(&header, 84) != 128
                    || long(&header, 88) != crc32(0, &entries) as usize
                {
                    return Err(invalid());
                }
            }
            t.first = quad(&h, 40);
            t.last = quad(&h, 48);
            t.id = guid(&h[56..]).to_string().to_ascii_uppercase();
            for (slot, e) in t.slots.iter_mut().zip(entries.chunks_exact(128)) {
                if e[..16] == [0; 16] {
                    continue;
                }
                let start = quad(e, 32);
                let size = quad(e, 40)
                    .checked_sub(start)
                    .and_then(|v| v.checked_add(1))
                    .ok_or_else(invalid)?;
                let name = String::from_utf16(
                    &e[56..]
                        .chunks_exact(2)
                        .map(|b| u16::from_le_bytes([b[0], b[1]]))
                        .take_while(|v| *v != 0)
                        .collect::<Vec<_>>(),
                )
                .map_err(|_| invalid())?;
                *slot = Some(Partition {
                    start,
                    size,
                    kind: guid(e).to_string().to_ascii_uppercase(),
                    uuid: guid(&e[16..]),
                    name,
                    attributes: quad(e, 48),
                    boot: false,
                })
            }
        }
        t.validate()?;
        // Never expose an incomplete logical partition list to an editor.
        for (_, p) in t.parts().filter(|(_, p)| p.kind == "5") {
            if read(f, p.start * 512 + 446, 64)?.iter().any(|&v| v != 0) {
                return Err(invalid());
            }
        }
        Ok(Some(t))
    }
    pub fn save(&self, f: &mut File) -> Result<()> {
        self.validate()?;
        let n = self.sectors;
        if f.metadata()?.len() / 512 != n as u64 {
            return Err(invalid());
        }
        let mut m = read(f, 0, 512)?;
        m[440..].fill(0);
        m[510..].copy_from_slice(&[85, 170]);
        if self.gpt {
            let id = Uuid::parse(self.id.as_bytes()).ok_or_else(invalid)?;
            m[447..454].copy_from_slice(&[0, 2, 0, 238, 255, 255, 255]);
            put32(&mut m, 454, 1);
            put32(&mut m, 458, (n - 1).min(u32::MAX as usize));
            let mut a = vec![0; 16384];
            for (i, p) in self.parts() {
                let e = &mut a[(i - 1) * 128..i * 128];
                e[..16].copy_from_slice(
                    &guid(&Uuid::parse(p.kind.as_bytes()).ok_or_else(invalid)?.0).0,
                );
                e[16..32].copy_from_slice(&guid(&p.uuid.0).0);
                set(e, 32, p.start);
                set(e, 40, p.start + p.size - 1);
                set(e, 48, p.attributes);
                for (b, v) in e[56..].chunks_exact_mut(2).zip(p.name.encode_utf16()) {
                    b.copy_from_slice(&v.to_le_bytes())
                }
            }
            for (here, other, pos) in [(n - 1, 1, n - 33), (1, n - 1, 2)] {
                let mut h = [0; 512];
                h[..8].copy_from_slice(b"EFI PART");
                put32(&mut h, 8, 65536);
                put32(&mut h, 12, 92);
                set(&mut h, 24, here);
                set(&mut h, 32, other);
                set(&mut h, 40, self.first);
                set(&mut h, 48, self.last);
                h[56..72].copy_from_slice(&guid(&id.0).0);
                set(&mut h, 72, pos);
                put32(&mut h, 80, 128);
                put32(&mut h, 84, 128);
                put32(&mut h, 88, crc32(0, &a) as usize);
                let check = crc32(0, &h[..92]);
                put32(&mut h, 16, check as usize);
                write(f, pos * 512, &a)?;
                write(f, here * 512, &h)?;
            }
        } else {
            let id =
                u32::from_str_radix(self.id.trim_start_matches("0x"), 16).map_err(|_| invalid())?;
            put32(&mut m, 440, id as usize);
            for (i, p) in self.parts() {
                let e = &mut m[446 + (i - 1) * 16..];
                e[0] = if p.boot { 128 } else { 0 };
                e[1..4].copy_from_slice(&chs(p.start));
                e[4] = u8::from_str_radix(&p.kind, 16).map_err(|_| invalid())?;
                e[5..8].copy_from_slice(&chs(p.start + p.size - 1));
                put32(e, 8, p.start);
                put32(e, 12, p.size)
            }
            for (_, p) in self.parts().filter(|(_, p)| p.kind == "5") {
                let offset = p.start * 512;
                if read(f, offset + 446, 64)?.iter().any(|&v| v != 0) {
                    return Err(invalid());
                }
                write(f, offset + 510, &[85, 170])?;
            }
            if read(f, 512, 8)? == b"EFI PART" {
                write(f, (n - 1) * 512, &[0; 8])?;
                write(f, 512, &[0; 8])?
            }
        }
        write(f, 0, &m)?;
        f.sync_all()
    }
}
fn chs(lba: usize) -> [u8; 3] {
    let cyl = lba / (255 * 63);
    if cyl > 1023 {
        [254, 255, 255]
    } else {
        [
            (lba / 63 % 255) as u8,
            ((lba % 63 + 1) | ((cyl >> 2) & 192)) as u8,
            cyl as u8,
        ]
    }
}
