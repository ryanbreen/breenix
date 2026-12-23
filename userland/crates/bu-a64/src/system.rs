//! Arm ARM, Branches, Exception Generating, and System Instructions.
use super::*;
use super::{control::CONTROL, sysops::OPERATIONS, sysregs::REGISTERS};

pub(super) fn branch(w: Word, pc: u64, o: Options) -> Option<Inst> {
    use BranchKind::*;
    let addr = |bits| pc.wrapping_add_signed(w.signed(5, bits) * 4);
    match w.bits(25, 6) {
        10 | 11 => {
            let dest = pc.wrapping_add_signed(w.signed(0, 26) * 4);
            if w.wide() {
                target("bl", "", dest, Some(Call))
            } else {
                target("b", "", dest, Some(Jump))
            }
        }
        26 => target(
            if w.bit(24) { "cbnz" } else { "cbz" },
            &format!("{}, ", reg(w.d(), w.wide(), false)),
            addr(19),
            Some(Conditional),
        ),
        27 => {
            let bit = w.bits(19, 5) + 32 * w.bits(31, 1);
            target(
                if w.bit(24) { "tbnz" } else { "tbz" },
                &format!("{}, #{bit}, ", reg(w.d(), w.wide(), false)),
                addr(14),
                Some(Conditional),
            )
        }
        42 if !w.wide() && !w.bit(24) => {
            let name = if w.bit(4) { "bc" } else { "b" };
            let i = w.bits(0, 4) as usize;
            let mut inst = target(
                &format!("{name}.{}", COND[i]),
                "",
                addr(19),
                Some(Conditional),
            )?;
            if !OTHER[i].is_empty() {
                for (j, alt) in OTHER[i].split(", ").enumerate() {
                    let sep = if j == 0 { "  // " } else { ", " };
                    inst.tokens
                        .push(Token::Text(Style::Comment, format!("{sep}{name}.{alt}")));
                }
            }
            Some(inst)
        }
        42 if w.wide() && !w.bit(24) => {
            let imm = w.bits(5, 16);
            let name = match (w.bits(21, 3), w.d()) {
                (0, 1) => "svc",
                (0, 2) => "hvc",
                (0, 3) => "smc",
                (1, 0) => "brk",
                (2, 0) => "hlt",
                (3, 0) => return op("tcancel", format!("#{imm}")),
                (5, 1) => "dcps1",
                (5, 2) => "dcps2",
                (5, 3) => "dcps3",
                _ => return None,
            };
            if imm == 0 && name.starts_with("dcps") {
                op(name, "")
            } else {
                op(name, format!("#0x{imm:x}"))
            }
        }
        42 if w.wide() && !w.bit(23) => system(w, o),
        43 if w.wide() && w.m() == 31 => {
            let rn = x(w.n());
            let k = w.bits(21, 4);
            match (k, w.bits(10, 6), w.d()) {
                (0, 0, 0) => op("br", rn),
                (1, 0, 0) => op("blr", rn),
                (2, 0, 0) => op("ret", if w.n() == 30 { "" } else { &rn }),
                (4, 0, 0) if w.n() == 31 => op("eret", ""),
                (5, 0, 0) if w.n() == 31 => op("drps", ""),
                (0..=1 | 8..=9, 2..=3, rt) if k >= 8 || rt == 31 => {
                    let prefix = if w.bit(21) { "blr" } else { "br" };
                    let key = if w.bit(10) { "ab" } else { "aa" };
                    if k >= 8 {
                        op(&format!("{prefix}{key}"), format!("{rn}, {}", base(rt)))
                    } else {
                        op(&format!("{prefix}{key}z"), rn)
                    }
                }
                (2 | 4, 2..=3, 31) if w.n() == 31 => op(
                    match (k, w.bit(10)) {
                        (2, false) => "retaa",
                        (2, true) => "retab",
                        (_, false) => "eretaa",
                        _ => "eretab",
                    },
                    "",
                ),
                _ => None,
            }
        }
        _ => None,
    }
}

fn spelling(line: &str) -> Option<Inst> {
    let (name, args) = line.split_once(' ').unwrap_or((line, ""));
    op(name, args)
}

fn system(w: Word, o: Options) -> Option<Inst> {
    let key = w.bits(5, 16) as u16;
    let pair = w.bit(22);
    let read = w.bit(21);
    let group = w.bits(19, 2);
    let rt = w.d();
    if pair && (group == 0 || group == 1 && read || rt % 2 == 1 && !(rt == 31 && group == 1)) {
        return None;
    }
    let mut regs = x(rt);
    if pair && rt != 31 && !(group == 1 && rt == 30) {
        regs.push_str(&format!(", {}", x(rt + 1)))
    }
    if group == 0 && !pair {
        if !read && rt == 31 {
            if (0x1900..0x1980).contains(&key)
                && key != 0x1928
                && (!o.aliases || CONTROL.binary_search_by_key(&key, |v| v.0).is_err())
            {
                return op("hint", format!("#0x{:x}", key - 0x1900));
            }
            if !o.aliases && matches!(key, 0x1984 | 0x19a4) {
                return op("dsb", format!("#0x{:02x}", w.bits(8, 4)));
            }
            if let Ok(i) = CONTROL.binary_search_by_key(&key, |v| v.0) {
                return spelling(CONTROL[i].1);
            }
        }
        match (read, key) {
            (false, 0x1880) => return op("wfet", regs),
            (false, 0x1881) => return op("wfit", regs),
            (true, 0x1983) => return op("tstart", regs),
            (true, 0x198b) => return op("ttest", regs),
            _ => {}
        }
    }
    let (op1, cn, cm, op2) = (w.bits(16, 3), w.bits(12, 4), w.bits(8, 4), w.bits(5, 3));
    if group == 1 && !pair {
        match w.0 & !31 {
            0xd50b7700 => return op("gcspushm", regs),
            0xd50b7740 => return op("gcsss1", regs),
            0xd52b7720 => return op("gcspopm", if rt == 31 { "" } else { &regs }),
            0xd52b7760 => return op("gcsss2", regs),
            _ => {}
        }
    }
    if group == 1 {
        if o.aliases && !read {
            if let Ok(i) = OPERATIONS.binary_search_by_key(&key, |v| v.0) {
                let line = OPERATIONS[i].1;
                if pair && line.starts_with("tlbi ") {
                    let mut body = line.replace("tlbi ", "tlbip ");
                    if !line.contains('@') && rt < 30 {
                        body.push_str(&format!(", {}", x(rt + 1)))
                    }
                    return spelling(&body.replace('@', &regs));
                }
                if !pair {
                    let mut body = line.replace('@', &regs);
                    if rt != 31 && body.starts_with("brb ") {
                        body.push_str(&format!("\t// unpredictable encoding (Rt!=31): #{rt}"))
                    }
                    return spelling(&body);
                }
            }
        }
        let mut args = format!("#{op1}, C{cn}, C{cm}, #{op2}");
        if read {
            return op("sysl", format!("{regs}, {args}"));
        }
        if rt != 31 {
            args.push_str(&format!(", {regs}"))
        }
        return op(if pair { "sysp" } else { "sys" }, args);
    }
    let mut note = "";
    let name = if let Ok(i) = REGISTERS.binary_search_by_key(&key, |v| v.0) {
        let (_, names, flags) = REGISTERS[i];
        if o.notes && flags & (1 << (read as u8)) != 0 {
            note = if read && flags != 3 {
                "  // note: reading from a write-only register"
            } else {
                "  // note: writing to a read-only register"
            }
        }
        names
            .split_once('|')
            .map_or(names, |(a, b)| if read { b } else { a })
            .to_owned()
    } else {
        format!("s{group}_{op1}_c{cn}_c{cm}_{op2}")
    };
    if read {
        op(
            if pair { "mrrs" } else { "mrs" },
            format!("{regs}, {name}{note}"),
        )
    } else {
        op(
            if pair { "msrr" } else { "msr" },
            format!("{name}, {regs}{note}"),
        )
    }
}
