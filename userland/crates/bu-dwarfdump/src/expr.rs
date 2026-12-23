use super::*;
// AADWARF64 §4 and AMD64 ABI §3.6.
pub(super) fn reg(m: u16, n: u64) -> String {
    match (m, n) {
        (183, 0..=30) => format!("x{n}"),
        (183, 31) => "sp".into(),
        (183, 32) => "pc".into(),
        (183, 64..=95) => format!("v{}", n - 64),
        (62, 0..=16) => [
            "rax", "rdx", "rcx", "rbx", "rsi", "rdi", "rbp", "rsp", "r8", "r9", "r10", "r11",
            "r12", "r13", "r14", "r15", "rip",
        ][n as usize]
            .into(),
        (62, 17..=32) => format!("xmm{}", n - 17),
        _ => format!("r{n}"),
    }
}
// DWARF 5 §2.5 and §7.7. GNU entry values use the same nested encoding.
pub(super) fn dump(b: &[u8], cu: &info::Unit, m: u16, out: Out, depth: u8) -> Res {
    if depth > 16 {
        return Err(Bad);
    }
    let mut r = Reader::new(b);
    while !r.data.is_empty() {
        if r.pos > 0 {
            write!(out, "; ")?
        }
        let op = r.byte()?;
        write!(out, "DW_OP_")?;
        match op {
            3 => write!(out, "addr: {:x}", r.num(cu.addr)?)?,
            6 => write!(out, "deref")?,
            8..=15 => {
                let n = 1 << ((op - 8) / 2);
                let v = r.num(n)?;
                if op % 2 == 0 {
                    write!(out, "const{n}u: {v}")?
                } else {
                    let s = 64 - n * 8;
                    write!(out, "const{n}s: {}", ((v << s) as i64) >> s)?
                }
            }
            16 => write!(out, "constu: {}", r.u()?)?,
            17 => write!(out, "consts: {}", r.s()?)?,
            21 => write!(out, "pick: {}", r.byte()?)?,
            35 => write!(out, "plus_uconst: {}", r.u()?)?,
            40 | 47 => write!(
                out,
                "{}: {}",
                if op == 40 { "bra" } else { "skip" },
                r.num(2)? as i16
            )?,
            18..=47 => write!(
                out,
                "{}",
                [
                    "dup",
                    "drop",
                    "over",
                    "pick",
                    "swap",
                    "rot",
                    "xderef",
                    "abs",
                    "and",
                    "div",
                    "minus",
                    "mod",
                    "mul",
                    "neg",
                    "not",
                    "or",
                    "plus",
                    "plus_uconst",
                    "shl",
                    "shr",
                    "shra",
                    "xor",
                    "bra",
                    "eq",
                    "ge",
                    "gt",
                    "le",
                    "lt",
                    "ne",
                    "skip"
                ][(op - 18) as usize]
            )?,
            0x30..=0x4f => write!(out, "lit{}", op - 0x30)?,
            0x50..=0x8f => {
                let n = (op - 0x50) % 32;
                let base = op >= 0x70;
                write!(out, "{}reg{n} ({})", if base { "b" } else { "" }, reg(m, n))?;
                if base {
                    write!(out, ": {}", r.s()?)?
                }
            }
            0x90 | 0x92 => {
                let n = r.u()?;
                write!(
                    out,
                    "{}regx: {n} ({})",
                    if op == 0x92 { "b" } else { "" },
                    reg(m, n)
                )?;
                if op == 0x92 {
                    write!(out, " {}", r.s()?)?
                }
            }
            0x91 => write!(out, "fbreg: {}", r.s()?)?,
            0x93 => write!(out, "piece: {}", r.u()?)?,
            0x94 | 0x95 => write!(
                out,
                "{}deref_size: {}",
                if op == 0x95 { "x" } else { "" },
                r.byte()?
            )?,
            0x96 => write!(out, "nop")?,
            0x97 => write!(out, "push_object_address")?,
            0x9b => write!(out, "form_tls_address")?,
            0x9c => write!(out, "call_frame_cfa")?,
            0x9d => write!(out, "bit_piece: size: {} offset: {} ", r.u()?, r.u()?)?,
            0x9e => {
                let block = r.block()?;
                write!(out, "implicit_value: {} byte block: ", block.len())?;
                for v in block {
                    write!(out, "{v:x} ")?
                }
            }
            0x9f => write!(out, "stack_value")?,
            0xa0 | 0xf2 => {
                let size = if cu.version == 2 { cu.addr } else { cu.w };
                write!(
                    out,
                    "{}implicit_pointer: <{}> {}",
                    if op == 0xf2 { "GNU_" } else { "" },
                    hex(r.num(size)?),
                    r.s()?
                )?
            }
            0xa1 | 0xa2 | 0xfb => {
                let name = match op {
                    0xa1 => "addrx",
                    0xa2 => "constx",
                    _ => "GNU_addr_index",
                };
                write!(out, "{name} <{}>", hex(r.u()?))?
            }
            0xa3 | 0xf3 => {
                write!(
                    out,
                    "{}entry_value: (",
                    if op == 0xf3 { "GNU_" } else { "" }
                )?;
                dump(r.block()?, cu, m, out, depth + 1)?;
                write!(out, ")")?
            }
            0xa5 | 0xf5 => {
                let n = r.u()?;
                write!(
                    out,
                    "{}regval_type: {n} ({}) <{}>",
                    if op == 0xf5 { "GNU_" } else { "" },
                    reg(m, n),
                    hex(cu.offset.wrapping_add(r.u()?))
                )?
            }
            0xe0 => write!(out, "GNU_push_tls_address")?,
            _ => {
                write!(out, "<unknown: {op:x}>")?;
                break;
            }
        }
    }
    Ok(())
}
