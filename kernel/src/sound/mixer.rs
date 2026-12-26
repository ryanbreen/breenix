//! What the sound device plays: each voice's waiting samples and its tone, and
//! their sum. Arithmetic only, so `tests/sound_mixer.rs` runs it on a host.

/// Frames a second.
pub const RATE: u32 = 48_000;
/// The frames mixed at once: 5.3 ms.
pub const PERIOD: usize = 256;
/// The frames a voice holds for the mixer: 16 ms. A program that writes ahead
/// is heard this much later, and one that is late by less leaves no gap.
pub const ROOM: usize = 3 * PERIOD;
/// One frame in a program's bytes: two 16-bit little-endian samples.
pub const FRAME: usize = 4;

/// The left and the right sample.
pub type Frame = [i16; 2];
/// A period while its voices are added.
pub type Sum = [[i32; 2]; PERIOD];

/// The samples of one open description, oldest first, and its tone.
pub struct Voice {
    frames: [Frame; ROOM],
    first: usize,
    held: usize,
    taken: u64,
    /// It filled the last period, so more is likely on its way.
    steady: bool,
    pub tone: Tone,
}

impl Voice {
    pub const fn new() -> Self {
        Self { frames: [[0; 2]; ROOM], first: 0, held: 0, taken: 0, steady: false, tone: Tone::new() }
    }

    /// The frames it has room for.
    pub fn room(&self) -> usize {
        ROOM - self.held
    }

    /// The frames mixed so far.
    pub fn taken(&self) -> u64 {
        self.taken
    }

    /// Take whole frames from `bytes` until it is full, and say how many bytes.
    pub fn push(&mut self, bytes: &[u8]) -> usize {
        let count = (bytes.len() / FRAME).min(self.room());
        for frame in bytes.chunks_exact(FRAME).take(count) {
            let at = (self.first + self.held) % ROOM;
            self.frames[at] = [i16::from_le_bytes([frame[0], frame[1]]), i16::from_le_bytes([frame[2], frame[3]])];
            self.held += 1;
        }
        count * FRAME
    }

    /// Whether the next period has anything of it.
    pub fn sounding(&self) -> bool {
        self.held != 0 || self.tone.sounding()
    }

    /// Whether its program is in the middle of a sound and has yet to write the
    /// next period of it.
    pub fn late(&self) -> bool {
        self.steady && self.held < PERIOD
    }

    /// Whether all that has an end has been mixed.
    pub fn drained(&self) -> bool {
        self.held == 0 && (self.tone.endless() || !self.tone.sounding())
    }

    /// Add its next period to `sum`. Whether it had anything to add.
    pub fn mix(&mut self, sum: &mut Sum) -> bool {
        let count = self.held.min(PERIOD);
        self.steady = count == PERIOD;
        if !self.sounding() {
            return false;
        }
        for total in &mut sum[..count] {
            let [left, right] = self.frames[self.first];
            total[0] += i32::from(left);
            total[1] += i32::from(right);
            self.first = (self.first + 1) % ROOM;
        }
        self.held -= count;
        self.taken += count as u64;
        self.tone.mix(sum);
        true
    }

    pub fn clear(&mut self) {
        (self.held, self.steady) = (0, false);
        self.tone = Tone::new();
    }
}

/// The clock whose count `KIOCSOUND` and `KDMKTONE` take as a tone's period
/// (ioctl_console(2)).
const CLOCK: u64 = 1_193_182;
/// The loudest sample of a tone, 23 dB below full scale: a beep is a hint.
const LEVEL: i32 = 2_400;
/// A tone starts and stops over this many frames, 5 ms, so it does not click.
const RAMP: i32 = 240;

/// One soft tone, as the console's requests ask for it.
pub struct Tone {
    /// The part of a wave a frame moves on by, of 2^32.
    step: u32,
    phase: u32,
    level: i32,
    /// The frames until it stops; `ENDLESS` until it is told to.
    left: u32,
}

const ENDLESS: u32 = u32::MAX;

impl Tone {
    pub const fn new() -> Self {
        Self { step: 0, phase: 0, level: 0, left: 0 }
    }

    /// `KIOCSOUND`: a wave of `clocks` ticks until the next request; 0 stops it.
    pub fn sound(&mut self, clocks: u32) {
        self.start(clocks, ENDLESS);
    }

    /// `KDMKTONE`: a wave of `argument`'s low 16 bits for as many
    /// milliseconds as its high 16 bits say.
    pub fn timed(&mut self, argument: u32) {
        self.start(argument & 0xffff, (argument >> 16) * (RATE / 1000));
    }

    fn start(&mut self, clocks: u32, frames: u32) {
        let step = if clocks == 0 { 0 } else { (CLOCK << 32) / (u64::from(RATE) * u64::from(clocks)) };
        // Above half the rate there is no such wave to play.
        if step == 0 || step >= 1 << 31 {
            self.left = 0;
        } else {
            (self.step, self.left) = (step as u32, frames);
        }
    }

    pub fn sounding(&self) -> bool {
        self.left != 0 || self.level != 0
    }

    fn endless(&self) -> bool {
        self.left == ENDLESS
    }

    pub fn mix(&mut self, sum: &mut Sum) -> bool {
        if !self.sounding() {
            return false;
        }
        for total in sum {
            if self.left == 0 {
                self.level = (self.level - LEVEL / RAMP).max(0);
            } else {
                self.level = (self.level + LEVEL / RAMP).min(LEVEL);
                self.left -= u32::from(self.left != ENDLESS);
            }
            // A parabola for each half of the wave, which is near a sine.
            let x = self.phase as i32 >> 16;
            let sample = ((x * (32_768 - x.abs())) >> 13) * self.level >> 15;
            total[0] += sample;
            total[1] += sample;
            self.phase = self.phase.wrapping_add(self.step);
        }
        if !self.sounding() {
            self.phase = 0;
        }
        true
    }
}

/// How many silent periods follow a sound. They push its end out of buffers that
/// the host passes on only when they are full. After them the device gets
/// nothing, so the next sound has no silence to wait behind.
pub const TAIL: u32 = 3;

/// The silent periods that went to the device since the last sound.
pub struct Quiet(u32);

impl Quiet {
    pub const fn new() -> Self {
        Self(0)
    }

    /// Whether the device gets no more of them.
    pub fn is_over(&self) -> bool {
        self.0 == TAIL
    }

    /// Whether the device gets a period just mixed, in which something
    /// `sounded` or nothing did. A sound can go, with its program or its seat,
    /// between the look that found it and the mix.
    pub fn passes(&mut self, sounded: bool) -> bool {
        let passes = sounded || !self.is_over();
        self.0 = if sounded { 0 } else { (self.0 + 1).min(TAIL) };
        passes
    }
}

/// The samples to play for `sum`: what is beyond full scale stays there.
pub fn finish(sum: &Sum, period: &mut [Frame; PERIOD]) {
    for (total, frame) in sum.iter().zip(period) {
        *frame = total.map(|sample| sample.clamp(i16::MIN.into(), i16::MAX.into()) as i16);
    }
}
