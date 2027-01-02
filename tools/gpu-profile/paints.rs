//! The fragment programs of `PAINT`, of clips, and of the two pipelines that go with them, for VirGL.
//!
//! What they compute is BreenGL's definition of one pixel (`docs/stream.md` there, and `crates/libgfx-ref/src/paint.rs`),
//! and the instructions are those of the TGSI documentation. Channels and texel places are floats that hold whole numbers
//! below 2^24, so that their sums and products are exact, whatever a device does with the order of others.
//!
//! `paints DIRECTORY` writes them: one program for each source of a paint, two pipelines, and the two ends of a program of
//! the catalog where clips hold, which `encode.rs` joins to it.
//!
//! The constants of a paint, four floats each (`encode.rs` fills them in):
//! 0, 1: the rows of the matrix from a pixel to the shape, and the shape's scale across and down in `w`; 2: its box;
//! 3, 4: its radii; 5 to 7: the box and the radii of the hole; 8: how many clips hold, 255, 1/2, and 1/255; 9: 1/256, 1,
//! the first constant of the clips, and 128; 10, 11: the source's matrix, and 5 in `w`; 12: its color; 13: its four numbers; 14: taps,
//! count, opacity, and whether there is a hole; 15: blend mode, and whether it repeats, takes the nearest texel, and has
//! no alpha; 16: 1 for red and 2 for alpha, and whether it is inside, down, and opaque; from 17 on stops, two
//! constants each, or weights. A clip has five constants, laid out as 0 to 4 are.
//!
//! A line is an instruction. Names in small letters are registers, and numbers are immediates.

use std::collections::HashMap;
use std::fmt::Write;

/// Registers of the ends that are joined to another program begin here, after all of the catalog's.
const ENDS: usize = 130;
const INDEXED: u32 = 17 + 128 + 40;

struct Asm {
    first: usize,
    temps: HashMap<String, usize>,
    immediates: Vec<u32>,
    body: String,
    tokens: u32,
}

impl Asm {
    fn new(first: usize) -> Self {
        Asm { first, temps: HashMap::new(), immediates: Vec::new(), body: String::new(), tokens: 0 }
    }
    /// The registers that were named.
    fn range(&self) -> String {
        format!("DCL TEMP[{}..{}]", self.first, self.first + self.temps.len() - 1)
    }
    fn operand(&mut self, text: &str, destination: bool) -> String {
        if let Some(rest) = text.strip_prefix('-').filter(|r| !r.starts_with(|c: char| c.is_ascii_digit())) {
            return format!("-{}", self.operand(rest, destination));
        }
        if let Some(rest) = text.strip_prefix('|') {
            return format!("|{}|", self.operand(rest.trim_end_matches('|'), destination));
        }
        if text.starts_with(|c: char| c.is_ascii_digit() || c == '-') {
            let bits = text.parse::<f32>().unwrap_or_else(|_| panic!("the number {text}")).to_bits();
            let at = self.immediates.iter().position(|&v| v == bits).unwrap_or_else(|| {
                self.immediates.push(bits);
                self.immediates.len() - 1
            });
            let part = ["xxxx", "yyyy", "zzzz", "wwww"][at % 4];
            return format!("IMM[{}].{part}", at / 4);
        }
        // The place of the parts is after the last bracket: an index has a point of its own.
        let bracket = text.rfind(']').map_or(0, |at| at + 1);
        let (name, parts) = match text[bracket..].find('.') {
            Some(dot) => (&text[..bracket + dot], Some(&text[bracket + dot + 1..])),
            None => (text, None),
        };
        let name = if name.starts_with(|c: char| c.is_ascii_lowercase()) {
            let next = self.first + self.temps.len();
            format!("TEMP[{}]", self.temps.entry(name.to_string()).or_insert(next))
        } else {
            name.to_string()
        };
        match parts {
            None => name,
            Some(parts) if destination => format!("{name}.{parts}"),
            Some(parts) => {
                let last = parts.chars().last().unwrap();
                format!("{name}.{parts}{}", last.to_string().repeat(4 - parts.len()))
            }
        }
    }
    fn add(&mut self, text: &str) {
        for line in text.lines().map(|l| l.split("//").next().unwrap().trim()).filter(|l| !l.is_empty()) {
            let (op, rest) = line.split_once(' ').unwrap_or((line, ""));
            let mut out = String::from(op);
            let mut operands = 0;
            for (i, part) in rest.split(',').map(str::trim).filter(|p| !p.is_empty()).enumerate() {
                let text = if part == "2D" || part.starts_with("SAMP") { part.to_string() } else { self.operand(part, i == 0 && op != "IF") };
                write!(out, "{} {text}", if i == 0 { "" } else { "," }).unwrap();
                operands += 1 + u32::from(part.contains("ADDR"));
            }
            writeln!(self.body, "{out}").unwrap();
            // Its own token, and one that a jump or a texture takes.
            self.tokens += 2 + operands;
        }
    }
    fn finish(self, constants: u32, samplers: u32) -> (String, u32) {
        let mut text = String::from("FRAG\nDCL IN[0], POSITION, LINEAR\nDCL OUT[0], COLOR\n");
        for i in 0..samplers { writeln!(text, "DCL SAMP[{i}]").unwrap(); }
        for i in 0..samplers { writeln!(text, "DCL SVIEW[{i}], 2D, FLOAT").unwrap(); }
        writeln!(text, "DCL CONST[0..{}]\n{}\nDCL ADDR[0]", constants - 1, self.range()).unwrap();
        for (i, v) in self.immediates.chunks(4).enumerate() {
            let at = |i: usize| v.get(i).copied().unwrap_or(0);
            writeln!(text, "IMM[{i}] UINT32 {{{}, {}, {}, {}}}", at(0), at(1), at(2), at(3)).unwrap();
        }
        text.push_str(&self.body);
        text.push_str("END\n");
        let tokens = 2 + 4 + 3 + samplers * 5 + 2 + 2 + 2 + 5 * self.immediates.len().div_ceil(4) as u32 + self.tokens + 1;
        (text, tokens)
    }
}

/// `to` = `from` / 255, rounded, for whole numbers up to 255 x 255.
fn div255(to: &str, from: &str) -> String {
    format!("
        ADD {to}, {from}, 128
        MUL tq, {to}, 0.00390625
        FLR tq, tq
        ADD {to}, {to}, tq
        MUL {to}, {to}, 0.00390625
        FLR {to}, {to}
    ")
}

/// `to.xy`: where the middle of the pixel, moved to `at`, is by two rows of a matrix.
fn place(to: &str, at: &str, row0: &str, row1: &str) -> String {
    format!("
        MUL pa.xy, {row0}.xy, {at}.xy
        ADD {to}.x, pa.x, pa.y
        ADD {to}.x, {to}.x, {row0}.z
        MUL pa.xy, {row1}.xy, {at}.xy
        ADD {to}.y, pa.x, pa.y
        ADD {to}.y, {to}.y, {row1}.z
    ")
}

/// How much of a pixel at `uv` a box with round corners has: `cover.x`, from 0 to 1. The numbers 0, 1, and 1/2 are where
/// `n` says, because a part that is joined to another program has no immediates.
fn boxed(b: &str, first: &str, second: &str, sx: &str, sy: &str, n: [&str; 3]) -> String {
    let [zero, one, half] = n;
    let mut text = format!("
        ADD e.xy, uv.xy, -{b}.xy
        ADD e.zw, {b}.zzzw, -uv.xxxy
        MUL e.xz, e, {sx}
        MUL e.yw, e, {sy}
        ADD_SAT e, e, {half}
        ADD e.xy, e.xy, e.zw
        ADD e.xy, e, -{one}
        MAX e.xy, e, {zero}
        MUL cover.x, e.x, e.y
        MOV rx.xy, {first}.xz
        MOV rx.zw, {second}.xxxz
        MOV ry.xy, {first}.yw
        MOV ry.zw, {second}.yyyw
        ADD e.xw, {b}.x, rx
        ADD dx.xw, e, -uv.x
        ADD e.yz, {b}.z, -rx
        ADD dx.yz, uv.x, -e
        ADD e.xy, {b}.y, ry
        ADD dy.xy, e, -uv.y
        ADD e.zw, {b}.w, -ry
        ADD dy.zw, uv.y, -e
        MIN e, dx, dy
        MIN in, rx, ry
        MIN in, in, e
        SLT in, {zero}, in
    ");
    for c in ["x", "y", "z", "w"] {
        write!(text, "
            IF in.{c}
            DIV e.x, dx.{c}, rx.{c}
            DIV e.y, dy.{c}, ry.{c}
            MUL e.z, e.x, e.x
            MUL e.w, e.y, e.y
            ADD e.z, e.z, e.w
            SQRT k.x, e.z
            MUL e.z, rx.{c}, {sx}
            DIV e.x, e.x, e.z
            MUL e.z, ry.{c}, {sy}
            DIV e.y, e.y, e.z
            MUL e.x, e.x, e.x
            MUL e.y, e.y, e.y
            ADD e.x, e.x, e.y
            SQRT k.y, e.x
            ADD k.z, {one}, -k.x
            MUL k.z, k.z, k.x
            DIV k.z, k.z, k.y
            ADD_SAT k.z, k.z, {half}
            MIN cover.x, cover.x, k.z
            ENDIF
        ").unwrap();
    }
    text
}

/// What all the clips leave of a pixel: `left.x`, from 0 to 255.
fn clips() -> String {
    let (one, half) = ("CONST[9].y", "CONST[8].z");
    let shape = boxed("cb", "cr", "cs", "cm.w", "cn.w", ["zero.x", one, half]);
    let place = place("uv", "IN[0]", "cm", "cn");
    format!("
        ADD zero.x, {one}, -{one}
        MOV left.x, CONST[8].y
        MOV more.x, CONST[8].x
        MOV more.y, CONST[9].z
        BGNLOOP
        SLT more.z, more.x, {half}
        IF more.z
        BRK
        ENDIF
        ARL ADDR[0].x, more.y
        MOV cm, CONST[ADDR[0].x]
        MOV cn, CONST[ADDR[0].x+1]
        MOV cb, CONST[ADDR[0].x+2]
        MOV cr, CONST[ADDR[0].x+3]
        MOV cs, CONST[ADDR[0].x+4]
        {place}
        {shape}
        MUL cover.x, cover.x, CONST[8].y
        ADD cover.x, cover.x, {half}
        FLR cover.x, cover.x
        MUL left.x, left.x, cover.x
        ADD left.x, left.x, CONST[9].w
        MUL cover.x, left.x, CONST[9].x
        FLR cover.x, cover.x
        ADD left.x, left.x, cover.x
        MUL left.x, left.x, CONST[9].x
        FLR left.x, left.x
        ADD more.x, more.x, -{one}
        ADD more.y, more.y, CONST[10].w
        ENDLOOP
    ")
}

/// `old`: the pixel as it was, from the copy of the target.
fn old() -> &'static str {
    "
        ADD at, CONST[9].y, -CONST[9].y
        MOV at.xy, IN[0]
        F2I at, at
        TXF old, at, SAMP[1], 2D
        MUL old, old, CONST[8].y
        ADD old, old, CONST[8].z
        FLR old, old
    "
}

/// Put as much of `new` over `old` as the clips leave, and hand it out.
fn mixed() -> &'static str {
    "
        MUL new, new, left.x
        ADD left.y, CONST[8].y, -left.x
        MUL old, old, left.y
        ADD new, new, old
        ADD new, new, CONST[9].w
        MUL old, new, CONST[9].x
        FLR old, old
        ADD new, new, old
        MUL new, new, CONST[9].x
        FLR new, new
        MUL OUT[0], new, CONST[8].w
    "
}

const COLOR: &str = "MOV c, CONST[12]\n";

fn gradient(source: u32) -> String {
    let mut text = place("uv", "IN[0]", "CONST[10]", "CONST[11]");
    text += match source {
        1 => "MOV t.x, uv.x\n",
        2 => "
            MUL e.x, uv.x, uv.x
            MUL e.y, uv.y, uv.y
            ADD e.x, e.x, e.y
            SQRT t.x, e.x
        ",
        _ => "
            MOV e.xy, |uv|
            MAX e.z, e.x, e.y
            MIN e.w, e.x, e.y
            MAX e.z, e.z, 1e-30
            DIV t.y, e.w, e.z
            MUL t.z, t.y, t.y
            MUL t.w, t.z, -0.0018651521
            ADD t.w, t.w, 0.008379072
            MUL t.w, t.w, t.z
            ADD t.w, t.w, -0.018529838
            MUL t.w, t.w, t.z
            ADD t.w, t.w, 0.030802904
            MUL t.w, t.w, t.z
            ADD t.w, t.w, -0.052938566
            MUL t.w, t.w, t.z
            ADD t.w, t.w, 0.15915132
            MUL t.x, t.y, t.w
            SLT k.x, e.x, e.y
            IF k.x
            ADD t.x, 0.25, -t.x
            ENDIF
            SLT k.x, uv.x, 0
            IF k.x
            ADD t.x, 0.5, -t.x
            ENDIF
            SLT k.x, uv.y, 0
            IF k.x
            ADD t.x, 1, -t.x
            ENDIF
        ",
    };
    // The first stop that lies after it, by halves.
    text + "
        IF CONST[15].y
        FLR e.x, t.x
        ADD t.x, t.x, -e.x
        ENDIF
        MOV i.x, 0
        MOV i.y, CONST[14].y
        BGNLOOP
        SGE k.x, i.x, i.y
        IF k.x
        BRK
        ENDIF
        ADD i.z, i.x, i.y
        MUL i.z, i.z, 0.5
        FLR i.z, i.z
        ADD i.w, i.z, i.z
        ARL ADDR[0].x, i.w
        MOV e.x, CONST[ADDR[0].x+17].x
        SGE k.x, t.x, e.x
        IF k.x
        ADD i.x, i.z, 1
        ELSE
        MOV i.y, i.z
        ENDIF
        ENDLOOP
        IF i.x
        ADD i.w, i.x, i.x
        ARL ADDR[0].x, i.w
        MOV c, CONST[ADDR[0].x+16]
        SLT k.x, i.x, CONST[14].y
        IF k.x
        MOV e.x, CONST[ADDR[0].x+15].x
        MOV e.y, CONST[ADDR[0].x+17].y
        MOV d, CONST[ADDR[0].x+18]
        ADD e.x, t.x, -e.x
        MUL_SAT e.x, e.x, e.y
        ADD d, d, -c
        MUL d, d, e.x
        ADD c, c, d
        ADD c, c, 0.5
        FLR c, c
        ENDIF
        ELSE
        MOV c, CONST[18]
        ENDIF
    "
}

/// Read the texel of the whole numbers `from.PARTS` into `to`, as bytes.
fn texel(to: &str, from: &str) -> String {
    format!("
        MOV at, 0
        MOV at.xy, {from}
        F2I at, at
        TXF {to}, at, SAMP[0], 2D
        MUL {to}, {to}, 255
        ADD {to}, {to}, 0.5
        FLR {to}, {to}
    ")
}

fn picture() -> String {
    let (corner, a, b, c, d) = (texel("c", "x.xy"), texel("ta", "x.xy"), texel("tb", "x.zy"), texel("tc", "x.xw"), texel("td", "x.zw"));
    let place = place("uv", "mv", "CONST[10]", "CONST[11]");
    let much = div255("c", "c");
    format!("
        ADD half.x, 1, -CONST[15].z
        ADD size.xy, CONST[13].zw, -CONST[13].xy
        ADD size.zw, size.xxxy, -1
        MOV sum, 0
        MOV j.y, 0
        BGNLOOP
        SGE k.x, j.y, CONST[14].x
        IF k.x
        BRK
        ENDIF
        MOV j.x, 0
        BGNLOOP
        SGE k.x, j.x, CONST[14].x
        IF k.x
        BRK
        ENDIF
        ADD e.xy, j.xy, 0.5
        DIV e.xy, e.xy, CONST[14].x
        ADD e.xy, e.xy, -0.5
        ADD mv.xy, IN[0].xy, e.xy
        {place}
        ADD e.xy, uv.xy, -CONST[13].xy
        MUL e.z, half.x, 0.5
        ADD e.xy, e.xy, -e.z
        IF CONST[15].y
        DIV e.zw, e.xxxy, size.xxxy
        FLR e.zw, e
        MUL e.zw, e, size.xxxy
        ADD e.xy, e.xy, -e.zw
        // A host may divide less exactly, and come to the next lower number for a place where the picture begins again.
        SGE k.xy, e, size
        MUL e.zw, k.xxxy, size.xxxy
        ADD e.xy, e.xy, -e.zw
        ENDIF
        MAX e.xy, e, -1
        MIN e.xy, e, size
        FLR f.xy, e
        ADD e.xy, e, -f
        MUL e.xy, e, 256
        FLR e.xy, e
        MUL e.xy, e, half.x
        IF CONST[15].y
        MIN g.xy, f, size.zw
        CMP g.xy, f, size.zw, g
        SGE k.xy, g, size.zw
        ADD g.zw, g.xxxy, 1
        CMP g.zw, -k.xxxy, 0, g
        ELSE
        MAX g.xy, f, 0
        MIN g.xy, g, size.zw
        ADD g.zw, f.xxxy, 1
        MAX g.zw, g, 0
        MIN g.zw, g, size
        ENDIF
        ADD x, g, CONST[13].xyxy
        IF CONST[15].z
        {corner}
        MUL c, c, 256
        ELSE
        {a}
        {b}
        {c}
        {d}
        ADD e.zw, 256, -e.xxxy
        MUL ta, ta, e.z
        MUL tb, tb, e.x
        ADD ta, ta, tb
        MUL tc, tc, e.z
        MUL td, td, e.x
        ADD tc, tc, td
        MUL ta, ta, e.w
        MUL tc, tc, e.y
        ADD c, ta, tc
        ADD c, c, 128
        MUL c, c, 0.00390625
        FLR c, c
        ENDIF
        ADD sum, sum, c
        ADD j.x, j.x, 1
        ENDLOOP
        ADD j.y, j.y, 1
        ENDLOOP
        MUL e.x, CONST[14].x, CONST[14].x
        MUL e.y, e.x, 128
        MUL e.x, e.x, 256
        ADD c, sum, e.y
        DIV c, c, e.x
        // A quotient that is whole stays so. The next lower one is four times as far away.
        ADD c, c, 0.00002
        FLR c, c
        IF CONST[15].w
        MOV c.w, 255
        ENDIF
        IF CONST[16].x
        SLT k.x, CONST[16].x, 1.5
        IF k.x
        MOV c.w, c.x
        ENDIF
        MUL c, CONST[12], c.w
        {much}
        ENDIF
    ")
}

/// The error function of `from`, in `to`, by the formula that BreenGL's definition names.
fn erf(to: &str, from: &str) -> String {
    format!("
        MOV q.x, |{from}|
        MIN q.x, q.x, 16
        MUL q.y, q.x, 0.078108
        ADD q.y, q.y, 0.000972
        MUL q.y, q.y, q.x
        ADD q.y, q.y, 0.230389
        MUL q.y, q.y, q.x
        ADD q.y, q.y, 0.278393
        MUL q.y, q.y, q.x
        ADD q.y, q.y, 1
        MUL q.y, q.y, q.y
        MUL q.y, q.y, q.y
        DIV q.y, 1, q.y
        ADD q.y, 1, -q.y
        CMP {to}, {from}, -q.y, q.y
    ")
}

fn shadow() -> String {
    let place = place("uv", "IN[0]", "CONST[10]", "CONST[11]");
    // Half of what lies between two places across or down, by CONST[13].w.
    let between = |to: &str, low: &str, high: &str| {
        let (a, b) = (erf("h.x", "h.x"), erf("h.y", "h.y"));
        format!("
            MUL h.x, {low}, CONST[13].w
            MUL h.y, {high}, CONST[13].w
            {a}
            {b}
            ADD {to}, h.y, -h.x
            MUL {to}, {to}, 0.5
        ")
    };
    let (across, down, strip) = (between("g.x", "e.x", "e.y"), between("g.y", "e.z", "e.w"), between("g.x", "e.x", "e.y"));
    let (first, next) = (erf("last.x", "h.x"), erf("g.y", "h.x"));
    let much = div255("c", "c");
    format!("
        {place}
        SLT k.x, 0, CONST[13].z
        IF k.x
        DIV e.x, 2.25, CONST[13].w
        ADD e.y, uv.y, -e.x
        ADD e.z, uv.y, e.x
        MAX e.yz, e, -CONST[13].y
        MIN e.yz, e, CONST[13].y
        MOV top.x, e.y
        ADD top.y, e.z, -e.y
        MUL top.y, top.y, 0.0625
        ADD h.x, uv.y, -top.x
        MUL h.x, h.x, CONST[13].w
        {first}
        MOV t.x, 0
        MOV i.x, 0
        BGNLOOP
        SGE k.x, i.x, 16
        IF k.x
        BRK
        ENDIF
        ADD e.x, i.x, 0.5
        MUL e.x, e.x, top.y
        ADD top.z, top.x, e.x
        ADD i.x, i.x, 1
        MUL e.x, i.x, top.y
        ADD e.x, top.x, e.x
        ADD h.x, uv.y, -e.x
        MUL h.x, h.x, CONST[13].w
        {next}
        ADD e.x, CONST[13].y, -CONST[13].z
        ADD e.x, |top.z|, -e.x
        MAX e.x, e.x, 0
        MUL e.x, e.x, e.x
        MUL e.y, CONST[13].z, CONST[13].z
        ADD e.x, e.y, -e.x
        MAX e.x, e.x, 0
        SQRT e.x, e.x
        ADD e.y, CONST[13].x, -CONST[13].z
        ADD top.w, e.y, e.x
        ADD e.x, uv.x, -top.w
        ADD e.y, uv.x, top.w
        ADD t.y, last.x, -g.y
        MUL t.y, t.y, 0.5
        MOV last.x, g.y
        {strip}
        MUL t.y, t.y, g.x
        ADD t.x, t.x, t.y
        ENDLOOP
        ELSE
        ADD e.x, uv.x, -CONST[13].x
        ADD e.y, uv.x, CONST[13].x
        ADD e.z, uv.y, -CONST[13].y
        ADD e.w, uv.y, CONST[13].y
        {across}
        {down}
        MUL t.x, g.x, g.y
        ENDIF
        MOV_SAT t.x, t.x
        IF CONST[16].y
        ADD t.x, 1, -t.x
        ENDIF
        MUL t.x, t.x, 255
        ADD t.x, t.x, 0.5
        FLR t.x, t.x
        MUL c, CONST[12], t.x
        {much}
    ")
}

fn blur() -> String {
    let place = place("uv", "IN[0]", "CONST[10]", "CONST[11]");
    let read = |to: &str, from: &str| {
        let texel = texel(to, "e.xy");
        format!("
            MAX e.xy, {from}, CONST[13].xy
            MIN e.xy, e, size
            {texel}
        ")
    };
    let (middle, before, after) = (read("c", "uv"), read("ta", "f.xy"), read("tb", "f.zw"));
    format!("
        {place}
        FLR uv.xy, uv
        ADD size.xy, CONST[13].zw, -1
        MOV d.y, CONST[16].z
        ADD d.x, 1, -d.y
        {middle}
        MUL sum, c, CONST[17].x
        MOV i.x, 1
        BGNLOOP
        SGE k.x, i.x, CONST[14].y
        IF k.x
        BRK
        ENDIF
        MUL e.xy, d, i.x
        ADD f.xy, uv, -e
        ADD f.zw, uv.xxxy, e.xxxy
        {before}
        {after}
        ADD ta, ta, tb
        ARL ADDR[0].x, i.x
        MUL ta, ta, CONST[ADDR[0].x+17].x
        ADD sum, sum, ta
        ADD i.x, i.x, 1
        ENDLOOP
        ADD c, sum, 32768
        MUL c, c, 0.0000152587890625
        FLR c, c
    ")
}

/// The modes that mix a backdrop `b` and a source `a`, both without alpha, into `m`. Each is a test of its own: the mode
/// is the same for the whole draw.
fn modes() -> String {
    let hard = |b: &str, s: &str| format!("
        MUL ta, {s}, 2
        MUL tb, {b}, ta
        ADD ta, ta, -1
        MUL tc, {b}, ta
        ADD ta, {b}, ta
        ADD ta, ta, -tc
        ADD tc, 0.5, -{s}
        CMP m, tc, ta, tb
    ");
    let lum = |to: &str, c: &str| format!("
        MUL q.x, {c}.x, 0.3
        MUL q.y, {c}.y, 0.59
        ADD q.x, q.x, q.y
        MUL q.y, {c}.z, 0.11
        ADD {to}, q.x, q.y
    ");
    // The least and the most of the three in q.x and q.y.
    let ends = |c: &str| format!("
        MIN q.x, {c}.x, {c}.y
        MIN q.x, q.x, {c}.z
        MAX q.y, {c}.x, {c}.y
        MAX q.y, q.y, {c}.z
    ");
    let with_sat = |c: &str, of: &str| format!("
        {}
        ADD t.x, q.y, -q.x
        {}
        ADD q.y, q.y, -q.x
        ADD m, {c}, -q.x
        MUL m, m, t.x
        MAX q.z, q.y, 1e-9
        DIV m, m, q.z
        SLT q.y, 0, q.y
        MUL m, m, q.y
    ", ends(of), ends(c));
    let (screen, overlay, hard) = ("MUL ta, b, a\nADD m, b, a\nADD m, m, -ta\n", hard("a", "b"), hard("b", "a"));
    let each = [
        (1, "MUL m, b, a\n"), (2, screen), (3, &overlay), (4, "MIN m, b, a\n"), (5, "MAX m, b, a\n"),
        (6, "ADD ta, 1, -a\nMAX ta, ta, 1e-9\nDIV m, b, ta\nMIN m, m, 1\n"),
        (7, "ADD ta, 1, -b\nMAX tb, a, 1e-9\nDIV m, ta, tb\nMIN m, m, 1\nADD m, 1, -m\n"),
        (8, &hard),
        (9, "
            MUL ta, a, 2
            ADD ta, 1, -ta
            MUL ta, ta, b
            ADD tb, 1, -b
            MUL ta, ta, tb
            ADD ta, b, -ta
            MUL tb, b, 16
            ADD tb, tb, -12
            MUL tb, tb, b
            ADD tb, tb, 4
            MUL tb, tb, b
            SQRT tc.x, b.x
            SQRT tc.y, b.y
            SQRT tc.z, b.z
            ADD td, 0.25, -b
            CMP tb, td, tc, tb
            ADD tb, tb, -b
            MUL tc, a, 2
            ADD tc, tc, -1
            MUL tb, tb, tc
            ADD tb, b, tb
            ADD tc, 0.5, -a
            CMP m, tc, tb, ta
        "),
        (10, "ADD m, b, -a\nMOV m, |m|\n"),
        (11, "MUL ta, b, a\nADD ta, ta, ta\nADD m, b, a\nADD m, m, -ta\n"),
    ];
    let mut text = String::new();
    for (mode, body) in each {
        write!(text, "
            SEQ k.x, CONST[15].x, {mode}
            IF k.x
            {body}
            ENDIF
        ").unwrap();
    }
    // The four that keep a luminosity: whose color, and whose luminosity.
    write!(text, "
        SLT k.x, 11.5, CONST[15].x
        IF k.x
        SEQ k.x, CONST[15].x, 12
        IF k.x
        {}
        ENDIF
        SEQ k.x, CONST[15].x, 13
        IF k.x
        {}
        ENDIF
        SEQ k.x, CONST[15].x, 14
        IF k.x
        MOV m, a
        ENDIF
        {}
        SEQ k.x, CONST[15].x, 15
        IF k.x
        MOV m, b
        {}
        ENDIF
        {}
        ADD t.y, t.x, -t.y
        ADD m, m, t.y
        {}
        {}
        SLT k.x, q.x, 0
        IF k.x
        ADD ta, m, -t.y
        MUL ta, ta, t.y
        ADD q.z, t.y, -q.x
        DIV ta, ta, q.z
        ADD m, t.y, ta
        ENDIF
        SLT k.x, 1, q.y
        IF k.x
        ADD ta, m, -t.y
        ADD q.z, 1, -t.y
        MUL ta, ta, q.z
        ADD q.z, q.y, -t.y
        DIV ta, ta, q.z
        ADD m, t.y, ta
        ENDIF
        ENDIF
    ", with_sat("a", "b"), with_sat("b", "a"), lum("t.x", "b"), lum("t.x", "a"), lum("t.y", "m"), lum("t.y", "m"), ends("m")).unwrap();
    text
}

/// Put the premultiplied `s` on `old`, in `new`.
fn blend() -> String {
    format!("
        SLT k.x, CONST[15].x, 0.5
        IF k.x
        ADD e.x, 255, -s.w
        MUL new, old, e.x
        {}
        ADD new, s, new
        MIN new, new, 255
        ELSE
        SLT k.x, 15.5, CONST[15].x
        IF k.x
        SLT k.x, CONST[15].x, 16.5
        IF k.x
        ADD new, s, old
        MIN new, new, 255
        ELSE
        MOV e.x, s.w
        SLT k.x, 17.5, CONST[15].x
        IF k.x
        ADD e.x, 255, -s.w
        ENDIF
        MUL new, old, e.x
        {}
        ENDIF
        ELSE
        DIV sf, s, 255
        DIV df, old, 255
        MAX e.x, sf.w, 1e-9
        DIV a, sf, e.x
        MIN a, a, 1
        MAX e.x, df.w, 1e-9
        DIV b, df, e.x
        MIN b, b, 1
        {}
        ADD e.x, 1, -df.w
        MUL new, sf, e.x
        ADD e.x, 1, -sf.w
        MUL e, df, e.x
        ADD new, new, e
        MUL e.x, sf.w, df.w
        MUL m, m, e.x
        ADD new, new, m
        ADD e.y, sf.w, df.w
        ADD new.w, e.y, -e.x
        MOV_SAT new, new
        MUL new, new, 255
        ADD new, new, 0.5
        FLR new, new
        ENDIF
        ENDIF
    ", div255("new", "new"), div255("new", "new"), modes())
}

fn paint(source: u32) -> (String, u32) {
    let numbers = ["0", "1", "0.5"];
    let shape = |b, r, s| boxed(b, r, s, "CONST[0].w", "CONST[1].w", numbers);
    let body = match source {
        0 => COLOR.to_string(),
        1..=3 => gradient(source),
        4 => picture(),
        5 => shadow(),
        _ => blur(),
    };
    let mut asm = Asm::new(0);
    asm.add(&place("uv", "IN[0]", "CONST[0]", "CONST[1]"));
    asm.add(&shape("CONST[2]", "CONST[3]", "CONST[4]"));
    asm.add("IF CONST[14].w\nMOV whole.x, cover.x\n");
    asm.add(&shape("CONST[5]", "CONST[6]", "CONST[7]"));
    asm.add("ADD cover.x, 1, -cover.x\nMUL cover.x, whole.x, cover.x\nENDIF\n");
    asm.add("MUL much.x, cover.x, 255\nADD much.x, much.x, 0.5\nFLR much.x, much.x\nMUL much.x, much.x, CONST[14].z\n");
    asm.add(&div255("much.x", "much.x"));
    asm.add("MOV s, 0\nIF much.x\n");
    asm.add(&body);
    asm.add("MUL s, c, much.x\n");
    asm.add(&div255("s", "s"));
    asm.add("ENDIF\n");
    asm.add(old());
    asm.add(&blend());
    asm.add("IF CONST[16].w\nMOV new.w, 255\nENDIF\n");
    asm.add(&clips());
    asm.add(mixed());
    asm.finish(INDEXED, 2)
}

/// `coverage_over` (16) or `solid_over` (17): a premultiplied color, by a texture's coverage, over what was there.
fn over(pipeline: u32) -> (String, u32) {
    let mut asm = Asm::new(0);
    asm.add("MUL s, CONST[5], 255\nADD s, s, 0.5\nFLR s, s\n");
    if pipeline == 16 {
        asm.add("
            MOV p, 0
            MOV p.xy, IN[0]
            F2I p, p
            INEG n.xy, CONST[0]
            UADD p.xy, p, n
            UADD p.xy, p, CONST[0].zw
            TXF c, p, SAMP[0], 2D
            MUL c.x, c.x, 255
            ADD c.x, c.x, 0.5
            FLR c.x, c.x
            MUL s, s, c.x
        ");
        asm.add(&div255("s", "s"));
    }
    asm.add("
        MOV at, 0
        MOV at.xy, IN[0]
        F2I at, at
        TXF old, at, SAMP[1], 2D
        MUL old, old, 255
        ADD old, old, 0.5
        FLR old, old
        ADD e.x, 255, -s.w
        MUL new, old, e.x
    ");
    asm.add(&div255("new", "new"));
    asm.add("ADD new, s, new\nMIN new, new, 255\nDIV OUT[0], new, 255\n");
    asm.finish(8, 2)
}

/// The end of a program of the catalog where clips hold, after which its own color is in the register `ENDS`.
/// `apart` mixes it with the copy of the target; the other hands out how much there is of it, for the device to blend.
fn end(apart: bool) -> (String, String, u32) {
    let mut asm = Asm::new(ENDS);
    asm.add("MOV_SAT new, new\n");
    asm.add(&clips());
    if apart {
        asm.add("MUL new, new, CONST[8].y\nADD new, new, CONST[8].z\nFLR new, new\n");
        asm.add(old());
        asm.add(mixed());
    } else {
        asm.add("MOV OUT[0], new\nMUL OUT[1], left.x, CONST[8].w\n");
    }
    assert!(asm.immediates.is_empty() && asm.temps["new"] == ENDS);
    let output = if apart { "" } else { "DCL OUT[1], COLOR[1]\n" };
    let declared = format!("{output}DCL CONST[8..50]\n{}\nDCL ADDR[0]\n", asm.range());
    (declared, asm.body + "END\n", asm.tokens + 3 + 2 + 2 + 2)
}

pub fn generate(destination: &std::path::Path) {
    std::fs::create_dir_all(destination).unwrap();
    let mut module = String::from("// Generated by tools/gpu-profile/paints.rs.\nuse super::{pipe, Program};\n\n");
    let put = |name: &str, constant: &str, text: &str, tokens: u32| {
        std::fs::write(destination.join(name), text).unwrap();
        println!("{name}: {} bytes, {tokens} tokens", text.len());
        format!("{constant}Program {{ kind: pipe::SHADER_FRAGMENT, text: include_bytes!(\"{name}\"), tokens: {tokens} }}")
    };
    module += "/// `PAINT`'s, one for each source.\npub const PAINTS: [Program; 7] = [\n";
    for source in 0..7 {
        let (text, tokens) = paint(source);
        writeln!(module, "{},", put(&format!("paint{source}.tgsi"), "    ", &text, tokens)).unwrap();
    }
    module += "];\n/// The pipelines from `pipeline::SHARED` on.\npub const OVER: [Program; 2] = [\n";
    for pipeline in [16, 17] {
        let (text, tokens) = over(pipeline);
        writeln!(module, "{},", put(&format!("{pipeline}.tgsi"), "    ", &text, tokens)).unwrap();
    }
    module += "];\n/// The ends of a clipped program of the catalog: for one that reads no target, and for one that blends with a copy of it.\n/// Each has the declarations, then the instructions.\npub const ENDS: [(Program, Program); 2] = [\n";
    for (name, apart) in [("plain", false), ("apart", true)] {
        let (declared, body, tokens) = end(apart);
        writeln!(module, "    ({}, {}),", put(&format!("{name}.declared.tgsi"), "", &declared, 0), put(&format!("{name}.end.tgsi"), "", &body, tokens)).unwrap();
    }
    writeln!(module, "];\n/// The register that the ends take the program's color from.\npub const COLOR: &[u8] = b\"TEMP[{ENDS}]\";").unwrap();
    std::fs::write(destination.join("mod.rs"), module).unwrap();
}

#[cfg(not(test))]
fn main() {
    generate(std::path::Path::new(&std::env::args().nth(1).expect("the directory to write to")));
}
