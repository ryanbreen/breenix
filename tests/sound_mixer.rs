//! What `/dev/sound` mixes (`kernel/src/sound/mixer.rs`), run on a host.
#![allow(dead_code)]

#[path = "../kernel/src/sound/mixer.rs"]
mod mixer;

use mixer::{finish, Frame, Quiet, Sum, Tone, Voice, PERIOD, RATE, ROOM, TAIL};

const SILENT: Sum = [[0; 2]; PERIOD];

fn bytes(frames: &[Frame]) -> Vec<u8> {
    frames.iter().flatten().flat_map(|sample| sample.to_le_bytes()).collect()
}

fn period(voices: &mut [&mut Voice]) -> [Frame; PERIOD] {
    let (mut sum, mut out) = (SILENT, [[0; 2]; PERIOD]);
    for voice in voices {
        voice.mix(&mut sum);
    }
    finish(&sum, &mut out);
    out
}

/// What a tone plays in `periods` periods.
fn tone(tone: &mut Tone, periods: usize) -> Vec<i32> {
    let mut samples = Vec::new();
    for _ in 0..periods {
        let mut sum = SILENT;
        tone.mix(&mut sum);
        assert!(sum.iter().all(|[left, right]| left == right));
        samples.extend(sum.iter().map(|frame| frame[0]));
    }
    samples
}

#[test]
fn a_voice_plays_every_frame_once_in_order() {
    // Writes and periods of lengths that share no factor with the queue's, so
    // it wraps at every offset.
    let frame = |n: usize| [n as i16, !(n as i16)];
    let mut voice = Voice::new();
    let (mut written, mut played) = (0, 0);
    while played < 20 * ROOM {
        let block: Vec<Frame> = (written..written + 173).map(frame).collect();
        let taken = voice.push(&bytes(&block)) / mixer::FRAME;
        written += taken;
        if taken == block.len() {
            continue;
        }
        assert_eq!(voice.room(), 0, "a short write fills the queue");
        for heard in period(&mut [&mut voice]) {
            assert_eq!(heard, frame(played));
            played += 1;
        }
    }
    assert_eq!(voice.taken(), played as u64);
}

#[test]
fn a_late_voice_is_silent_for_the_rest_of_the_period_only() {
    let mut voice = Voice::new();
    voice.push(&bytes(&[[5, 6]; 100]));
    assert!(!voice.drained());
    let heard = period(&mut [&mut voice]);
    assert!(heard[..100].iter().all(|frame| *frame == [5, 6]) && heard[100..].iter().all(|frame| *frame == [0, 0]));
    assert!(voice.drained() && !voice.sounding() && !voice.mix(&mut { SILENT }));
    // It ended inside a period, so nobody waits for more of it. One that filled
    // its last period is waited for, once.
    assert!(!voice.late());
    voice.push(&bytes(&[[5, 6]; PERIOD + 9]));
    assert!(!voice.late());
    period(&mut [&mut voice]);
    assert!(voice.late());
    period(&mut [&mut voice]);
    assert!(!voice.late());
}

#[test]
fn voices_add_up_and_stay_within_full_scale() {
    let mut voices = [Voice::new(), Voice::new(), Voice::new()];
    for (voice, frame) in voices.iter_mut().zip([[100, 30_000], [-30, 20_000], [7, 0]]) {
        voice.push(&bytes(&[frame; PERIOD]));
    }
    let [a, b, c] = &mut voices;
    assert_eq!(period(&mut [a, b, c]), [[77, i16::MAX]; PERIOD]);
    a.push(&bytes(&[[i16::MIN, 1]; PERIOD]));
    b.push(&bytes(&[[i16::MIN, 1]; PERIOD]));
    assert_eq!(period(&mut [a, b, c]), [[i16::MIN, 2]; PERIOD]);
}

#[test]
fn a_cleared_voice_is_silent() {
    let mut voice = Voice::new();
    voice.push(&bytes(&[[9, 9]; ROOM]));
    voice.tone.sound(1193);
    voice.clear();
    assert_eq!((voice.sounding(), voice.room()), (false, ROOM));
}

/// A tone that is taken back before the first period of it: the mixer never
/// has anything of the voice, so its end is there at once.
#[test]
fn a_tone_taken_back_before_it_began_has_ended() {
    let mut voice = Voice::new();
    voice.tone.timed(500 << 16 | 1193);
    assert!(!voice.drained());
    voice.tone.sound(0);
    assert!(voice.drained() && !voice.mix(&mut { SILENT }));
}

#[test]
fn silence_after_a_sound_is_a_few_periods_and_never_more() {
    let mut quiet = Quiet::new();
    for _ in 0..3 {
        assert!(quiet.passes(true) && !quiet.is_over());
        for _ in 0..TAIL {
            assert!(!quiet.is_over() && quiet.passes(false));
        }
        // Voices that were there at the look and gone at the mix.
        for _ in 0..5 {
            assert!(quiet.is_over() && !quiet.passes(false));
        }
        assert!(quiet.is_over());
    }
}

#[test]
fn a_tone_has_the_asked_pitch_length_and_no_click() {
    // beep -f 2000 -l 50 as KDMKTONE takes it: 596 ticks for 50 ms.
    let mut beep = Tone::new();
    beep.timed(50 << 16 | 596);
    let samples = tone(&mut beep, 12);
    assert!(!beep.sounding());
    let last = samples.iter().rposition(|&sample| sample != 0).unwrap();
    // 50 ms, and the 5 ms in which it fades.
    assert!((2400..=2640).contains(&last), "{last}");
    let rises = samples[..2400].windows(2).filter(|pair| pair[0] < 0 && pair[1] >= 0).count();
    assert!((99..=100).contains(&rises), "{rises} waves in 50 ms");
    let peak = samples.iter().map(|sample| sample.abs()).max().unwrap();
    assert!((2300..=2400).contains(&peak), "{peak}");
    // A 2000 Hz sine of this height moves on by 2 pi 2000/48000 of it a frame.
    let step = samples.windows(2).map(|pair| (pair[1] - pair[0]).abs()).max().unwrap();
    assert!(step < 850, "{step}");
}

#[test]
fn a_tone_plays_until_it_is_told_to_stop() {
    let mut beep = Tone::new();
    beep.sound(1193);
    assert!(tone(&mut beep, 200).iter().rev().take(48).any(|&sample| sample > 2300));
    beep.sound(0);
    let end = tone(&mut beep, 1);
    assert!(end[240..].iter().all(|&sample| sample == 0) && !beep.sounding());
    // Nothing sounds above half the rate, and nothing overflows.
    for clocks in [1, 49, u32::MAX] {
        beep.sound(clocks);
        tone(&mut beep, 1);
    }
    assert_eq!(RATE, 48_000);
}
