//! The template Mars: what somebody sees who stands there on the ground, to draw on. It is a background as Saturn Night is
//! (`super::saturn`), and all of it is pressed into the paper.
//!
//! The paper beyond the picture has one color, and the sky and the ground have others. So that color is the dust in
//! the air, which lies between the two: away from the middle of the horizon the sky and the ground both go over
//! into it, far enough beyond the stage that nobody finds an edge.
use super::saturn::{away, between, half, mix, round, Dice};
use super::super::easel::{plain, Easel, Spot};

/// The dust that all of it goes over into.
const DUST: u32 = 0xB97443;
const HORIZON: i32 = 372;
/// How far the sky reaches from the middle of the horizon, and the ground, and what each goes through on its way.
const SKY: ((Spot, Spot), [(i32, u32); 5]) = (((500, HORIZON), (1250, 560)), [(0, 0xF6DDB4), (160, 0xEFCB99), (400, 0xDFAE76), (700, 0xC98A54), (1000, DUST)]);
const GROUND: ((Spot, Spot), [(i32, u32); 6]) = (((500, HORIZON), (1250, 640)), [(0, 0xDB9C66), (50, 0xCB7E4A), (170, 0xB65E30), (380, 0x9C4822), (620, 0xA4552C), (1000, DUST)]);
/// Where the craters are, and how wide each is from its middle.
const CRATERS: [(Spot, i32); 4] = [((430, 402), 17), ((688, 430), 44), ((226, 444), 32), ((872, 480), 88)];
fn sky(at: Spot) -> u32 { between(&SKY.1, away(at, SKY.0)) }
fn ground(at: Spot) -> u32 { between(&GROUND.1, away(at, GROUND.0)) }
/// What lies in the shade, and what the sun shines on.
const SHADE: u32 = 0x3E1A14;
const LIT: u32 = 0xF3B47C;

pub fn desert(e: &mut Easel) {
    e.stage().ground(plain(DUST));
    half(e, SKY.0, 180.0, |away| between(&SKY.1, away));
    sun(e, (196, 118));
    moons(e);
    volcano(e);
    half(e, GROUND.0, 0.0, |away| between(&GROUND.1, away));
    let mut dice = Dice(11);
    far_land(e, &mut dice);
    ripples(e, &mut dice);
    for (at, wide) in CRATERS { crater(e, at, wide); }
    rocks(e, &mut dice);
    e.press();
}

/// A small pale sun, and the blue light that the fine dust round it lets through. The light is as wide as the stage is, for
/// each part of it to go over into the very sky behind it.
fn sun(e: &mut Easel, at: Spot) {
    const RINGS: i32 = 34;
    const PARTS: i32 = 60;
    const FAR: f32 = 150.0;
    let on = |far: f32, turn: i32| round((at.0 as f32, at.1 as f32), (far, far), turn as f32 * 180.0 / PARTS as f32);
    e.stage();
    for i in 0..RINGS {
        let (outer, inner) = (FAR * (RINGS - i) as f32 / RINGS as f32, FAR * (RINGS - i - 1) as f32 / RINGS as f32);
        let near = 1.0 - (outer + inner) / 2.0 / FAR;
        for part in (0..PARTS * 2).step_by(2) {
            let back = sky(on((outer + inner) / 2.0, part + 1));
            let blue = mix(mix(back, 0xBFD6EA, (near.powf(1.7) * 760.0) as i32), 0xF4FAFF, (near.powi(7) * 900.0) as i32);
            e.area(&[on(outer, part), on(outer, part + 1), on(outer, part + 2), on(inner, part + 2), on(inner, part + 1), on(inner, part)], plain(blue));
        }
    }
    e.at(at.0, at.1, 10).disc((0, 0), 150, plain(0xF6FBFF)).disc((0, 0), 118, plain(0xFFFFFF));
}
/// Phobos, which has the form of a potato, and Deimos.
fn moons(e: &mut Easel) {
    let light = mix(sky((768, 92)), 0xFFF2DC, 720);
    let (dim, dark) = (mix(light, 0x8A5C44, 330), mix(light, 0x7A4E3A, 660));
    // Each part is what the sun, at the left, still reaches.
    e.at(768, 92, 10).turn(-20).blob(&[(-124, 8), (-98, -62), (-22, -88), (62, -76), (118, -22), (108, 46), (40, 82), (-58, 72)], plain(dark));
    e.blob(&[(-124, 8), (-98, -62), (-22, -88), (50, -78), (84, -30), (74, 30), (22, 72), (-58, 72)], plain(dim));
    e.blob(&[(-124, 8), (-98, -62), (-22, -88), (26, -80), (48, -34), (40, 22), (-4, 58), (-62, 70)], plain(light));
    for ((x, y), r) in [((-52, -22), 24), ((-8, 26), 15), ((-76, 28), 12), ((8, -48), 11)] { e.disc((x, y), r, plain(dim)).disc((x + r / 4, y + r / 4), r * 7 / 10, plain(mix(light, dim, 450))); }
    e.at(884, 150, 10).disc((0, 0), 44, plain(dark)).oval((-7, -3), (36, 40), plain(light));
}

/// A strip of land from beyond the left edge of the stage to beyond the right one, which goes over into the dust there.
fn strip(e: &mut Easel, top: impl Fn(f32) -> f32, foot: i32, color: u32) {
    let mut part = |from: i32, to: i32, color: u32| {
        let steps = ((to - from) / 5).max(1);
        let mut points: Vec<Spot> = (0..=steps).map(|i| { let x = from + (to - from) * i / steps; (x, top(x as f32).round() as i32) }).collect();
        points.extend([(to, foot), (from, foot)]);
        e.stage().area(&points, plain(color));
    };
    part(-20, 1020, color);
    const PARTS: i32 = 40;
    const WIDE: i32 = 15;
    for i in 0..PARTS {
        let faded = mix(color, ground((1020 + i * WIDE, foot)), (i + 1) * 1000 / PARTS);
        part(1020 + i * WIDE, 1020 + (i + 1) * WIDE, faded);
        part(-20 - (i + 1) * WIDE, -20 - i * WIDE, faded);
    }
}
/// A line that wanders, between -1 and 1.
fn wanders(x: f32, seed: f32) -> f32 { (x / 61.0 + seed).sin() * 0.45 + (x / 23.0 + seed * 3.0).sin() * 0.25 + (x / 137.0 + seed * 5.0).sin() * 0.3 + (x / 9.0 + seed).sin() * 0.08 }

/// A shield that is hundreds of miles wide, so far away that its foot is lost in the haze.
fn volcano(e: &mut Easel) {
    let (middle, wide, high) = (586.0, 455.0, 104.0);
    const STEPS: i32 = 40;
    // How wide it is that far up, on each side: a cliff at the foot, and gentle above it.
    let side = |up: f32, seed: f32| wide * (1.0 - 0.055 * (up / 0.12).min(1.0) - (up - 0.12).max(0.0).powf(0.86) * 0.92 + 0.007 * wanders(up * 420.0, seed));
    let y = |up: f32| HORIZON as f32 - high * up;
    let row = |up: f32, part: f32| ((middle + part * side(up, if part < 0.0 { 1.0 } else { 4.0 })).round() as i32, y(up).round() as i32);
    e.stage();
    for i in 0..STEPS {
        let (low, top) = (i as f32 / STEPS as f32, (i + 1) as f32 / STEPS as f32);
        let back = sky((middle as i32, y(low) as i32));
        let rock = |light: u32| mix(back, light, 150 + (low * 370.0) as i32);
        e.area(&[row(low, -1.0), row(low, 1.0), row(top, 1.0), row(top, -1.0)], plain(rock(0xBE7E5C)));
        // The sun stands on its left, and bit by bit less of it comes round to the right.
        for shade in 0..14 {
            let from = -0.35 + shade as f32 * 0.085;
            e.area(&[row(low, from), row(low, 1.0), row(top, 1.0), row(top, from)], plain(rock(mix(0xBE7E5C, 0x76402E, shade * 1000 / 13))));
        }
    }
    // Where lava once ran down.
    for (from, part) in [(0.94, -0.74), (0.86, -0.42), (0.97, -0.18), (0.80, 0.08), (0.93, 0.30), (0.88, 0.55), (0.95, 0.80)] {
        for i in 0..12 {
            let (up, to) = (from - i as f32 * 0.055, from - (i + 1) as f32 * 0.055);
            let at = |up: f32, more: f32| row(up, part + 0.03 * (up * 23.0 + part * 9.0).sin() + more);
            let back = sky((middle as i32, y(up) as i32));
            e.area(&[at(up, 0.0), at(up, 0.012), at(to, 0.016), at(to, 0.0)], plain(mix(back, if part < 0.1 { 0xAA6A4C } else { 0x6E3A2A }, 150 + (up * 370.0) as i32)));
        }
    }
    // The hollow at its top.
    let (rim, back) = (y(1.0) as i32, sky((middle as i32, y(1.0) as i32)));
    let (left, right) = (row(1.0, -1.0).0, row(1.0, 1.0).0);
    e.area(&[(left, rim + 1), (left + 9, rim - 3), (left + 26, rim - 1), (right - 30, rim), (right - 10, rim - 4), (right, rim + 1)], plain(mix(back, 0x965A42, 500)));
    e.area(&[(left + 12, rim), (left + 28, rim - 2), (right - 34, rim - 1), (right - 16, rim), ((left + right) / 2, rim + 4)], plain(mix(back, 0x65362A, 520)));
}

/// Table mountains and the low hills before them.
fn far_land(e: &mut Easel, dice: &mut Dice) {
    strip(e, |x| HORIZON as f32 - 5.0 - 5.0 * wanders(x, 2.0), HORIZON + 8, mix(0xA85C38, sky((500, HORIZON)), 560));
    for (x, wide, high, haze) in [(392, 40, 34, 520), (330, 64, 46, 470), (742, 52, 30, 500)] { mesa(e, dice, (x, HORIZON + 3), (wide, high), haze); }
    strip(e, |x| HORIZON as f32 + 2.0 - 4.0 * wanders(x, 7.0), HORIZON + 12, mix(0xA85C38, sky((500, HORIZON)), 420));
    for (x, wide, high, haze) in [(206, 92, 84, 330), (70, 128, 112, 260), (872, 70, 64, 320), (968, 112, 128, 220)] { mesa(e, dice, (x, HORIZON + 10), (wide, high), haze); }
    strip(e, |x| HORIZON as f32 + 9.0 - 4.0 * wanders(x, 4.0), HORIZON + 20, mix(0xA9552D, sky((500, HORIZON)), 260));
}
/// One of them: layers of rock with a flat top, over a slope of what fell down. `haze` is how much of 1000 of it the air takes.
fn mesa(e: &mut Easel, dice: &mut Dice, (x, foot): Spot, (wide, high): (i32, i32), haze: i32) {
    const LAYERS: [u32; 9] = [0xB9683C, 0x9C4C2A, 0xC27A4A, 0xA5552F, 0x8A4026, 0xB56A40, 0x9A4A2A, 0xB06038, 0xA25530];
    let rows = (high / 3).max(8);
    let air = |color: u32| mix(color, sky((500, HORIZON - 20)), haze);
    // Where the wall is on each side, row by row from the top, of the half width.
    let mut walls: [Vec<f32>; 2] = Default::default();
    for wall in &mut walls {
        let (mut at, start) = (0.0, 0.56 + dice.next(120) as f32 / 1000.0);
        for i in 0..=rows {
            let down = i as f32 / rows as f32;
            // Hard layers stand out, and the slope begins at half of the way.
            at += if down < 0.5 { dice.next(100) as f32 / 1000.0 * if i % 4 == 0 { 0.7 } else { 0.12 } } else { 0.62 / rows as f32 * (0.6 + 1.6 * (down - 0.5) + dice.next(40) as f32 / 100.0) };
            wall.push(start + at);
        }
    }
    let y = |i: i32| foot - high + high * i / rows;
    let across = |side: usize, i: i32| (walls[side][i as usize] * wide as f32) as i32;
    // Where the lit side meets the one in the shade.
    let ridge = |i: i32| { let down = i as f32 / rows as f32; x + (wide as f32 * (0.10 + 0.05 * (down * 9.0 + wide as f32).sin() + 0.022 * (i as f32 * 2.1).sin() + 0.34 * (down - 0.5).max(0.0))) as i32 };
    e.stage();
    for i in 0..rows {
        let rock = if i * 2 < rows { LAYERS[i as usize % LAYERS.len()] } else { mix(0xB2643A, 0xC07A4C, (i * 2 - rows) * 1000 / rows) };
        let row = |i: i32| ((x - across(0, i), y(i)), (x + across(1, i), y(i)));
        let ((a, b), (c, d)) = (row(i), row(i + 1));
        e.area(&[a, b, d, c], plain(air(mix(rock, LIT, 170)))).area(&[(ridge(i), y(i)), b, d, (ridge(i + 1), y(i + 1))], plain(air(mix(rock, SHADE, 430))));
    }
    // Clefts that run down the wall, and gullies in the slope.
    for i in 0..wide / 7 {
        let at = x - across(0, 1) + 3 + dice.next((across(0, 1) + across(1, 1) - 6).max(1));
        let (from, to) = (dice.next(rows / 4), rows / 2 + dice.next(rows / 4));
        let dark = if at > ridge(from) { 0x5A2A1C } else { 0x8A4428 };
        let (thick, lean) = (1 + i % 3, (at - x) * 12 / wide);
        e.area(&[(at, y(from)), (at + thick, y(from)), (at + lean + thick / 2, y(to)), (at + lean, y(to))], plain(air(dark)));
    }
    // Its flat top, in the light.
    e.area(&[(x - across(0, 0) - 1, y(0)), (x - across(0, 0) + 5, y(0) - 2), (x + across(1, 0) - 4, y(0) - 2), (x + across(1, 0) + 1, y(0) + 1), (x - across(0, 0), y(0) + 1)], plain(air(LIT)));
}

/// How large a thing is on the ground that far down the stage, of 1000 at its foot.
fn near(y: i32) -> i32 { (y - HORIZON) * 1000 / (600 - HORIZON) }
/// How much of 1000 there is of what lies at a place beyond the stage: less and less, and in the end nothing.
fn left_of((x, y): Spot) -> i32 { (1000 - ((x - 500).abs() - 500).max((y - 610) * 2).max(0) * 1000 / 330).max(0) }
/// Low waves of dust, each with a lit side and one in the shade, and pale and dark drifts under them.
fn ripples(e: &mut Easel, dice: &mut Dice) {
    // A long thin form with pointed ends, `bow` lower in its middle.
    let lens = |(x, y): Spot, long: i32, thick: i32, bow: i32| -> Vec<Spot> {
        let edge = move |part: i32, up: i32| { let u = part as f32 / 10.0; let round = 1.0 - u * u; (x * 10 + long * part, y * 10 + (bow as f32 * round) as i32 + (up as f32 * thick as f32 * round) as i32) };
        (-10..=10).map(|i| edge(i, -1)).chain((-10..=10).rev().map(|i| edge(i, 1))).collect()
    };
    let mut draw = |e: &mut Easel, points: Vec<Spot>, color: u32| { e.stage().area(&points.into_iter().map(|(x, y)| ((x as f32 / 10.0).round() as i32, (y as f32 / 10.0).round() as i32)).collect::<Vec<Spot>>(), plain(color)); };
    for i in 0..60 {
        let y = HORIZON + 16 + i * i * 214 / 3600;
        let (at, near) = ((dice.next(1100) - 50, y), near(y));
        let color = if i % 2 == 0 { mix(ground(at), LIT, 70 + dice.next(70)) } else { mix(ground(at), SHADE, 50 + dice.next(70)) };
        draw(e, lens(at, 90 + dice.next(160), 14 + near * 60 / 1000, 0), color);
    }
    let mut y = HORIZON as f32 + 18.0;
    while y < 760.0 {
        let close = near(y as i32);
        let mut x = -330 + dice.next(90);
        while x < 1330 {
            let long = 16 + close * 66 / 1000 + dice.next(20 + close * 70 / 1000);
            let at = (x + long, y as i32 + ((x as f32 / 70.0).sin() * close as f32 / 160.0) as i32 + dice.next(3 + close / 120));
            // They come in fields, with bare ground between them.
            let field = wanders(x as f32 * 1.3 + y * 2.0, 3.0) + wanders(y * 4.0, 1.0) * 0.6;
            if field > -0.25 && left_of(at) > 60 {
                let (thick, bow) = (5 + close * 26 / 1000, close * 60 / 1000);
                let strong = (110 + (field * 130.0) as i32) * left_of(at) / 1000;
                draw(e, lens((at.0, at.1 + 1 + close / 330), long, thick, bow), mix(ground(at), SHADE, strong));
                draw(e, lens(at, long, thick * 7 / 10, bow), mix(ground(at), LIT, strong * 3 / 2));
            }
            x += long * 2 + dice.next(26);
        }
        y += 4.0 + close as f32 * 13.0 / 1000.0;
    }
}

/// A bowl in the ground, as wide each way, with a rim that stands up. The sun is low at the left, so its left side is dark.
fn crater(e: &mut Easel, at: Spot, wide: i32) {
    let back = ground(at);
    let oval = |(x, y): Spot, across: i32, down: i32| -> Vec<Spot> { (0..40).map(|i| { let rough = 1.0 + 0.035 * (i as f32 * 2.3).sin() + 0.025 * (i as f32 * 5.1).sin(); round((x as f32, y as f32), (across as f32 * rough, down as f32 * rough), i as f32 * 9.0) }).collect() };
    let w = wide * 10;
    let flat = |part: i32| w * part * 24 / 10_000;
    e.at(at.0, at.1, 10);
    // What it threw out, then the shadow of the rim, and the rim.
    e.area(&oval((0, flat(8)), w * 150 / 100, flat(150)), plain(mix(back, LIT, 90)));
    e.area(&oval((w * 16 / 100, flat(16)), w * 112 / 100, flat(112)), plain(mix(back, SHADE, 330)));
    e.area(&oval((0, 0), w * 110 / 100, flat(112)), plain(mix(back, LIT, 420)));
    // The bowl: each oval lies further to the side that the light comes to.
    const STEPS: i32 = 12;
    for i in 0..STEPS {
        let size = 100 - i * 6;
        let light = i * 1000 / (STEPS - 1);
        e.area(&oval((w * i * 26 / 1000, flat(i * 22 / 10)), w * size / 100, flat(size)), plain(mix(mix(back, SHADE, 640), mix(back, LIT, 260), light)));
    }
}

/// Stones, small ones far away and large ones near, and most of them at the sides.
fn rocks(e: &mut Easel, dice: &mut Dice) {
    let mut all: Vec<(Spot, i32)> = Vec::new();
    for _ in 0..190 {
        let y = HORIZON + 24 + dice.next(230).min(dice.next(260));
        let x = dice.next(1700) - 350;
        let middle = (300..740).contains(&x);
        if CRATERS.iter().any(|(at, wide)| away((x, y), (*at, (wide * 14 / 10, wide * 5 / 10))) < 1000) || dice.next(1000) > left_of((x, y)) { continue; }
        // Most are small.
        let size = (5 + dice.next(26) * dice.next(26) / 26) * (120 + near(y)) / 1000;
        all.push(((x, y), if middle { size * 45 / 100 } else { size }.max(1)));
    }
    all.extend([((74, 548), 62), ((150, 574), 34), ((26, 588), 40), ((930, 566), 74), ((846, 588), 36), ((1002, 592), 42), ((786, 560), 15), ((236, 586), 16), ((300, 540), 8), ((716, 588), 11)]);
    all.sort();
    all.sort_by_key(|(at, _)| at.1);
    for (at, size) in all { rock(e, dice, at, size); }
}
fn rock(e: &mut Easel, dice: &mut Dice, at: Spot, size: i32) {
    let back = ground(at);
    e.at(at.0, at.1, 10);
    if size < 4 {
        let s = size * 10;
        e.area(&[(-s / 2, 0), (s * 2, s / 3), (s, s / 2), (-s / 2, s / 3)], plain(mix(back, SHADE, 480))).area(&[(-s, s / 4), (-s / 2, -s / 2), (s / 2, -s / 2), (s, s / 4)], plain(mix(back, SHADE, 260))).area(&[(-s, s / 4), (-s / 2, -s / 2), (s / 3, -s / 2), (0, s / 4)], plain(mix(back, LIT, 330)));
        return;
    }
    // In thousandths of its size.
    let mut near = |x: i32, y: i32| ((x + dice.next(180) - 90) * size / 100, (y + dice.next(140) - 70) * size / 100);
    let (left, right, foot) = (near(-900, 120), near(900, 160), near(-120, 330));
    let (top, crown, shoulder) = (near(-420, -640), near(180, -760), near(640, -380));
    let (edge, low) = (near(-80, -330), near(330, 260));
    e.area(&[left, foot, (size * 26, size * 6), (size * 30, size * 2), (size * 16, -size), right], plain(mix(back, SHADE, 560)));
    let stone = mix(0x8E4629, 0x7A4030, dice.next(1000));
    e.area(&[left, top, crown, shoulder, right, low, foot], plain(mix(stone, SHADE, 300)));
    e.area(&[left, top, edge, foot], plain(mix(stone, LIT, 330)));
    e.area(&[top, crown, shoulder, edge], plain(mix(stone, LIT, 560)));
    e.area(&[edge, shoulder, low, foot], plain(mix(stone, SHADE, 120)));
    e.area(&[shoulder, right, low], plain(mix(stone, SHADE, 520)));
    // The dust that lies against it.
    e.area(&[(-size * 11, size * 2), foot, (size * 4, size * 4), (0, size * 9 / 2), (-size * 7, size * 4)], plain(mix(back, LIT, 130)));
}
