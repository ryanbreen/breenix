//! Arm ARM, Data Processing (Scalar Floating-Point and Advanced SIMD).
use super::*;
use super::{indexed::INDEXED, narrow::NARROW, unary::UNARY, vector::VECTOR};

pub(super) fn decode(w: Word, alias: bool) -> Option<Inst> {
    let (d, n, m) = (w.d(), w.n(), w.m());
    let mut key = w.0 & !1023;
    let top = w.bits(24, 8);
    if top == 0x1f || top == 0x1e && w.bit(21) {
        let f = ["s", "d", "", "h"][w.bits(22, 2) as usize];
        if f.is_empty() {
            return None;
        }
        if top == 0x1f {
            let name = ["fmadd", "fmsub", "fnmadd", "fnmsub"]
                [(w.bits(21, 1) * 2 + w.bits(15, 1)) as usize];
            return op(name, format!("{f}{d}, {f}{n}, {f}{m}, {f}{}", w.a()));
        }
        let cond = w.bits(12, 4);
        match w.bits(10, 2) {
            1 => {
                return op(
                    if w.bit(4) { "fccmpe" } else { "fccmp" },
                    format!("{f}{n}, {f}{m}, #0x{:x}, {}", d & 15, condition(cond)),
                )
            }
            3 => {
                return op(
                    "fcsel",
                    format!("{f}{d}, {f}{n}, {f}{m}, {}", condition(cond)),
                )
            }
            0 if w.bits(12, 4) == 2 && d & 7 == 0 => {
                let rhs = if w.bit(3) {
                    "#0.0".into()
                } else {
                    format!("{f}{m}")
                };
                return op(
                    if w.bit(4) { "fcmpe" } else { "fcmp" },
                    format!("{f}{n}, {rhs}"),
                );
            }
            0 if w.bits(12, 1) == 1 && n == 0 => {
                return op("fmov", format!("{f}{d}, {}", float(w.bits(13, 8))))
            }
            _ => {}
        }
    }
    if top == 0xce {
        let k = w.bits(21, 3);
        if k < 3 && !w.bit(15) {
            let shape = if k == 2 { "4s" } else { "16b" };
            return op(
                ["eor3", "bcax", "sm3ss1"][k as usize],
                format!(
                    "v{d}.{shape}, v{n}.{shape}, v{m}.{shape}, v{}.{shape}",
                    w.a()
                ),
            );
        }
        if k == 4 {
            return op(
                "xar",
                format!("v{d}.2d, v{n}.2d, v{m}.2d, #{}", w.bits(10, 6)),
            );
        }
    }
    if w.0 & 0xbfe08c00 == 0x0e000000 {
        let shape = if w.bit(30) { "16b" } else { "8b" };
        let list = memory::list(n, w.bits(13, 2) + 1, "16b");
        return op(
            if w.bit(12) { "tbx" } else { "tbl" },
            format!("v{d}.{shape}, {list}, v{m}.{shape}"),
        );
    }
    if matches!(top, 0x0e | 0x4e | 0x5e | 0x6e) && w.0 & 0x00e08400 == 0x400 {
        return copy(w, alias);
    }
    let mut shift = 0;
    if matches!(top, 0x0f | 0x2f | 0x4f | 0x6f | 0x5f | 0x7f) && w.bit(10) && !w.bit(23) {
        let imm = w.bits(16, 7);
        if imm < 8 {
            return modified(w);
        }
        shift = 1 << (31 - imm.leading_zeros());
        key &= !((shift - 1) << 16);
    }
    if matches!(top, 0x1e | 0x9e) && !w.bit(21) {
        key &= if w.wide() { !0xfc00 } else { !0x7c00 };
    }
    // A lane selector may share one or two bits with Rm. Each table
    // has a fixed register width, so only the opcode participates in lookup.
    for (mask, table) in [(0, UNARY), (31, VECTOR), (15, INDEXED), (7, NARROW)] {
        let code = key & !(mask << 16);
        if let Ok(i) = table.binary_search_by_key(&code, |item| item.0) {
            let (mut name, args) = table[i].1.split_once(' ')?;
            let mut args = args.to_owned();
            if name.starts_with("luti") {
                args = args
                    .replace("vNPAIR", &memory::list(n, 2, "8h"))
                    .replace("vNONE", &memory::list(n, 1, "16b"))
                    .replace("vNHALF", &memory::list(n, 1, "8h"));
            }
            args = args
                .replace('D', &d.to_string())
                .replace('N', &n.to_string())
                .replace('M', &(m & mask).to_string())
                .replace("w31", "wzr")
                .replace("x31", "xzr");
            if shift != 0 {
                let imm = w.bits(16, 7);
                args = args
                    .replace('R', &(2 * shift - imm).to_string())
                    .replace('L', &(imm - shift).to_string());
                if alias && shift == imm {
                    name = match name {
                        "sshll" => "sxtl",
                        "sshll2" => "sxtl2",
                        "ushll" => "uxtl",
                        "ushll2" => "uxtl2",
                        _ => name,
                    };
                    if name.contains("xtl") {
                        args.truncate(args.find(", #")?)
                    }
                }
            } else if args.contains("#F") {
                args = args.replace('F', &(64 - w.bits(10, 6)).to_string())
            }
            if alias && name == "not" {
                name = "mvn"
            }
            if alias && name == "orr" && n == m {
                name = "mov";
                args.truncate(args.rfind(", ")?);
            }
            return op(name, args);
        }
    }
    None
}

fn copy(w: Word, alias: bool) -> Option<Inst> {
    let (d, n) = (w.d(), w.n());
    let q = w.bit(30);
    let size = w.m().trailing_zeros();
    let elem = ["b", "h", "s", "d"].get(size as usize)?;
    let index = w.m() >> (size + 1);
    let lane = format!("v{n}.{elem}[{index}]");
    let dst = format!("v{d}.{elem}[{index}]");
    let code = w.bits(11, 4);
    let ins = if alias { "mov" } else { "ins" };
    if w.bit(29) {
        return op(ins, format!("{dst}, v{n}.{elem}[{}]", code >> size));
    }
    if w.bit(28) {
        return if code == 0 {
            op(
                if alias { "mov" } else { "dup" },
                format!("{elem}{d}, {lane}"),
            )
        } else {
            None
        };
    }
    let vector = format!("v{d}.{}{elem}", (if q { 16 } else { 8 }) >> size);
    let gpr = reg(n, size == 3, false);
    match code {
        0 if q || size != 3 => op("dup", format!("{vector}, {lane}")),
        1 if q || size != 3 => op("dup", format!("{vector}, {gpr}")),
        3 if q => op(ins, format!("{dst}, {gpr}")),
        5 if size < 2 + q as u32 => op("smov", format!("{}, {lane}", reg(d, q, false))),
        7 if q == (size == 3) => op(
            if alias && size >= 2 { "mov" } else { "umov" },
            format!("{}, {lane}", reg(d, q, false)),
        ),
        _ => None,
    }
}

// Arm ARM, VFPExpandImm. All fractions are exact multiples of a power of two.
fn float(imm: u32) -> String {
    let exp = (((imm >> 4) & 7) as i32 ^ 4) - 3;
    let sign = if imm >= 128 { "-" } else { "" };
    let val = (16 + (imm & 15)) as f64 * 2f64.powi(exp - 4);
    let text = format!("{val:.18e}");
    let (frac, e) = text.split_once('e').unwrap_or((&text, "0"));
    format!("#{sign}{frac}e{:+03}", e.parse::<i32>().unwrap_or_default())
}

fn modified(w: Word) -> Option<Inst> {
    if w.bit(28) {
        return None;
    }
    let q = w.bit(30);
    let inv = w.bit(29);
    let mode = w.bits(12, 4);
    let imm = (w.bits(16, 3) << 5) | w.n();
    let d = w.d();
    let vector = |shape: &str| format!("v{d}.{shape}");
    let s = vector(if q { "4s" } else { "2s" });
    let h = vector(if q { "8h" } else { "4h" });
    if mode == 15 {
        let dest = match (inv, w.bit(11)) {
            (false, false) => s,
            (false, true) => h,
            (true, false) if q => vector("2d"),
            _ => return None,
        };
        return op("fmov", format!("{dest}, {}", float(imm)));
    }
    if w.bit(11) {
        return None;
    }
    if mode == 14 && inv {
        let mut value = 0u64;
        for i in 0..8 {
            if imm & (1 << i) != 0 {
                value |= 255u64 << (i * 8)
            }
        }
        let dst = if q { vector("2d") } else { format!("d{d}") };
        return op("movi", format!("{dst}, #0x{value:x}"));
    }
    let name = match (inv, mode < 12 && mode % 2 == 1) {
        (true, true) => "bic",
        (false, true) => "orr",
        (true, false) => "mvni",
        _ => "movi",
    };
    let (dst, shift) = match mode {
        0..=7 => (s, 8 * (mode >> 1)),
        8..=11 => (h, 8 * ((mode - 8) >> 1)),
        12 | 13 => (s, 8 * (mode - 11)),
        _ => (vector(if q { "16b" } else { "8b" }), 0),
    };
    let mut args = format!("{dst}, #0x{imm:x}");
    if shift != 0 {
        args.push_str(&format!(
            ", {} #{shift}",
            if mode >= 12 { "msl" } else { "lsl" }
        ))
    }
    op(name, args)
}
