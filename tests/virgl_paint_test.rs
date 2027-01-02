//! `PAINT`, `CLIP`, and the pipelines that go with them, as the VirGL encoder translates them. A small device runs the
//! encoded commands with the very programs that they create, and every pixel has to be what `libgfx-ref` makes of it. What
//! the catalog's own programs draw is what they draw without a clip, mixed by the reference. The streams are random, and
//! `STREAMS` is how many.
extern crate alloc;
const PAGE: usize = 4096;
const POISON: u32 = 0x3c5a_a5c3;
mod gpu {
    pub mod dma {
        #[derive(Default)]
        pub struct WordBuf(Vec<u32>);
        impl WordBuf {
            pub fn new() -> Self { Self::default() }
            pub fn len(&self) -> usize { self.0.len() }
            pub fn push(&mut self, word: u32) -> bool { self.0.push(word); true }
            pub fn word(&self, index: usize) -> u32 { self.0[index] }
        }
    }
}
#[path = "../tools/gpu-host-tests/virgl.rs"] mod virgl;
#[allow(dead_code)]
#[path = "../tools/gpu-profile/paints.rs"] mod generator;

use std::collections::BTreeMap;
use std::rc::Rc;
use gpu_abi::breengel::paint::{self, blend, block, flags, source};
use gpu_abi::{draw, format, pipeline as p, stream::{self, cmd, encode as words_of, SourceInfo, TargetInfo}};
use libgfx_ref::paint as reference;
use virgl::{encode, wire::{self, ccmd, obj}};

type Pixel = [u8; 4];
const SCRATCH: [u32; 2] = [90, 91];
const DATA: u32 = 92;
const VERTICES: u32 = 93;
const DATA_WIDTH: u32 = 1024;
const RECTS: u64 = 21;

// The programs.

#[derive(Clone, Copy, PartialEq)]
enum File { Temp, Immediate, Constant, Input, Output, Address }
#[derive(Clone, Copy)]
struct Operand { file: File, index: usize, by_address: bool, lanes: [usize; 4], negative: bool, absolute: bool }
struct Instruction { op: String, saturate: bool, to: Option<(Operand, [bool; 4])>, from: Vec<Operand>, sampler: usize, jump: usize }
struct Program { instructions: Vec<Instruction>, immediates: Vec<[u32; 4]>, temps: usize }

fn operand(text: &str) -> Operand {
    let (negative, text) = text.strip_prefix('-').map_or((false, text), |t| (true, t));
    let (absolute, text) = text.strip_prefix('|').map_or((false, text), |t| (true, t.trim_end_matches('|')));
    let (open, close) = (text.find('[').unwrap(), text.rfind(']').unwrap());
    let file = match &text[..open] {
        "TEMP" => File::Temp, "IMM" => File::Immediate, "CONST" => File::Constant, "IN" => File::Input, "OUT" => File::Output, "ADDR" => File::Address,
        other => panic!("{other}"),
    };
    let index = &text[open + 1..close];
    let by_address = index.starts_with("ADDR[0].x");
    let index = index.trim_start_matches("ADDR[0].x").trim_start_matches('+');
    let parts: Vec<usize> = text.get(close + 2..).unwrap_or("xyzw").chars().map(|c| "xyzw".find(c).unwrap()).collect();
    let lanes = core::array::from_fn(|i| *parts.get(i).unwrap_or(parts.last().unwrap()));
    Operand { file, index: if index.is_empty() { 0 } else { index.parse().unwrap() }, by_address, lanes, negative, absolute }
}

impl Program {
    fn parse(text: &str) -> Program {
        let mut program = Program { instructions: vec![], immediates: vec![], temps: 0 };
        let mut declared = [false; 256];
        let mut others = std::collections::BTreeSet::new();
        let mut open: Vec<usize> = Vec::new();
        for line in text.trim_end_matches('\0').lines().map(str::trim).filter(|l| !l.is_empty() && *l != "FRAG") {
            if let Some(range) = line.strip_prefix("DCL TEMP[") {
                let (from, to) = range.trim_end_matches(']').split_once("..").unwrap_or(("0", range.trim_end_matches(']')));
                for i in from.parse::<usize>().unwrap()..=to.parse().unwrap() {
                    assert!(!core::mem::replace(&mut declared[i], true), "the register {i} is declared twice");
                    program.temps = program.temps.max(i + 1);
                }
                continue;
            }
            if let Some(what) = line.strip_prefix("DCL ") {
                let (file, rest) = what.split_once('[').unwrap();
                let range = &rest[..rest.find(']').unwrap()];
                let (from, to) = range.split_once("..").unwrap_or((range, range));
                others.extend((from.parse::<usize>().unwrap()..=to.parse().unwrap()).map(|i| (file.to_string(), i)));
                continue;
            }
            if line.starts_with("IMM[") {
                let values = line[line.find('{').unwrap() + 1..line.find('}').unwrap()].split(", ").map(|v| v.parse::<u32>().unwrap());
                program.immediates.push(values.collect::<Vec<_>>().try_into().unwrap());
                continue;
            }
            let (op, rest) = line.split_once(' ').unwrap_or((line, ""));
            let at = program.instructions.len();
            let mut operands: Vec<&str> = if rest.is_empty() { vec![] } else { rest.split(", ").collect() };
            let mut sampler = 0;
            if op == "TXF" {
                sampler = operands[2]["SAMP[".len()..].trim_end_matches(']').parse().unwrap();
                operands.truncate(2);
            }
            let (op, saturate) = op.strip_suffix("_SAT").map_or((op, false), |o| (o, true));
            let reads_only = matches!(op, "IF" | "UIF");
            let to = (!reads_only && !operands.is_empty()).then(|| {
                let first = operands.remove(0);
                let mut mask = [false; 4];
                let parts = first.find("].").map_or("xyzw", |at| &first[at + 2..]);
                for c in parts.chars() { mask["xyzw".find(c).unwrap()] = true; }
                (operand(first), mask)
            });
            let mut jump = 0;
            match op {
                "IF" | "UIF" | "BGNLOOP" => open.push(at),
                "ELSE" => {
                    let start = open.pop().unwrap();
                    program.instructions[start].jump = at + 1;
                    open.push(at);
                }
                "ENDIF" => { let start = open.pop().unwrap(); program.instructions[start].jump = at; }
                "ENDLOOP" => { jump = open.pop().unwrap(); program.instructions[jump].jump = at + 1; }
                _ => {}
            }
            program.instructions.push(Instruction { op: op.into(), saturate, to, from: operands.into_iter().map(operand).collect(), sampler, jump });
        }
        assert!(open.is_empty());
        // The host refuses a program that uses what it does not declare.
        for r in program.instructions.iter().flat_map(|i| i.from.iter().chain(i.to.iter().map(|t| &t.0))) {
            let has = |file: &str| others.contains(&(file.to_string(), r.index));
            assert!(match r.file {
                File::Temp => declared[r.index],
                File::Immediate => r.index < program.immediates.len(),
                File::Constant => r.by_address || has("CONST"),
                File::Input => has("IN"),
                File::Output => has("OUT"),
                File::Address => has("ADDR"),
            } && (!r.by_address || others.contains(&("ADDR".to_string(), 0))), "a register that is not declared, in\n{text}");
        }
        for i in program.instructions.iter().filter(|i| i.op == "TXF") {
            assert!(["SAMP", "SVIEW"].iter().all(|file| others.contains(&(file.to_string(), i.sampler))));
        }
        program
    }

    /// What it hands out for a pixel: two colors, or nothing when it discards it.
    fn run(&self, constants: &[u32], [x, y]: [usize; 2], texel: &dyn Fn(usize, [i32; 2]) -> [f32; 4]) -> Option<[[f32; 4]; 2]> {
        let mut temps = vec![[0u32; 4]; self.temps];
        let mut out = [[0u32; 4]; 2];
        let mut address = 0i32;
        let input = [(x as f32 + 0.5).to_bits(), (y as f32 + 0.5).to_bits(), 0, 1f32.to_bits()];
        let mut loops = Vec::new();
        let (mut at, mut steps) = (0, 0);
        loop {
            steps += 1;
            assert!(steps < 200_000, "a program ends");
            let i = &self.instructions[at];
            at += 1;
            let value = |n: usize| -> [u32; 4] {
                let r = &i.from[n];
                let index = if r.by_address { (r.index as i32 + address) as usize } else { r.index };
                let v = match r.file {
                    File::Temp => temps[index],
                    File::Immediate => self.immediates[index],
                    File::Constant => core::array::from_fn(|k| *constants.get(4 * index + k).unwrap_or_else(|| panic!("constant {index} of {}", constants.len() / 4))),
                    File::Input => input,
                    File::Output => out[index],
                    File::Address => panic!(),
                };
                r.lanes.map(|l| {
                    let v = if r.absolute { v[l] & !(1 << 31) } else { v[l] };
                    if r.negative { v ^ 1 << 31 } else { v }
                })
            };
            let floats = |n: usize| value(n).map(f32::from_bits);
            let f2 = |f: fn(f32, f32) -> f32| { let (a, b) = (floats(0), floats(1)); core::array::from_fn(|k| f(a[k], b[k]).to_bits()) };
            let u2 = |f: fn(u32, u32) -> u32| { let (a, b) = (value(0), value(1)); core::array::from_fn(|k| f(a[k], b[k])) };
            let result: [u32; 4] = match &i.op[..] {
                "END" => return Some(out.map(|o| o.map(f32::from_bits))),
                "KILL" => return None,
                "BGNLOOP" => { loops.push(at - 1); continue; }
                "ENDLOOP" => { at = i.jump + 1; continue; }
                "BRK" => { at = self.instructions[loops.pop().unwrap()].jump; continue; }
                "IF" => { if floats(0)[0] == 0.0 { at = i.jump; } continue; }
                "UIF" => { if value(0)[0] == 0 { at = i.jump; } continue; }
                "ELSE" => { at = i.jump; continue; }
                "ENDIF" => continue,
                "ARL" => { address = floats(0)[0].floor() as i32; continue; }
                "TXF" => { let v = value(0); texel(i.sampler, [v[0] as i32, v[1] as i32]).map(f32::to_bits) }
                "MOV" => value(0),
                "ADD" => f2(|a, b| a + b), "MUL" => f2(|a, b| a * b), "DIV" => f2(|a, b| a / b),
                "MIN" => f2(|a, b| if a < b { a } else { b }), "MAX" => f2(|a, b| if a > b { a } else { b }),
                "SLT" => f2(|a, b| f32::from(a < b)), "SGE" => f2(|a, b| f32::from(a >= b)), "SEQ" => f2(|a, b| f32::from(a == b)),
                "FLR" => floats(0).map(|a| a.floor().to_bits()),
                // One number, for all four.
                "SQRT" => [floats(0)[0].sqrt().to_bits(); 4],
                "CMP" => { let (a, b, c) = (floats(0), value(1), value(2)); core::array::from_fn(|k| if a[k] < 0.0 { b[k] } else { c[k] }) }
                "F2I" => floats(0).map(|a| a as i32 as u32), "F2U" => floats(0).map(|a| a as u32), "U2F" => value(0).map(|a| (a as f32).to_bits()),
                "INEG" => value(0).map(u32::wrapping_neg),
                "UADD" => u2(u32::wrapping_add), "UMUL" => u2(u32::wrapping_mul),
                "AND" => u2(|a, b| a & b), "OR" => u2(|a, b| a | b), "XOR" => u2(|a, b| a ^ b),
                "SHL" => u2(|a, b| a << (b & 31)), "USHR" => u2(|a, b| a >> (b & 31)),
                "USLT" => u2(|a, b| if a < b { u32::MAX } else { 0 }), "USEQ" => u2(|a, b| if a == b { u32::MAX } else { 0 }), "USNE" => u2(|a, b| if a != b { u32::MAX } else { 0 }),
                other => panic!("the instruction {other}"),
            };
            let (to, mask) = i.to.as_ref().unwrap();
            let register = match to.file { File::Temp => &mut temps[to.index], File::Output => &mut out[to.index], _ => panic!() };
            for k in 0..4 {
                if mask[k] { register[k] = if i.saturate { f32::from_bits(result[k]).max(0.0).min(1.0).to_bits() } else { result[k] }; }
            }
        }
    }
}

// The device.

#[derive(Clone)]
struct Image { target: bool, format: u32, width: usize, height: usize, pixels: Vec<Pixel> }
impl Image {
    fn at(&self, [x, y]: [i32; 2], what: usize) -> Pixel {
        assert!(x >= 0 && y >= 0 && (x as usize) < self.width && (y as usize) < self.height, "a texel at {x}, {y} of {} by {} through the slot {what}", self.width, self.height);
        self.pixels[y as usize * self.width + x as usize]
    }
}

#[derive(Clone)]
struct World { images: BTreeMap<u32, Image>, rects: Vec<u32>, programs: Rc<std::cell::RefCell<BTreeMap<Vec<u32>, Rc<Program>>>> }

fn wire_format(format: u32) -> u32 {
    match format { format::R8 => wire::format::R8_UNORM, format::R8G8B8A8 => wire::format::R8G8B8A8_UNORM, _ => wire::format::B8G8R8A8_UNORM }
}
impl World {
    fn image(&self, h: u64) -> Option<&Image> { self.images.get(&u32::try_from(h).ok()?) }
}
impl encode::Bindings for World {
    fn target(&self, h: u64) -> Option<encode::TargetRes> {
        let info = stream::Resolver::target(self, h)?;
        Some(encode::TargetRes { id: h as u32, format: wire_format(info.format), info })
    }
    fn source(&self, h: u64) -> Option<encode::SourceRes> {
        let i = self.image(h)?;
        Some(encode::SourceRes { id: h as u32, format: wire_format(i.format), width: i.width as u32, height: i.height as u32 })
    }
    fn buffer_rect(&self, h: u64, offset: u64) -> [i32; 4] { stream::Resolver::buffer_rect(self, h, offset) }
    fn buffer_word(&self, _: u64, _: u64) -> u32 { panic!("no table") }
}
impl stream::Resolver for World {
    fn target(&self, h: u64) -> Option<TargetInfo> {
        self.image(h).filter(|i| i.target).map(|i| TargetInfo { width: i.width as u32, height: i.height as u32, format: i.format, invalid: false })
    }
    fn source(&self, h: u64) -> Option<SourceInfo> {
        self.image(h).map(|i| SourceInfo { width: i.width as u32, height: i.height as u32, format: i.format, invalid: false })
    }
    fn buffer_size(&self, h: u64) -> Option<u64> { (h == RECTS).then_some(4 * self.rects.len() as u64) }
    fn buffer_rect(&self, _: u64, offset: u64) -> [i32; 4] { core::array::from_fn(|k| self.rects[offset as usize / 4 + k] as i32) }
}

impl World {
    /// Run the encoded commands. Returns the pixels that the last target was drawn into, and how many times copies for
    /// blended draws were made.
    fn run(&mut self, words: &[u32]) -> (Vec<bool>, u64) {
        let mut enc = encode::Enc::new();
        let mut objects = encode::Objects::new();
        encode::translate(&mut enc, &mut objects, words, &*self, encode::Extras {
            vertex_buffer: VERTICES, scratch: SCRATCH, clears: [true; 3], data: DATA, data_width: DATA_WIDTH, flip_y: false, corrupt: None, suppress: None, swap: None });
        for id in SCRATCH.into_iter().chain([DATA]) {
            // What an earlier submission left there, or a texture's storage before it was made.
            self.images.insert(id, Image { target: true, format: format::B8G8R8A8, width: 64, height: 64, pixels: vec![[0xee, 0x11, 0xdd, 0x77]; 64 * 64] });
        }
        let (mut vertices, mut constants, mut texts) = (vec![0u32; 1 << 18], Vec::new(), BTreeMap::<u32, Vec<u32>>::new());
        let (mut surfaces, mut views, mut blends) = (BTreeMap::new(), BTreeMap::new(), BTreeMap::new());
        let (mut slots, mut program, mut blending, mut target) = ([0u32; 3], None, false, 0u32);
        let (mut drawn, mut copies, mut copying) = (Vec::new(), 0, false);
        let mut own = SCRATCH.into_iter().chain([DATA]).collect::<std::collections::BTreeSet<_>>();
        for chunk in enc.finish().unwrap() {
            let mut at = 0;
            while at < chunk.len() {
                let head = chunk.word(at);
                let w: Vec<u32> = (at + 1..at + 1 + (head >> 16) as usize).map(|k| chunk.word(k)).collect();
                at += 1 + w.len();
                if matches!(head & 255, ccmd::DRAW_VBO | ccmd::RESOURCE_COPY_REGION) {
                    for id in core::mem::take(&mut own) {
                        assert!(self.images[&id].pixels.iter().all(|&p| p == [0; 4]), "{id} holds what was there before");
                    }
                }
                match (head & 255, head >> 8 & 255) {
                    (ccmd::CREATE_OBJECT, obj::SHADER) => texts.entry(w[0]).or_default().extend_from_slice(&w[5..]),
                    (ccmd::CREATE_OBJECT, obj::SURFACE) => { surfaces.insert(w[0], w[1]); }
                    (ccmd::CREATE_OBJECT, obj::SAMPLER_VIEW) => { views.insert(w[0], w[1]); }
                    (ccmd::CREATE_OBJECT, obj::BLEND) => { blends.insert(w[0], w[3]); }
                    (ccmd::BIND_OBJECT, obj::BLEND) => {
                        blending = blends.get(&w[0]).is_some_and(|s| s & 1 != 0);
                        if blending { assert_eq!(blends[&w[0]], wire::blend_s2_by_second(15)); }
                    }
                    (ccmd::BIND_SHADER, _) if w[1] == wire::pipe::SHADER_FRAGMENT => {
                        let text = &texts[&w[0]];
                        program = Some(self.programs.borrow_mut().entry(text.clone()).or_insert_with(|| {
                            let bytes: Vec<u8> = text.iter().flat_map(|w| w.to_le_bytes()).collect();
                            Rc::new(Program::parse(std::str::from_utf8(&bytes).unwrap()))
                        }).clone());
                    }
                    (ccmd::SET_FRAMEBUFFER_STATE, _) => {
                        target = surfaces[&w[2]];
                        let image = &self.images[&target];
                        drawn = vec![false; image.width * image.height];
                    }
                    (ccmd::SET_SAMPLER_VIEWS, _) => slots[w[1] as usize] = views[&w[2]],
                    (ccmd::SET_CONSTANT_BUFFER, _) => constants = w[2..].to_vec(),
                    (ccmd::RESOURCE_INLINE_WRITE, _) if w[0] == VERTICES => vertices[w[5] as usize / 4..][..w.len() - 11].copy_from_slice(&w[11..]),
                    (ccmd::CLEAR, _) => {
                        let image = self.images.get_mut(&target).unwrap();
                        image.pixels.fill(core::array::from_fn(|k| (f32::from_bits(w[1 + k]) * 255.0).round() as u8));
                        drawn.fill(true);
                    }
                    (ccmd::RESOURCE_COPY_REGION, _) => {
                        let [x, y, sx, sy, width, height] = [2, 3, 7, 8, 10, 11].map(|k| w[k] as usize);
                        let from = self.images[&w[5]].clone();
                        let to = self.images.get_mut(&w[0]).unwrap();
                        for row in 0..height {
                            to.pixels[(y + row) * to.width + x..][..width].copy_from_slice(&from.pixels[(sy + row) * from.width + sx..][..width]);
                        }
                        if SCRATCH.contains(&w[0]) && !core::mem::replace(&mut copying, true) { copies += 1; }
                    }
                    (ccmd::DRAW_VBO, _) => {
                        copying = false;
                        let program = program.as_ref().unwrap();
                        let before = &self.images;
                        let mut new = Vec::new();
                        let image = &before[&target];
                        for quad in vertices[w[0] as usize * 2..][..w[1] as usize * 2].chunks_exact(12) {
                            let pixel = |v: u32| ((f32::from_bits(v) + 1.0) * 8192.0) as usize;
                            for y in pixel(quad[1])..pixel(quad[9]) {
                                for x in pixel(quad[0])..pixel(quad[8]) {
                                    let texel = |slot: usize, at: [i32; 2]| {
                                        assert_ne!(slots[slot], target, "a program does not read what it draws into");
                                        before[&slots[slot]].at(at, slot).map(|v| f32::from(v) / 255.0)
                                    };
                                    if let Some(out) = program.run(&constants, [x, y], &texel) { new.push((y * image.width + x, out)); }
                                }
                            }
                        }
                        let image = self.images.get_mut(&target).unwrap();
                        for (at, [color, much]) in new {
                            drawn[at] = true;
                            let old = image.pixels[at];
                            image.pixels[at] = core::array::from_fn(|k| {
                                let v = if blending { color[k] * much[k] + f32::from(old[k]) / 255.0 * (1.0 - much[k]) } else { color[k] };
                                (v.max(0.0).min(1.0) * 255.0).round() as u8
                            });
                            if image.format == format::R8 { image.pixels[at] = [image.pixels[at][0], 0, 0, 255]; }
                        }
                    }
                    _ => {}
                }
            }
        }
        for id in SCRATCH.into_iter().chain([DATA]) { self.images.remove(&id); }
        (drawn, copies)
    }

    /// The stream's own meaning, a command at a time.
    fn follow(&mut self, words: &[u32]) {
        let handle = |at: usize| u64::from(words[at]) | u64::from(words[at + 1]) << 32;
        let (mut target, mut scissor, mut clips, mut at) = (0u32, None::<[i32; 4]>, Vec::new(), 0);
        while at < words.len() {
            let w = &words[at..at + words[at + 1] as usize];
            let n = |i: usize| w[i] as usize;
            let rect = |i: usize| -> [i32; 4] { core::array::from_fn(|k| w[i + k] as i32) };
            let mut alone: Vec<Vec<u32>> = Vec::new();
            match w[0] {
                cmd::BEGIN => { (target, scissor) = (w[2], None); clips.clear(); }
                cmd::SCISSOR => scissor = Some(rect(2)),
                paint::CLIP => clips = w[3..].to_vec(),
                cmd::COPY => { self.run(&[&[cmd::BEGIN, 4, target, 0], w].concat()); }
                paint::PAINT => {
                    let block = &w[paint::HEADER + 4 * n(6)..];
                    let from = self.image(handle(at + 4)).cloned();
                    for i in 0..n(6) {
                        self.each(target, scissor, rect(paint::HEADER + 4 * i), &clips, |x, y, under| {
                            let texels = |x: u32, y: u32| from.as_ref().unwrap().at([x as i32, y as i32], 9).map(u32::from);
                            reference::paint(w[2], w[3], block, &reference::Texels(&texels), x, y, under)
                        });
                    }
                }
                draw::COMMAND if w[2] >= p::SHARED => {
                    let from = self.image(handle(at + 4)).cloned();
                    let color = [w[3] >> 16 & 255, w[3] >> 8 & 255, w[3] & 255, w[3] >> 24];
                    for i in w[draw::HEADER..].chunks_exact(draw::INSTANCE) {
                        self.each(target, scissor, core::array::from_fn(|k| i[k] as i32), &clips, |x, y, under| {
                            let much = if w[2] == p::COVERAGE_OVER {
                                from.as_ref().unwrap().at([0, 1].map(|k| [x, y][k].wrapping_sub(i[4 + k]).wrapping_add(i[6 + k]) as i32), 9)[0]
                            } else { 255 };
                            let whole = |v: u32| (2 * v + 255) / 510;
                            let s = color.map(|c| whole(c * u32::from(much)));
                            core::array::from_fn(|k| (s[k] + whole(under[k] * (255 - s[3]))).min(255))
                        });
                    }
                }
                cmd::CLEAR => alone.push(w.to_vec()),
                cmd::DRAW | cmd::DRAW_BUFFER => for i in 0..if w[0] == cmd::DRAW { n(4) } else { n(7) } {
                    let r = if w[0] == cmd::DRAW { rect(5 + 4 * i) } else { stream::Resolver::buffer_rect(self, 0, u64::from(w[6]) + 16 * i as u64) };
                    let mut one = Vec::new();
                    words_of::draw(&mut one, p::SOLID, w[3], &[r]);
                    alone.push(one);
                },
                cmd::DRAW_SAMPLED => for i in w[6..].chunks_exact(6) {
                    let mut one = Vec::new();
                    words_of::draw_sampled(&mut one, p::COPY, handle(at + 3), &[core::array::from_fn(|k| i[k] as i32)]);
                    alone.push(one);
                },
                draw::COMMAND => for i in w[draw::HEADER..].chunks_exact(draw::INSTANCE) {
                    let i = draw::Instance { rect: core::array::from_fn(|k| i[k] as i32), params: core::array::from_fn(|k| i[4 + k]) };
                    let mut one = Vec::new();
                    draw::encode(&mut one, w[2], w[3], handle(at + 4), handle(at + 6), w[8], &[i]);
                    alone.push(one);
                },
                other => panic!("the command {other}"),
            }
            for one in alone {
                let mut all = vec![cmd::BEGIN, 4, target, 0];
                if let Some(s) = scissor { all.extend([cmd::SCISSOR, 6].into_iter().chain(s.map(|v| v as u32))); }
                all.extend(one);
                let mut other = self.clone();
                let (drawn, _) = other.run(&all);
                let new = &other.images[&target];
                let pixels = &new.pixels;
                let width = new.width;
                self.each(target, None, [0, 0, width as i32, new.height as i32], &clips, |x, y, under| {
                    let at = y as usize * width + x as usize;
                    if drawn[at] { pixels[at].map(u32::from) } else { under }
                });
            }
            at += w.len();
        }
    }

    fn each(&mut self, target: u32, scissor: Option<[i32; 4]>, rect: [i32; 4], clips: &[u32], f: impl Fn(u32, u32, [u32; 4]) -> [u32; 4]) {
        let image = self.images.get_mut(&target).unwrap();
        let Some([x0, y0, x1, y1]) = stream::clipped(rect, image.width as u32, image.height as u32, scissor) else { return };
        for y in y0..y1 {
            for x in x0..x1 {
                let pixel = &mut image.pixels[y as usize * image.width + x as usize];
                let under = pixel.map(u32::from);
                *pixel = reference::clipped(clips, x, y, f(x, y, under), under).map(|v| v as u8);
            }
        }
    }
}

// The streams, as BreenGL's own random ones are made (`crates/system/tests/streams.rs` there).

struct Random(u64);
impl Random {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        self.0 >> 20
    }
    fn one_in(&mut self, n: u64) -> bool { self.next() % n == 0 }
    fn within(&mut self, low: i32, high: i32) -> i32 { low + (self.next() % (high - low + 1) as u64) as i32 }
    fn color(&mut self) -> u32 { self.next() as u32 }
    fn of<T: Copy>(&mut self, all: &[T]) -> T { all[self.next() as usize % all.len()] }
    fn part(&mut self, low: i32, high: i32, of: f32) -> f32 { self.within(low, high) as f32 / of }
    /// A color whose channels were multiplied by its alpha.
    fn premultiplied(&mut self) -> u32 {
        let c = self.color();
        let a = c >> 24;
        [0, 8, 16].iter().fold(a << 24, |to, by| to | ((c >> by & 255) * a / 255) << by)
    }
    fn rect(&mut self, width: usize, height: usize) -> [i32; 4] {
        let (x, y) = (self.within(-9, width as i32), self.within(-9, height as i32));
        [x, y, x + self.within(0, 40), y + self.within(0, 30)]
    }

    fn shape(&mut self) -> [u32; block::SHAPE] {
        let mut s = [0f32; block::SHAPE];
        let (x, y) = (self.part(-40, 120, 4.0), self.part(-40, 120, 4.0));
        if self.one_in(2) {
            let by = self.of(&[1.0, 1.0, 0.5, 2.0]);
            (s[0], s[4], s[2], s[5]) = (by, by, self.part(-20, 20, 2.0), self.part(-20, 20, 2.0));
            (s[18], s[19]) = (1.0 / by, 1.0 / by);
        } else {
            s[..6].fill_with(|| self.part(-300, 300, 128.0));
            (s[2], s[5]) = (s[2] * 10.0, s[5] * 10.0);
            (s[18], s[19]) = (self.part(1, 300, 64.0), self.part(1, 300, 64.0));
        }
        (s[6], s[7]) = (x, y);
        (s[8], s[9]) = (x + self.part(0, 160, 4.0), y + self.part(0, 160, 4.0));
        if self.one_in(2) { s[10..18].fill_with(|| self.part(0, 60, 4.0)); }
        s.map(f32::to_bits)
    }

    fn paint(&mut self, world: &World, target: u32, out: &mut Vec<u32>) {
        let from = self.next() as u32 % source::COUNT;
        let mut b = vec![0u32; block::WORDS];
        b[..block::SHAPE].copy_from_slice(&self.shape());
        let mut f = if self.one_in(2) { self.next() as u32 % blend::COUNT } else { 0 };
        if self.one_in(3) { f |= flags::OPAQUE; }
        if self.one_in(4) {
            f |= flags::HOLE;
            b[block::HOLE..block::MATRIX].copy_from_slice(&self.shape()[6..18]);
        }
        b[block::OPACITY] = if self.one_in(2) { 255 } else { self.next() as u32 % 256 };
        let of = self.of(&[1.0, 64.0, 4096.0]);
        b[block::MATRIX..block::OPACITY].fill_with(|| self.part(-130, 130, of).to_bits());
        let single = from == source::PICTURE && self.one_in(4);
        let texture = if single { self.of(&[14, 15]) } else if source::samples(from) { self.source(target) } else { 0 };
        b[block::COLOR] = self.premultiplied();
        if source::stops(from) {
            if self.one_in(3) { f |= flags::REPEAT; }
            let count = self.within(1, 6) as usize;
            let mut places: Vec<f32> = (0..count).map(|_| self.part(-4, 20, 16.0)).collect();
            places.sort_by(f32::total_cmp);
            b[block::COUNT] = count as u32;
            for i in 0..count {
                let apart = if i == 0 { 0.0 } else { places[i] - places[i - 1] };
                b.extend([places[i].to_bits(), if apart > 0.0 { (1.0 / apart).to_bits() } else { 0 }, self.premultiplied()]);
            }
            b[block::COLOR] = 0;
        } else if from == source::SHADOW {
            let (w, h) = (self.part(0, 30, 2.0), self.part(0, 30, 2.0));
            let r = if self.one_in(3) { 0.0 } else { w.min(h) * self.part(0, 4, 4.0) };
            b[block::FROM..block::TAPS].copy_from_slice(&[w, h, r, self.part(1, 200, 64.0)].map(f32::to_bits));
            if self.one_in(3) { f |= flags::INSIDE; }
        } else if texture != 0 {
            let image = &world.images[&texture];
            let (width, height) = (image.width as i32, image.height as i32);
            let (x, y) = (self.within(0, width - 1), self.within(0, height - 1));
            b[block::FROM..block::TAPS].copy_from_slice(&[x, y, self.within(x + 1, width), self.within(y + 1, height)].map(|v| v as u32));
            b[block::COLOR] = 0;
            if from == source::PICTURE {
                b[block::TAPS] = self.of(&[1, 1, 1, 2, 3, 8]);
                for flag in [flags::REPEAT, flags::NEAREST, flags::SOLID] { if self.one_in(3) { f |= flag; } }
                if single || self.one_in(4) {
                    f |= self.of(&[flags::RED, flags::ALPHA]);
                    b[block::COLOR] = self.premultiplied();
                }
            } else {
                let places = [1.0, 0.0, self.part(-20, 30, 1.0), 0.0, 1.0, self.part(-20, 30, 1.0)];
                b[block::MATRIX..block::OPACITY].copy_from_slice(&places.map(f32::to_bits));
                if self.one_in(2) { f |= flags::DOWN; }
                let count = self.within(1, paint::WEIGHTS as i32) as u32;
                let side = 65_536 / (2 * count);
                b[block::COUNT] = count;
                b.extend((0..count).map(|i| if i == 0 { 65_536 - 2 * side * (count - 1) } else { side }));
            }
        }
        let image = &world.images[&target];
        let rects: Vec<_> = (0..self.within(1, 3)).map(|_| self.rect(image.width, image.height)).collect();
        paint::encode(out, from, f, texture.into(), &b, &rects);
    }

    fn source(&mut self, target: u32) -> u32 {
        let any = self.of(&[1, 2, 3, 11, 11, 12, 13]);
        if any == target { 11 } else { any }
    }

    /// The command with parameters, for any pipeline but the one that reads a table.
    fn instances(&mut self, world: &World, target: u32, out: &mut Vec<u32>) {
        let pipe = self.of(&[2, 3, 4, 5, 6, 7, 9, 10, 11, 12, 13, 14, 15, 16, 16, 17, 17]);
        let lcd = self.next() as u32 & 1;
        let texture = match pipe {
            p::BITMAP_TEXT => 14,
            p::COVERAGE | p::COVERAGE_OVER if lcd == 0 => self.of(&[14, 15]),
            _ if draw::sampled(pipe) => self.source(target),
            _ => 0,
        };
        let (width, height) = world.images.get(&texture).map_or((1, 1), |i| (i.width as i32, i.height as i32));
        let to = &world.images[&target];
        let instances: Vec<_> = (0..self.within(1, 3)).map(|_| {
            let mut a = [0u32; 16];
            let (x, y) = (self.within(-15, 30), self.within(-15, 30));
            let (tx, ty) = (self.within(0, width - 1), self.within(0, height - 1));
            let (w, h) = (self.within(1, width - tx), self.within(1, height - ty));
            let signed = |v: &[i32]| -> Vec<u32> { v.iter().map(|&v| v as u32).collect() };
            let some = match pipe {
                p::COPY_SCALED => vec![x, y, tx, ty, self.within(1, 6)],
                p::NEAREST_SCALED => vec![x, y, self.within(1, 70), self.within(1, 50), tx, ty, w, h],
                p::BOX_FILTER => vec![x, y, self.within(1, w), self.within(1, h), tx, ty, w, h],
                p::OVER | p::OVER_STRAIGHT | p::COVERAGE_OVER => vec![x, y, tx, ty],
                p::COVERAGE => vec![x, y, tx, ty, lcd as i32],
                p::BITMAP_TEXT => vec![x, y, tx, ty, w.min(8), h, self.within(1, 4), 0],
                p::LINE => vec![x, y, self.within(-20, 60), self.within(-20, 60)],
                p::TRIANGLE => (0..6).map(|_| self.within(-20, 60)).collect(),
                p::CIRCLE_FILL | p::CIRCLE_OUTLINE => vec![x + 15, y + 15, self.within(0, 30)],
                p::ROUNDED_RECT => vec![x, y, self.within(0, 45), self.within(0, 35), self.within(0, 20)],
                p::GRADIENT_V => vec![y, self.within(1, 60), self.color() as i32],
                _ => vec![],
            };
            a[..some.len()].copy_from_slice(&signed(&some));
            let [x0, y0, x1, y1] = self.rect(to.width, to.height);
            // No texel outside of a texture may be named.
            let have = match pipe {
                p::COPY_SCALED => [x - tx * some[4], y - ty * some[4], x + (width - tx) * some[4], y + (height - ty) * some[4]],
                p::OVER | p::OVER_STRAIGHT | p::COVERAGE | p::COVERAGE_OVER => [x - tx, y - ty, x - tx + width, y - ty + height],
                _ => [x0, y0, x1, y1],
            };
            let (x0, y0) = (x0.max(have[0]), y0.max(have[1]));
            draw::Instance { rect: [x0, y0, x1.min(have[2]).max(x0), y1.min(have[3]).max(y0)], params: a }
        }).collect();
        let color = match pipe {
            p::OVER | p::OVER_STRAIGHT => self.within(0, 3) as u32,
            p::COPY_SCALED => lcd,
            p::COVERAGE_OVER | p::SOLID_OVER => self.premultiplied(),
            _ => self.color(),
        };
        draw::encode(out, pipe, color, texture.into(), 0, 0, &instances);
    }

    fn damage(&mut self, words: &mut Vec<u32>) {
        for _ in 0..self.within(1, 2) {
            if words.is_empty() { return; }
            let at = self.next() as usize % words.len();
            match self.next() % 9 {
                0 => words.truncate(at),
                1 => words.insert(at, self.color()),
                2 => { words.remove(at); }
                3 => { let to = (at + self.within(1, 24) as usize).min(words.len()); words.extend_from_within(at..to) }
                4 => words[at] = self.color(),
                5 => words[at] ^= 1 << (self.next() % 32),
                6 => words[at] = self.of(&[0, 1, u32::MAX, i32::MAX as u32, i32::MIN as u32, 1 << 16, 1 << 14]),
                7 => words[at] = self.within(-70, 70) as u32,
                _ => words[at] = self.of(&words[..]),
            }
        }
    }

    fn stream(&mut self, world: &World) -> Vec<u32> {
        let mut words = Vec::new();
        let mut target = self.of(&[1, 2, 3]);
        words_of::begin(&mut words, target.into());
        for _ in 0..self.within(1, 7) {
            let (width, height) = (world.images[&target].width, world.images[&target].height);
            match self.next() % 24 {
                0 => { target = self.of(&[1, 2, 3]); words_of::begin(&mut words, target.into()); }
                1 => words_of::clear(&mut words, self.color()),
                2 | 3 => words.extend([cmd::SCISSOR, 6].into_iter().chain(self.rect(width, height).map(|v| v as u32))),
                4 => {
                    let rects: Vec<_> = (0..self.within(0, 5)).map(|_| self.rect(width, height)).collect();
                    words_of::draw(&mut words, p::SOLID, self.color(), &rects);
                }
                5 => words_of::draw_buffer(&mut words, p::SOLID, self.color(), RECTS, 16 * self.within(0, 20) as u32, self.within(0, 9) as u32),
                6 => {
                    let from = self.source(target);
                    let image = &world.images[&from];
                    if (image.format == format::R8G8B8A8) == (target == 3) {
                        let [w, h] = [image.width, image.height].map(|v| self.within(0, v as i32) as u32);
                        words_of::copy(&mut words, from.into(), [0, 0, w, h], target.into(), [self.within(0, 20) as u32, self.within(0, 20) as u32]);
                    }
                }
                7 => {
                    let from = self.source(target);
                    let image = &world.images[&from];
                    let [x, y, ..] = self.rect(width, height);
                    let (sx, sy) = (self.within(0, image.width as i32), self.within(0, image.height as i32));
                    words_of::draw_sampled(&mut words, p::COPY, from.into(), &[[x, y, x + self.within(0, image.width as i32 - sx), y + self.within(0, image.height as i32 - sy), sx, sy]]);
                }
                8..=10 => {
                    let shapes: Vec<_> = (0..self.within(0, 3)).map(|_| self.shape()).collect();
                    paint::encode_clips(&mut words, &shapes);
                }
                11..=16 => self.instances(world, target, &mut words),
                _ => self.paint(world, target, &mut words),
            }
        }
        words
    }
}

fn world(random: &mut Random) -> World {
    let images = [(1, 48, 32, format::B8G8R8A8), (2, 21, 37, format::B8G8R8A8), (3, 32, 20, format::R8G8B8A8),
                  (11, 40, 30, format::B8G8R8A8), (12, 16, 16, format::R8G8B8A8), (13, 1, 1, format::B8G8R8A8), (14, 40, 30, format::R8), (15, 9, 40, format::R8)];
    let images = images.map(|(id, width, height, format)| {
        let pixels = (0..width * height).map(|_| match format {
            format::R8 => [random.color() as u8, 0, 0, 255],
            _ if id == 12 => random.color().to_le_bytes(),
            _ => { let [b, g, r, a] = random.premultiplied().to_le_bytes(); [r, g, b, a] }
        }).collect();
        (id, Image { target: id < 11, format, width, height, pixels })
    });
    let rects = (0..32).flat_map(|_| random.rect(48, 32)).map(|v| v as u32).collect();
    World { images: images.into(), rects, programs: Default::default() }
}

#[test]
fn every_pixel_of_a_paint_and_of_a_clip_is_the_references() {
    let streams: usize = std::env::var("STREAMS").map_or(600, |n| n.parse().unwrap());
    let seed: u64 = std::env::var("SEED").map_or(1, |n| n.parse().unwrap());
    let mut random = Random(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
    let mut world = world(&mut random);
    let (mut taken, mut pixels, mut paints, mut clipped) = (0u64, 0u64, [0u32; source::COUNT as usize], [0u32; p::COUNT as usize]);
    // How many channels are 1 and how many are further away.
    let mut apart = [0u64; 2];
    for round in 0..streams {
        let words = random.stream(&world);
        let Ok(plan) = stream::validate_paints(&words[..], &world) else { continue };
        taken += 1;
        let (mut at, mut holds) = (0, false);
        while at < words.len() {
            match words[at] {
                cmd::BEGIN => holds = false,
                paint::CLIP => holds = words[at + 2] > 0,
                paint::PAINT => paints[words[at + 2] as usize] += 1,
                draw::COMMAND if holds => clipped[words[at + 2] as usize] += 1,
                _ => {}
            }
            at += words[at + 1] as usize;
        }
        let mut want = world.clone();
        want.follow(&words);
        let (_, copies) = world.run(&words);
        assert_eq!(copies, plan.shared, "round {round}: a stream pays for every copy");
        for (id, image) in &world.images {
            for (i, (got, want)) in image.pixels.iter().zip(&want.images[id].pixels).enumerate() {
                pixels += 1;
                let far = (0..4).map(|k| got[k].abs_diff(want[k])).max().unwrap();
                if far > 0 {
                    apart[usize::from(far > 1)] += 1;
                    if apart[1] < 10 && far > 1 { println!("round {round}: the image {id} at {}, {}: {got:?}, and {want:?} by the reference; {:?}", i % image.width, i / image.width, commands(&words)); }
                }
            }
        }
        // Each stream begins with the reference's pixels.
        world.images = want.images;
    }
    println!("{taken} streams, {pixels} pixels, {apart:?} apart by one and by more; paints {paints:?}, clipped {clipped:?}");
    assert!(paints.iter().all(|&n| n > 5) && [2, 3, 4, 5, 6, 7, 9, 10, 11, 12, 13, 14, 15, 16, 17].iter().all(|&i| clipped[i] > 0));
    assert_eq!(apart, [0, 0]);
}

/// A stranger's streams, two of three with damage: the check refuses each or lets the encoder have it, which translates all
/// that it gets. `CHECKS` is how many, for each of eight threads.
#[test]
fn a_damaged_stream_is_refused_or_translated() {
    let checks: usize = std::env::var("CHECKS").map_or(3_000, |n| n.parse().unwrap());
    let some = |seed: u64| {
        let mut random = Random((seed + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let world = world(&mut random);
        let mut taken = 0;
        for n in 0..checks {
            let mut words = random.stream(&world);
            if n % 3 != 0 { random.damage(&mut words); }
            let Ok(plan) = stream::validate_paints(&words[..], &world) else { continue };
            assert!(plan.work() <= gpu_abi::limits::WORK);
            taken += 1;
            let (mut enc, mut objects) = (encode::Enc::new(), encode::Objects::new());
            encode::translate(&mut enc, &mut objects, &words[..], &world, encode::Extras {
                vertex_buffer: VERTICES, scratch: SCRATCH, clears: [true; 3], data: DATA, data_width: DATA_WIDTH, flip_y: false, corrupt: None, suppress: None, swap: None });
            assert!(enc.finish().is_some(), "{words:?}");
        }
        taken
    };
    let taken: Vec<usize> = std::thread::scope(|s| (0..8).map(|seed| s.spawn(move || some(seed))).collect::<Vec<_>>().into_iter().map(|t| t.join().unwrap()).collect());
    println!("{taken:?} of {checks} each were taken");
    assert!(taken.iter().all(|&n| n > checks / 4 && n < checks * 9 / 10));
}

fn commands(words: &[u32]) -> Vec<(u32, u32, u32)> {
    let (mut at, mut all) = (0, Vec::new());
    while at < words.len() {
        all.push((words[at], words[at + 2], words[at + 3]));
        at += words[at + 1] as usize;
    }
    all
}

/// What is committed is what the generator writes.
#[test]
fn the_programs_are_those_that_the_generator_writes() {
    let to = std::env::temp_dir().join(format!("paints-{}", std::process::id()));
    generator::generate(&to);
    let committed = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../kernel/src/gpu/virgl/paints");
    let names = |at: &std::path::Path| { let mut n: Vec<_> = std::fs::read_dir(at).unwrap().map(|e| e.unwrap().file_name()).collect(); n.sort(); n };
    assert_eq!(names(&to), names(&committed));
    for name in names(&to) { assert!(std::fs::read(to.join(&name)).unwrap() == std::fs::read(committed.join(&name)).unwrap(), "{name:?}"); }
    std::fs::remove_dir_all(to).unwrap();
}
