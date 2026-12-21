//! Field edits keep the rest of the input byte-for-byte, including padding.
use super::*;

fn code(field: &str, value: &[u8]) -> Result<u16> {
    let v = value.to_ascii_lowercase();
    let table: &[(&[u8], u16)] = match field {
        "mach" => &[
            (b"i386", 3),
            (b"iamcu", 6),
            (b"l1om", 180),
            (b"k1om", 181),
            (b"x86-64", 62),
        ],
        "type" => &[(b"rel", 1), (b"exec", 2), (b"dyn", 3)],
        "osabi" => &[
            (b"none", 0),
            (b"hpux", 1),
            (b"netbsd", 2),
            (b"gnu", 3),
            (b"linux", 3),
            (b"solaris", 6),
            (b"aix", 7),
            (b"irix", 8),
            (b"freebsd", 9),
            (b"tru64", 10),
            (b"modesto", 11),
            (b"openbsd", 12),
            (b"openvms", 13),
            (b"nsk", 14),
            (b"aros", 15),
            (b"fenixos", 16),
        ],
        "feature" => &[(b"ibt", 1), (b"shstk", 2), (b"lam_u48", 4), (b"lam_u57", 8)],
        _ => {
            return u8::try_from(number(value)?)
                .map(u16::from)
                .map_err(|_| bad("invalid ABI version"))
        }
    };
    table
        .iter()
        .find(|(name, _)| *name == v)
        .map(|(_, n)| *n)
        .ok_or_else(|| bad("invalid ELF field value"))
}

pub(super) fn update(data: &[u8], args: &Args) -> Result<Vec<u8>> {
    if !data.starts_with(b"\x7fELF")
        || data.len() < 52
        || data[5] != 1
        || !matches!(data[4], 1 | 2)
        || (data[4] == 2 && data.len() < 64)
    {
        return Err(bad("invalid little-endian ELF header"));
    }
    let mut output = data.to_vec();
    let mut changed = false;
    for (name, offset, size) in [
        ("mach", 18, 2),
        ("type", 16, 2),
        ("osabi", 7, 1),
        ("abiversion", 8, 1),
    ] {
        if let Some(v) = args.get(&format!("input-{name}")) {
            if data[offset..offset + size] != code(name, v)?.to_le_bytes()[..size] {
                return Err(bad("ELF input field does not match"));
            }
        }
        if let Some(v) = args.get(&format!("output-{name}")) {
            output[offset..offset + size].copy_from_slice(&code(name, v)?.to_le_bytes()[..size]);
            changed = true;
        }
    }
    if args.has("enable-x86-feature") || args.has("disable-x86-feature") {
        let elf = Elf::parse(data).map_err(bad)?;
        if elf.machine != 62 || !matches!(elf.kind, 2 | 3) {
            return Err(bad("expected x86-64 executable or shared library"));
        }
        let sec = elf
            .section(b".note.gnu.property")
            .ok_or_else(|| bad("missing GNU property note"))?;
        let note = sec.data;
        if note.len() < 16 || &note[..4] != b"\x04\0\0\0" || &note[8..16] != b"\x05\0\0\0GNU\0" {
            return Err(bad("invalid GNU property note"));
        }
        let end = 16 + word(&note[4..]) as usize;
        if end > note.len() {
            return Err(bad("truncated GNU property note"));
        }
        let mut at = 16;
        let mut found = false;
        while at + 8 <= end {
            let size = word(&note[at + 4..]) as usize;
            if at + 8 + size > end {
                return Err(bad("truncated feature"));
            }
            // GNU_PROPERTY_X86_FEATURE_1_AND, AMD64 ABI chapter 5.
            if word(&note[at..]) == 0xc0000002 && size == 4 {
                let mut value = word(&note[at + 8..]);
                for field in args.values("enable-x86-feature") {
                    value |= u32::from(code("feature", field)?)
                }
                for field in args.values("disable-x86-feature") {
                    value &= !u32::from(code("feature", field)?)
                }
                let start = sec.offset as usize + at + 8;
                output[start..start + 4].copy_from_slice(&value.to_le_bytes());
                found = true;
            }
            at += 8 + size.next_multiple_of(8);
        }
        if !found {
            return Err(bad("missing x86 feature word"));
        }
        changed = true;
    }
    if !changed {
        return Err(bad("select at least one output field"));
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn guard_precedes_edit() {
        let mut input = [0; 64];
        input[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
        input[16] = 2;
        let args = Args::parse(
            "elfedit",
            ["--input-type=rel", "--output-osabi=Linux"]
                .into_iter()
                .map(OsString::from),
        )
        .unwrap();
        assert!(update(&input, &args).is_err());
        input[16] = 1;
        let actual = update(&input, &args).unwrap();
        input[7] = 3;
        assert_eq!(actual, input);
    }
}
