//! A64 instruction decoding for objdump's disassembly.
//! Encoding fields and allocation tables follow the Arm ARM, A64 instruction set.
//! Operand spellings and color boundaries follow observations of objdump 2.44.
#![forbid(unsafe_code)]

mod control;
mod indexed;
mod integer;
mod memory;
mod narrow;
mod simd;
mod sve;
mod sysops;
mod sysregs;
mod system;
#[cfg(test)]
mod tests;
mod unary;
mod vector;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
    Text,
    Mnemonic,
    SubMnemonic,
    Register,
    Immediate,
    Address,
    Symbol,
    Comment,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Token {
    Text(Style, String),
    /// The caller resolves the address and supplies any symbol annotation.
    Target(u64),
}

#[derive(Clone, Copy, Debug)]
pub struct Options {
    /// Prefer the assembly aliases enabled by default in objdump.
    pub aliases: bool,
    /// Include the additional diagnostics requested by -M notes.
    pub notes: bool,
}

#[derive(Clone, Debug)]
pub struct Inst {
    /// Everything after the encoding column and its tab.
    pub tokens: Vec<Token>,
    /// Direct branch destination, excluding data references.
    pub branch: Option<Branch>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Branch {
    pub target: u64,
    pub kind: BranchKind,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BranchKind {
    Jump,
    Conditional,
    Call,
}

#[derive(Clone, Copy)]
struct Word(u32);
impl Word {
    fn bits(self, lo: u32, len: u32) -> u32 {
        (self.0 >> lo) & ((1 << len) - 1)
    }
    fn bit(self, i: u32) -> bool {
        self.bits(i, 1) != 0
    }
    fn signed(self, lo: u32, len: u32) -> i64 {
        ((self.0 << (32 - lo - len)) as i32 >> (32 - len)) as i64
    }
    fn d(self) -> u32 {
        self.bits(0, 5)
    }
    fn n(self) -> u32 {
        self.bits(5, 5)
    }
    fn m(self) -> u32 {
        self.bits(16, 5)
    }
    fn a(self) -> u32 {
        self.bits(10, 5)
    }
    fn wide(self) -> bool {
        self.bit(31)
    }
}

fn reg(n: u32, wide: bool, sp: bool) -> String {
    if n == 31 && sp {
        return if wide { "sp" } else { "wsp" }.into();
    }
    let p = if wide { 'x' } else { 'w' };
    if n == 31 {
        format!("{p}zr")
    } else {
        format!("{p}{n}")
    }
}
fn x(n: u32) -> String {
    reg(n, true, false)
}
fn base(n: u32) -> String {
    reg(n, true, true)
}

fn op(name: &str, args: impl AsRef<str>) -> Option<Inst> {
    let mut tokens = vec![Token::Text(Style::Mnemonic, name.into())];
    let mut rest = args.as_ref();
    if !rest.is_empty() {
        tokens.push(Token::Text(Style::Text, "\t".into()));
    }
    // Only the operand grammar is scanned. Comments and addresses stay separate.
    while !rest.is_empty() {
        if rest.starts_with("\t//") || rest.starts_with("  //") {
            tokens.push(Token::Text(Style::Comment, rest.into()));
            break;
        }
        let sep = |c: char| " ,[]{}!\t".contains(c);
        let (end, style) = if rest.starts_with(sep) || rest.starts_with('-') {
            (1, Style::Text)
        } else {
            let end = rest
                .find(|c| sep(c) || (c == '-' && rest.starts_with('v')))
                .unwrap_or(rest.len());
            let part = &rest[..end];
            let style = if part.starts_with('#') || part.starts_with(|c: char| c.is_ascii_digit()) {
                Style::Immediate
            } else if matches!(
                name,
                "msr"
                    | "mrs"
                    | "tlbi"
                    | "at"
                    | "ic"
                    | "dc"
                    | "sys"
                    | "sysl"
                    | "sysp"
                    | "tlbip"
                    | "msrr"
                    | "mrrs"
                    | "dvp"
                    | "cfp"
                    | "cosp"
                    | "cpp"
                    | "rprfm"
            ) || part.starts_with(['x', 'w'])
                || matches!(part, "sp" | "wsp")
                || (part.starts_with(['s', 'h', 'b', 'q', 'd', 'v', 'z', 'p'])
                    && part.as_bytes().get(1).is_some_and(u8::is_ascii_digit))
            {
                Style::Register
            } else {
                Style::SubMnemonic
            };
            (
                if name == "mov" && part.starts_with("#0x") {
                    rest.find('\t').unwrap_or(end)
                } else {
                    end
                },
                style,
            )
        };
        tokens.push(Token::Text(style, rest[..end].into()));
        rest = &rest[end..];
    }
    Some(Inst {
        tokens,
        branch: None,
    })
}

fn target(name: &str, prefix: &str, addr: u64, kind: Option<BranchKind>) -> Option<Inst> {
    let mut inst = op(name, prefix)?;
    if prefix.is_empty() {
        inst.tokens.push(Token::Text(Style::Text, "\t".into()))
    }
    inst.tokens.push(Token::Target(addr));
    inst.branch = kind.map(|kind| Branch { target: addr, kind });
    Some(inst)
}

// Arm ARM, ConditionHolds. The alternate names are printed even with no-aliases.
const COND: [&str; 16] = [
    "eq", "ne", "cs", "cc", "mi", "pl", "vs", "vc", "hi", "ls", "ge", "lt", "gt", "le", "al", "nv",
];
const OTHER: [&str; 16] = [
    "none",
    "any",
    "hs, nlast",
    "lo, ul, last",
    "first",
    "nfrst",
    "",
    "",
    "pmore",
    "plast",
    "tcont",
    "tstop",
    "",
    "",
    "",
    "",
];
fn condition(i: u32) -> String {
    let i = (i & 15) as usize;
    let c = COND[i];
    if OTHER[i].is_empty() {
        c.into()
    } else {
        format!("{c}\t// {c} = {}", OTHER[i])
    }
}

// Arm ARM, top-level encoding groups. Leave SME and most of SVE to the caller.
fn classify(w: Word, pc: u64, o: Options) -> Option<Option<Inst>> {
    Some(match w.bits(25, 4) {
        0 if w.wide() => return None,
        _ if matches!(
            w.0,
            0xd503427f | 0xd503437f | 0xd503447f | 0xd503457f | 0xd503467f | 0xd503477f
        ) =>
        {
            return None
        }
        0 if w.bits(21, 11) == 1 => Some(unallocated(w.0, " ; NYI")),
        0 if w.0 < 65536 => op("udf", format!("#{}", w.0)),
        0 | 1 | 3 => None,
        2 => return sve::decode(w).map(Some),
        8 | 9 => integer::immediate(w, pc, o.aliases),
        5 | 13 => integer::register(w, o.aliases),
        10 | 11 => system::branch(w, pc, o),
        4 | 6 | 12 | 14 => memory::load_store(w, pc, o),
        _ => simd::decode(w, o.aliases),
    })
}

/// Returns None for classes outside this decoder. For MOPS sequence notes,
/// decode consecutive instructions in address order on one thread.
pub fn decode(word: u32, pc: u64, options: Options) -> Option<Inst> {
    let w = Word(word);
    let mut result = classify(w, pc, options);
    if options.notes {
        memory::sequence_note(w, pc, result.as_mut().and_then(Option::as_mut))
    }
    result.map(|inst| inst.unwrap_or_else(|| unallocated(word, " ; undefined")))
}

fn unallocated(word: u32, comment: &str) -> Inst {
    Inst {
        branch: None,
        tokens: vec![
            Token::Text(Style::Mnemonic, ".inst\t".into()),
            Token::Text(Style::Immediate, format!("0x{word:08x}")),
            Token::Text(Style::Comment, comment.into()),
        ],
    }
}

/// UDF or unallocated in a covered encoding group.
pub fn undefined(word: u32) -> bool {
    word < 65536
        || matches!(
            classify(
                Word(word),
                0,
                Options {
                    aliases: false,
                    notes: false
                }
            ),
            Some(None)
        )
}
