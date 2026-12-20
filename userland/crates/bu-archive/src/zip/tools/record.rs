//! Single-disk ZIP records, APPNOTE sections 4.3.7, 4.3.12, and 4.3.16.
use super::*;
use std::io::SeekFrom;

pub(super) struct Item {
    pub entry: Member,
    // Keep the original payload on disk during updates and splits.
    data: Option<Vec<u8>>,
}
#[derive(Default)]
pub(super) struct Archive {
    pub items: Vec<Item>,
    pub comment: Vec<u8>,
    pub source: Option<File>,
}
fn short(v: usize) -> Result<[u8; 2]> {
    Ok(u16::try_from(v)
        .map_err(|_| bad("ZIP field too long"))?
        .to_le_bytes())
}
fn long(v: u64) -> Result<[u8; 4]> {
    if v >= u32::MAX as u64 {
        return Err(bad("writing ZIP64 is unsupported"));
    }
    Ok((v as u32).to_le_bytes())
}
fn dos(t: i64) -> Result<u32> {
    let date = zone()
        .format(
            Timestamp::new(t, 0).map_err(|_| bad("bad timestamp"))?,
            "%Y %m %d %H %M %S",
        )
        .map_err(|_| bad("bad timestamp"))?;
    let mut values = date
        .split_whitespace()
        .map(|s| s.parse::<u32>().map_err(|_| bad("bad timestamp")));
    let mut next = || values.next().ok_or_else(|| bad("bad timestamp"))?;
    let year = next()?.clamp(1980, 2107);
    Ok(((year - 1980) << 25)
        | (next()? << 21)
        | (next()? << 16)
        | (next()? << 11)
        | (next()? << 5)
        | (next()? / 2))
}
impl Item {
    pub fn is_new(&self) -> bool {
        self.data.is_some()
    }
    pub fn new(name: Vec<u8>, raw: Vec<u8>, mode: u32, time: i64, level: u8) -> Result<Self> {
        if name.is_empty() || name.len() > PATH_LIMIT {
            return Err(bad("invalid member name"));
        }
        let size = raw.len() as u64;
        let crc = bu_crc::crc32(0, &raw);
        let mut packed = Vec::new();
        if level > 0 && !raw.is_empty() {
            bu_flate::encode(
                &mut &raw[..],
                &mut packed,
                bu_flate::Format::Raw,
                level,
                None,
                0,
            )?;
        }
        let (method, data) = if !packed.is_empty() && packed.len() < raw.len() {
            (8, packed)
        } else {
            (0, raw)
        };
        let kind = mode & TYPE;
        let entry = Member {
            name,
            creator: 0x31e,
            needed: if method == 8 { 20 } else { 10 },
            attr: 0,
            external: (mode << 16) | if kind == DIR { 16 } else { 0 },
            extra: vec![],
            local_extra: (0, 0),
            comment: vec![],
            flags: 0,
            method,
            offset: 0,
            compressed: data.len() as u64,
            size,
            crc,
            kind,
            mode: mode & 0o777,
            modified: Some(time),
            dos: dos(time)?,
        };
        Ok(Self {
            entry,
            data: Some(data),
        })
    }
    pub fn cost(&self) -> u64 {
        let e = &self.entry;
        76 + (2 * e.name.len() + e.extra.len() + e.comment.len()) as u64
            + u64::from(e.local_extra.1)
            + e.compressed
    }
}
impl Archive {
    pub fn open(mut file: File) -> Result<Self> {
        let dir = directory::Directory::read(
            &mut file,
            &mut Work {
                steps: 0,
                limit: u64::MAX,
            },
        )?;
        Ok(Self {
            items: dir
                .entries
                .into_iter()
                .map(|entry| Item { entry, data: None })
                .collect(),
            comment: dir.comment,
            source: Some(file),
        })
    }
    pub fn write(&mut self, mut out: impl Write, indices: &[usize]) -> Result<()> {
        if indices.len() >= 65535 {
            return Err(bad("too many ZIP members"));
        }
        let mut central = Vec::new();
        let mut offset = 0u64;
        for &index in indices {
            let item = &self.items[index];
            let e = &item.entry;
            let mut common = Vec::new();
            common.extend(e.needed.to_le_bytes());
            // Sizes are known, so no data descriptor follows the payload.
            common.extend((e.flags & !8).to_le_bytes());
            common.extend(e.method.to_le_bytes());
            common.extend(e.dos.to_le_bytes());
            common.extend(e.crc.to_le_bytes());
            common.extend(long(e.compressed)?);
            common.extend(long(e.size)?);
            common.extend(short(e.name.len())?);
            out.write_all(b"PK\x03\x04")?;
            out.write_all(&common)?;
            out.write_all(&e.local_extra.1.to_le_bytes())?;
            out.write_all(&e.name)?;
            if let Some(data) = &item.data {
                out.write_all(data)?
            } else {
                let f = self
                    .source
                    .as_mut()
                    .ok_or_else(|| bad("missing original archive"))?;
                f.seek(SeekFrom::Start(e.local_extra.0))?;
                let count = u64::from(e.local_extra.1) + e.compressed;
                if io::copy(&mut f.take(count), &mut out)? != count {
                    return Err(bad("short ZIP member"));
                }
            }
            central.extend(b"PK\x01\x02");
            central.extend(e.creator.to_le_bytes());
            central.extend(common);
            central.extend(short(e.extra.len())?);
            central.extend(short(e.comment.len())?);
            central.extend([0, 0]);
            central.extend(e.attr.to_le_bytes());
            central.extend(e.external.to_le_bytes());
            central.extend(long(offset)?);
            central.extend(&e.name);
            central.extend(&e.extra);
            central.extend(&e.comment);
            offset += 30 + e.name.len() as u64 + u64::from(e.local_extra.1) + e.compressed;
        }
        out.write_all(&central)?;
        out.write_all(b"PK\x05\x06\0\0\0\0")?;
        for _ in 0..2 {
            out.write_all(&short(indices.len())?)?
        }
        out.write_all(&long(central.len() as u64)?)?;
        out.write_all(&long(offset)?)?;
        out.write_all(&short(self.comment.len())?)?;
        out.write_all(&self.comment)?;
        out.flush()
    }
    pub fn save(&mut self, dest: &Path, indices: &[usize], replace: bool) -> Result<()> {
        if dest == Path::new("-") {
            return self.write(io::stdout().lock(), indices);
        }
        let temp = dest.with_file_name(format!(".zip-{}", std::process::id()));
        if temp == dest {
            return Err(bad("reserved temporary path"));
        }
        let (guard, mut f) =
            bu_sys::ScratchFile::create_with_mode(temp, if replace { 0o600 } else { 0o666 })?;
        self.write(&mut f, indices)?;
        if replace {
            if let Some(file) = &self.source {
                f.set_permissions(file.metadata()?.permissions())?
            }
        }
        f.sync_all()?;
        drop(f);
        if replace {
            fs::rename(guard.path(), dest)
        } else {
            fs::hard_link(guard.path(), dest)
        }
    }
}
