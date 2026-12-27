//! The templates: pictures to start from. Each is a recipe that draws itself on the part of an empty drawing that the view
//! shows (`super::easel`), so nothing that happens to a drawing ever reaches the template it came from.
//!
//! The order is the one in which the sheet shows them (`super::sheet`).
use super::{canvas::textures::Paint, easel::{of, plain, Easel, Spot, PIXEL}, text::Faces};
use libcollab::wire::{Area, DrawOp};

#[path = "mars.rs"] mod mars;
#[path = "saturn.rs"] mod saturn;

pub struct Template {
    pub name: &'static str,
    draw: fn(&mut Easel),
}
impl Template {
    /// What draws it on that part of white paper.
    pub fn ops(&self, area: Area, faces: &Faces) -> Vec<DrawOp> {
        let mut easel = Easel::new(area, faces);
        (self.draw)(&mut easel);
        easel.into_ops()
    }
}
pub const TEMPLATES: [Template; 12] = [
    Template { name: "Volcano", draw: volcano },
    Template { name: "Slime Monster", draw: monster },
    Template { name: "Rocket", draw: rocket },
    Template { name: "Dragon Castle", draw: castle },
    Template { name: "Under the Sea", draw: reef },
    Template { name: "Robot", draw: robot },
    Template { name: "Race Track", draw: race },
    Template { name: "Haunted House", draw: haunted },
    Template { name: "Comic Book", draw: comic },
    Template { name: "Saturn Night", draw: saturn::night },
    Template { name: "Mars", draw: mars::desert },
    Template { name: "Color Me In", draw: outlines },
];

const CRAYON: u8 = 1;
const CHALK: u8 = 2;
const SPRAY: u8 = 3;
const BRICKS: u8 = 4;
const STRIPES: u8 = 5;
const DOTS: u8 = 6;
const GRASS: u8 = 7;
const WOOD: u8 = 8;
const LAVA: u8 = 9;
const SLIME: u8 = 10;

/// The fonts, by their places in the panel.
const POPPINS: usize = 0;
const BANGERS: usize = 1;
const CHEWY: usize = 3;
const BUBBLES: usize = 5;
const SCHOOLBELL: usize = 7;
const MARKER: usize = 8;
const CREEPSTER: usize = 9;
const WET_PAINT: usize = 10;

/// The line round what a child would color in.
const INK: u32 = 0x2A2233;
const WHITE: u32 = 0xFFFFFF;

// ---- What more than one of them has ----

/// A round eye that looks to where its pupil lies, with a glint in it.
fn eye(e: &mut Easel, at: Spot, r: i32, (dx, dy): Spot) {
    let pupil = (at.0 + dx * r / 24, at.1 + dy * r / 24);
    e.disc(at, r, plain(WHITE)).no_pen();
    e.disc(pupil, r * 11 / 20, plain(INK)).disc((pupil.0 - r / 5, pupil.1 - r / 5), r / 6, plain(WHITE)).pen(4, INK);
}
/// A cloud with a flat foot.
fn cloud(e: &mut Easel, (x, y): Spot, percent: i32, color: u32) {
    let puffs = [(-70, -14, 26), (-32, -34, 36), (20, -40, 42), (64, -18, 30)];
    e.at(x, y, percent);
    for (x, y, r) in puffs { e.disc((x, y), r, plain(color)); }
    e.rect((-72, -30), (68, 12), plain(color)).disc((-74, -8), 20, plain(color)).disc((72, -10), 22, plain(color));
}
/// A star with four points.
fn twinkle(e: &mut Easel, (x, y): Spot, percent: i32, color: u32) {
    e.at(x, y, percent).area(&[(0, -24), (5, -5), (24, 0), (5, 5), (0, 24), (-5, 5), (-24, 0), (-5, -5)], plain(color));
}
/// Points on two circles in turn: a star, a burst, or the rays of a sun.
fn star(points: i32, (outer, inner): (i32, i32), squash: i32) -> Vec<Spot> {
    (0..points * 2).map(|i| {
        let (r, turn) = (if i % 2 == 0 { outer } else { inner }, std::f32::consts::PI * i as f32 / points as f32);
        ((r as f32 * turn.sin()) as i32, (-(r * squash / 100) as f32 * turn.cos()) as i32)
    }).collect()
}
/// A palm that stands with its foot at the middle.
fn palm(e: &mut Easel) {
    e.limb(&[(0, 8), (8, -70), (30, -140), (62, -196)], 17, of(WOOD, 0xA9713F));
    for (degrees, color) in [(-165, 0x2F8A4A), (-20, 0x2F8A4A), (-128, 0x3DA557), (-58, 0x3DA557), (-195, 0x54BE62), (18, 0x54BE62)] {
        e.on((62, -198), degrees, |e| { e.blob(&[(0, 0), (34, -20), (74, -20), (112, 6), (72, 4), (34, 8)], plain(color)); });
    }
    e.disc((55, -184), 10, plain(0x7A4A28)).disc((72, -182), 10, plain(0x7A4A28));
}

/// A balloon with nothing said in it yet, and its tail.
fn balloon(e: &mut Easel, (x, y): Spot, (across, down): Spot, tip: Spot) {
    let (root, high) = (tip.0 / 2, down - 12);
    let paper = plain(WHITE);
    e.at(x, y, 100).pen(5, INK).area(&[(root - 17, high), tip, (root + 17, high)], paper);
    e.blob(&[(-across, 0), (-across * 5 / 6, -down * 3 / 4), (0, -down), (across * 5 / 6, -down * 3 / 4), (across, 0), (across * 5 / 6, down * 3 / 4), (0, down), (-across * 5 / 6, down * 3 / 4)], paper);
    // Where the two meet there is no line.
    e.no_pen().area(&[(root - 11, high - 2), (tip.0 + (root - tip.0) / 3, tip.1 + (high - tip.1) / 3), (root + 9, high - 2)], paper);
}

// ---- The pictures ----

fn volcano(e: &mut Easel) {
    let horizon = 424;
    e.ground(plain(0x33265C));
    e.land(&[(-10, 96), (250, 74), (520, 106), (770, 70), (1010, 100)], plain(0x6A2F6B));
    e.land(&[(-10, 190), (230, 172), (480, 204), (760, 166), (1010, 192)], plain(0xB33F63));
    e.land(&[(-10, 276), (270, 292), (560, 266), (1010, 288)], plain(0xEB6A50));
    e.land(&[(-10, 356), (300, 344), (1010, 360)], plain(0xFFAE57));
    // The smoke drifts off to the right.
    for (x, y, r) in [(968, 34, 76), (880, 52, 66), (796, 44, 58), (742, 80, 46), (694, 66, 44), (640, 40, 40), (668, 104, 36)] { e.at(x, y, 100).disc((0, 0), r, of(CHALK, 0x6C5872)); }
    e.at(262, horizon - 4, 100).disc((0, 0), 74, plain(0xFFE9A6));
    e.stage().rect((-10, horizon), (1010, 610), plain(0x2A5F8F));
    e.land(&[(-10, 470), (200, 462), (460, 474), (760, 462), (1010, 472)], plain(0x1F4D7C));
    e.land(&[(-10, 530), (260, 540), (600, 526), (1010, 538)], plain(0x173D67));
    for (x, y, wide) in [(262, 440, 62), (262, 456, 46), (262, 474, 54), (262, 492, 30)] { e.rect((x - wide, y - 3), (x + wide, y + 3), plain(0xFFCB7A)); }
    // The mountain, its bright side and its dark one.
    e.line(&[(600, 156), (690, 156)], 74, of(SPRAY, 0xFF9340));
    e.pen(5, INK).area(&[(360, 480), (430, 418), (478, 372), (510, 300), (556, 232), (592, 150), (700, 150), (734, 226), (786, 288), (826, 360), (900, 412), (1010, 446), (1010, 500), (700, 506)], of(CRAYON, 0x6B4552));
    e.no_pen().area(&[(674, 156), (698, 154), (731, 228), (783, 291), (823, 363), (898, 415), (1010, 450), (1010, 497), (820, 500), (760, 400), (716, 300), (700, 220)], of(CRAYON, 0x49303F));
    for ridge in [[(566, 236), (540, 300), (506, 356)], [(520, 370), (500, 410), (450, 440)], [(560, 330), (556, 372), (524, 420)]] { e.curve(&ridge, 7, of(CRAYON, 0x8E6069)); }
    // Lava down its side and into the sea, with a bright edge where it is hottest.
    let river = [(612, 158), (606, 214), (632, 268), (622, 320), (582, 372), (572, 424), (536, 474), (560, 506), (640, 512), (694, 494), (672, 440), (668, 388), (704, 330), (700, 270), (672, 214), (676, 158)];
    e.closed(&river, 10, plain(0xFFC04D)).blob(&river, of(LAVA, 0xE85414));
    e.curve(&[(690, 158), (722, 232), (742, 292), (790, 352), (806, 400)], 24, plain(0xFFC04D)).curve(&[(690, 158), (722, 232), (742, 292), (790, 352), (806, 400)], 14, of(LAVA, 0xE85414));
    e.oval((646, 152), (56, 13), plain(0xFFC04D)).oval((646, 153), (49, 9), of(LAVA, 0xE85414));
    // What it throws up.
    let fountain = [(618, 150), (610, 112), (628, 122), (640, 62), (656, 114), (680, 92), (674, 150)];
    e.closed(&fountain, 9, plain(0xFFC04D)).blob(&fountain, of(LAVA, 0xE85414));
    for (x, y, r) in [(584, 88, 9), (606, 52, 12), (680, 44, 10), (708, 98, 8), (562, 128, 7), (732, 132, 8)] { e.at(x, y, 100).disc((0, 0), r + 3, plain(0xFFC04D)).disc((0, 0), r, of(LAVA, 0xE85414)); }
    for (x, y, r) in [(534, 500, 26), (572, 514, 30), (616, 522, 28), (664, 512, 30), (704, 500, 24), (590, 486, 18), (650, 490, 16), (552, 484, 20), (620, 492, 26), (686, 486, 18)] { e.at(x, y, 100).disc((0, 0), r, of(CHALK, 0xE6D9DE)); }
    for (x, y) in [(480, 566), (830, 556), (900, 506), (690, 578)] { e.at(x, y, 100).curve(&[(-34, 0), (-17, -9), (0, 0), (17, -9), (34, 0)], 4, plain(0x6FA7CF)); }
    // A boat that keeps its distance.
    e.at(392, 496, 100).pen(4, INK).area(&[(-3, -112), (-3, -16), (-50, -16)], of(STRIPES, 0xD9443A)).area(&[(5, -100), (5, -16), (40, -16)], plain(0xFFF4DE));
    e.line(&[(1, -116), (1, 0)], 4, plain(INK)).area(&[(-58, -8), (58, -8), (38, 22), (-40, 22)], of(WOOD, 0xB5713B));
    // The beach in front.
    e.stage().blob(&[(-60, 520), (60, 496), (180, 514), (286, 556), (370, 640), (-60, 700)], plain(0xF3CF8C)).no_pen();
    e.blob(&[(-60, 548), (40, 530), (120, 562), (168, 640), (-60, 700)], of(GRASS, 0x4A9A45));
    e.at(74, 556, 118).pen(4, INK);
    palm(e);
    // A crab, who waves with both claws.
    let shell = plain(0xE4574B);
    e.at(212, 562, 100).pen(4, INK);
    for side in [-1, 1] {
        for (y, out, foot) in [(0, 42, 16), (6, 38, 24), (10, 28, 29)] { e.line(&[(side * 18, y), (side * out, y + 2), (side * (out + 5), foot)], 5, plain(INK)); }
        e.limb(&[(side * 22, -4), (side * 40, -12), (side * 42, -24)], 6, shell);
        e.on((side * 43, -34), side * 14, |e| { e.blob(&[(0, 14), (-12, 6), (-13, -10), (-6, -18), (-1, -3), (5, -19), (13, -10), (12, 6)], shell); });
        e.line(&[(side * 9, -12), (side * 10, -24)], 4, plain(INK));
    }
    e.oval((0, 0), (31, 19), shell);
    for side in [-1, 1] { e.no_pen().disc((side * 10, -27), 8, plain(WHITE)).disc((side * 10 + 2, -27), 4, plain(INK)).bow((side * 10, -27), (8, 8), (0, 360), 3, plain(INK)); }
    e.bow((0, 0), (11, 8), (15, 165), 4, plain(INK));
}

fn monster(e: &mut Easel) {
    e.ground(of(DOTS, 0x7C6BC4)).rect((-10, 452), (1010, 610), of(WOOD, 0xC98F55)).rect((-10, 440), (1010, 456), plain(0x4B3D8C));
    // A frame with nothing in it yet.
    e.at(112, 92, 80).pen(6, INK).rect((-104, -92), (104, 92), of(WOOD, 0xE0A243)).rect((-84, -72), (84, 72), plain(WHITE));
    // A window onto the night.
    e.at(880, 150, 100).rect((-84, -92), (84, 92), plain(0xF6EFD9)).rect((-70, -78), (70, 78), plain(0x22305E)).no_pen();
    e.disc((22, -30), 24, plain(0xFFE680)).disc((12, -36), 20, plain(0x22305E)).disc((-40, -46), 3, plain(WHITE)).disc((-30, 34), 3, plain(WHITE)).disc((46, 40), 3, plain(WHITE));
    e.rect((-4, -78), (4, 78), plain(0xF6EFD9)).rect((-70, -4), (70, 4), plain(0xF6EFD9)).pen(5, INK);
    let slime = of(SLIME, 0x5FD03A);
    e.at(520, 340, 112).no_pen().oval((0, 176), (290, 30), plain(0x8A5A30)).pen(5, INK);
    // Eyes on stalks, then the monster over the feet of them.
    let stalks = [([(-96, -60), (-150, -130), (-164, -186)], 38), ([(-30, -100), (-52, -180), (-62, -236)], 32), ([(40, -100), (48, -160), (52, -204)], 44), ([(110, -60), (150, -120), (156, -166)], 30)];
    for (stalk, r) in &stalks { e.limb(stalk, r * 3 / 4, slime); }
    e.limb(&[(-170, 40), (-240, 30), (-272, -20), (-256, -66)], 40, slime).limb(&[(170, 40), (238, 60), (282, 20), (290, -40)], 40, slime);
    e.blob(&[(-60, -124), (40, -130), (140, -92), (190, 0), (206, 90), (244, 150), (236, 182), (190, 172), (160, 192), (110, 176), (60, 196), (0, 178), (-60, 198), (-110, 176), (-160, 194), (-196, 172), (-246, 180), (-250, 148), (-208, 90), (-192, 0), (-146, -88)], slime);
    e.no_pen();
    // No line where an arm or a stalk grows out of it.
    for (stalk, r) in &stalks { e.on(stalk[0], 0, |e| { e.disc((0, -4), r * 3 / 8, slime); }); }
    e.curve(&[(-150, 44), (-196, 40), (-230, 32)], 40, slime).curve(&[(150, 40), (196, 50), (226, 52)], 40, slime).pen(5, INK);
    for (stalk, r) in &stalks { e.disc(stalk[2], r + 11, slime); }
    for (i, (stalk, r)) in stalks.iter().enumerate() { eye(e, stalk[2], *r, [(6, 6), (3, 8), (-3, 8), (-7, 5)][i]); }
    e.pen(5, INK).disc((-6, -48), 60, slime);
    eye(e, (-6, -48), 50, (0, 7));
    // A grin with teeth, and a tongue.
    e.pen(5, INK).blob(&[(-130, 36), (-60, 58), (0, 62), (60, 58), (130, 36), (110, 104), (50, 142), (-50, 142), (-110, 104)], plain(0x4A1238));
    e.no_pen().blob(&[(-46, 130), (-30, 104), (0, 112), (32, 102), (50, 128), (0, 142)], plain(0xF06C86)).pen(4, INK);
    for (x, y, tall) in [(-96, 47, 30), (-52, 58, 26), (-4, 61, 34), (46, 59, 24), (90, 48, 32)] { e.area(&[(x - 18, y), (x + 18, y - 1), (x, y + tall)], plain(0xFFF8E0)); }
    for (x, y, r) in [(-150, 110, 16), (150, 118, 20), (118, -42, 14), (-118, -20, 12)] { e.no_pen().disc((x, y), r, of(SLIME, 0x2F9E3C)); }
    // A small one that would like to be as big.
    let small = of(SLIME, 0xF06AC0);
    e.at(892, 506, 100).no_pen().oval((0, 58), (88, 14), plain(0x8A5A30)).pen(5, INK).limb(&[(0, -40), (6, -74), (18, -92)], 10, small);
    e.blob(&[(0, -56), (50, -34), (66, 20), (84, 52), (50, 58), (24, 50), (0, 62), (-26, 50), (-52, 60), (-84, 50), (-64, 16), (-50, -34)], small).disc((20, -98), 13, plain(0xFFD84A));
    eye(e, (-20, -8), 18, (-8, 0));
    eye(e, (24, -8), 18, (-8, 0));
    e.no_pen().bow((2, 20), (20, 14), (10, 170), 5, plain(INK));
    // Someone left their snack.
    e.at(140, 520, 100).pen(4, INK).blob(&[(-60, 20), (-10, 8), (52, 18), (66, 40), (0, 52), (-64, 40)], of(SLIME, 0x5FD03A)).area(&[(-22, -34), (26, -34), (18, 30), (-14, 30)], of(STRIPES, 0xE4473C)).no_pen();
    // What it said is still on the wall.
    e.at(108, 238, 100).pen(5, INK).blob(&[(-96, -24), (-62, -46), (-20, -40), (24, -50), (70, -42), (99, -18), (96, 16), (74, 34), (66, 62), (54, 62), (48, 38), (4, 36), (-6, 54), (-18, 54), (-24, 38), (-58, 40), (-66, 80), (-80, 80), (-84, 32), (-102, 8)], plain(0x33196B)).no_pen();
    for (x, y) in [(-4, 0), (4, 0), (0, -4), (0, 4), (-3, -3), (3, 3), (3, -3), (-3, 3)] { e.words("BLORP!", (x - 2, y), WET_PAINT, 47, plain(0x16131C)); }
    e.words("BLORP!", (-2, 0), WET_PAINT, 47, plain(0xFFE05C));
}

fn rocket(e: &mut Easel) {
    e.ground(plain(0x141536));
    e.curve(&[(40, 140), (260, 90), (520, 190), (760, 330), (1010, 330)], 110, of(SPRAY, 0x3B2A78)).curve(&[(120, 130), (330, 110), (560, 220), (780, 350), (1010, 350)], 34, of(SPRAY, 0x7A3FA0));
    for (x, y, r) in [(36, 40, 3), (120, 250, 2), (210, 40, 4), (316, 200, 3), (380, 40, 2), (470, 92, 3), (560, 40, 4), (650, 190, 2), (706, 60, 3), (960, 60, 4), (930, 300, 3), (600, 420, 3), (660, 300, 3), (70, 380, 3), (250, 320, 2), (980, 200, 2), (520, 470, 2), (760, 440, 3)] { e.at(x, y, 100).disc((0, 0), r, plain(0xFFF3C9)); }
    for (x, y, size, color) in [(300, 66, 90, 0xFFE27A), (612, 116, 60, 0xFFFFFF), (66, 306, 70, 0xFFFFFF), (948, 412, 80, 0xFFE27A)] { twinkle(e, (x, y), size, color); }
    // A planet with rings, one of lava, and a spotted one.
    e.at(826, 158, 100).turn(-16).bow((0, 0), (150, 40), (180, 360), 26, plain(INK)).bow((0, 0), (150, 40), (180, 360), 16, plain(0xC99B5C)).pen(5, INK).disc((0, 0), 86, of(STRIPES, 0xE8973A));
    e.no_pen().bow((0, 0), (150, 40), (0, 180), 26, plain(INK)).bow((0, 0), (150, 40), (-4, 184), 16, plain(0xF6D58E));
    e.at(128, 150, 100).pen(5, INK).disc((0, 0), 62, of(DOTS, 0x2FA7A0));
    e.at(612, 356, 100).no_pen().disc((0, 0), 44, plain(0xFFB347)).pen(5, INK).disc((0, 0), 36, of(LAVA, 0xE85414));
    // Smoke, fire, and the rocket.
    for (x, y, r) in [(28, 556, 70), (98, 546, 58), (40, 486, 44), (110, 492, 40), (178, 568, 50), (244, 584, 38), (296, 600, 28)] { e.at(x, y, 100).no_pen().disc((0, 0), r, of(CHALK, 0x9A97B8)); }
    e.at(384, 306, 122).turn(40);
    e.blob(&[(-36, 80), (-60, 132), (-50, 196), (-36, 172), (-26, 236), (-12, 212), (0, 300), (12, 212), (26, 236), (36, 172), (50, 196), (60, 132), (36, 80)], plain(0xFF7A29));
    e.blob(&[(-30, 80), (-44, 130), (-32, 168), (-20, 156), (0, 256), (20, 156), (32, 168), (44, 130), (30, 80)], plain(0xFFC93C));
    e.blob(&[(-22, 84), (-32, 126), (-18, 164), (0, 214), (18, 164), (32, 126), (22, 84)], plain(0xFFF0A0));
    let core = [(0, 108), (-14, 132), (-8, 156), (0, 184), (8, 156), (14, 132)];
    e.closed(&core, 9, plain(0xFF9A2E)).blob(&core, of(LAVA, 0xF0601A));
    e.pen(5, INK).area(&[(-44, -6), (-98, 66), (-94, 118), (-40, 72)], plain(0xE2453C)).area(&[(44, -6), (98, 66), (94, 118), (40, 72)], plain(0xE2453C));
    e.rect((-30, 70), (30, 90), plain(0x6E7285));
    e.blob(&[(0, -160), (34, -116), (52, -54), (54, 10), (40, 74), (0, 78), (-40, 74), (-54, 10), (-52, -54), (-34, -116)], plain(0xF6F2E6));
    e.blob(&[(0, -161), (22, -136), (40, -98), (0, -88), (-40, -98), (-22, -136)], plain(0xE2453C));
    e.area(&[(-53, 24), (0, 30), (53, 24), (48, 48), (0, 54), (-48, 48)], of(STRIPES, 0x3E7BD6));
    e.disc((0, -34), 32, plain(0xF2B233)).disc((0, -34), 22, plain(0x9BE0F5)).no_pen().bow((0, -34), (14, 14), (190, 260), 5, plain(WHITE));
    e.pen(5, INK).area(&[(-7, 58), (7, 58), (7, 116), (0, 126), (-7, 116)], plain(0xE2453C));
    // Somebody else is out here.
    e.at(752, 440, 100).turn(-10).no_pen().area(&[(-34, 24), (34, 24), (84, 116), (-84, 116)], of(CHALK, 0x54508C)).pen(5, INK);
    e.blob(&[(-44, 0), (-34, -44), (0, -62), (34, -44), (44, 0), (0, 10)], of(SLIME, 0x7BE04A));
    eye(e, (-14, -26), 13, (-6, 3));
    eye(e, (16, -26), 13, (-6, 3));
    e.pen(5, INK).oval((0, 10), (94, 24), plain(0xB8BED6)).no_pen();
    for (x, y, color) in [(-62, 8, 0xFF5D5D), (-22, 16, 0xFFD23F), (22, 16, 0x5DE08A), (62, 8, 0xFF5D5D)] { e.disc((x, y), 7, plain(color)); }
    // The moon in front.
    e.stage().pen(5, INK).land(&[(-40, 640), (300, 604), (520, 546), (760, 522), (1040, 530)], of(CRAYON, 0xB9BCD2)).no_pen();
    for (x, y, wide) in [(600, 580, 40), (742, 556, 30), (936, 572, 46), (840, 592, 20)] { e.oval((x, y), (wide, wide * 2 / 5), plain(0x7F83A3)).oval((x + 3, y + 3), (wide * 4 / 5, wide / 4), plain(0x999DBB)); }
    // A flag that wants a sign.
    e.at(888, 544, 100).pen(4, INK).limb(&[(0, 0), (0, -104)], 5, plain(0xE8EAF4)).area(&[(3, -104), (40, -98), (80, -104), (80, -54), (40, -48), (3, -54)], plain(WHITE));
}

fn castle(e: &mut Easel) {
    e.ground(plain(0x9ADCF2));
    e.at(70, 70, 100).no_pen().area(&star(12, (92, 62), 100), plain(0xFFD84A)).disc((0, 0), 52, plain(0xFFEB94));
    cloud(e, (560, 92), 90, WHITE);
    cloud(e, (238, 128), 66, WHITE);
    cloud(e, (930, 86), 76, WHITE);
    e.stage().land(&[(-10, 330), (140, 262), (330, 330), (560, 280), (760, 336), (1010, 270)], plain(0x86C98B));
    e.land(&[(-10, 392), (200, 344), (520, 372), (800, 340), (1010, 372)], plain(0x58AE62));
    e.land(&[(-10, 446), (300, 420), (640, 440), (1010, 408)], of(GRASS, 0x4C9A3C));
    // The moat, and the island that the castle stands on.
    e.at(338, 350, 110).pen(5, INK).oval((0, 128), (296, 74), plain(0x2F86C9)).oval((0, 108), (244, 50), of(GRASS, 0x5FAF46)).no_pen();
    for (x, y) in [(-236, 142), (220, 150), (-130, 184), (170, 178)] { e.curve(&[(x - 22, y), (x - 11, y - 6), (x, y), (x + 11, y - 6), (x + 22, y)], 4, plain(0xA8DCF5)); }
    let (wall, back, roof) = (of(BRICKS, 0xA59AB5), of(BRICKS, 0x857A9A), of(STRIPES, 0xD8433B));
    let flag = |e: &mut Easel, (x, y): Spot, color: u32| { e.line(&[(x, y), (x, y - 44)], 5, plain(INK)).area(&[(x + 2, y - 44), (x + 40, y - 32), (x + 2, y - 20)], plain(color)); };
    // The towers behind, the wall, and the towers in front.
    e.pen(5, INK);
    flag(e, (0, -214), 0x3E7BD6);
    e.rect((-50, -140), (50, 60), back).area(&[(-64, -138), (0, -216), (64, -138)], of(STRIPES, 0x3E7BD6));
    e.blob(&[(-13, -70), (-13, -96), (0, -110), (13, -96), (13, -70)], plain(0xFFE27A));
    e.rect((-130, -26), (130, 118), wall);
    for x in [-104, -52, 0, 52, 104] { e.rect((x - 15, -50), (x + 15, -24), wall); }
    for side in [-1, 1] {
        // The dragon's fire has had the other flag.
        if side < 0 { flag(e, (side * 158, -166), 0xFFC93C); }
        e.rect((side * 158 - 42, -80), (side * 158 + 42, 126), wall).area(&[(side * 158 - 58, -78), (side * 158, -168), (side * 158 + 58, -78)], roof);
        e.blob(&[(side * 158 - 12, -12), (side * 158 - 12, -38), (side * 158, -52), (side * 158 + 12, -38), (side * 158 + 12, -12)], plain(0x3A2F52));
        e.rect((side * 158 - 48, 60), (side * 158 + 48, 78), plain(0x857A9A));
        e.blob(&[(side * 88 - 10, 44), (side * 88 - 10, 22), (side * 88, 10), (side * 88 + 10, 22), (side * 88 + 10, 44)], plain(0x3A2F52));
    }
    // The gate, open over the moat.
    let arch = [(-46, 118), (-46, 50), (-34, 24), (0, 8), (34, 24), (46, 50), (46, 118)];
    e.area(&arch, plain(0x2B2140)).no_pen();
    for x in [-24, 0, 24] { e.line(&[(x, 22), (x, 70)], 5, plain(0x857A9A)); }
    for y in [36, 56] { e.line(&[(-40, y), (40, y)], 5, plain(0x857A9A)); }
    e.pen(5, INK).area(&[(-44, 118), (44, 118), (62, 214), (-62, 214)], of(WOOD, 0xB87A3F)).line(&[(-46, 60), (-60, 208)], 4, plain(INK)).line(&[(46, 60), (60, 208)], 4, plain(INK));
    // The dragon, who only wants to play.
    let (skin, belly, wing, claw) = (plain(0x3FA66B), plain(0xF4E3A0), plain(0xF08A3C), plain(0xFFF8E0));
    // An arm bends at its elbow, and its hand has three claws.
    let arm = |e: &mut Easel, [shoulder, elbow, hand]: [Spot; 3], degrees: i32| {
        e.pen(3, INK).on(hand, degrees, |e| { for y in [-11, 0, 11] { e.area(&[(-4, y - 7), (-28, y), (-4, y + 7)], claw); } });
        e.pen(5, INK).limb(&[shoulder, elbow, hand], 22, skin);
    };
    e.at(812, 340, 116).pen(5, INK);
    e.blob(&[(50, 120), (110, 134), (134, 110), (120, 76), (136, 72), (156, 112), (134, 152), (50, 160)], skin).area(&[(108, 84), (124, 38), (152, 78)], wing);
    e.blob(&[(0, -20), (4, -80), (34, -150), (44, -152), (70, -118), (104, -128), (114, -90), (146, -80), (136, -40), (152, -4), (110, 6), (76, 50), (30, 40)], wing);
    for tip in [(42, -146), (102, -122), (143, -78)] { e.line(&[(20, 10), tip], 5, plain(INK)); }
    for (x, y, degrees) in [(-6, -132, 60), (2, -98, 80), (6, -62, 76), (32, -28, 46), (62, 6, 50), (86, 48, 68)] { e.on((x, y), degrees, |e| { e.area(&[(-13, 6), (0, -20), (13, 6)], wing); }); }
    arm(e, [(-46, -14), (-84, 14), (-104, -8)], 28);
    e.blob(&[(-40, -160), (-10, -150), (0, -110), (2, -62), (40, -20), (78, 30), (90, 100), (64, 160), (-20, 164), (-72, 150), (-80, 90), (-66, 30), (-56, -20), (-58, -80), (-66, -130)], skin);
    e.no_pen().blob(&[(-44, -40), (-20, -20), (-2, 40), (4, 100), (-20, 150), (-62, 142), (-70, 88), (-58, 30)], belly);
    for (y, from, to) in [(-8, -50, -14), (24, -56, -4), (58, -64, 2), (92, -68, 4), (124, -66, -4)] { e.line(&[(from, y), (to, y + 3)], 4, plain(0xC9A95C)); }
    e.pen(5, INK);
    arm(e, [(22, 2), (12, 44), (-28, 40)], 0);
    // No line where it grows out of the body.
    e.no_pen().curve(&[(30, -12), (22, 4), (18, 20)], 22, skin).pen(5, INK);
    // The fire comes out between its jaws.
    e.area(&[(-46, -176), (-30, -222), (-22, -170)], belly).area(&[(-22, -170), (2, -210), (0, -156)], belly);
    e.blob(&[(-8, -140), (-24, -104), (-62, -86), (-104, -82), (-122, -92), (-108, -104), (-66, -114), (-40, -140)], skin);
    e.no_pen().area(&[(-34, -140), (-126, -146), (-112, -102), (-64, -112)], plain(0x7A1C2C));
    let flame = |e: &mut Easel, percent: i32, paint: Paint| {
        let tongues = [(0, -4), (-36, -26), (-84, -44), (-140, -76), (-124, -46), (-206, -58), (-170, -28), (-250, -8), (-174, 10), (-214, 40), (-134, 32), (-150, 62), (-84, 38), (-34, 18), (0, 8)];
        e.on((-88, -124), 12, |e| { e.area(&tongues.map(|(x, y)| (x * percent / 100, y * percent / 100)), paint); });
    };
    flame(e, 100, plain(0xFF7A29));
    flame(e, 82, plain(0xFFC93C));
    flame(e, 66, plain(0xFFF0A0));
    let core = [(38, 1), (8, -11), (-22, -17), (-50, -14), (-34, -1), (-46, 9), (-14, 12), (12, 9)];
    e.on((-180, -144), 12, |e| { e.closed(&core, 9, plain(0xFF9A2E)).blob(&core, of(LAVA, 0xF0601A)); });
    e.pen(4, INK);
    for (x, y) in [(-112, -142), (-90, -140)] { e.area(&[(x - 7, y), (x + 7, y), (x, y + 16)], claw); }
    e.area(&[(-112, -98), (-98, -100), (-107, -114)], claw).pen(5, INK);
    e.blob(&[(-34, -188), (2, -168), (2, -134), (-30, -124), (-70, -132), (-104, -138), (-136, -146), (-142, -164), (-126, -178), (-96, -172), (-66, -188)], skin);
    eye(e, (-56, -164), 17, (-7, 1));
    e.no_pen().disc((-124, -162), 5, plain(INK)).pen(5, INK);
    e.blob(&[(20, 96), (62, 92), (84, 130), (60, 168), (-6, 170), (-22, 154), (10, 144)], skin).blob(&[(-90, 172), (-84, 150), (-50, 146), (-30, 160), (-34, 174)], skin);
    // A fair warning.
    e.at(584, 512, 100).pen(5, INK).rect((-8, 0), (8, 78), of(WOOD, 0xA9713F)).area(&[(-104, -46), (96, -52), (104, 30), (-98, 34)], plain(0xF6DFAE)).no_pen();
    for (x, y) in [(-92, -34), (86, -40), (92, 20), (-88, 24)] { e.disc((x, y), 4, plain(0x8A5A34)); }
    e.words("BEWARE OF", (0, -26), BANGERS, 38, plain(0xC2281E)).words("THE DRAGON", (0, 9), BANGERS, 38, plain(INK));
}

fn reef(e: &mut Easel) {
    e.ground(plain(0x8FE0E3));
    for (y, color) in [(70, 0x56C2D6), (170, 0x35A3C6), (280, 0x2384B0), (390, 0x196698)] { e.land(&[(-10, y), (240, y - 16), (500, y + 14), (760, y - 12), (1010, y + 8)], plain(color)); }
    // Far rocks, then the sand.
    e.blob(&[(-40, 620), (-20, 430), (60, 380), (120, 440), (190, 470), (240, 620)], of(CRAYON, 0x24507C)).blob(&[(760, 620), (800, 470), (870, 440), (930, 350), (1040, 330), (1060, 620)], of(CRAYON, 0x24507C));
    e.land(&[(-10, 520), (200, 500), (460, 530), (740, 506), (1010, 522)], plain(0xF3D99B)).land(&[(-10, 566), (300, 556), (640, 574), (1010, 560)], of(CRAYON, 0xE3BF78));
    // Coral and weed.
    let branch = |e: &mut Easel, color: u32| {
        for part in [[(0, 0), (0, -60), (-6, -120)], [(0, -30), (34, -62), (44, -112)], [(0, -50), (-36, -78), (-46, -124)], [(38, -76), (66, -90), (78, -122)]] { e.curve(&part, 15, of(SPRAY, color)); }
    };
    e.at(66, 540, 120);
    branch(e, 0xFF6F91);
    e.at(944, 556, 130).flip();
    branch(e, 0xFF9A4D);
    for (x, y, tall, color) in [(176, 530, 150, 0x2FA36B), (200, 540, 110, 0x56C271), (824, 536, 170, 0x2FA36B), (852, 546, 120, 0x56C271), (796, 548, 96, 0x56C271)] {
        e.at(x, y, 100).curve(&[(0, 0), (-14, -tall / 4), (10, -tall / 2), (-10, -tall * 3 / 4), (6, -tall)], 13, plain(color));
    }
    e.at(142, 566, 100).pen(4, INK);
    for (x, tall, wide) in [(-34, 60, 15), (32, 72, 16), (0, 96, 18)] { e.blob(&[(x - wide, 14), (x - wide, -tall), (x + wide, -tall), (x + wide, 14)], plain(0xB36AE0)).oval((x, -tall), (wide - 2, 7), plain(0x5E2F8A)); }
    // The big fish.
    e.at(540, 226, 130).pen(4, INK);
    e.area(&[(96, 0), (164, -56), (150, 0), (166, 54)], plain(0xFFC93C)).blob(&[(-30, -62), (10, -106), (64, -84), (60, -44)], plain(0xFFC93C)).blob(&[(0, 58), (30, 96), (56, 78), (48, 48)], plain(0xFFC93C));
    e.blob(&[(-128, 4), (-92, -46), (-20, -72), (60, -50), (112, -6), (60, 46), (-20, 70), (-92, 48)], of(STRIPES, 0xF26B2A));
    e.blob(&[(-128, 4), (-96, -43), (-60, -60), (-46, 0), (-60, 60), (-96, 46)], plain(0xFFF1D6));
    eye(e, (-86, -14), 17, (-7, 2));
    e.no_pen().bow((-108, 14), (20, 16), (20, 100), 5, plain(INK)).pen(4, INK).blob(&[(-22, 4), (26, -12), (38, 12), (22, 34)], plain(0xFFC93C));
    // A school of small ones.
    for (x, y, color) in [(290, 96, 0xFFE05C), (356, 140, 0xFF7C8A), (232, 150, 0xFFE05C), (306, 190, 0xFF7C8A)] {
        e.at(x, y, 100).area(&[(16, 0), (36, -14), (36, 14)], plain(color)).oval((0, 0), (24, 14), plain(color)).no_pen().disc((-12, -3), 3, plain(INK)).pen(4, INK);
    }
    // A jellyfish of slime.
    let jelly = of(SLIME, 0xE27BE8);
    e.at(860, 176, 110);
    for (x, sway) in [(-44, -9), (-22, -11), (0, -9), (22, -11), (44, -9)] { e.no_pen().curve(&[(x, 10), (x + sway, 50), (x - sway, 92), (x + sway, 134)], 8, jelly); }
    e.pen(4, INK).blob(&[(-74, 14), (-66, -40), (-30, -76), (30, -76), (66, -40), (74, 14), (50, 24), (26, 10), (0, 24), (-26, 10), (-50, 24)], jelly);
    eye(e, (-20, -26), 13, (-3, 5));
    eye(e, (20, -26), 13, (-3, 5));
    e.no_pen().bow((0, -8), (12, 9), (10, 170), 4, plain(INK));
    // The octopus, on its rock.
    let skin = of(DOTS, 0x8E4FC4);
    e.at(348, 422, 108).pen(4, INK).blob(&[(-150, 110), (-120, 66), (-40, 50), (60, 54), (134, 76), (160, 116), (0, 134)], of(CRAYON, 0x6C7E9A));
    // Eight arms: two of them are up behind its head.
    for arm in [[(-40, 0), (-88, -8), (-108, -48), (-90, -82)], [(40, 0), (88, -10), (106, -50), (90, -84)], [(-40, 20), (-90, 30), (-126, 0), (-146, 24)], [(-30, 34), (-74, 66), (-116, 62), (-128, 92)], [(-12, 40), (-30, 84), (-64, 96), (-62, 120)], [(12, 40), (24, 88), (56, 98), (58, 124)], [(30, 34), (74, 62), (112, 62), (130, 94)], [(40, 20), (92, 22), (118, -4), (146, 16)]] { e.limb(&arm, 21, skin); }
    e.blob(&[(-54, 30), (-64, -40), (-50, -92), (0, -114), (50, -92), (64, -40), (54, 30), (0, 48)], skin);
    eye(e, (-22, -34), 19, (4, -6));
    eye(e, (24, -34), 19, (4, -6));
    e.no_pen().bow((2, -8), (20, 16), (10, 170), 5, plain(INK));
    // The treasure.
    e.at(678, 506, 112).pen(4, INK).area(&[(-78, -22), (-70, -74), (-50, -92), (56, -92), (76, -74), (82, -22)], of(WOOD, 0xA9713F)).rect((-74, -30), (78, -14), plain(0x5A3A20));
    for (x, y) in [(-50, -24), (-22, -32), (8, -34), (36, -30), (58, -24), (-36, -16), (-6, -20), (24, -18), (46, -14)] { e.disc((x, y), 15, plain(0xFFD23F)); }
    e.rect((-78, -12), (82, 46), of(WOOD, 0xB87A3F)).rect((-14, -12), (18, 46), plain(0xF2B233)).disc((2, 14), 8, plain(INK));
    // Bubbles, thin and thick.
    for (x, y, r) in [(300, 262, 13), (326, 232, 8), (398, 74, 14), (424, 40, 9), (280, 226, 7), (690, 386, 12), (676, 350, 8), (704, 326, 14), (724, 60, 11), (744, 28, 7), (90, 340, 14), (112, 300, 9), (84, 250, 18)] {
        e.at(x, y, 100).no_pen().bow((0, 0), (r, r), (0, 360), 3, plain(0xE8FBFF)).bow((0, 0), (r * 3 / 5, r * 3 / 5), (190, 260), 3, plain(0xE8FBFF));
    }
    e.at(112, 92, 100).words("BLUB", (0, 0), BUBBLES, 74, plain(WHITE)).at(112, 160, 100).words("BLUB", (30, 0), BUBBLES, 42, plain(0xE8FBFF));
}

fn robot(e: &mut Easel) {
    e.ground(plain(0xF4DDB4)).rect((-10, 470), (1010, 610), of(WOOD, 0x9C7B5E)).rect((-10, 458), (1010, 474), plain(0x7A5C44));
    // A plan on the wall, with room for another.
    e.at(222, 172, 100).pen(5, INK).rect((-116, -104), (116, 104), plain(0x2C62B4)).no_pen();
    let chalk = of(CHALK, 0xF2F7FF);
    e.closed(&[(-60, -60), (-10, -60), (-10, -20), (-60, -20)], 5, chalk).line(&[(-35, -20), (-35, -6)], 5, chalk).line(&[(-70, -6), (0, -6), (0, 50), (-70, 50), (-70, -6)], 5, chalk).line(&[(-50, 50), (-50, 78)], 5, chalk).line(&[(-20, 50), (-20, 78)], 5, chalk);
    e.bow((62, 24), (32, 32), (0, 360), 5, chalk).line(&[(24, -60), (96, -60)], 5, chalk).line(&[(24, -40), (80, -40)], 5, chalk);
    // Gears that turn on a board, each with a bolt in its middle.
    e.at(852, 148, 100).pen(5, INK).rect((-128, -122), (128, 122), of(DOTS, 0xB98A5A));
    for (x, y, r, color) in [(808, 112, 72, 0xE2A63B), (912, 196, 54, 0x8FA3AD)] {
        e.at(x, y, 100).pen(5, INK);
        let teeth: Vec<Spot> = (0..40).map(|i| {
            let (r, turn) = (if i % 4 < 2 { r } else { r * 4 / 5 }, std::f32::consts::TAU * i as f32 / 40.0);
            ((r as f32 * turn.cos()) as i32, (r as f32 * turn.sin()) as i32)
        }).collect();
        e.area(&teeth, plain(color)).disc((0, 0), r * 2 / 5, plain(0x6E7285)).disc((0, 0), r / 6, plain(0xF2F0E6));
    }
    // Its name, on a plate.
    e.at(854, 326, 100).rect((-126, -32), (126, 32), plain(0xC9D3D8)).no_pen();
    for (x, y) in [(-114, -20), (114, -20), (-114, 20), (114, 20)] { e.disc((x, y), 4, plain(INK)); }
    e.words("ROBO-1", (0, 0), PIXEL, 34, plain(0xC2281E));
    // The robot.
    let (metal, dark, trim) = (plain(0x3FB3B0), plain(0x2A7F86), plain(0xF2C43C));
    e.at(470, 330, 116).no_pen().oval((0, 216), (190, 22), plain(0x6E523C)).pen(5, INK);
    for side in [-1, 1] {
        // A leg on a wheel, and a spring for an arm.
        e.rect((side * 52 - 16, 110), (side * 52 + 16, 176), dark).disc((side * 56, 182), 34, plain(0x3C3A46)).disc((side * 56, 182), 14, trim);
        let spring: Vec<Spot> = (0..9).map(|i| (side * (100 + i * 13), 6 + i * 7 + if i % 2 == 0 { -14 } else { 14 })).collect();
        e.line(&spring, 13, plain(INK)).line(&spring, 6, plain(0xC9D3D8));
        e.on((side * 218, 66), side * -20, |e| {
            e.disc((0, 0), 20, trim).area(&[(-22, 8), (-8, 14), (-14, 40), (0, 58), (-20, 62), (-36, 36)], metal).area(&[(22, 8), (8, 14), (14, 40), (0, 58), (20, 62), (36, 36)], metal);
        });
        e.disc((side * 98, 4), 20, trim);
        // An antenna with a bulb that jiggles.
        e.line(&[(side * 44, -150), (side * 70, -206)], 7, plain(INK)).disc((side * 74, -216), 22, of(SLIME, if side < 0 { 0xFF6FB0 } else { 0x6FD84A }));
    }
    // Its brain, in a glass.
    e.blob(&[(-46, -140), (-48, -186), (-26, -216), (0, -222), (26, -216), (48, -186), (46, -140)], plain(0xDDF6FA)).no_pen().blob(&[(-32, -146), (-34, -176), (-14, -196), (0, -190), (16, -197), (34, -176), (32, -146)], of(SLIME, 0xF58AC0)).pen(5, INK);
    e.rect((-80, -148), (80, -36), metal).rect((-90, -112), (-78, -72), trim).rect((78, -112), (90, -72), trim);
    eye(e, (-34, -100), 24, (4, 4));
    e.pen(5, INK).disc((36, -100), 28, trim);
    eye(e, (36, -100), 18, (4, 4));
    e.pen(4, INK).rect((-46, -66), (46, -48), plain(0xFFF8E0));
    for x in [-28, -10, 8, 26] { e.line(&[(x, -66), (x, -48)], 4, plain(INK)); }
    e.pen(5, INK).rect((-24, -36), (24, -20), dark).area(&[(-92, -20), (92, -20), (102, 116), (-102, 116)], metal);
    // The fire that drives it.
    e.disc((-34, 40), 47, trim).disc((-34, 40), 35, of(LAVA, 0xE85414));
    e.rect((28, 2), (84, 40), plain(0x25323B)).no_pen().line(&[(34, 28), (44, 28), (50, 12), (58, 34), (64, 20), (78, 20)], 4, plain(0x7CF07A)).pen(4, INK);
    for (x, color) in [(36, 0xE4473C), (56, 0xF2C43C), (76, 0x6FD84A)] { e.disc((x, 62), 9, plain(color)); }
    e.rect((-94, 92), (94, 110), of(STRIPES, 0xF2B21C)).no_pen();
    // Its dog.
    e.at(894, 520, 98).oval((0, 62), (100, 12), plain(0x6E523C)).pen(5, INK).limb(&[(64, -10), (86, -34), (82, -58)], 7, plain(0xC9D3D8)).disc((82, -64), 9, plain(0xE4473C));
    for x in [-44, 44] { e.disc((x, 46), 20, plain(0x3C3A46)).disc((x, 46), 7, trim); }
    e.rect((-66, -22), (66, 34), plain(0xF07C3E)).rect((-14, -22), (14, 34), of(DOTS, 0xE4473C)).area(&[(-78, -76), (-64, -102), (-48, -74)], plain(0xF07C3E)).rect((-104, -76), (-36, -20), plain(0xF07C3E)).rect((-122, -46), (-98, -22), plain(0xFFF8E0));
    eye(e, (-72, -54), 13, (-6, 0));
    // The stove, and a wrench.
    e.stage().pen(5, INK).rect((56, -20), (86, 450), plain(0x8FA3AD)).rect((50, 200), (92, 218), plain(0x7D8790));
    e.at(96, 480, 104).rect((-52, -76), (52, 62), of(BRICKS, 0xB4543C)).rect((-60, -90), (60, -72), plain(0x7D8790)).area(&[(-34, 62), (-34, 8), (0, -14), (34, 8), (34, 62)], of(LAVA, 0xE85414)).no_pen();
    e.at(246, 556, 100).turn(-14).pen(5, INK).rect((-62, -8), (40, 8), plain(0x9BA8B0)).area(&[(36, -20), (72, -24), (62, -8), (62, 8), (72, 24), (36, 20)], plain(0x9BA8B0)).no_pen();
}

fn race(e: &mut Easel) {
    e.ground(of(GRASS, 0x5FAF46));
    let track = [(222, 98), (340, 90), (465, 129), (599, 155), (715, 114), (814, 108), (888, 152), (914, 241), (888, 336), (871, 416), (806, 483), (680, 494), (540, 464), (400, 484), (240, 500), (128, 440), (92, 306), (120, 170)];
    // No bend is narrower than the track is wide, or its inner edge would fold.
    e.closed(&track, 146, plain(INK)).closed(&track, 138, plain(0xF5F2EA)).dashes(&track, (26, 138), plain(0xD93A34)).closed(&track, 112, plain(0x4C4F5C)).dashes(&track, (26, 6), plain(0xF5F2EA));
    // The start.
    for column in 0..3 { for row in 0..8 { e.at(330, 91, 100).rect((column * 14 - 21, row * 14 - 56), (column * 14 - 7, row * 14 - 42), plain(if (column + row) % 2 == 0 { WHITE } else { INK })); } }
    // The pond, with a duck on it.
    e.stage().pen(5, INK).blob(&[(500, 300), (570, 268), (650, 290), (690, 340), (640, 390), (560, 380), (500, 350)], plain(0x3FA0DC)).no_pen();
    e.at(600, 334, 100).pen(4, INK).blob(&[(-30, 0), (0, -8), (30, -16), (28, 10), (0, 18), (-22, 14)], plain(0xFFD84A)).disc((-24, -12), 13, plain(0xFFD84A)).area(&[(-36, -14), (-52, -8), (-36, -4)], plain(0xF07C3E)).no_pen().disc((-28, -15), 3, plain(INK));
    // The pits.
    e.at(306, 326, 100).pen(5, INK).rect((-112, -66), (112, 66), of(BRICKS, 0xB4543C)).area(&[(-122, -66), (122, -66), (122, -30), (-122, -30)], of(STRIPES, 0x3E7BD6));
    for x in [-70, 0, 70] { e.rect((x - 27, -8), (x + 27, 66), plain(0x2B2F3A)); }
    e.no_pen();
    for x in [-70, 0, 70] { e.words(["1", "2", "3"][(x / 70 + 1) as usize], (x, 30), POPPINS, 44, plain(0xF2C43C)); }
    // Trees from above, and stacks of tires.
    for (x, y, size) in [(40, 60, 90), (34, 552, 110), (966, 38, 100), (992, 400, 84), (610, 26, 70), (474, 580, 60), (958, 552, 120)] {
        e.at(x, y, size).pen(5, INK).blob(&[(0, -50), (30, -44), (48, -14), (46, 22), (18, 46), (-18, 48), (-46, 24), (-50, -12), (-32, -42)], plain(0x2C7F3F)).no_pen().disc((-6, -6), 28, plain(0x3F9E4C)).disc((-12, -14), 13, plain(0x63BE5C));
    }
    for (x, y) in [(780, 236), (748, 252), (720, 272)] { e.at(x, y, 100).pen(4, INK).disc((0, 0), 16, plain(0x3C3A46)).disc((0, 0), 6, plain(0xF5F2EA)).no_pen(); }
    let car = |e: &mut Easel, at: Spot, degrees: i32, color: u32, number: &str| {
        e.at(at.0, at.1, 100).turn(degrees).no_pen();
        for (x, y) in [(-30, -25), (24, -25), (-30, 25), (24, 25)] { e.rect((x - 12, y - 7), (x + 12, y + 7), plain(0x1E1E26)); }
        e.pen(4, INK).rect((-54, -24), (-42, 24), plain(color)).blob(&[(-48, -17), (0, -20), (40, -14), (58, 0), (40, 14), (0, 20), (-48, 17)], plain(color)).blob(&[(0, -13), (18, -10), (22, 0), (18, 10), (0, 13), (-4, 0)], plain(0xBDEBFA)).no_pen();
        e.words(number, (-24, 1), MARKER, 26, plain(WHITE));
    };
    car(e, (432, 90), 16, 0xE4473C, "5");
    car(e, (528, 168), 14, 0x3E7BD6, "8");
    car(e, (890, 230), 86, 0xF07C3E, "2");
    car(e, (676, 516), 186, 0x8E4FC4, "7");
    car(e, (90, 380), 254, 0x2FA36B, "4");
    // The spill to steer round.
    e.at(330, 508, 100).pen(4, INK).blob(&[(-40, 4), (-20, -20), (14, -14), (40, -22), (52, 4), (24, 20), (-10, 16)], of(SLIME, 0x7BE04A)).no_pen();
    e.at(300, 210, 100).words("START", (0, 0), MARKER, 46, plain(WHITE));
}

fn haunted(e: &mut Easel) {
    e.ground(plain(0x34327C)).land(&[(-10, 200), (300, 176), (640, 210), (1010, 180)], plain(0x4C409A)).land(&[(-10, 330), (300, 350), (640, 320), (1010, 344)], plain(0x7A57B4));
    for (x, y, r) in [(60, 60, 3), (150, 130, 2), (260, 50, 3), (350, 110, 2), (620, 40, 3), (680, 130, 2), (960, 150, 3), (930, 40, 2), (210, 190, 2)] { e.at(x, y, 100).disc((0, 0), r, plain(0xFFF3C9)); }
    e.at(806, 134, 100).disc((0, 0), 98, of(SPRAY, 0x9A8AD0)).disc((0, 0), 84, plain(0xFBE9A8)).disc((-30, -20), 14, plain(0xE9CF82)).disc((26, 26), 20, plain(0xE9CF82)).disc((24, -38), 9, plain(0xE9CF82));
    e.stage().land(&[(-10, 430), (200, 408), (480, 372), (760, 410), (1010, 440)], plain(0x1E3A34)).land(&[(-10, 500), (300, 486), (700, 498), (1010, 484)], of(GRASS, 0x2F6B45));
    // The path to the door.
    e.area(&[(462, 424), (534, 424), (640, 610), (400, 610)], of(CRAYON, 0x8C7BA6));
    // The house: nothing about it is straight.
    let (boards, roof, light) = (of(WOOD, 0x7A6596), plain(0x35264F), plain(0xFFC63D));
    e.at(500, 300, 112).pen(5, INK);
    e.area(&[(64, -120), (96, -124), (100, -190), (60, -186)], of(BRICKS, 0x9C4A48));
    e.area(&[(-150, 156), (-160, -40), (-60, -52), (-56, 156)], boards).area(&[(-184, -34), (-116, -184), (-40, -46)], roof);
    e.area(&[(-74, 158), (-80, -26), (138, -40), (150, 158)], boards).area(&[(-104, -18), (-38, -132), (92, -146), (176, -34)], roof);
    e.area(&[(-28, -76), (12, -128), (54, -80), (48, -46), (-22, -44)], boards).area(&[(-44, -74), (12, -144), (70, -80), (50, -72), (12, -116), (-24, -66)], roof);
    e.disc((13, -74), 17, light).line(&[(13, -91), (13, -57)], 4, plain(INK)).line(&[(-4, -74), (30, -74)], 4, plain(INK));
    let window = |e: &mut Easel, (x, y): Spot, degrees: i32| {
        e.on((x, y), degrees, |e| { e.rect((-21, -27), (21, 27), light).line(&[(0, -27), (0, 27)], 4, plain(INK)).line(&[(-21, 0), (21, 0)], 4, plain(INK)); });
    };
    window(e, (-110, 14), -5);
    window(e, (-104, 98), 4);
    window(e, (100, 12), 6);
    window(e, (-34, 18), 3);
    // The cat is at home.
    e.rect((78, 72), (128, 120), light).no_pen().blob(&[(90, 119), (94, 100), (104, 94), (114, 100), (118, 119)], plain(INK)).disc((104, 92), 9, plain(INK)).area(&[(96, 88), (96, 76), (103, 84)], plain(INK)).area(&[(112, 88), (112, 76), (105, 84)], plain(INK)).pen(5, INK);
    e.blob(&[(4, 158), (4, 92), (16, 66), (32, 58), (48, 66), (60, 92), (60, 158)], of(WOOD, 0xB4543C)).disc((48, 112), 5, light).area(&[(-12, 156), (76, 156), (86, 172), (-22, 172)], plain(0x8C7BA6));
    // A bare tree.
    let bark = plain(0x2A1E33);
    let limbs: [(&[Spot], i32); 6] = [(&[(0, 34), (6, -50), (-8, -130)], 30), (&[(2, -60), (-34, -110), (-40, -160), (-70, -186)], 15), (&[(-4, -110), (32, -150), (30, -196), (52, -224)], 15), (&[(-37, -130), (-70, -138), (-98, -128)], 9), (&[(30, -170), (58, -176), (74, -196)], 9), (&[(-8, -124), (-18, -180), (-8, -214)], 11)];
    e.at(890, 470, 114).no_pen();
    // The moon lights its edge.
    for (limb, width) in limbs { e.curve(limb, width + 7, plain(0xB9A6E6)); }
    for (limb, width) in limbs { e.curve(limb, width, bark); }
    // Graves with room for names.
    for (x, y, size, words) in [(716, 474, 96, "RIP"), (806, 520, 120, "")] {
        e.at(x, y, size).pen(5, INK).area(&[(-34, 44), (-34, -20), (-24, -42), (0, -50), (24, -42), (34, -20), (34, 44)], of(CHALK, 0x8B90A8)).no_pen().words(words, (0, -14), CREEPSTER, 34, plain(INK));
    }
    // Ghosts.
    let ghost = |e: &mut Easel, at: Spot, size: i32| {
        e.at(at.0, at.1, size).pen(5, INK).blob(&[(0, -76), (40, -56), (50, 0), (62, 58), (36, 44), (18, 66), (-4, 46), (-28, 66), (-42, 42), (-66, 52), (-50, 0), (-40, -56)], of(CHALK, 0xE6ECFA)).no_pen();
        e.oval((-16, -28), (9, 13), plain(INK)).oval((18, -28), (9, 13), plain(INK)).oval((1, 4), (10, 14), plain(INK)).disc((-34, -8), 7, plain(0xF5A9C0)).disc((36, -8), 7, plain(0xF5A9C0));
    };
    ghost(e, (188, 250), 104);
    ghost(e, (700, 276), 70);
    // Bats, one of them right before the moon.
    for (x, y, size) in [(270, 78, 104), (112, 92, 76), (640, 66, 84), (812, 140, 96)] {
        e.at(x, y, size).area(&[(0, 14), (-16, 6), (-30, 14), (-44, 4), (-64, 10), (-52, -16), (-26, -20), (-12, -6), (-9, -20), (-3, -10), (3, -10), (9, -20), (12, -6), (26, -20), (52, -16), (64, 10), (44, 4), (30, 14), (16, 6)], plain(0x0E0C22)).disc((-4, -3), 2, plain(0xFF5D5D)).disc((4, -3), 2, plain(0xFF5D5D));
    }
    // A witch's kettle over a fire of lava.
    e.at(216, 500, 116).pen(4, INK).area(&[(-60, 68), (-52, 26), (-34, 46), (-14, 18), (6, 46), (26, 20), (40, 48), (56, 26), (62, 68)], of(LAVA, 0xE85414)).no_pen();
    e.line(&[(-66, 70), (60, 62)], 12, of(WOOD, 0x8A5A34)).line(&[(-58, 62), (68, 70)], 12, of(WOOD, 0x8A5A34)).pen(5, INK);
    e.blob(&[(-62, -34), (62, -34), (70, 4), (44, 42), (0, 50), (-44, 42), (-70, 4)], plain(0x34364A)).oval((0, -36), (68, 17), plain(0x4C4F68)).no_pen().oval((0, -37), (58, 12), of(SLIME, 0x8BE03A)).pen(4, INK);
    e.blob(&[(-52, -34), (-34, -34), (-36, 0), (-44, 10), (-52, -2)], of(SLIME, 0x8BE03A)).blob(&[(18, -30), (40, -32), (36, 14), (29, 24), (22, 12)], of(SLIME, 0x8BE03A));
    for (x, y, r) in [(-18, -62, 13), (14, -84, 9), (-4, -108, 6)] { e.disc((x, y), r, of(SLIME, 0x8BE03A)); }
    // A pumpkin.
    e.at(650, 550, 104).pen(4, INK).line(&[(0, -36), (8, -56)], 11, plain(0x3E7A3C)).oval((-26, 0), (30, 38), plain(0xE8792B)).oval((26, 0), (30, 38), plain(0xE8792B)).oval((0, 0), (32, 42), plain(0xF58C33)).pen(4, INK);
    let glow = plain(0xFFF27A);
    e.area(&[(-36, -4), (-8, -4), (-22, -26)], glow).area(&[(8, -4), (36, -4), (22, -26)], glow).area(&[(-42, 6), (-20, 14), (-10, 7), (0, 16), (10, 7), (20, 14), (42, 6), (22, 32), (-22, 32)], glow).no_pen();
    // The sign at the gate.
    e.at(384, 540, 100).pen(5, INK).rect((-7, 10), (7, 70), of(WOOD, 0x8A5A34)).area(&[(-68, -32), (66, -40), (72, 16), (-64, 20)], plain(0xE2BE85)).no_pen().on((2, -10), -3, |e| { e.words("KEEP OUT", (0, 0), CREEPSTER, 36, plain(0x7A1C2C)); });
}

fn comic(e: &mut Easel) {
    // Five panels with a white gap between them. The first and the last tell how it starts and how it ends.
    e.pen(6, 0x16131C).rect((16, 18), (396, 304), plain(0x2B2660)).rect((414, 18), (984, 304), of(DOTS, 0xFFC93C));
    e.rect((16, 324), (330, 582), plain(0x9ADCF2)).rect((348, 324), (660, 582), plain(WHITE)).rect((678, 324), (984, 582), plain(WHITE)).no_pen();
    // One: something comes down.
    for (x, y, r) in [(50, 90, 3), (220, 50, 2), (290, 70, 3), (350, 110, 2), (366, 190, 3), (60, 180, 2), (330, 40, 2)] { e.at(x, y, 100).disc((0, 0), r, plain(0xFFF3C9)); }
    e.at(250, 172, 100).turn(24).pen(5, 0x16131C).area(&[(4, -44), (-70, -40), (-120, -56), (-104, -30), (-176, -22), (-124, -2), (-196, 16), (-110, 20), (-140, 44), (-60, 36), (4, 44)], plain(0xFFC93C));
    e.no_pen().area(&[(0, -32), (-64, -26), (-52, -12), (-130, 2), (-58, 12), (-76, 26), (0, 32)], plain(0xFF9340)).pen(5, 0x16131C).disc((0, 0), 42, of(LAVA, 0xE85414)).no_pen().stage();
    for (x, top, wide) in [(20, 240, 44), (64, 262, 40), (104, 228, 36), (140, 256, 60), (200, 270, 44), (244, 236, 40), (284, 258, 52), (336, 222, 56)] {
        e.rect((x, top), (x + wide, 300), plain(0x14112E));
        for i in 0..(wide - 8) / 14 { if (x + i * 5) % 3 != 0 { e.rect((x + 7 + i * 14, top + 10), (x + 14 + i * 14, top + 20), plain(0xFFE27A)); } }
    }
    e.pen(4, 0x16131C).rect((26, 28), (178, 66), plain(0xFFF2A8)).no_pen().words("One day...", (102, 47), SCHOOLBELL, 30, plain(0x16131C));
    // Two: it lands.
    e.at(699, 160, 100).pen(6, 0x16131C).area(&star(16, (262, 172), 52), plain(0xE4473C)).area(&star(16, (222, 150), 52), plain(0xFF9340)).area(&star(16, (184, 136), 52), plain(0xFFF2A8)).no_pen();
    e.on((0, 0), -7, |e| {
        for (x, y) in [(-6, 0), (6, 0), (0, -6), (0, 6), (-5, -5), (5, 5), (5, -5), (-5, 5), (9, 9)] { e.words("BOOM!", (x, y), BANGERS, 136, plain(0x16131C)); }
        e.words("BOOM!", (0, 0), BANGERS, 136, plain(0xFFE05C));
    });
    // What is drawn up to a panel's edge goes under its frame.
    let frame = |e: &mut Easel, left: i32, right: i32| { e.stage().line(&[(left, 324), (right, 324), (right, 582), (left, 582), (left, 324)], 6, plain(0x16131C)); };
    // Three: a hero hears it. What does he say?
    e.stage();
    e.area(&[(16, 540), (330, 526), (330, 582), (16, 582)], plain(0x58AE62));
    frame(e, 16, 330);
    e.at(116, 474, 92).pen(5, 0x16131C);
    e.blob(&[(-24, -40), (30, -40), (86, 30), (96, 86), (50, 68), (20, 84), (-10, 60)], plain(0xE4473C));
    e.limb(&[(-18, 50), (-20, 84)], 14, plain(0xD9A05B)).limb(&[(18, 50), (20, 84)], 14, plain(0xD9A05B));
    e.blob(&[(0, -84), (40, -66), (52, -10), (44, 44), (0, 64), (-44, 44), (-52, -10), (-40, -66)], plain(0xD9A05B)).limb(&[(-46, 2), (-74, 14), (-62, 36)], 13, plain(0xD9A05B)).limb(&[(46, 2), (70, -18), (74, -56)], 13, plain(0xD9A05B));
    e.blob(&[(-46, -48), (0, -40), (46, -48), (48, -22), (0, -14), (-48, -22)], plain(0x3E7BD6));
    e.disc((-17, -31), 11, plain(WHITE)).disc((19, -31), 11, plain(WHITE)).no_pen().disc((-14, -31), 5, plain(INK)).disc((22, -31), 5, plain(INK)).bow((2, 4), (17, 13), (0, 180), 5, plain(INK));
    balloon(e, (248, 382), (70, 42), (-54, 72));
    e.stage();
    // Four: whatever happens next, it is fast.
    for (from, wide) in [((348, 336), 26), ((348, 420), 20), ((348, 500), 26), ((360, 582), 30), ((440, 582), 20), ((520, 582), 22), ((610, 582), 28), ((660, 540), 26), ((660, 460), 20), ((660, 380), 26), ((640, 324), 28), ((560, 324), 20), ((470, 324), 22), ((394, 324), 26)] {
        let (dx, dy): Spot = (504 - from.0, 453 - from.1);
        let across = dx.abs() * 258 > dy.abs() * 312;
        let to = (from.0 + dx * 2 / 5, from.1 + dy * 2 / 5);
        let (a, b) = if across { ((from.0, from.1 - wide / 2), (from.0, from.1 + wide / 2)) } else { ((from.0 - wide / 2, from.1), (from.0 + wide / 2, from.1)) };
        let inside = |(x, y): Spot| (x.clamp(348, 660), y.clamp(324, 582));
        e.area(&[inside(a), to, inside(b)], plain(0x3E7BD6));
    }
    frame(e, 348, 660);
    // Five: only the balloon and the end are there.
    balloon(e, (800, 394), (96, 52), (-66, 98));
    e.stage();
    e.pen(4, 0x16131C).rect((846, 534), (974, 572), plain(0xFFF2A8)).no_pen().words("The end!", (910, 553), CHEWY, 30, plain(0x16131C));
}

fn outlines(e: &mut Easel) {
    let paper = plain(WHITE);
    e.pen(5, 0x000000);
    // The sun, clouds, and hills.
    e.at(120, 110, 100).area(&star(12, (104, 70), 100), paper).disc((0, 0), 54, paper).no_pen();
    e.disc((-17, -8), 5, plain(0)).disc((17, -8), 5, plain(0)).bow((0, 4), (24, 20), (15, 165), 5, plain(0)).pen(5, 0);
    for (x, y, size) in [(380, 84, 100), (820, 76, 112)] {
        e.at(x, y, size).blob(&[(-90, 20), (-100, -8), (-66, -26), (-50, -50), (-14, -50), (10, -64), (44, -48), (56, -28), (92, -20), (96, 12), (70, 24), (0, 20)], paper);
    }
    e.stage().land(&[(-20, 360), (110, 280), (260, 350), (400, 330), (560, 300), (740, 344), (880, 384), (1020, 340)], paper);
    e.land(&[(-20, 470), (200, 450), (500, 470), (800, 446), (1020, 466)], paper);
    // The dinosaur, with its plates behind it.
    e.at(476, 372, 117);
    for (x, y, degrees, size) in [(-108, -118, 74, 15), (-94, -74, 66, 17), (-36, -58, -8, 26), (16, -76, 2, 32), (70, -62, 20, 30), (118, -30, 38, 26), (164, 6, 34, 21), (212, 32, 26, 16)] {
        e.on((x, y), degrees, |e| { e.area(&[(-size, 14), (-size * 3 / 4, -size), (0, -size * 3 / 2), (size * 3 / 4, -size), (size, 14)], paper); });
    }
    for (x, y) in [(-52, 76), (92, 72)] { e.blob(&[(x - 24, y), (x - 24, y + 50), (x - 30, y + 74), (x + 22, y + 74), (x + 24, y + 40), (x + 24, y)], paper); }
    e.blob(&[(-190, -160), (-164, -178), (-124, -166), (-108, -130), (-98, -76), (-66, -44), (0, -64), (62, -56), (116, -20), (170, 18), (236, 44), (282, 40), (252, 74), (186, 82), (130, 74), (80, 94), (0, 100), (-66, 84), (-112, 40), (-138, -20), (-146, -84), (-168, -104), (-206, -106), (-222, -128), (-214, -150)], paper);
    for (x, y) in [(-88, 60), (54, 64)] { e.blob(&[(x - 26, y), (x - 28, y + 60), (x - 36, y + 94), (x + 26, y + 94), (x + 30, y + 50), (x + 30, y), (x, y - 26)], paper); }
    for x in [-110, 32] { for i in 0..3 { e.bow((x + i * 17, 154), (7, 9), (180, 360), 4, plain(0)); } }
    for (x, y, wide, tall) in [(-20, -20, 22, 17), (36, -14, 28, 20), (4, 30, 18, 14), (92, 26, 20, 15), (-118, -52, 11, 14), (-108, 0, 13, 16), (150, 42, 15, 11)] { e.oval((x, y), (wide, tall), paper); }
    e.disc((-170, -146), 12, paper).no_pen().disc((-172, -145), 6, plain(0)).disc((-208, -134), 3, plain(0)).curve(&[(-212, -120), (-184, -116), (-158, -124)], 5, plain(0)).pen(5, 0);
    // A palm, and the egg with somebody in it.
    e.at(846, 476, 98).area(&[(-18, 30), (-6, -110), (18, -200), (36, -196), (24, -100), (24, 30)], paper);
    for (degrees, wide) in [(-172, 118), (-10, 112), (-134, 108), (-48, 108), (-92, 90), (158, 90), (26, 90)] { e.on((28, -204), degrees, |e| { e.blob(&[(0, 0), (wide / 3, -24), (wide * 2 / 3, -22), (wide, 6), (wide * 2 / 3, 8), (wide / 3, 12)], paper); }); }
    e.disc((14, -186), 14, paper).disc((42, -184), 14, paper);
    e.at(142, 500, 108).blob(&[(-34, 0), (-38, -44), (-22, -74), (12, -78), (34, -52), (34, 0)], paper).disc((-8, -46), 8, paper).no_pen().disc((-10, -46), 4, plain(0)).bow((-16, -32), (14, 10), (20, 130), 5, plain(0)).pen(5, 0);
    e.area(&[(-58, 0), (-40, -16), (-24, 2), (-8, -16), (8, 2), (24, -16), (40, 2), (58, -14), (62, 8), (60, 26), (52, 44), (38, 58), (20, 67), (0, 70), (-20, 67), (-38, 58), (-52, 44), (-60, 26)], paper);
    e.oval((-24, 30), (12, 10), paper).oval((16, 40), (14, 11), paper).oval((32, 16), (9, 8), paper);
    // Flowers.
    for (x, y, size) in [(282, 548, 100), (728, 540, 104), (946, 552, 92)] {
        e.at(x, y, size).line(&[(0, 0), (0, 44)], 5, plain(0));
        for turn in 0..5 { e.on((0, -8), turn * 72, |e| { e.oval((0, -19), (12, 16), paper); }); }
        e.disc((0, -8), 11, paper);
    }
    // Somebody flies by.
    e.at(620, 158, 100).turn(-12).blob(&[(-4, -8), (-52, -50), (-80, -20), (-52, 4), (-70, 34), (-34, 44), (-4, 12)], paper).blob(&[(4, -8), (52, -50), (80, -20), (52, 4), (70, 34), (34, 44), (4, 12)], paper);
    e.disc((-50, -18), 11, paper).disc((50, -18), 11, paper).disc((-38, 24), 8, paper).disc((38, 24), 8, paper).oval((0, 2), (7, 30), paper).no_pen();
    e.curve(&[(-2, -26), (-10, -44), (-22, -50)], 4, plain(0)).curve(&[(2, -26), (10, -44), (22, -50)], 4, plain(0));
}

#[cfg(test)]
mod tests {
    use super::{super::scene::Drawing, *};

    /// All of Mars is paper, that no press takes. The sky and the ground have gone over into the paper's one color where the
    /// picture ends, so that nobody finds an edge there.
    #[test]
    fn mars_is_paper_and_has_no_edge_on_it() {
        let faces = Faces::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../fonts"));
        let mars = TEMPLATES.iter().find(|t| t.name == "Mars").unwrap();
        for (w, h) in [(300, 200), (584, 520), (1148, 654)] {
            let mut drawing = Drawing::default();
            for op in mars.ops(Area::new(0, 0, w, h), &faces) { drawing.act_alone(&op); }
            for (x, y) in [(w / 5, h / 5), (w / 2, h / 2), (w / 12, h * 9 / 10)] { assert!(drawing.shows((x, y), 6).is_none(), "{x}, {y} of {w}x{h}"); }
            let all = drawing.used().unwrap();
            assert!(all.x < -w / 2 && all.y < 0 && all.x + all.w > w * 3 / 2 && all.y + all.h > h, "{all:?} of {w}x{h}");
            let seen = drawing.part(all.wider(1));
            let (w, h) = seen.dimensions();
            let dust = seen.color(0, 0);
            let edge = (1..w - 1).flat_map(|x| [(x, 1), (x, h - 2)]).chain((1..h - 1).flat_map(|y| [(1, y), (w - 2, y)]));
            for (x, y) in edge { assert!(seen.color(x, y).iter().zip(dust).all(|(a, b)| a.abs_diff(b) <= 4), "{:?} on {dust:?} at {x}, {y} of {w}x{h}", seen.color(x, y)); }
        }
    }
}
