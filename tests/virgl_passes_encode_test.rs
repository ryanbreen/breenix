//! What the VirGL encoder draws together must leave the pixels that the stream's own order
//! leaves. A small model of the device runs the encoded commands with a value for each pixel
//! that says what was drawn there and over what, and is compared with the stream taken one
//! instance at a time.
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
use gpu_abi::{draw, format, pipeline, stream::{self, SourceInfo, TargetInfo}};
use virgl::{encode, wire::{self, ccmd}};

const SIDE: usize = 64;
const TARGET: u32 = 19;
const SCRATCH: u32 = 20;
const VERTICES: u32 = 27;
const INFO: TargetInfo = TargetInfo { width: SIDE as u32, height: SIDE as u32, format: format::B8G8R8A8, invalid: false };

struct View;
impl encode::Bindings for View {
    fn target(&self, h: u64) -> Option<encode::TargetRes> { (h == 1).then_some(encode::TargetRes { id: TARGET, format: wire::format::B8G8R8A8_UNORM, info: INFO }) }
    fn source(&self, h: u64) -> Option<encode::SourceRes> {
        let side = SIDE as u32;
        [(1, TARGET), (2, 30)].into_iter().find(|s| s.0 == h)
            .map(|(_, id)| encode::SourceRes { id, format: wire::format::B8G8R8A8_UNORM, width: side, height: side })
    }
    fn buffer_rect(&self, _: u64, _: u64) -> [i32; 4] { panic!("no buffer") }
    fn buffer_word(&self, _: u64, _: u64) -> u32 { panic!("no buffer") }
}

type Picture = Vec<u64>;
fn blank() -> Picture { vec![0; SIDE * SIDE] }
fn mix(values: &[u32], under: u64) -> u64 {
    values.iter().fold(under ^ 0xcbf2_9ce4_8422_2325, |h, &v| (h ^ u64::from(v)).wrapping_mul(0x0100_0000_01b3).rotate_left(17))
}
fn fill(to: &mut Picture, [x0, y0, x1, y1]: [u32; 4], value: impl Fn(usize, usize) -> u64) {
    for y in y0 as usize..y1 as usize { for x in x0 as usize..x1 as usize { to[y * SIDE + x] = value(x, y); } }
}
/// The mark of an instance: parameters that the clip does not read.
const MARK: usize = 12;
const BLENDS: usize = 13;
fn colour(c: u32) -> u32 { (c >> 24) << 24 | c & 0xffffff }
/// A copied texel says where it came from.
fn texel(x: usize, y: usize) -> u64 { mix(&[7, x as u32, y as u32], 0) }

/// The stream's own meaning: each command after the last, and all of a blended command over
/// what was there before it.
fn meaning(words: &[u32]) -> Picture {
    let mut out = blank();
    let (mut at, mut scissor) = (0, None);
    while at < words.len() {
        let w = &words[at..at + words[at + 1] as usize];
        match w[0] {
            stream::cmd::SCISSOR => scissor = Some([2, 3, 4, 5].map(|k| w[k] as i32)),
            stream::cmd::DRAW => for r in w[5..].chunks_exact(4) {
                let r = core::array::from_fn(|k| r[k] as i32);
                if let Some(r) = stream::clipped(r, INFO.width, INFO.height, scissor) { fill(&mut out, r, |_, _| mix(&[colour(w[3])], 1)); }
            },
            stream::cmd::COPY => {
                let r = [4, 5, 6, 7, 10, 11].map(|k| w[k]);
                if let Some([sx, sy, w, h, x, y]) = stream::copy_clip(r, [INFO.width; 2], [INFO.width; 2]) {
                    fill(&mut out, [x, y, x + w, y + h], |px, py| texel(px + sx as usize - x as usize, py + sy as usize - y as usize));
                }
            }
            draw::COMMAND => {
                let before = out.clone();
                for i in w[draw::HEADER..].chunks_exact(draw::INSTANCE) {
                    let i = draw::Instance { rect: core::array::from_fn(|k| i[k] as i32), params: core::array::from_fn(|k| i[4 + k]) };
                    let source = Some(SourceInfo { width: INFO.width, height: INFO.height, format: 0, invalid: false });
                    let Some(r) = draw::source_clip(w[2], i, source).and_then(|i| draw::clip(w[2], i, INFO.width, INFO.height, scissor)) else { continue };
                    let blends = i.params[BLENDS] != 0;
                    fill(&mut out, r, |x, y| mix(&[i.params[MARK]], if blends { before[y * SIDE + x] } else { 2 }));
                }
            }
            _ => {}
        }
        at += w.len();
    }
    out
}

/// What the device does with the encoded commands: the picture, its draws, and its copies.
fn device(words: &[u32]) -> (Picture, usize, usize) {
    let mut enc = encode::Enc::new();
    encode::translate(&mut enc, &mut encode::Objects::new(), words, &View, encode::Extras {
        vertex_buffer: VERTICES, scratch: [SCRATCH; 2], clears: [false; 3], data: 0, data_width: 1024, flip_y: false, corrupt: None, suppress: None, swap: None });
    let (mut target, mut scratch, mut vertices, mut constants) = (blank(), blank(), vec![0u32; 1 << 18], Vec::new());
    let (mut draws, mut copies) = (0, 0);
    for chunk in enc.finish().unwrap() {
        let mut at = 0;
        while at < chunk.len() {
            let head = chunk.word(at);
            let w: Vec<u32> = (at + 1..at + 1 + (head >> 16) as usize).map(|k| chunk.word(k)).collect();
            at += 1 + w.len();
            match head & 255 {
                ccmd::RESOURCE_INLINE_WRITE if w[0] == VERTICES => {
                    let first = w[5] as usize / 4;
                    vertices[first..first + w.len() - 11].copy_from_slice(&w[11..]);
                }
                ccmd::SET_CONSTANT_BUFFER => constants = w[2..].to_vec(),
                ccmd::RESOURCE_COPY_REGION => {
                    assert_eq!((w[0], w[5]), (SCRATCH, TARGET), "only what a blend needs is copied");
                    assert_eq!([w[2], w[3]], [w[7], w[8]]);
                    fill(&mut scratch, [w[2], w[3], w[2] + w[10], w[3] + w[11]], |x, y| target[y * SIDE + x]);
                    copies += 1;
                }
                ccmd::DRAW_VBO => {
                    draws += 1;
                    for quad in vertices[w[0] as usize * 2..][..w[1] as usize * 2].chunks_exact(12) {
                        let pixel = |v: u32| ((f32::from_bits(v) + 1.0) * 8192.0) as u32;
                        let r = [pixel(quad[0]), pixel(quad[1]), pixel(quad[8]), pixel(quad[9])];
                        let c = &constants;
                        fill(&mut target, r, |x, y| match (c.len(), c[3]) {
                            (4, 0) => texel(x.wrapping_add_signed(c[0] as i32 as isize), y.wrapping_add_signed(c[1] as i32 as isize)),
                            (4, _) => {
                                let [r, g, b, a] = core::array::from_fn(|k| (f32::from_bits(c[k]) * 255.0).round() as u32);
                                mix(&[a << 24 | r << 16 | g << 8 | b], 1)
                            }
                            _ => mix(&[c[MARK]], if c[BLENDS] != 0 { scratch[y * SIDE + x] } else { 2 }),
                        });
                    }
                }
                _ => {}
            }
        }
    }
    (target, draws, copies)
}

fn instance(rect: [i32; 4], mark: u32, blends: bool) -> draw::Instance {
    let mut params = [0; 16];
    (params[MARK], params[BLENDS]) = (mark, blends.into());
    draw::Instance { rect, params }
}
fn over(out: &mut Vec<u32>, instances: &[draw::Instance]) { draw::encode(out, pipeline::OVER, 0, 2, 0, 0, instances); }
fn shapes(out: &mut Vec<u32>, instances: &[draw::Instance]) { draw::encode(out, pipeline::COPY, 0, 2, 0, 0, instances); }

#[test]
fn a_line_of_characters_takes_one_copy_and_one_draw_for_those_alike() {
    let mut words = Vec::new();
    stream::encode::begin(&mut words, 1);
    for x in 0..6 { over(&mut words, &[instance([x * 8, 0, x * 8 + 7, 9], 3, true)]); }
    let (picture, draws, copies) = device(&words);
    assert_eq!((draws, copies), (6, 1), "places that nothing was drawn in since the copy share it");
    assert!(picture == meaning(&words));

    // The third lies on the first, so it blends with it, and needs a copy made after it.
    over(&mut words, &[instance([4, 4, 12, 12], 4, true)]);
    let (picture, draws, copies) = device(&words);
    assert_eq!((draws, copies), (7, 2));
    assert!(picture == meaning(&words));

    let mut words = Vec::new();
    stream::encode::begin(&mut words, 1);
    shapes(&mut words, &[0, 10, 20, 30].map(|x| instance([x, 0, x + 9, 9], 5, false)));
    stream::encode::copy(&mut words, 2, [3, 4, 20, 20], 1, [10, 30]);
    let (picture, draws, copies) = device(&words);
    assert_eq!((draws, copies), (2, 0), "a copy into the target is a draw");
    assert!(picture == meaning(&words));
}

/// A target and a source as large as a screen.
struct Wide;
const WIDE: u32 = 4096;
impl encode::Bindings for Wide {
    fn target(&self, h: u64) -> Option<encode::TargetRes> {
        (h == 1).then_some(encode::TargetRes { id: TARGET, format: wire::format::B8G8R8A8_UNORM, info: TargetInfo { width: WIDE, height: WIDE, ..INFO } })
    }
    fn source(&self, _: u64) -> Option<encode::SourceRes> {
        Some(encode::SourceRes { id: 30, format: wire::format::B8G8R8A8_UNORM, width: WIDE, height: WIDE })
    }
    fn buffer_rect(&self, _: u64, _: u64) -> [i32; 4] { panic!("no buffer") }
    fn buffer_word(&self, _: u64, _: u64) -> u32 { panic!("no buffer") }
}
impl stream::Resolver for Wide {
    fn target(&self, h: u64) -> Option<TargetInfo> { encode::Bindings::target(self, h).map(|t| t.info) }
    fn source(&self, _: u64) -> Option<SourceInfo> { Some(SourceInfo { width: WIDE, height: WIDE, format: format::B8G8R8A8, invalid: false }) }
    fn buffer_size(&self, _: u64) -> Option<u64> { None }
    fn buffer_rect(&self, _: u64, _: u64) -> [i32; 4] { panic!("no buffer") }
}

/// The pixels of each copy to the scratch texture that the encoded commands make, in lists of those that follow one another.
fn copied(words: &[u32]) -> Vec<Vec<u64>> {
    let mut enc = encode::Enc::new();
    encode::translate(&mut enc, &mut encode::Objects::new(), words, &Wide, encode::Extras {
        vertex_buffer: VERTICES, scratch: [SCRATCH; 2], clears: [false; 3], data: 0, data_width: 1024, flip_y: false, corrupt: None, suppress: None, swap: None });
    let (mut sizes, mut drawn) = (Vec::<Vec<u64>>::new(), true);
    for chunk in enc.finish().unwrap() {
        let mut at = 0;
        while at < chunk.len() {
            let head = chunk.word(at);
            match head & 255 {
                ccmd::RESOURCE_COPY_REGION if chunk.word(at + 1) == SCRATCH => {
                    if core::mem::take(&mut drawn) { sizes.push(Vec::new()); }
                    sizes.last_mut().unwrap().push(u64::from(chunk.word(at + 11)) * u64::from(chunk.word(at + 12)));
                }
                ccmd::DRAW_VBO => drawn = true,
                _ => {}
            }
            at += 1 + (head >> 16) as usize;
        }
    }
    sizes
}

#[test]
fn the_estimate_charges_what_the_copies_take() {
    let corners = |pairs: usize, side: i32| {
        let mut words = Vec::new();
        stream::encode::begin(&mut words, 1);
        for _ in 0..pairs {
            for at in [0, side - 1] { over(&mut words, &[instance([at, at, at + 1, at + 1], 0, false)]); }
        }
        let plan = stream::validate(&words[..], &Wide).unwrap();
        let sizes = copied(&words);
        assert_eq!(sizes.len() as u64, plan.shared);
        let sizes = sizes.concat();
        let charged = plan.estimate - plan.area * stream::steps(pipeline::OVER, false).unwrap();
        assert_eq!(sizes.iter().sum::<u64>(), charged, "{pairs} pairs");
        sizes
    };
    assert_eq!(corners(1, 256), [256 * 256], "one copy for two draws takes what lies between them");
    assert_eq!(corners(1, 300), [1, 1], "it is not worth more than another copy");
    // Each pair lies on the last one, so it needs copies of its own.
    let sizes = corners(600, 256);
    assert_eq!(sizes.iter().filter(|&&size| size > 1).count(), 256, "a submission's copies take a bounded number of such pixels");
}

/// The 65th place that a pass draws into ends it, and what is drawn there is copied once.
#[test]
fn a_draw_that_a_pass_has_no_room_for_is_copied_with_the_next_ones() {
    let mut words = Vec::new();
    stream::encode::begin(&mut words, 1);
    over(&mut words, &[instance([0, 0, 1, 1], 0, false)]);
    for n in 0..63 { stream::encode::draw(&mut words, pipeline::SOLID, 0xff00_0000, &[[2 * n, 2000, 2 * n + 1, 2001]]); }
    over(&mut words, &[instance([1, 1, 513, 513], 0, false)]);
    let plan = stream::validate(&words[..], &Wide).unwrap();
    let sizes = copied(&words);
    let charged = plan.estimate - 63 - (plan.area - 63) * stream::steps(pipeline::OVER, false).unwrap();
    assert_eq!(sizes, [vec![1], vec![512 * 512]]);
    assert_eq!((charged, plan.shared), (1 + 512 * 512, 2));
}

/// The price and the translation mean the same by a blended draw that needs a copy.
#[test]
fn a_stream_pays_for_every_copy_that_it_makes_the_device_take() {
    let mut random = Random(0x2545_f491_4f6c_dd1d);
    let (mut all, mut shared) = (0, 0);
    for round in 0..4000 {
        let mut words = Vec::new();
        stream::encode::begin(&mut words, 1);
        // All in one corner, or in the whole of a large target.
        let reach = [60, 600, WIDE - 40][round % 3];
        for _ in 0..1 + random.below(160) {
            let [x, y] = [0; 2].map(|_| random.below(reach) as i32);
            let place = [x, y, x + 1 + random.below(20) as i32, y + 1 + random.below(20) as i32];
            match random.below(48) {
                0 => stream::encode::begin(&mut words, 1),
                1 => stream::encode::copy(&mut words, 2, [5, 5, 9, 9], 1, [x as u32, y as u32]),
                2 => stream::encode::copy(&mut words, 1, [5, 4000, 9, 9], 1, [x as u32, y as u32 / 2]),
                3 => { stream::encode::clear(&mut words, 7); }
                4 => words.extend([stream::cmd::SCISSOR, 6, 0, 0, WIDE, WIDE]),
                5 | 6 => shapes(&mut words, &[instance(place, 0, false)]),
                7..=9 => stream::encode::draw(&mut words, pipeline::SOLID, 7, &[place; 3]),
                _ => over(&mut words, &[instance(place, 0, false)]),
            }
        }
        let plan = stream::validate(&words[..], &Wide).unwrap();
        let sizes = copied(&words);
        assert_eq!(sizes.len() as u64, plan.shared, "round {round}");
        all += sizes.concat().len();
        shared += sizes.len();
    }
    assert!(all > shared && shared > 4000, "{all} copies in {shared} places");
}

struct Random(u64);
impl Random {
    fn below(&mut self, n: u32) -> u32 {
        self.0 ^= self.0 << 13; self.0 ^= self.0 >> 7; self.0 ^= self.0 << 17;
        (self.0 >> 32) as u32 % n
    }
    fn place(&mut self, side: u32) -> [i32; 4] {
        let [x, y] = [0; 2].map(|_| self.below(68) as i32 - 4);
        [x, y, x + 1 + self.below(side) as i32, y + 1 + self.below(side) as i32]
    }
}

#[test]
fn any_stream_leaves_the_pixels_of_its_own_order() {
    let mut random = Random(0x9e37_79b9_7f4a_7c15);
    for round in 0..3000 {
        let mut words = Vec::new();
        stream::encode::begin(&mut words, 1);
        for _ in 0..1 + random.below(24) {
            match random.below(5) {
                0 => stream::encode::draw(&mut words, pipeline::SOLID, 0xff00_0000 | random.below(4), &[random.place(20), random.place(9)]),
                1 => stream::encode::copy(&mut words, 2, [random.below(30), random.below(30), 1 + random.below(30), 1 + random.below(30)], 1, [random.below(60), random.below(60)]),
                2 => {
                    let [x0, y0, x1, y1] = random.place(60);
                    words.extend([stream::cmd::SCISSOR, 6].into_iter().chain([x0, y0, x1, y1].map(|v| v.max(0) as u32)));
                }
                kind => {
                    let instances: Vec<_> = (0..1 + random.below(7)).map(|_| {
                        instance(random.place(14), random.below(6), kind == 3)
                    }).collect();
                    if kind == 3 { over(&mut words, &instances) } else { shapes(&mut words, &instances) }
                }
            }
        }
        let (picture, ..) = device(&words);
        assert!(picture == meaning(&words), "round {round}: {words:?}");
    }
}
