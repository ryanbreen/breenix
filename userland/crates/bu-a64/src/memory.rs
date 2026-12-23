//! Arm ARM, Loads and Stores, including atomics and Advanced SIMD structures.
use super::*;

const SUFFIX: [&str; 4] = ["b", "h", "", ""];
const ORDER: [&str; 4] = ["", "l", "a", "al"];
const LANE: [&str; 5] = ["b", "h", "s", "d", "q"];

pub(super) fn load_store(w: Word, pc: u64, o: Options) -> Option<Inst> {
    let size = w.bits(30, 2) as usize;
    let vector = w.bit(26);
    let opc = w.bits(22, 2) as usize;
    let mode = w.bits(10, 2);
    match w.bits(28, 2) {
        0 if vector && !w.wide() => structure(w),
        0 if !vector && !w.bit(24) => exclusive(w, size),
        0 => None,
        1 if !w.bit(24) => {
            let (name, arg) = match (vector, size) {
                (true, 3) => return None,
                (true, _) => ("ldr", format!("{}{}", LANE[size + 2], w.d())),
                (_, 3) => ("prfm", prefetch(w.d())),
                (_, 2) => ("ldrsw", x(w.d())),
                _ => ("ldr", reg(w.d(), size == 1, false)),
            };
            target(
                name,
                &format!("{arg}, "),
                pc.wrapping_add_signed(w.signed(5, 19) * 4),
                None,
            )
        }
        1 if !w.bit(21) && mode == 1 && size == 0 => mops(w, opc),
        1 if !w.bit(21) && mode == if vector { 2 } else { 0 } => single(w, size, opc, true),
        1 if !vector && !w.bit(21) && opc < 2 && mode == 2 && w.bits(13, 3) == 0 => {
            let wide = w.bit(30);
            let r = |n| reg(n, wide, false);
            let delta = if wide { 16 } else { 8 };
            let mem = if w.bit(12) {
                address(w, 0, 0)
            } else if opc == 0 {
                address(w, 3, -delta)
            } else {
                address(w, 1, delta)
            };
            op(
                if opc == 0 { "stilp" } else { "ldiapp" },
                format!("{}, {}, {mem}", r(w.d()), r(w.m())),
            )
        }
        1 if !vector && w.bit(21) && size < 2 => pair_atomic(w, opc),
        1 if w.bit(21) && size == 3 && !vector => {
            let off = w.signed(12, 9) * 16;
            let (name, rt) = if mode == 0 {
                if off != 0 && opc != 1 {
                    return None;
                }
                (["stzgm", "ldg", "stgm", "ldgm"][opc], x(w.d()))
            } else {
                (["stg", "stzg", "st2g", "stz2g"][opc], base(w.d()))
            };
            op(name, format!("{rt}, {}", address(w, mode, off)))
        }
        1 => None,
        2 if size < 3 => {
            let load = w.bit(22);
            let mode = w.bits(23, 2);
            let special = size == 1 && !vector;
            if special
                && (mode == 0
                    || load
                        && (w.d() == w.a()
                            || mode % 2 == 1 && w.n() != 31 && (w.n() == w.d() || w.n() == w.a())))
            {
                return None;
            }
            let name = match (load, special, mode) {
                (false, true, _) => "stgp",
                (true, true, _) => "ldpsw",
                (false, _, 0) => "stnp",
                (true, _, 0) => "ldnp",
                (true, _, _) => "ldp",
                _ => "stp",
            };
            let r = |n| {
                if vector {
                    format!("{}{n}", LANE[size + 2])
                } else {
                    reg(n, size != 0, false)
                }
            };
            let shift = if vector {
                size + 2
            } else if special && !load {
                4
            } else if size == 2 {
                3
            } else {
                2
            };
            let mem = address(w, mode, w.signed(15, 7) << shift);
            op(name, format!("{}, {}, {mem}", r(w.d()), r(w.a())))
        }
        2 => None,
        _ if !w.bit(24) && w.bit(21) && mode == 0 && !vector => atomic(w, size, o.aliases),
        _ if !w.bit(24) && w.bit(21) && mode % 2 == 1 && size == 3 && !vector => {
            let off = (w.bits(12, 9) as i64 - 512 * i64::from(w.bit(22))) * 8;
            let mut mem = address(w, 0, off);
            if mode == 3 {
                mem.push('!')
            }
            op(
                if w.bit(23) { "ldrab" } else { "ldraa" },
                format!("{}, {mem}", x(w.d())),
            )
        }
        _ => single(w, size, opc, false),
    }
}

fn address(w: Word, mode: u32, offset: i64) -> String {
    let b = base(w.n());
    match mode {
        1 => format!("[{b}], #{offset}"),
        3 => format!("[{b}, #{offset}]!"),
        _ if offset == 0 => format!("[{b}]"),
        _ => format!("[{b}, #{offset}]"),
    }
}

fn prefetch(t: u32) -> String {
    if t >= 24 {
        return format!("#0x{t:02x}");
    }
    let kind = ["pld", "pli", "pst"][(t >> 3) as usize];
    let level = ["l1", "l2", "l3", "slc"][((t >> 1) & 3) as usize];
    format!("{kind}{level}{}", if t & 1 == 0 { "keep" } else { "strm" })
}

fn single(w: Word, size: usize, opc: usize, acquire: bool) -> Option<Inst> {
    let vector = w.bit(26);
    let mode = w.bits(10, 2);
    let unsigned = w.bit(24) && !acquire;
    let indexed = !unsigned && w.bit(21);
    if indexed && mode != 2 {
        return None;
    }
    let pre = !vector && size == 3 && opc == 2;
    if pre && (acquire || !unsigned && !indexed && mode != 0) {
        return None;
    }
    let load = if vector { w.bit(22) } else { opc != 0 };
    let shift = if vector && opc >= 2 { 4 } else { size };
    let (rt, suffix) = if vector {
        if (opc >= 2 && size != 0) || (!unsigned && !indexed && !acquire && mode == 2) {
            return None;
        }
        (format!("{}{}", LANE[shift], w.d()), "")
    } else if pre {
        (prefetch(w.d()), "")
    } else {
        if size >= 2 && opc == 3 {
            return None;
        }
        let suffix = if opc >= 2 {
            ["sb", "sh", "sw", ""][size]
        } else {
            SUFFIX[size]
        };
        (reg(w.d(), size == 3 || opc == 2, false), suffix)
    };
    let root = if acquire {
        if load {
            "ldapur"
        } else {
            "stlur"
        }
    } else if pre {
        if unsigned || indexed {
            "prfm"
        } else {
            "prfum"
        }
    } else if !unsigned && !indexed && mode == 0 {
        if load {
            "ldur"
        } else {
            "stur"
        }
    } else if !unsigned && !indexed && mode == 2 {
        if load {
            "ldtr"
        } else {
            "sttr"
        }
    } else if load {
        "ldr"
    } else {
        "str"
    };
    let mem = if unsigned {
        address(w, 0, (w.bits(10, 12) as i64) << shift)
    } else if indexed {
        let ext = w.bits(13, 3) as usize;
        if ext & 2 == 0 {
            return None;
        }
        let b = base(w.n());
        if pre && w.d() >= 24 {
            let val = (w.bits(15, 1) << 5) | (w.bits(12, 2) << 3) | w.bits(0, 3);
            let arg = match val {
                0 => "pldkeep".into(),
                1 => "pstkeep".into(),
                4 => "pldstrm".into(),
                5 => "pststrm".into(),
                _ => format!("#{val}"),
            };
            return op("rprfm", format!("{arg}, {}, [{b}]", x(w.m())));
        }
        let mut arg = reg(w.m(), ext & 1 != 0, false);
        if ext != 3 || w.bit(12) {
            arg.push_str(", ");
            arg.push_str(if ext == 3 { "lsl" } else { integer::EXT[ext] });
            if w.bit(12) {
                arg.push_str(&format!(" #{shift}"))
            }
        }
        format!("[{b}, {arg}]")
    } else {
        address(w, mode, w.signed(12, 9))
    };
    op(&format!("{root}{suffix}"), format!("{rt}, {mem}"))
}

fn exclusive(w: Word, size: usize) -> Option<Inst> {
    let b = base(w.n());
    let ordered = w.bit(23);
    let load = w.bit(22);
    let pair = w.bit(21);
    let alt = w.bit(15);
    let suffix = SUFFIX[size];
    let r = |n| reg(n, size == 3, false);
    if pair && (ordered || size < 2) {
        if w.a() != 31 {
            return None;
        }
        let order = ORDER[load as usize * 2 + alt as usize];
        if ordered {
            return op(
                &format!("cas{order}{suffix}"),
                format!("{}, {}, [{b}]", r(w.m()), r(w.d())),
            );
        }
        if w.m() % 2 != 0 || w.d() % 2 != 0 {
            return None;
        }
        let p = |n| {
            format!(
                "{}, {}",
                reg(n, size == 1, false),
                reg(n + 1, size == 1, false)
            )
        };
        return op(
            &format!("casp{order}"),
            format!("{}, {}, [{b}]", p(w.m()), p(w.d())),
        );
    }
    // The reference accepts an alternate Rs field for LDAR and LDARB.
    if ordered && load && alt && (w.a() != 31 || !(w.m() == 31 || w.m() == 15 && size != 1)) {
        return None;
    }
    let root = match (ordered, load, alt) {
        (true, true, true) => "ldar",
        (true, true, false) => "ldlar",
        (true, false, true) => "stlr",
        (true, false, false) => "stllr",
        (false, true, true) => "ldax",
        (false, true, false) => "ldx",
        (false, false, true) => "stlx",
        (false, false, false) => "stx",
    };
    let mut args = Vec::new();
    if !ordered && !load {
        args.push(reg(w.m(), false, false))
    }
    args.push(r(w.d()));
    if pair {
        args.push(r(w.a()))
    }
    args.push(format!("[{b}]"));
    let form = if ordered {
        ""
    } else if pair {
        "p"
    } else {
        "r"
    };
    op(&format!("{root}{form}{suffix}"), args.join(", "))
}

fn pair_atomic(w: Word, opc: usize) -> Option<Inst> {
    let b = base(w.n());
    let order = ORDER[opc];
    let safe = if w.bit(30) { "s" } else { "" };
    let code = w.bits(10, 6);
    if code == 2 || code == 3 {
        let cas = format!("rcw{safe}cas");
        if code == 2 {
            return op(
                &format!("{cas}{order}"),
                format!("{}, {}, [{b}]", x(w.m()), x(w.d())),
            );
        }
        if w.m() % 2 != 0 || w.d() % 2 != 0 {
            return None;
        }
        return op(
            &format!("{cas}p{order}"),
            format!(
                "{}, {}, {}, {}, [{b}]",
                x(w.m()),
                x(w.m() + 1),
                x(w.d()),
                x(w.d() + 1)
            ),
        );
    }
    let root = match code {
        4 if !w.bit(30) => "ldclrp".to_string(),
        12 if !w.bit(30) => "ldsetp".to_string(),
        32 if !w.bit(30) => "swpp".to_string(),
        36 => format!("rcw{safe}clrp"),
        40 => format!("rcw{safe}swpp"),
        44 => format!("rcw{safe}setp"),
        _ => return None,
    };
    op(
        &format!("{root}{order}"),
        format!("{}, {}, [{b}]", x(w.d()), x(w.m())),
    )
}

fn atomic(w: Word, size: usize, alias: bool) -> Option<Inst> {
    let code = w.bits(12, 4) as usize;
    let order = w.bits(22, 2) as usize;
    let b = base(w.n());
    let suffix = SUFFIX[size];
    if code == 12 && order == 2 && w.m() == 31 {
        return op(
            &format!("ldapr{suffix}"),
            format!("{}, [{b}]", reg(w.d(), size == 3, false)),
        );
    }
    if size == 3 && order == 0 && code >= 9 {
        let args = format!("{}, [{b}]", x(w.d()));
        return match code {
            9 | 13 if w.m() == 31 => op(if code == 9 { "st64b" } else { "ld64b" }, args),
            10 | 11 => op(
                if code == 10 { "st64bv0" } else { "st64bv" },
                format!("{}, {args}", x(w.m())),
            ),
            _ => None,
        };
    }
    if size < 2 && (9..=11).contains(&code) {
        let root = if size == 0 { "rcw" } else { "rcws" };
        return op(
            &format!("{root}{}{}", ["clr", "swp", "set"][code - 9], ORDER[order]),
            format!("{}, {}, [{b}]", x(w.m()), x(w.d())),
        );
    }
    let action = [
        "add", "clr", "eor", "set", "smax", "smin", "umax", "umin", "swp",
    ]
    .get(code)?;
    let store = alias && code != 8 && order < 2 && w.d() == 31;
    let prefix = if code == 8 {
        ""
    } else if store {
        "st"
    } else {
        "ld"
    };
    let mut args = reg(w.m(), size == 3, false);
    if !store {
        args.push_str(&format!(", {}", reg(w.d(), size == 3, false)))
    }
    op(
        &format!("{prefix}{action}{}{suffix}", ORDER[order]),
        format!("{args}, [{b}]"),
    )
}

fn mops(w: Word, opc: usize) -> Option<Inst> {
    let (d, n, m) = (w.d(), w.n(), w.m());
    if d == 31 || n == 31 || d == n || n == m || m == d {
        return None;
    }
    if opc != 3 && m == 31 {
        return None;
    }
    let name = mops_name(w, mops_stage(w))?;
    if opc == 3 {
        op(&name, format!("[x{d}]!, x{n}!, {}", x(m)))
    } else {
        op(&name, format!("[x{d}]!, [x{m}]!, x{n}!"))
    }
}

fn mops_stage(w: Word) -> u32 {
    if w.bits(22, 2) == 3 {
        w.bits(14, 2)
    } else {
        w.bits(22, 2)
    }
}

fn mops_name(w: Word, stage: u32) -> Option<String> {
    let phase = ["p", "m", "e"].get(stage as usize)?;
    let flags = w.bits(12, 4) as usize;
    if w.bits(22, 2) == 3 {
        let tag = if w.bit(26) { "g" } else { "" };
        let opts = ["", "t", "n", "tn"][flags & 3];
        Some(format!("set{tag}{phase}{opts}"))
    } else {
        let forward = if w.bit(26) { "" } else { "f" };
        let t = ["", "wt", "rt", "t"][flags & 3];
        let nt = ["", "wn", "rn", "n"][flags >> 2];
        Some(format!("cpy{forward}{phase}{t}{nt}"))
    }
}

// Objdump checks prologue, main, and epilogue instructions as a sequence.
// Only a pending MOPS diagnostic needs context across decode calls.
pub(super) fn sequence_note(w: Word, pc: u64, inst: Option<&mut Inst>) {
    use std::cell::Cell;
    thread_local! {
        static PENDING: Cell<Option<(u64, Word)>> = const { Cell::new(None) };
    }
    let prev = PENDING
        .take()
        .filter(|(addr, _)| *addr == pc)
        .map(|(_, w)| w);
    // A raw encoding does not consume the pending sequence diagnostic.
    let Some(inst) = inst else {
        if let Some(p) = prev {
            PENDING.set(Some((pc.wrapping_add(4), p)))
        }
        return;
    };
    let is_mops = w.0 & 0xfb200c00 == 0x19000400;
    let phase = if is_mops { mops_stage(w) } else { 3 };
    let comment = |s: String| Token::Text(Style::Comment, s);
    let mut operand = None;
    let message = if let Some(p) = prev {
        let last = mops_stage(p);
        if phase < 2 {
            PENDING.set(Some((pc.wrapping_add(4), w)))
        }
        let expected = mops_name(p, last + 1).unwrap_or_default();
        if phase == 0 {
            "instruction opens new dependency sequence without ending previous one".to_owned()
        } else if !is_mops || mops_name(w, phase).as_deref() != Some(&expected) {
            let before = mops_name(p, last).unwrap_or_default();
            format!("expected `{expected}' after previous `{before}'")
        } else {
            let set = w.bits(22, 2) == 3;
            let (kind, i) = if w.d() != p.d() {
                ("destination", 1)
            } else if !set && w.m() != p.m() {
                ("source", 2)
            } else if w.n() != p.n() {
                ("size", if set { 2 } else { 3 })
            } else {
                return;
            };
            operand = Some(i);
            format!("{kind} register differs from preceding instruction")
        }
    } else if phase == 1 || phase == 2 {
        let name = mops_name(w, phase).unwrap_or_default();
        let prior = mops_name(w, phase - 1).unwrap_or_default();
        format!("this `{name}' should have an immediately preceding `{prior}'")
    } else {
        if phase == 0 {
            PENDING.set(Some((pc.wrapping_add(4), w)))
        }
        return;
    };
    inst.tokens.push(comment("  // note: ".into()));
    inst.tokens.push(comment(message));
    if let Some(i) = operand {
        inst.tokens.push(comment(format!(" at operand {i}")))
    }
}

pub(super) fn list(start: u32, count: u32, shape: &str) -> String {
    if count == 1 {
        format!("{{v{start}.{shape}}}")
    } else {
        format!("{{v{start}.{shape}-v{}.{shape}}}", (start + count - 1) % 32)
    }
}

fn structure(w: Word) -> Option<Inst> {
    let q = w.bits(30, 1);
    let post = w.bit(23);
    if w.0 & 0xbfbffc00 == 0x0d018400 {
        return op(
            if w.bit(22) { "ldap1" } else { "stl1" },
            format!("{{v{}.d}}[{q}], [{}]", w.d(), base(w.n())),
        );
    }
    if !post && w.m() != 0 {
        return None;
    }
    let size = w.bits(10, 2);
    let root = if w.bit(22) { "ld" } else { "st" };
    let shape = |s: u32| format!("{}{}", (8 << q) >> s, LANE[s as usize]);
    let (count, form, regs, bytes) = if !w.bit(24) {
        if w.bit(21) {
            return None;
        }
        let (n, k) = match w.bits(12, 4) {
            0 => (4, 4),
            2 => (4, 1),
            4 => (3, 3),
            6 => (3, 1),
            7 => (1, 1),
            8 => (2, 2),
            10 => (2, 1),
            _ => return None,
        };
        if q == 0 && size == 3 && k != 1 {
            return None;
        }
        (n, k.to_string(), list(w.d(), n, &shape(size)), 8 << q)
    } else {
        let n = 1 + w.bits(21, 1) + 2 * w.bits(13, 1);
        let scale = w.bits(14, 2);
        if scale == 3 {
            if w.bit(12) || !w.bit(22) {
                return None;
            }
            (n, format!("{n}r"), list(w.d(), n, &shape(size)), 1 << size)
        } else {
            let scale = if scale == 2 && size == 1 { 3 } else { scale };
            let lane = (q << 3) | w.bits(10, 3);
            if (scale == 1 && size % 2 == 1)
                || (scale == 2 && size != 0)
                || (scale == 3 && w.bit(12))
            {
                return None;
            }
            let regs = list(w.d(), n, LANE[scale as usize]);
            (
                n,
                n.to_string(),
                format!("{regs}[{}]", lane >> scale),
                1 << scale,
            )
        }
    };
    let mut args = format!("{regs}, [{}]", base(w.n()));
    if post {
        let offset = if w.m() == 31 {
            format!("#{}", bytes * count)
        } else {
            x(w.m())
        };
        args.push_str(&format!(", {offset}"))
    }
    op(&format!("{root}{form}"), args)
}
