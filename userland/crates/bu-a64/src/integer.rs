//! Arm ARM, Data Processing (Immediate) and Data Processing (Register).
use super::*;

const SHIFT: [&str; 4] = ["lsl", "lsr", "asr", "ror"];
pub(super) const EXT: [&str; 8] = [
    "uxtb", "uxth", "uxtw", "uxtx", "sxtb", "sxth", "sxtw", "sxtx",
];
const MINMAX: [&str; 4] = ["smax", "umax", "smin", "umin"];

fn mov(d: String, value: u64, wide: bool) -> Option<Inst> {
    let (v, signed) = if wide {
        (value, value as i64)
    } else {
        (value as u32 as u64, value as i32 as i64)
    };
    let imm = format!("#0x{v:x}");
    op("mov", format!("{d}, {imm:<23}\t// #{signed}"))
}

// Arm ARM, DecodeBitMasks for logical immediates. Replicate the rotated element.
fn mask(w: Word) -> Option<u64> {
    let s = w.bits(10, 6);
    let t = (w.bits(22, 1) << 6) | (!s & 63);
    if t < 2 || (!w.wide() && t >= 64) {
        return None;
    }
    let size = 1u32 << (31 - t.leading_zeros());
    let ones = (s & (size - 1)) + 1;
    if ones == size {
        return None;
    }
    let mut value = (1u64 << ones) - 1;
    let mut width = size;
    while width < 64 {
        value |= value << width;
        width *= 2
    }
    value = value.rotate_right(w.bits(16, 6));
    Some(if w.wide() {
        value
    } else {
        value & u32::MAX as u64
    })
}

pub(super) fn immediate(w: Word, pc: u64, alias: bool) -> Option<Inst> {
    let wide = w.wide();
    let width = if wide { 64 } else { 32 };
    let opc = w.bits(29, 2) as usize;
    let d = reg(w.d(), wide, false);
    let n = reg(w.n(), wide, false);
    let r = w.bits(16, 6);
    let s = w.bits(10, 6);
    match w.bits(23, 3) {
        0 | 1 => {
            let offset = (w.signed(5, 19) << 2) + w.bits(29, 2) as i64;
            let (name, addr) = if wide {
                ("adrp", (pc & !4095).wrapping_add_signed(offset << 12))
            } else {
                ("adr", pc.wrapping_add_signed(offset))
            };
            target(name, &format!("{}, ", x(w.d())), addr, None)
        }
        2 => {
            let imm = w.bits(10, 12);
            if alias && opc == 0 && !w.bit(22) && imm == 0 && (w.n() == 31 || w.d() == 31) {
                return op(
                    "mov",
                    format!("{}, {}", reg(w.d(), wide, true), reg(w.n(), wide, true)),
                );
            }
            let shift = if w.bit(22) { ", lsl #12" } else { "" };
            add_sub(w, alias, true, format!("#0x{imm:x}{shift}"))
        }
        3 if wide && !w.bit(29) && !w.bit(22) && s < 16 => op(
            if w.bit(30) { "subg" } else { "addg" },
            format!(
                "{}, {}, #0x{:x}, #0x{s:x}",
                base(w.d()),
                base(w.n()),
                16 * r
            ),
        ),
        3 if w.bit(22) && opc == 0 && w.bits(20, 2) == 0 => {
            let value = if w.bit(18) {
                w.bits(10, 8) as i64
            } else {
                w.signed(10, 8)
            };
            op(
                MINMAX[w.bits(18, 2) as usize],
                format!("{d}, {n}, #{value}"),
            )
        }
        4 => {
            let value = mask(w)?;
            if alias && opc == 3 && w.d() == 31 {
                return op("tst", format!("{n}, #0x{value:x}"));
            }
            let d = reg(w.d(), wide, opc != 3);
            if alias && opc == 1 && w.n() == 31 {
                // MoveWidePreferred: a single MOVZ or MOVN can form the value.
                let full = if wide { u64::MAX } else { u32::MAX as u64 };
                if w.d() == 31
                    || !(0..width).step_by(16).any(|shift| {
                        let outside = full & !(65535u64 << shift);
                        value & outside == 0 || value & outside == outside
                    })
                {
                    return mov(d, value, wide);
                }
            }
            op(
                ["and", "orr", "eor", "ands"][opc],
                format!("{d}, {n}, #0x{value:x}"),
            )
        }
        5 if opc != 1 => {
            let shift = w.bits(21, 2) * 16;
            if shift >= width {
                return None;
            }
            let imm = w.bits(5, 16);
            if alias && opc != 3 && (shift == 0 || imm != 0) && (opc != 0 || wide || imm != 65535) {
                let value = (imm as u64) << shift;
                return mov(d, if opc == 0 { !value } else { value }, wide);
            }
            let suffix = if shift == 0 {
                String::new()
            } else {
                format!(", lsl #{shift}")
            };
            op(
                ["movn", "", "movz", "movk"][opc],
                format!("{d}, #0x{imm:x}{suffix}"),
            )
        }
        6 if opc < 3 && w.bit(22) == wide && s < width && r < width => {
            if !alias {
                return op(
                    ["sbfm", "bfm", "ubfm"][opc],
                    format!("{d}, {n}, #{r}, #{s}"),
                );
            }
            if opc != 1 {
                if s == width - 1 {
                    return op(
                        if opc == 0 { "asr" } else { "lsr" },
                        format!("{d}, {n}, #{r}"),
                    );
                }
                if opc == 2 && s + 1 == r {
                    return op("lsl", format!("{d}, {n}, #{}", width - r));
                }
                if r == 0 && (opc == 0 || !wide) && matches!(s, 7 | 15 | 31) {
                    let suffix = if s == 7 {
                        "b"
                    } else if s == 15 {
                        "h"
                    } else {
                        "w"
                    };
                    let sign = if opc == 0 { "s" } else { "u" };
                    return op(
                        &format!("{sign}xt{suffix}"),
                        format!("{d}, {}", reg(w.n(), false, false)),
                    );
                }
            }
            if s < r {
                if opc == 1 && w.n() == 31 {
                    return op("bfc", format!("{d}, #{}, #{}", width - r, s + 1));
                }
                op(
                    ["sbfiz", "bfi", "ubfiz"][opc],
                    format!("{d}, {n}, #{}, #{}", width - r, s + 1),
                )
            } else {
                op(
                    ["sbfx", "bfxil", "ubfx"][opc],
                    format!("{d}, {n}, #{r}, #{}", s - r + 1),
                )
            }
        }
        7 if opc == 0 && w.bit(22) == wide && !w.bit(21) && s < width => {
            if alias && w.m() == w.n() {
                op("ror", format!("{d}, {n}, #{s}"))
            } else {
                op(
                    "extr",
                    format!("{d}, {n}, {}, #{s}", reg(w.m(), wide, false)),
                )
            }
        }
        _ => None,
    }
}

fn add_sub(w: Word, alias: bool, sp: bool, rhs: String) -> Option<Inst> {
    let opc = w.bits(29, 2) as usize;
    let d = reg(w.d(), w.wide(), sp && !w.bit(29));
    let n = reg(w.n(), w.wide(), sp);
    if alias && w.bit(29) && w.d() == 31 {
        op(if opc == 1 { "cmn" } else { "cmp" }, format!("{n}, {rhs}"))
    } else if alias && !sp && w.bit(30) && w.n() == 31 {
        op(if opc == 2 { "neg" } else { "negs" }, format!("{d}, {rhs}"))
    } else {
        op(
            ["add", "adds", "sub", "subs"][opc],
            format!("{d}, {n}, {rhs}"),
        )
    }
}

pub(super) fn register(w: Word, alias: bool) -> Option<Inst> {
    let wide = w.wide();
    let r = |num| reg(num, wide, false);
    let (d, n, m) = (r(w.d()), r(w.n()), r(w.m()));
    let opc = w.bits(29, 2) as usize;
    let sub = w.bits(10, 6);
    let c = w.bits(12, 4);
    let shift = w.bits(22, 2) as usize;
    let key = w.bits(21, 4);
    if !w.bit(28) {
        if w.bit(24) && w.bit(21) {
            let ext = w.bits(13, 3) as usize;
            let amount = w.bits(10, 3);
            if shift != 0 || amount > 4 {
                return None;
            }
            let plain =
                (w.n() == 31 || (w.d() == 31 && !w.bit(29))) && ext == if wide { 3 } else { 2 };
            let mut rhs = reg(w.m(), wide && ext % 4 == 3, false);
            if !plain || amount != 0 {
                rhs.push_str(", ");
                rhs.push_str(if plain { "lsl" } else { EXT[ext] });
                if amount != 0 {
                    rhs.push_str(&format!(" #{amount}"))
                }
            }
            return add_sub(w, alias, true, rhs);
        }
        if (!wide && sub >= 32) || (w.bit(24) && shift == 3) {
            return None;
        }
        let mut rhs = m;
        if shift != 0 || sub != 0 {
            rhs.push_str(&format!(", {} #{sub}", SHIFT[shift]))
        }
        if w.bit(24) {
            return add_sub(w, alias, false, rhs);
        }
        let invert = w.bit(21);
        if alias && opc == 1 && w.n() == 31 && (invert || shift == 0 && sub == 0) {
            return op(if invert { "mvn" } else { "mov" }, format!("{d}, {rhs}"));
        }
        if alias && opc == 3 && w.d() == 31 && !invert {
            return op("tst", format!("{n}, {rhs}"));
        }
        return op(
            ["and", "bic", "orr", "orn", "eor", "eon", "ands", "bics"][opc * 2 + invert as usize],
            format!("{d}, {n}, {rhs}"),
        );
    }
    if w.bit(24) {
        if opc != 0 {
            return None;
        }
        let neg = w.bit(15);
        let short = alias && w.a() == 31;
        if key == 11 && wide {
            return op(
                if neg { "msubpt" } else { "maddpt" },
                format!("{d}, {n}, {m}, {}", x(w.a())),
            );
        }
        let (prefix, suffix) = match key {
            8 => ("", ""),
            9 if wide => ("s", "l"),
            13 if wide => ("u", "l"),
            10 | 14 if wide && !neg => {
                return op(
                    if key == 10 { "smulh" } else { "umulh" },
                    format!("{d}, {n}, {m}"),
                )
            }
            _ => return None,
        };
        let mul = match (short, neg) {
            (true, false) => "mul",
            (true, true) => "mneg",
            (false, false) => "madd",
            _ => "msub",
        };
        let mut args = format!(
            "{d}, {}, {}",
            reg(w.n(), wide && key == 8, false),
            reg(w.m(), wide && key == 8, false)
        );
        if !short {
            args.push_str(&format!(", {}", r(w.a())))
        }
        return op(&format!("{prefix}{mul}{suffix}"), args);
    }
    match key {
        0 if wide && !w.bit(29) && (8..16).contains(&sub) => {
            let mut args = format!("{}, {}, {m}", base(w.d()), base(w.n()));
            if sub != 8 {
                args.push_str(&format!(", lsl #{}", sub - 8))
            }
            op(if w.bit(30) { "subpt" } else { "addpt" }, args)
        }
        0 if sub == 0 => {
            if alias && opc >= 2 && w.n() == 31 {
                return op(if opc == 2 { "ngc" } else { "ngcs" }, format!("{d}, {m}"));
            }
            op(
                ["adc", "adcs", "sbc", "sbcs"][opc],
                format!("{d}, {n}, {m}"),
            )
        }
        0 if wide && opc == 1 && w.bits(10, 5) == 1 && !w.bit(4) => {
            op("rmif", format!("{n}, #{}, #{}", w.bits(15, 6), w.d()))
        }
        0 if !wide && opc == 1 && w.m() == 0 && matches!(sub, 2 | 18) && w.d() == 13 => {
            op(if sub == 2 { "setf8" } else { "setf16" }, n)
        }
        2 if w.bit(29) && !w.bit(10) && !w.bit(4) => {
            let arg = if w.bit(11) {
                format!("#0x{:x}", w.m())
            } else {
                m
            };
            op(
                if opc == 1 { "ccmn" } else { "ccmp" },
                format!("{n}, {arg}, #0x{:x}, {}", w.d(), condition(c)),
            )
        }
        4 if !w.bit(29) && !w.bit(11) => {
            let i = opc + w.bits(10, 1) as usize;
            if alias && i != 0 && w.m() == w.n() && c < 14 {
                let cond = condition(c ^ 1);
                if i != 3 && w.n() == 31 {
                    return op(
                        if i == 1 { "cset" } else { "csetm" },
                        format!("{d}, {cond}"),
                    );
                }
                return op(["", "cinc", "cinv", "cneg"][i], format!("{d}, {n}, {cond}"));
            }
            op(
                ["csel", "csinc", "csinv", "csneg"][i],
                format!("{d}, {n}, {m}, {}", condition(c)),
            )
        }
        6 if opc == 2 && w.m() == 0 => {
            let name = [
                "rbit",
                "rev16",
                if wide { "rev32" } else { "rev" },
                "rev",
                "clz",
                "cls",
                "ctz",
                "cnt",
                "abs",
            ];
            if sub == 3 && !wide {
                return None;
            }
            op(name.get(sub as usize)?, format!("{d}, {n}"))
        }
        6 if opc == 2 && wide && w.m() == 1 => {
            let name = [
                "pacia", "pacib", "pacda", "pacdb", "autia", "autib", "autda", "autdb", "paciza",
                "pacizb", "pacdza", "pacdzb", "autiza", "autizb", "autdza", "autdzb", "xpaci",
                "xpacd",
            ];
            if sub >= 8 && w.n() != 31 {
                return None;
            }
            op(
                name.get(sub as usize)?,
                if sub < 8 {
                    format!("{d}, {}", base(w.n()))
                } else {
                    d
                },
            )
        }
        6 if wide && opc <= 1 && sub == 0 => {
            let args = format!("{}, {}", base(w.n()), base(w.m()));
            if alias && opc == 1 && w.d() == 31 {
                op("cmpp", args)
            } else {
                op(
                    if opc == 0 { "subp" } else { "subps" },
                    format!("{d}, {args}"),
                )
            }
        }
        6 if opc == 0 => {
            let name = match sub {
                2 => "udiv",
                3 => "sdiv",
                4 if wide => {
                    let mut args = format!("{}, {}", base(w.d()), base(w.n()));
                    if w.m() != 31 {
                        args.push_str(&format!(", {m}"))
                    }
                    return op("irg", args);
                }
                5 if wide => return op("gmi", format!("{d}, {}, {m}", base(w.n()))),
                8..=11 => {
                    if alias {
                        SHIFT[sub as usize - 8]
                    } else {
                        ["lslv", "lsrv", "asrv", "rorv"][sub as usize - 8]
                    }
                }
                12 if wide => return op("pacga", format!("{d}, {n}, {}", base(w.m()))),
                16..=23 if wide == (sub % 4 == 3) => {
                    let suffix = ["b", "h", "w", "x", "cb", "ch", "cw", "cx"][sub as usize - 16];
                    return op(
                        &format!("crc32{suffix}"),
                        format!(
                            "{}, {}, {m}",
                            reg(w.d(), false, false),
                            reg(w.n(), false, false)
                        ),
                    );
                }
                24..=27 => MINMAX[sub as usize - 24],
                _ => return None,
            };
            op(name, format!("{d}, {n}, {m}"))
        }
        _ => None,
    }
}
