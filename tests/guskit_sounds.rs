//! What Gus Kit sounds like (`userspace/programs/src/guskit/sounds/synth.rs`), played on a host by hands that move as
//! people's do.
//!
//! With GUSKIT_SOUNDS=DIRECTORY each sound also goes there as a WAV file, to look at and to listen to
//! (`docs/gui/guskit-sounds.md`).
#[path = "../userspace/programs/src/guskit/sounds/synth.rs"]
mod synth;

use synth::{Cue, Hand, Sound, Synth, RATE, STEP};

/// What somebody drags, and how that sounds when it is let go.
const DRAGGED: [(&str, Sound); 11] = [
    ("paper", Sound::Paper), ("crayon", Sound::Crayon), ("chalk", Sound::Chalk), ("spray", Sound::Spray), ("bricks", Sound::Brick), ("stripes", Sound::Stripes),
    ("dots", Sound::Dots), ("grass", Sound::Grass), ("wood", Sound::Wood), ("lava", Sound::Lava), ("slime", Sound::Slime),
];
const TOOLS: [(&str, Sound, f32); 3] = [("pencil", Sound::Pencil, 1.0), ("brush", Sound::Brush, 11.0), ("eraser", Sound::Eraser, 21.0)];

/// How long the pointer's news are apart, in seconds.
const NEWS: f32 = 0.008;

/// Where a hand is that scribbles: quick strokes there and back, with a slower one now and then.
fn scribbles(t: f32) -> [f32; 2] {
    let turn = 2.0 * std::f32::consts::PI * (1.7 * t + 0.35 * (1.3 * t).sin());
    [500.0 + 40.0 * t + 95.0 * turn.sin(), 300.0 + 28.0 * t + 24.0 * (turn * 0.5).cos()]
}
/// Where a hand is that takes a shape somewhere: off to the right, a wait, down and back, and slowly to its place.
fn drags(t: f32) -> [f32; 2] {
    let ease = |from: f32, to: f32| { let p = ((t - from) / (to - from)).clamp(0.0, 1.0); p * p * (3.0 - 2.0 * p) };
    let (a, b, c) = (ease(0.0, 0.85), ease(1.0, 1.75), ease(1.75, 2.6));
    [200.0 + 430.0 * a - 330.0 * b + 130.0 * c, 200.0 + 40.0 * (3.0 * a).sin() + 210.0 * b - 60.0 * c]
}
/// Where a hand is that drags something to and fro, at that many pixels a second in the middle of its way.
fn sways(speed: f32) -> impl Fn(f32) -> [f32; 2] {
    const FAR: f32 = 150.0;
    move |t| { let turn = speed / FAR * t; [400.0 - FAR * turn.cos(), 300.0 + 0.2 * FAR * (2.0 * turn).sin()] }
}
struct Take { synth: Synth, out: Vec<[f32; 2]>, hands: Vec<Hand> }
impl Take {
    fn new() -> Self { Self { synth: Synth::new(0x5EED), out: Vec::new(), hands: Vec::new() } }
    fn now(&self) -> f32 { self.out.len() as f32 / RATE }
    fn play(&mut self, seconds: f32) { let end = self.now() + seconds; while self.now() < end { self.out.extend(self.synth.next()); } }
    /// A hand moves along `path` for so long. The pointer has whole pixels, and only what it says is known.
    fn moves(&mut self, hand: Hand, seconds: f32, path: impl Fn(f32) -> [f32; 2]) {
        let mut hand = Hand { at: path(0.0).map(f32::round), ..hand };
        for i in 0..(seconds / NEWS) as usize {
            let at = path(i as f32 * NEWS).map(f32::round);
            hand.travel += (at[0] - hand.at[0]).hypot(at[1] - hand.at[1]);
            hand.at = at;
            self.synth.hands(&[&self.hands[..], &[hand]].concat());
            self.play(NEWS);
        }
        self.synth.hands(&self.hands);
    }
    fn mono(&self) -> Vec<f32> { self.out.iter().map(|f| (f[0] + f[1]) / 2.0).collect() }
}
fn hand(sound: Sound, size: f32) -> Hand { Hand { key: 1, sound, at: [0.0; 2], travel: 0.0, size, gain: 1.0, pan: 0.0 } }
fn lands(sound: Sound) -> Cue { Cue::Lands { sound, size: 60.0, gain: 1.0, pan: 0.0 } }

fn drawn(sound: Sound, size: f32) -> Take {
    let mut take = Take::new();
    take.moves(hand(sound, size), 2.7, scribbles);
    take.play(0.4);
    take
}
fn dragged(sound: Sound) -> Take {
    let mut take = Take::new();
    take.moves(hand(sound, MIDDLE), 2.65, drags);
    // As loud as what the Select tool lets go of.
    take.synth.play(Cue::Lands { sound, size: 60.0, gain: 0.6, pan: 0.0 });
    take.play(1.0);
    take
}
fn swayed(sound: Sound, speed: f32) -> Take {
    let mut take = Take::new();
    take.moves(hand(sound, MIDDLE), 4.0, sways(speed));
    take.play(0.6);
    take
}
const MIDDLE: f32 = 12.0;
/// A piece that is pulled, let go, and wobbles: `swing` radians a second, and `loss` of it a second.
fn pulled(sound: Sound, swing: f32, loss: f32) -> Take {
    let mut take = Take::new();
    let mut thing = hand(sound, MIDDLE);
    let path = |t: f32| if t < 0.7 { let p = t / 0.7; 90.0 * p * p * (3.0 - 2.0 * p) } else { 90.0 * (-(t - 0.7) * loss).exp() * ((t - 0.7) * swing).cos() };
    let mut last = 0.0;
    for i in 0..(3.6 / 0.016) as usize {
        let t = i as f32 * 0.016;
        if i == 44 { take.synth.play(lands(sound)); }
        thing.travel += (path(t) - last).abs();
        (last, thing.at) = (path(t), [path(t), 0.0]);
        take.synth.hands(&[thing]);
        take.play(0.016);
    }
    take.synth.hands(&[]);
    take.play(0.4);
    take
}
fn once(cue: Cue) -> Take {
    let mut take = Take::new();
    take.synth.play(cue);
    take.play(0.9);
    take
}
fn all() -> Vec<(String, Take)> {
    let mut all: Vec<(String, Take)> = TOOLS.iter().map(|&(name, sound, size)| (name.into(), drawn(sound, size))).collect();
    all.extend(DRAGGED.iter().map(|&(name, sound)| (format!("drag-{name}"), dragged(sound))));
    all.extend([("slow", 160.0), ("middle", 550.0), ("fast", 1500.0)].map(|(name, speed)| (format!("drag-slime-{name}"), swayed(Sound::Slime, speed))));
    all.push(("pull-slime".into(), pulled(Sound::Slime, 13.0, 1.3)));
    all.push(("pull-lava".into(), pulled(Sound::Lava, 7.5, 2.6)));
    for (name, sound) in DRAGGED { all.push((format!("lands-{name}"), once(lands(sound)))); }
    for (name, sound) in [("paper", Sound::Paper), ("slime", Sound::Slime), ("bricks", Sound::Brick)] { all.push((format!("pour-{name}"), once(Cue::Pours { sound, gain: 1.0, pan: 0.0 }))); }
    for (name, cue) in [("splash", Cue::Splash { gain: 1.0, pan: 0.0 }), ("undo", Cue::Undo { gain: 1.0 }), ("redo", Cue::Redo { gain: 1.0 })] { all.push((name.into(), once(cue))); }
    all
}

fn wav(samples: &[[f32; 2]]) -> Vec<u8> {
    let data: Vec<u8> = samples.iter().flatten().flat_map(|x| ((x * 32767.0) as i16).to_le_bytes()).collect();
    let mut file = b"RIFF".to_vec();
    file.extend((36 + data.len() as u32).to_le_bytes());
    file.extend(b"WAVEfmt \x10\0\0\0\x01\0\x02\0");
    file.extend((RATE as u32).to_le_bytes());
    file.extend((RATE as u32 * 4).to_le_bytes());
    file.extend(b"\x04\0\x10\0data");
    file.extend((data.len() as u32).to_le_bytes());
    file.extend(data);
    file
}

fn rms(x: &[f32]) -> f32 { (x.iter().map(|x| x * x).sum::<f32>() / x.len() as f32).sqrt() }

#[test]
fn every_sound_starts_and_ends_softly_and_never_clicks() {
    let to = std::env::var_os("GUSKIT_SOUNDS").map(std::path::PathBuf::from);
    for (name, take) in all() {
        if let Some(to) = &to { std::fs::write(to.join(format!("{name}.wav")), wav(&take.out)).unwrap(); }
        let x = take.mono();
        let peak = x.iter().fold(0.0f32, |m, x| m.max(x.abs()));
        assert!((0.004..0.3).contains(&peak), "{name}: peak {peak}");
        assert!(x[0].abs() < 1e-3, "{name} starts at {}", x[0]);
        assert!(x[x.len() - 480..].iter().all(|x| x.abs() < 1e-4), "{name} still sounds at its end");
        assert!(!take.synth.sounds(), "{name} never ends");
        // Strengths change once in STEP samples. A jump there would be a click, and larger than those between.
        let jump = |at_step: bool| (1..x.len()).filter(|i| (i % STEP == 0) == at_step).map(|i| (x[i] - x[i - 1]).abs()).fold(0.0, f32::max);
        assert!(jump(true) <= 1.3 * jump(false) + 1e-4, "{name} clicks: {} beside {}", jump(true), jump(false));
    }
}

/// What tells one sound from another: how its strength is spread over nine octaves, in tens of decibels, and how much it
/// flutters, faster and slower.
fn mark(x: &[f32]) -> Vec<f32> {
    let mut mark: Vec<f32> = (0..9).map(|octave| {
        let g = (std::f32::consts::PI * 62.5 * 2f32.powi(octave) / RATE).tan();
        let (mut low, mut band, mut sum) = (0.0, 0.0, 0.0);
        for x in x {
            let v = (band + g * (x - low)) / (1.0 + g * (g + 1.0));
            let u = low + g * v;
            (band, low) = (2.0 * v - band, 2.0 * u - low);
            sum += v * v;
        }
        sum
    }).collect();
    let all: f32 = mark.iter().sum();
    for band in &mut mark { *band = (*band / all).log10().max(-3.5); }
    for ms in [2, 12] {
        let parts: Vec<f32> = x.chunks_exact(48 * ms).map(rms).collect();
        let (mut change, mut loud) = (0.0, 0.0);
        for pair in parts.windows(2) { (change, loud) = (change + (pair[1] - pair[0]).abs(), loud + pair[0]); }
        mark.push(3.0 * change / loud);
    }
    mark
}
#[test]
fn no_two_materials_sound_alike_and_the_eraser_is_far_from_the_pencil() {
    let marks: Vec<(&str, Vec<f32>)> = TOOLS.iter().map(|&(name, sound, size)| (name, drawn(sound, size)))
        .chain(DRAGGED.iter().map(|&(name, sound)| (name, dragged(sound)))).map(|(name, take)| (name, mark(&take.mono()[..(2.6 * RATE) as usize]))).collect();
    let apart = |a: &[f32], b: &[f32]| a.iter().zip(b).map(|(a, b)| (a - b).powi(2)).sum::<f32>().sqrt();
    for (i, (name, own)) in marks.iter().enumerate() {
        for (other, theirs) in &marks[..i] {
            let least = if (*other, *name) == ("pencil", "eraser") { 3.0 } else { 0.6 };
            assert!(apart(own, theirs) > least, "{name} and {other} are {} apart", apart(own, theirs));
        }
    }
}

/// After a long way in one stroke a step of the hand is small beside all that it has come. It still ends.
#[test]
fn a_long_stroke_is_silent_once_the_hand_waits_or_lets_go() {
    for travel in [0.0, 33_000.0, 70_000.0, 1_000_000.0] {
        for lets_go in [false, true] {
            let mut take = Take::new();
            let mut held = Hand { travel, ..hand(Sound::Pencil, 1.0) };
            for i in 0..60 {
                (held.travel, held.at) = (travel + 6.0 * i as f32, [6.0 * i as f32, 0.0]);
                take.synth.hands(&[held]);
                take.play(NEWS);
            }
            let from = take.out.len();
            assert!(rms(&take.mono()[from / 2..]) > 1e-3, "{travel} pixels");
            if lets_go { take.synth.hands(&[]); }
            take.play(1.0);
            assert!(!take.synth.sounds(), "{travel} pixels, lets go: {lets_go}");
        }
    }
}

#[test]
fn a_hand_that_waits_is_silent_and_many_are_no_louder_than_one() {
    for (name, sound) in DRAGGED {
        let mut take = Take::new();
        let mut held = hand(sound, MIDDLE);
        for i in 0..60 {
            (held.travel, held.at) = (6.0 * i as f32, [6.0 * i as f32, 0.0]);
            take.synth.hands(&[held]);
            take.play(NEWS);
        }
        // Lava and slime go on for a moment.
        let (from, wait) = (take.out.len(), if matches!(sound, Sound::Lava | Sound::Slime) { 1.2 } else { 0.5 });
        take.play(wait + 0.1);
        assert!(rms(&take.mono()[from + (wait * RATE) as usize..]) < 1e-4, "{name} goes on while the hand waits");
    }
    let one = |sound| { let mut take = Take::new(); take.moves(hand(sound, MIDDLE), 1.5, drags); rms(&take.mono()) };
    let loudest = DRAGGED.iter().map(|&(_, sound)| one(sound)).fold(0.0, f32::max);
    let mut take = Take::new();
    for i in 0..(1.5 / NEWS) as usize {
        let hands: Vec<Hand> = DRAGGED.iter().enumerate().map(|(k, &(_, sound))| Hand { key: k as u64, at: [5.0 * i as f32, 0.0], travel: 5.0 * i as f32, ..hand(sound, MIDDLE) }).collect();
        take.synth.hands(&hands);
        take.play(NEWS);
    }
    let together = rms(&take.mono());
    assert!(together < 1.2 * loudest, "{together} together, {loudest} alone");
}
