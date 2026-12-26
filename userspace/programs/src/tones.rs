//! Play a rising scale, or one tone: `tones [HERTZ MILLISECONDS]`.
//!
//! One tone also prints when its first samples were written, in nanoseconds of
//! the wall clock, so a recording shows how late it was heard.

use libbreenix::audio::{Output, SAMPLE_RATE};
use std::f32::consts::TAU;
use std::time::{SystemTime, UNIX_EPOCH};

/// C major pentatonic: C4, E4, G4, A4, C5, E5, and G5.
const SCALE: [(f32, u32); 7] =
    [(261.63, 280), (329.63, 280), (392.0, 280), (440.0, 280), (523.25, 280), (659.25, 280), (783.99, 600)];
/// The frames of one write.
const BLOCK: usize = 256;
const LOUD: f32 = 8_000.0;
/// How long a note of the scale takes to rise and to fall, in frames.
const RISE: f32 = 700.0;
const FALL: f32 = 2_900.0;

fn play(output: &Output, hertz: f32, milliseconds: u32, shape: impl Fn(f32, f32) -> f32) -> Result<(), String> {
    let frames = (SAMPLE_RATE * milliseconds / 1000) as usize;
    let mut block = [0i16; BLOCK * 2];
    for start in (0..frames).step_by(BLOCK) {
        let count = BLOCK.min(frames - start);
        for (at, frame) in block.chunks_exact_mut(2).take(count).enumerate() {
            let at = (start + at) as f32;
            let sample = (at * hertz / SAMPLE_RATE as f32).fract() * TAU;
            frame.fill((sample.sin() * LOUD * shape(at, frames as f32 - at)) as i16);
        }
        output.write(&block[..count * 2]).map_err(|error| format!("write: {error}"))?;
    }
    Ok(())
}

fn run() -> Result<(), String> {
    let mut arguments = std::env::args().skip(1).map(|word| word.parse::<u32>().map_err(|_| format!("not a number: {word}")));
    let output = Output::open().map_err(|error| format!("/dev/sound: {error}"))?;
    if let Some(hertz) = arguments.next() {
        let milliseconds = arguments.next().unwrap_or(Ok(1000))?;
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_err(|error| error.to_string())?;
        play(&output, hertz? as f32, milliseconds, |_, _| 1.0)?;
        println!("{}", now.as_nanos());
    } else {
        for (hertz, milliseconds) in SCALE {
            play(&output, hertz, milliseconds, |since, until| (since / RISE).min(until / FALL).min(1.0))?;
        }
    }
    output.drain().map_err(|error| format!("drain: {error}"))
}

fn main() {
    if let Err(error) = run() {
        eprintln!("tones: {error}");
        std::process::exit(1);
    }
}
