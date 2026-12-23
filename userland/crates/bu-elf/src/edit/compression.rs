//! Compressed debugging sections: the gABI's SHF_COMPRESSED form, and the older
//! `.zdebug` form, whose contents start with "ZLIB" and a big-endian size.
use super::{parts::Part, *};
use crate::contents::COMPRESSED;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Form {
    None,
    Zlib,
    ZlibGnu,
    Zstd,
}

impl Form {
    pub fn parse(name: &[u8]) -> Option<Self> {
        Some(match name {
            b"none" => Self::None,
            b"" | b"zlib" | b"zlib-gabi" => Self::Zlib,
            b"zlib-gnu" => Self::ZlibGnu,
            b"zstd" => Self::Zstd,
            _ => return None,
        })
    }
}

fn gabi(kind: u32, size: u64, align: u64) -> Vec<u8> {
    let mut head = kind.to_le_bytes().to_vec();
    head.extend([0; 4]);
    head.extend(size.to_le_bytes());
    head.extend(align.to_le_bytes());
    head
}

/// Undo either form, before the change to another.
pub(super) fn expand(p: &mut Part, to: Form) -> Result<()> {
    if p.flags & COMPRESSED != 0 {
        let (_, _, align, _) = crate::contents::compression_header(&p.data).map_err(bad)?;
        p.data = crate::contents::decompress(&p.data).map_err(bad)?;
        p.flags &= !COMPRESSED;
        p.align = align;
    } else if let Some((size, stream)) = crate::contents::gnu_compression(&p.name, &p.data) {
        p.data = crate::contents::decompress_gnu(size, stream).map_err(bad)?;
        p.name = bu_dwarfdump::plain(&p.name).into_owned();
    } else if to != Form::ZlibGnu {
        // Without a whole header only the name changes, as in the reference.
        p.name = bu_dwarfdump::plain(&p.name).into_owned();
    }
    Ok(())
}

/// Compress a debugging section when that makes it smaller.
pub(super) fn compress(p: &mut Part, form: Form) -> Result<()> {
    if form == Form::None || !p.debugging() || !p.name.starts_with(b".debug") {
        return Ok(());
    }
    let size = p.data.len() as u64;
    let mut out = match form {
        Form::ZlibGnu => [b"ZLIB".as_slice(), &size.to_be_bytes()].concat(),
        Form::Zstd => gabi(2, size, p.align),
        _ => gabi(1, size, p.align),
    };
    if form == Form::Zstd {
        bu_zstd::encode(&p.data[..], &mut out, 3, false)?;
    } else {
        bu_flate::encode(
            &mut &p.data[..],
            &mut out,
            bu_flate::Format::Zlib,
            6,
            None,
            0,
        )?;
    }
    if out.len() >= p.data.len() {
        return Ok(());
    }
    p.data = out;
    if form == Form::ZlibGnu {
        p.name = [b".z".as_slice(), &p.name[1..]].concat();
    } else {
        p.flags |= COMPRESSED;
        p.align = 8;
    }
    Ok(())
}
