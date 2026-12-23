//! SFrame v2, little-endian FDEs and variable-width frame row entries.
use super::{word, Error, Result, Write};

const BAD: Error = Error::Format("Buffer does not contain SFrame data.");

fn number(data: &mut &[u8], width: usize) -> Result<u32> {
    let (n, rest) = data.split_at_checked(width).ok_or(BAD)?;
    *data = rest;
    Ok(match n {
        [x] => *x as u32,
        [a, b] => u16::from_le_bytes([*a, *b]) as u32,
        [_, _, _, _] => word(n, 0),
        _ => return Err(BAD),
    })
}

struct Rows<'a> {
    data: &'a [u8],
    left: u32,
    fp: i8,
    ra: i8,
}

impl Rows<'_> {
    fn function(
        &mut self,
        fde: &[u8],
        idx: usize,
        addr: u64,
        abi: u8,
        out: &mut dyn Write,
    ) -> Result<()> {
        let pc = addr.wrapping_add_signed(word(fde, 0) as i32 as i64);
        let size = word(fde, 4);
        let mut data = self.data.get(word(fde, 8) as usize..).ok_or(BAD)?;
        let count = word(fde, 12);
        self.left = self.left.checked_sub(count).ok_or(BAD)?;
        // SFrame v2 FDE info packs the start width, PC mode, and PAC key.
        let info = fde[16];
        let width = 1usize
            .checked_shl((info & 15) as u32)
            .filter(|&w| w <= 4)
            .ok_or(BAD)?;
        let masked = info & 16 != 0;
        let key = if matches!(abi, 1 | 2) && info & 32 != 0 {
            ", pauth = B key"
        } else {
            ""
        };
        writeln!(
            out,
            "\n    func idx [{idx}]: pc = {pc:#x}, size = {size} bytes{key}"
        )?;
        let start = if masked { "STARTPC[m]" } else { "STARTPC" };
        writeln!(out, "    {start:<16}{:<10}{:<10}{:<13}", "CFA", "FP", "RA")?;
        for _ in 0..count {
            let delta = number(&mut data, width)? as u64;
            let location = if masked {
                delta
            } else {
                pc.wrapping_add(delta)
            };
            // SFrame v2 FRE info selects the base, offset count, width, and signing state.
            let flags = number(&mut data, 1)?;
            let n = ((flags >> 1) & 15) as usize;
            let bytes = 1 << ((flags >> 5) & 3);
            let mut offsets = [-1; 3];
            for off in offsets.get_mut(..n).ok_or(BAD)? {
                let value = number(&mut data, bytes)?;
                *off = match bytes {
                    1 => value as i8 as i32,
                    2 => value as i16 as i32,
                    _ => value as i32,
                };
            }
            let reg = if flags & 1 != 0 { "sp" } else { "fp" };
            let cfa = format!("{reg}+{}", offsets[0]);
            let slot = |i: usize| {
                if i < n {
                    format!("c{:+}", offsets[i])
                } else {
                    "u".to_owned()
                }
            };
            let fp = if self.fp != 0 {
                format!("c{:+}", self.fp)
            } else {
                slot(if self.ra == 0 { 2 } else { 1 })
            };
            let mut ra = if self.ra != 0 { "f".into() } else { slot(1) };
            if flags & 128 != 0 {
                ra.push_str("[s]");
            }
            writeln!(out, "    {location:016x}  {cfa:<10}{fp:<10}{ra:<13}")?;
        }
        Ok(())
    }
}

pub(super) fn dump(name: &[u8], data: &[u8], addr: u64, out: &mut dyn Write) -> Result<()> {
    // SFrame format, fixed header and preamble magic.
    let h = data.get(..28).ok_or(BAD)?;
    if !h.starts_with(&[0xe2, 0xde]) {
        return Err(BAD);
    }
    let version = h[2];
    if !matches!(version, 1 | 2) || h[3] > 3 {
        return Err(Error::Format("Out of Memory."));
    }
    let flags = match h[3] {
        0 => "NONE",
        1 => "SFRAME_F_FDE_SORTED",
        _ => "SFRAME_F_FRAME_POINTER",
    };
    let fp = h[5] as i8;
    let ra = h[6] as i8;
    let fdes = word(h, 8);
    let fres = word(h, 12);
    let body = data.get(28 + h[7] as usize..).ok_or(BAD)?;
    let entries = body.get(word(h, 20) as usize..).ok_or(BAD)?;
    let rows = body
        .get(word(h, 24) as usize..)
        .and_then(|b| b.get(..word(h, 16) as usize))
        .ok_or(BAD)?;
    // Even a row without stack offsets needs a start and an info byte.
    if fres as usize > rows.len() / 2 {
        return Err(BAD);
    }
    out.write_all(b"Contents of the SFrame section ")?;
    out.write_all(name)?;
    writeln!(
        out,
        ":\n  Header :\n\n    Version: SFRAME_VERSION_{version}\n    Flags: {flags}"
    )?;
    if fp != 0 {
        writeln!(out, "    CFA fixed FP offset: {fp}")?;
    }
    if ra != 0 {
        writeln!(out, "    CFA fixed RA offset: {ra}")?;
    }
    writeln!(out, "    Num FDEs: {fdes}\n    Num FREs: {fres}")?;
    if version == 1 {
        writeln!(
            out,
            "\n No further information can be displayed.  SFrame version not supported"
        )?;
        return Ok(());
    }
    writeln!(out, "\n  Function Index :")?;
    let mut table = Rows {
        data: rows,
        left: fres,
        fp,
        ra,
    };
    let len = (fdes as usize).checked_mul(20).ok_or(BAD)?;
    for (i, fde) in entries.get(..len).ok_or(BAD)?.chunks_exact(20).enumerate() {
        table.function(fde, i, addr, h[4], out)?;
    }
    Ok(())
}
