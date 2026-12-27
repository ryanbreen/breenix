//! What Gus Kit sounds like: a small synthesizer whose input is where the hands are. It knows nothing of the
//! program or of the sound device, so a host can listen to it too (`tests/guskit_sounds.rs`).
//!
//! A hand that moves is a rub. How far it has come drives everything: bands of noise get louder and brighter with
//! its speed, teeth along its way make them rough, and grains lie along the way too, a few pixels or a few dozen
//! apart, each of which rings or puffs once. No sound has a loop, and a hand that stops falls silent by itself.
//! What each tool and texture is made of is one entry in `stuff`.
//!
//! The means are from the literature: a struck thing is a few damped sines (modal
//! synthesis), a bubble is one whose pitch rises as it dies (van den Doel, "Physically-based Models for Liquid
//! Sounds", 2005), and rubbing is noise through resonances with the speed as its strength.
use core::f32::consts::TAU;

/// Samples a second, and how many of them one step of the slower changes takes.
pub const RATE: f32 = 48_000.0;
pub const STEP: usize = 32;
const TICK: f32 = STEP as f32 / RATE;
/// How loud all of it is: quiet. The most that is ever played, of 1, and where the last bend toward that begins.
const LOUD: f32 = 0.095;
const MOST: f32 = 0.35;
const KNEE: f32 = 0.18;
/// The times in which a rub takes in how far the hand came, and evens that out: the pointer's news come 8 to 16 ms
/// apart.
const CATCH: f32 = 0.017;
const EVEN: f32 = 0.011;
/// The speed, in pixels a second, at which a rub has a third of its strength.
const HALF: f32 = 420.0;
/// What sounds at once. More than that would be no more to hear.
const RUBS: usize = 16;
const MOTES: usize = 96;
/// A size in pixels at which everything has its own pitch.
const MIDDLE: f32 = 12.0;

/// What makes the sound: a tool, or what the texture is of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sound { Pencil, Brush, Eraser, Paper, Crayon, Chalk, Spray, Brick, Stripes, Dots, Grass, Wood, Lava, Slime, Paint }

/// A band of noise: its middle in Hertz, how much of that a fast hand adds, how narrow it is, and its strength.
struct Band { hz: f32, climb: f32, q: f32, level: f32 }
/// Something that sounds once.
#[derive(Clone, Copy)]
enum Part {
    /// A damped sine: its pitch, strength, and seconds to fall to a third, and the octaves a second that it climbs.
    Ring(f32, f32, f32, f32),
    /// A burst of noise: its middle, strength, and seconds, and how narrow it is.
    Puff(f32, f32, f32, f32),
    /// A fat bubble that comes up through something thick: its pitch at first, its strength, the seconds until it pops, and
    /// the octaves that it climbs by then. A smaller one is higher and pops sooner.
    Blub(f32, f32, f32, f32),
}
use Part::{Blub, Puff, Ring};
/// How long a pop takes to fall to a third, how much louder it is than its bubble, and the octaves a second that it climbs.
const POP: (f32, f32, f32) = (0.005, 1.2, 50.0);
/// Parts that lie along the way: so many pixels apart, from by chance (0) to evenly (1), how strong, and how many
/// octaves the pitch of one may differ from another's and a fast hand adds to it, or the notes there are.
struct Grain { every: f32, even: f32, level: f32, apart: f32, climb: f32, notes: &'static [f32], parts: &'static [Part] }
/// What holds fast and slips, over and over: how often a second, how strong, how many pixels from one spell of it to
/// the next, and what each slip sets off.
struct Creak { hz: f32, level: f32, every: f32, parts: &'static [Part] }
/// What sloshes when the hand turns or stops: the radians a second of its swing, how much of each it loses, the
/// octaves that it bends the bands, and how loud it is.
struct Slosh { swing: f32, loss: f32, bend: f32, level: f32 }

struct Stuff {
    loud: f32,
    bands: &'static [Band],
    /// The pixels between two teeth, and how much of the noise a tooth can take away.
    teeth: (f32, f32),
    grains: &'static [Grain],
    creak: Option<Creak>,
    slosh: Option<Slosh>,
    /// What it sounds like when it is let go or put down.
    lands: &'static [Part],
}
const NOTHING: Stuff = Stuff { loud: 1.0, bands: &[], teeth: (20.0, 0.0), grains: &[], creak: None, slosh: None, lands: &[] };
const GRAIN: Grain = Grain { every: 20.0, even: 0.0, level: 1.0, apart: 0.0, climb: 0.0, notes: &[], parts: &[] };

fn stuff(sound: Sound) -> &'static Stuff {
    match sound {
        // Graphite over the tooth of the paper: thin, high, and dry.
        Sound::Pencil => &Stuff {
            loud: 1.05,
            bands: &[Band { hz: 1900.0, climb: 0.35, q: 2.4, level: 0.65 }, Band { hz: 3700.0, climb: 0.2, q: 2.0, level: 0.25 }],
            teeth: (6.0, 0.97), lands: &[Puff(2400.0, 1.0, 0.006, 1.5)], ..NOTHING
        },
        // Wet hair: soft swells, and now and then a drop.
        Sound::Brush => &Stuff {
            loud: 0.75,
            bands: &[Band { hz: 740.0, climb: 0.7, q: 1.0, level: 0.7 }, Band { hz: 2100.0, climb: 0.3, q: 1.0, level: 0.25 }],
            teeth: (48.0, 0.55),
            grains: &[Grain { every: 44.0, level: 1.5, apart: 0.8, parts: &[Ring(1100.0, 1.0, 0.016, 16.0)], ..GRAIN }],
            lands: &[Puff(1100.0, 1.0, 0.025, 1.0)], ..NOTHING
        },
        // Rubber: low and round, and it judders.
        Sound::Eraser => &Stuff {
            loud: 1.0,
            bands: &[Band { hz: 270.0, climb: 0.25, q: 1.2, level: 1.0 }, Band { hz: 560.0, climb: 0.2, q: 1.2, level: 0.35 }],
            teeth: (21.0, 0.95), lands: &[Ring(190.0, 1.0, 0.025, -3.0)], ..NOTHING
        },
        Sound::Paper => &Stuff {
            loud: 0.55,
            bands: &[Band { hz: 1250.0, climb: 0.25, q: 1.2, level: 0.75 }, Band { hz: 3100.0, climb: 0.2, q: 1.2, level: 0.2 }],
            teeth: (55.0, 0.8),
            grains: &[Grain { every: 38.0, level: 3.2, apart: 0.8, parts: &[Puff(4400.0, 1.0, 0.005, 1.3)], ..GRAIN }],
            lands: &[Puff(900.0, 1.6, 0.022, 0.8), Ring(170.0, 1.2, 0.02, -2.0)], ..NOTHING
        },
        // Wax: it grips, so its pitch is narrow and rough.
        Sound::Crayon => &Stuff {
            loud: 0.9,
            bands: &[Band { hz: 760.0, climb: 0.35, q: 5.0, level: 0.75 }, Band { hz: 1640.0, climb: 0.35, q: 5.0, level: 0.45 }],
            teeth: (8.0, 0.9), lands: &[Ring(420.0, 1.2, 0.014, 0.0), Puff(1500.0, 1.0, 0.01, 2.0)], ..NOTHING
        },
        Sound::Chalk => &Stuff {
            loud: 0.95,
            bands: &[Band { hz: 5200.0, climb: 0.1, q: 1.2, level: 0.35 }],
            teeth: (6.0, 0.95),
            grains: &[Grain { every: 8.0, level: 1.5, apart: 0.25, parts: &[Puff(5200.0, 0.8, 0.003, 1.6), Ring(2300.0, 1.0, 0.0035, 0.0)], ..GRAIN }],
            lands: &[Ring(1300.0, 1.2, 0.008, 0.0), Puff(3600.0, 1.4, 0.008, 1.0)], ..NOTHING
        },
        // A can: one even hiss.
        Sound::Spray => &Stuff {
            loud: 0.8,
            bands: &[Band { hz: 9200.0, climb: 0.05, q: 0.9, level: 1.0 }, Band { hz: 5200.0, climb: 0.1, q: 1.2, level: 0.25 }],
            teeth: (120.0, 0.2), lands: &[Puff(6500.0, 1.6, 0.03, 0.7)], ..NOTHING
        },
        // Stone on stone.
        Sound::Brick => &Stuff {
            loud: 0.95,
            bands: &[Band { hz: 560.0, climb: 0.25, q: 1.4, level: 0.65 }, Band { hz: 1500.0, climb: 0.3, q: 1.3, level: 0.4 }],
            teeth: (10.0, 1.0),
            grains: &[
                Grain { every: 42.0, even: 0.2, level: 1.5, apart: 0.5, parts: &[Ring(480.0, 1.0, 0.014, 0.0), Ring(1130.0, 0.7, 0.01, 0.0), Ring(2070.0, 0.4, 0.007, 0.0)], ..GRAIN },
                Grain { every: 13.0, level: 0.9, apart: 0.6, parts: &[Puff(3400.0, 1.0, 0.003, 1.4)], ..GRAIN },
            ],
            lands: &[Ring(210.0, 2.4, 0.03, 0.0), Ring(520.0, 1.4, 0.02, 0.0), Ring(1290.0, 0.7, 0.012, 0.0), Puff(900.0, 1.6, 0.02, 0.8)], ..NOTHING
        },
        // A stick along a ribbed thing: a tick at every stripe.
        Sound::Stripes => &Stuff {
            loud: 0.85,
            grains: &[Grain { every: 13.0, even: 1.0, level: 2.4, apart: 0.12, parts: &[Ring(1650.0, 1.0, 0.0045, 0.0), Ring(2900.0, 0.5, 0.003, 0.0)], ..GRAIN }],
            lands: &[Ring(1100.0, 2.2, 0.012, 0.0), Ring(1650.0, 1.4, 0.008, 0.0)], ..NOTHING
        },
        // A little marimba: five notes that go together in any order.
        Sound::Dots => &Stuff {
            loud: 0.75,
            grains: &[Grain { every: 42.0, even: 0.75, level: 2.0, notes: &[0.75, 0.84, 1.0, 1.12, 1.26, 1.5, 1.68], parts: &[Ring(620.0, 1.0, 0.05, 0.0), Ring(2470.0, 0.2, 0.012, 0.0)], ..GRAIN }],
            lands: &[Ring(465.0, 2.2, 0.07, 0.0), Ring(1860.0, 0.4, 0.014, 0.0)], ..NOTHING
        },
        // Many dry blades.
        Sound::Grass => &Stuff {
            loud: 0.8,
            bands: &[Band { hz: 4400.0, climb: 0.1, q: 1.0, level: 0.12 }],
            teeth: (60.0, 0.9),
            grains: &[Grain { every: 23.0, level: 2.2, apart: 1.2, parts: &[Puff(5600.0, 1.0, 0.035, 1.5)], ..GRAIN }],
            lands: &[Puff(3300.0, 1.5, 0.05, 1.0), Puff(1500.0, 1.0, 0.03, 1.0)], ..NOTHING
        },
        // It knocks, and creaks in spells.
        Sound::Wood => &Stuff {
            loud: 0.95,
            bands: &[Band { hz: 620.0, climb: 0.2, q: 2.0, level: 0.12 }],
            teeth: (18.0, 0.7),
            grains: &[Grain { every: 95.0, even: 0.4, level: 3.2, apart: 0.3, parts: &[Ring(255.0, 1.0, 0.032, 0.0), Ring(610.0, 0.7, 0.022, 0.0), Ring(1120.0, 0.35, 0.012, 0.0)], ..GRAIN }],
            creak: Some(Creak { hz: 78.0, level: 1.1, every: 210.0, parts: &[Ring(690.0, 1.0, 0.007, 0.0), Ring(1270.0, 0.7, 0.005, 0.0), Ring(2050.0, 0.35, 0.003, 0.0)] }),
            lands: &[Ring(185.0, 2.4, 0.05, 0.0), Ring(430.0, 1.5, 0.035, 0.0), Ring(980.0, 0.6, 0.016, 0.0)], ..NOTHING
        },
        // Heavy: a rumble, slow glugs, and sparks.
        Sound::Lava => &Stuff {
            loud: 1.05,
            bands: &[Band { hz: 125.0, climb: 0.2, q: 1.1, level: 0.75 }, Band { hz: 290.0, climb: 0.25, q: 1.5, level: 0.5 }],
            teeth: (34.0, 0.7),
            grains: &[
                Grain { every: 90.0, even: 0.3, level: 2.6, apart: 0.6, parts: &[Ring(150.0, 1.0, 0.07, 4.5), Ring(305.0, 0.6, 0.05, 4.5)], ..GRAIN },
                Grain { every: 45.0, level: 0.35, apart: 1.0, parts: &[Puff(3000.0, 1.0, 0.002, 2.0)], ..GRAIN },
            ],
            slosh: Some(Slosh { swing: 7.5, loss: 0.45, bend: 0.5, level: 0.8 }),
            lands: &[Ring(105.0, 1.9, 0.1, 5.0), Ring(215.0, 1.4, 0.075, 5.0), Puff(190.0, 1.1, 0.06, 1.0)], ..NOTHING
        },
        // Thick and wet: fat bubbles and small ones that climb and pop, over a gurgle that the sloshing bends.
        Sound::Slime => &Stuff {
            loud: 0.45,
            bands: &[Band { hz: 230.0, climb: 0.3, q: 5.0, level: 1.0 }, Band { hz: 460.0, climb: 0.4, q: 8.0, level: 0.3 }],
            teeth: (26.0, 1.0),
            grains: &[
                Grain { every: 46.0, level: 2.7, apart: 0.6, climb: 0.35, parts: &[Blub(270.0, 1.0, 0.09, 1.3)], ..GRAIN },
                Grain { every: 27.0, level: 1.7, apart: 0.7, climb: 0.35, parts: &[Blub(520.0, 1.0, 0.055, 1.1)], ..GRAIN },
            ],
            slosh: Some(Slosh { swing: 13.0, loss: 0.3, bend: 0.9, level: 1.1 }),
            lands: &[Blub(170.0, 4.6, 0.1, 1.5), Puff(420.0, 2.0, 0.03, 3.0), Blub(430.0, 2.5, 0.14, 1.2)], ..NOTHING
        },
        // Paint that is poured out for a fill.
        Sound::Paint => &Stuff {
            loud: 0.9,
            bands: &[Band { hz: 760.0, climb: 0.2, q: 2.2, level: 0.45 }, Band { hz: 1700.0, climb: 0.2, q: 1.5, level: 0.2 }],
            teeth: (16.0, 0.8),
            grains: &[Grain { every: 13.0, level: 1.4, apart: 0.9, parts: &[Ring(640.0, 1.0, 0.022, 10.0)], ..GRAIN }],
            ..NOTHING
        },
    }
}

/// A hand that rubs, or a thing that somebody's hand set in motion.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Hand {
    /// Which one it is, from one time to the next.
    pub key: u64,
    pub sound: Sound,
    /// Where it is, and how far it has come since it was first there, in pixels.
    pub at: [f32; 2],
    pub travel: f32,
    /// How wide what rubs is, in pixels: wide is lower and a little louder.
    pub size: f32,
    pub gain: f32,
    /// From -1 at the left to 1 at the right.
    pub pan: f32,
}
/// Something that happened once.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Cue {
    /// Something was let go or put down.
    Lands { sound: Sound, size: f32, gain: f32, pan: f32 },
    /// An area was filled.
    Pours { sound: Sound, gain: f32, pan: f32 },
    /// A splash beside every piece.
    Splash { gain: f32, pan: f32 },
    Undo { gain: f32 },
    Redo { gain: f32 },
}

struct Random(u32);
impl Random {
    fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0
    }
    /// From 0 to 1.
    fn part(&mut self) -> f32 { (self.next() >> 8) as f32 / (1 << 24) as f32 }
    /// From -1 to 1.
    fn noise(&mut self) -> f32 { self.next() as i32 as f32 / (1u32 << 31) as f32 }
}
/// How much of the way to its goal something goes in a tick that takes `seconds` for two thirds of it.
fn way(seconds: f32) -> f32 { 1.0 - (-TICK / seconds).exp() }

/// A resonance that noise goes through, as loud as the band is wide or narrow.
#[derive(Clone, Copy, Default)]
struct Filter { low: f32, band: f32, g: f32, k: f32, level: f32 }
impl Filter {
    fn tune(&mut self, hz: f32, q: f32) {
        let hz = hz.clamp(40.0, 16_000.0);
        (self.g, self.k) = ((TAU / 2.0 * hz / RATE).tan(), 1.0 / q);
        // White noise of this much, in a band of this width, comes out at a strength of 1.
        self.level = self.k * (3.0 * RATE / 2.0 / (TAU / 4.0 * hz * self.k)).sqrt();
    }
    fn next(&mut self, x: f32) -> f32 {
        let band = (self.band + self.g * (x - self.low)) / (1.0 + self.g * (self.g + self.k));
        let low = self.low + self.g * band;
        (self.band, self.low) = (2.0 * band - self.band, 2.0 * low - self.low);
        band * self.level
    }
}

/// A part that sounds now.
struct Mote {
    part: Part,
    hz: f32,
    level: f32,
    /// Its strength at the end of the last tick, which the next one goes on from, so nothing jumps.
    now: f32,
    age: f32,
    /// It grows for so long and then ends, in place of dying away: a sound played backward.
    grows: Option<f32>,
    pan: f32,
    turn: [f32; 2],
    filter: Filter,
}
impl Mote {
    fn new(part: Part, by: f32, level: f32, pan: f32) -> Self {
        let (Ring(hz, own, ..) | Puff(hz, own, ..) | Blub(hz, own, ..)) = part;
        let part = if let Blub(.., s, bend) = part { Blub(hz, own, s / by.powf(0.7), bend) } else { part };
        Self { part, hz: hz * by, level: level * own, now: 0.0, age: 0.0, grows: None, pan, turn: [1.0, 0.0], filter: Filter::default() }
    }
    fn seconds(&self) -> f32 { let (Ring(_, _, s, _) | Puff(_, _, s, _) | Blub(_, _, s, _)) = self.part; s }
    fn goes_on(&self) -> bool {
        if let Blub(.., s, _) = self.part { return self.age < s + 7.0 * POP.0; }
        match self.grows { Some(long) => self.age < long + 0.012, None => self.age < self.seconds() * 7.0 }
    }
    /// How strong it is `age` seconds on.
    fn strength(&self, age: f32) -> f32 {
        if let Blub(.., s, _) = self.part {
            // It swells on its way up.
            let part = age / s;
            if part < 1.0 { let up = (part / 0.3).min(1.0); return up * up * (3.0 - 2.0 * up) * (0.6 + 0.4 * part); }
            let pop = (age - s) / POP.0;
            return POP.1 * (-pop).exp() * (7.0 - pop).clamp(0.0, 1.0);
        }
        match self.grows {
            Some(long) if age < long => ((age - long) / self.seconds()).exp() * (age / 0.01).min(1.0),
            Some(long) => (1.0 - (age - long) / 0.012).max(0.0),
            // A step from what the last tick of a mote still has to nothing would be one to hear.
            None => {
                // A puff swells a little before it goes. A sine starts at nothing by itself.
                let swells = if let Puff(.., s, _) = self.part { (age / (0.3 * s)).min(1.0) } else { 1.0 };
                swells * (-age / self.seconds()).exp() * (7.0 - age / self.seconds()).clamp(0.0, 1.0)
            }
        }
    }
    fn add(&mut self, out: &mut [[f32; 2]], random: &mut Random) {
        self.age += TICK;
        let to = self.level * self.strength(self.age);
        let by = (to - self.now) / STEP as f32;
        let sides = [1.0 - self.pan, 1.0 + self.pan];
        match self.part {
            Ring(.., bend) => {
                self.hz = (self.hz * (bend * TICK).exp2()).min(9000.0);
                let (sin, cos) = (TAU * self.hz / RATE).sin_cos();
                for frame in out {
                    self.now += by;
                    self.turn = [self.turn[0] * cos - self.turn[1] * sin, self.turn[0] * sin + self.turn[1] * cos];
                    let x = self.turn[1] * self.now;
                    for (sum, side) in frame.iter_mut().zip(sides) { *sum += x * side; }
                }
            }
            Blub(.., s, bend) => {
                // Slowly at first, and then faster and faster.
                let climbs = if self.age < s { 2.0 * bend * self.age / (s * s) } else { POP.2 };
                self.hz = (self.hz * (climbs * TICK).exp2()).min(4000.0);
                let (sin, cos) = (TAU * self.hz / RATE).sin_cos();
                for frame in out {
                    self.now += by;
                    self.turn = [self.turn[0] * cos - self.turn[1] * sin, self.turn[0] * sin + self.turn[1] * cos];
                    // With an octave in it, which makes it round.
                    let x = self.turn[1] * (1.0 + 0.6 * self.turn[0]) * self.now;
                    for (sum, side) in frame.iter_mut().zip(sides) { *sum += x * side; }
                }
            }
            Puff(.., q) => {
                self.filter.tune(self.hz, q);
                for frame in out {
                    self.now += by;
                    let x = self.filter.next(random.noise()) * self.now;
                    for (sum, side) in frame.iter_mut().zip(sides) { *sum += x * side; }
                }
            }
        }
        self.now = to;
    }
}

/// How a hand that is on its way sounds.
struct Rub {
    hand: Hand,
    /// How much of its way it has yet to take in, where it is by now, and how fast it goes. The rest is kept, and not
    /// the whole way so far, for beside a long way a short step would be rounded to nothing.
    rest: f32,
    at: [f32; 2],
    going: [f32; 2],
    speed: f32,
    /// How strong it is: how loud the last tick was.
    loud: f32,
    filters: [Filter; 2],
    levels: [f32; 2],
    /// The way to the next tooth, how much the last one lets through, and how much gets through now.
    tooth: f32,
    lets: f32,
    gate: f32,
    /// A slow drift of its pitch, and where to.
    drift: [f32; 2],
    /// The way to the next of each grain.
    grains: [f32; 2],
    /// The way to the next spell of creaking, the seconds left of this one, and how far it is to the next slip.
    creak: (f32, f32, f32),
    /// How far what sloshes leans, and how fast it moves.
    lean: [f32; 2],
    /// The seconds since a pour began.
    pours: Option<f32>,
    /// It is gone, and only what is left of its way still sounds.
    gone: bool,
}
/// How long a pour takes, and how fast it goes.
const POUR: f32 = 0.55;
const POURS: f32 = 520.0;
impl Rub {
    fn new(hand: Hand, random: &mut Random) -> Self {
        let stuff = stuff(hand.sound);
        let grains = core::array::from_fn(|i| stuff.grains.get(i).map_or(0.0, |g| g.every * random.part()));
        Self {
            hand, rest: 0.0, at: hand.at, going: [0.0; 2], speed: 0.0, loud: 0.0, filters: [Filter::default(); 2], levels: [0.0; 2],
            tooth: 0.0, lets: 1.0, gate: 1.0, drift: [0.0; 2], grains,
            creak: (stuff.creak.as_ref().map_or(0.0, |c| c.every * random.part()), 0.0, 0.0), lean: [0.0; 2], pours: None, gone: false,
        }
    }
    fn goes_on(&self) -> bool { !self.gone || self.loud > 1e-4 }
    fn add(&mut self, out: &mut [[f32; 2]], motes: &mut Vec<Mote>, random: &mut Random) {
        let stuff = stuff(self.hand.sound);
        let mut pitch = (MIDDLE / self.hand.size.max(1.0)).powf(0.16).clamp(0.7, 1.35);
        if let Some(age) = &mut self.pours {
            *age += TICK;
            // It starts and ends softly, and what is filled sounds higher the fuller it is.
            let part = (*age / POUR).min(1.0);
            self.rest += POURS * (part * TAU / 2.0).sin().max(0.0).sqrt() * TICK;
            pitch *= 0.8 + 0.7 * part;
            self.gone = part >= 1.0;
        }
        let step = self.rest * way(CATCH);
        self.rest -= step;
        self.speed += (step / TICK - self.speed) * way(EVEN);
        let before = self.going;
        for k in 0..2 {
            let step = (self.hand.at[k] - self.at[k]) * way(CATCH);
            self.at[k] += step;
            self.going[k] += (step / TICK - self.going[k]) * way(EVEN);
        }
        // What sloshes stays behind when the hand starts, and goes on when it turns or stops.
        let (mut bend, mut stirs) = (0.0, 0.0);
        if let Some(s) = &stuff.slosh {
            let kick = (self.going[0] - before[0]) + 0.6 * (self.going[1] - before[1]);
            self.lean[1] += kick - (s.swing * s.swing * self.lean[0] + 2.0 * s.loss * s.swing * self.lean[1]) * TICK;
            self.lean[0] += self.lean[1] * TICK;
            bend = s.bend * (self.lean[0] * s.swing / 500.0).clamp(-1.0, 1.0);
            stirs = s.level * self.lean[1].abs();
        }
        let speed = self.speed.max(0.0) + stirs * 0.5;
        // The last bit of a way is no sound.
        let push = (speed / (speed + HALF)).powf(1.5) * (speed / 12.0).min(1.0);
        self.loud = push;
        let gain = self.hand.gain * stuff.loud * (0.8 + 0.2 * (self.hand.size / MIDDLE).min(2.5));
        let went = speed * TICK;

        self.tooth -= went;
        if self.tooth <= 0.0 {
            self.tooth = stuff.teeth.0 * (0.4 + 1.2 * random.part());
            self.lets = 1.0 - stuff.teeth.1 * random.part();
        }
        self.gate += (self.lets - self.gate) * way((stuff.teeth.0 / speed.max(1.0) * 0.25).clamp(0.0005, 0.06));
        if random.part() < TICK * 5.0 { self.drift[1] = random.noise() * 0.12; }
        self.drift[0] += (self.drift[1] - self.drift[0]) * way(0.09);
        // To and fro do not sound the same, nor do up and down.
        let tilt = 1.0 - (0.06 * self.going[0] + 0.09 * self.going[1]) / (speed + 200.0);
        let tune = pitch * tilt * (self.drift[0] + bend).exp2();

        let sides = [1.0 - self.hand.pan, 1.0 + self.hand.pan];
        for ((band, filter), level) in stuff.bands.iter().zip(&mut self.filters).zip(&mut self.levels) {
            filter.tune(band.hz * (1.0 + band.climb * push) * tune, band.q);
            let to = band.level * push * self.gate * gain;
            if to < 1e-6 && *level < 1e-6 { continue; }
            let by = (to - *level) / STEP as f32;
            for frame in out.iter_mut() {
                *level += by;
                let x = filter.next(random.noise()) * *level;
                for (sum, side) in frame.iter_mut().zip(sides) { *sum += x * side; }
            }
        }
        let mut set_off = |parts: &[Part], by: f32, level: f32| for part in parts {
            if motes.len() < MOTES { motes.push(Mote::new(*part, by, level, self.hand.pan)); }
        };
        for (grain, left) in stuff.grains.iter().zip(&mut self.grains) {
            *left -= went;
            if *left > 0.0 { continue; }
            // By chance, as drops fall, or by the ruler.
            let chance = -(1.0 - random.part()).ln();
            *left = (grain.every * (chance + (1.0 - chance) * grain.even)).max(went);
            let by = if grain.notes.is_empty() { (grain.apart * random.noise() + grain.climb * push).exp2() * tune } else { grain.notes[random.next() as usize % grain.notes.len()] * pitch };
            let strong = 1.0 - (1.0 - grain.even * 0.6) * 0.8 * random.part();
            // Many bubbles that sound at once are not louder than one, so that each is still heard.
            let crowd = if let [Blub(_, _, long, _)] = grain.parts { (speed * long / grain.every).max(1.0) } else { 1.0 };
            set_off(grain.parts, by, grain.level * strong * gain * (0.25 + 0.75 * push) * (speed / 40.0).min(1.0) / crowd.sqrt());
        }
        if let Some(c) = &stuff.creak {
            let (until, spell, slip) = &mut self.creak;
            *until -= went;
            if *until <= 0.0 { (*until, *spell) = (c.every * (0.5 + random.part()), 0.07 + 0.13 * random.part()); }
            *spell -= TICK;
            if *spell > 0.0 {
                *slip += c.hz * (0.6 + 0.8 * push) * (self.drift[0] * 4.0).exp2() * TICK;
                if *slip >= 1.0 {
                    *slip -= 1.0;
                    set_off(c.parts, tune, c.level * gain * push * (*spell / 0.05).min(1.0) * (0.7 + 0.3 * random.part()));
                }
            }
        }
    }
}

pub struct Synth {
    rubs: Vec<Rub>,
    motes: Vec<Mote>,
    random: Random,
    /// How much room everybody gets, so that many are no louder than one.
    room: f32,
}
impl Synth {
    /// `seed` makes the noise of one run differ from another's.
    pub fn new(seed: u32) -> Self { Self { rubs: Vec::with_capacity(RUBS), motes: Vec::with_capacity(MOTES), random: Random(seed | 1), room: 1.0 } }
    /// These hands are there now, and no others.
    pub fn hands(&mut self, hands: &[Hand]) {
        for rub in &mut self.rubs { rub.gone = rub.pours.is_none() && !hands.iter().any(|h| h.key == rub.hand.key && h.sound == rub.hand.sound); }
        for hand in hands {
            // One that comes back is a new hand: it has no way behind it.
            if let Some(rub) = self.rubs.iter_mut().find(|r| r.pours.is_none() && r.hand.key == hand.key && r.hand.sound == hand.sound && hand.travel >= r.hand.travel) {
                rub.rest += hand.travel - rub.hand.travel;
                rub.hand = *hand;
            }
            else if self.rubs.len() < RUBS { self.rubs.push(Rub::new(*hand, &mut self.random)); }
        }
    }
    pub fn play(&mut self, cue: Cue) {
        let mut set_off = |part: Part, by: f32, level: f32, pan: f32, grows: Option<f32>| {
            if self.motes.len() < MOTES { self.motes.push(Mote { grows, ..Mote::new(part, by, level, pan) }); }
        };
        match cue {
            Cue::Lands { sound, size, gain, pan } => {
                let stuff = stuff(sound);
                let by = (60.0 / size.max(1.0)).powf(0.13).clamp(0.75, 1.5) * (0.1 * self.random.noise()).exp2();
                for part in stuff.lands { set_off(*part, by, 0.45 * gain * stuff.loud, pan, None); }
            }
            Cue::Pours { sound, gain, pan } => {
                let own = (!matches!(sound, Sound::Paper | Sound::Crayon | Sound::Chalk)).then_some((sound, 0.7));
                for (sound, part) in [Some((Sound::Paint, 1.0)), own].into_iter().flatten() {
                    let hand = Hand { key: 0, sound, at: [0.0; 2], travel: 0.0, size: MIDDLE, gain: gain * part, pan };
                    if self.rubs.len() < RUBS { self.rubs.push(Rub { pours: Some(0.0), ..Rub::new(hand, &mut self.random) }); }
                }
            }
            Cue::Splash { gain, pan } => for (hz, level, bend) in [(620.0, 0.8, 14.0), (980.0, 0.5, 18.0)] { set_off(Ring(hz, level, 0.022, bend), (0.3 * self.random.noise()).exp2(), gain, pan, None); },
            Cue::Undo { gain } => {
                set_off(Ring(330.0, 0.6, 0.05, 4.5), 1.0, gain, 0.0, Some(0.17));
                set_off(Puff(1500.0, 0.35, 0.05, 1.5), 1.0, gain, 0.0, Some(0.17));
            }
            Cue::Redo { gain } => {
                set_off(Ring(560.0, 0.8, 0.045, -4.5), 1.0, gain, 0.0, None);
                set_off(Puff(1500.0, 0.45, 0.04, 1.5), 1.0, gain, 0.0, None);
            }
        }
    }
    /// Whether there is anything to hear.
    pub fn sounds(&self) -> bool { !self.motes.is_empty() || self.rubs.iter().any(|r| r.loud > 1e-4 || r.rest > 0.5 || r.pours.is_some()) }
    #[cfg(test)]
    #[allow(dead_code)]
    pub fn rubs(&self) -> Vec<Sound> { self.rubs.iter().filter(|r| !r.gone).map(|r| r.hand.sound).collect() }
    /// The next `STEP` samples, left and right.
    pub fn next(&mut self) -> [[f32; 2]; STEP] {
        let mut out = [[0.0; 2]; STEP];
        for rub in &mut self.rubs { rub.add(&mut out, &mut self.motes, &mut self.random); }
        self.rubs.retain(Rub::goes_on);
        for mote in &mut self.motes { mote.add(&mut out, &mut self.random); }
        self.motes.retain(Mote::goes_on);
        // All together are as loud as the loudest one.
        let loud = || self.rubs.iter().map(|r| r.hand.gain * r.loud);
        let (most, all) = (loud().fold(0.0, f32::max), loud().map(|l| l * l).sum::<f32>().sqrt());
        self.room += (if all > 0.0 { most / all } else { 1.0 } - self.room) * way(0.03);
        let gain = LOUD * self.room;
        out.map(|frame| frame.map(|x| {
            let x = x * gain;
            // What is still too much bends toward the most there is.
            let over = x.abs() - KNEE;
            if over <= 0.0 { x } else { x.signum() * (KNEE + (MOST - KNEE) * (over / (MOST - KNEE)).tanh()) }
        }))
    }
}
