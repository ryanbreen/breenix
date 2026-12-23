//! Each way to write a frame, read back by our own decoder. The suite of zstd
//! has the reference decode what these settings write.
use bu_zstd::{
    decode_with, encode_with, fault_of, list, Dictionary, Fault, Limits, Long, Params, Settings,
};

/// Text with repeats near and far, then bytes without any.
fn sample(size: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let mut n = 1u32;
    while out.len() < size {
        n = n.wrapping_mul(1103515245).wrapping_add(12345);
        if (out.len() / 40_000) % 4 == 3 {
            out.extend(n.to_be_bytes());
        } else {
            out.extend(format!("entry {} of group {}\n", n >> 20, n % 11).bytes());
        }
    }
    out.truncate(size);
    out
}

fn pack(data: &[u8], s: &Settings) -> Vec<u8> {
    let mut frame = Vec::new();
    assert_eq!(encode_with(data, &mut frame, s).unwrap(), data.len() as u64);
    frame
}

fn unpack(frame: &[u8], limits: &Limits) -> Vec<u8> {
    let mut out = Vec::new();
    decode_with(frame, &mut out, limits).unwrap();
    out
}

#[test]
fn every_level_restores_every_size() {
    let data = sample(300_000);
    for level in (1..=22).chain([-1, -50]) {
        for size in [0, 1, 5, 200, 5000, 131_072, 131_073, 300_000] {
            let input = &data[..size];
            for known in [None, Some(size as u64)] {
                let mut s = Settings::new(level, known);
                // The tables of the largest levels would only cost memory.
                s.params.hash = s.params.hash.min(18);
                s.params.chain = s.params.chain.min(18);
                let frame = pack(input, &s);
                assert!(
                    unpack(&frame, &Limits::default()) == input,
                    "{level} {size}"
                );
            }
        }
    }
}

#[test]
fn stronger_levels_are_smaller() {
    let data = sample(300_000);
    let size = |level| pack(&data, &Settings::new(level, Some(300_000))).len();
    assert!(size(-50) > size(1));
    assert!(size(1) > size(6));
    assert!(size(6) > size(19));
}

#[test]
fn jobs_join_into_one_frame() {
    let data = sample(3_000_000);
    for (overlap, long) in [(0, None), (1, None), (9, Some(Long::new(21)))] {
        let mut s = Settings::new(1, Some(data.len() as u64));
        s.workers = 3;
        s.job = 512 << 10;
        s.overlap = overlap;
        s.long = long;
        assert!(unpack(&pack(&data, &s), &Limits::default()) == data);
    }
}

#[test]
fn a_window_that_slides_keeps_its_matches_right() {
    let data = sample(4_000_000);
    let mut s = Settings::new(3, None);
    s.params.window = 12;
    s.long = Some(Long::new(12));
    assert!(unpack(&pack(&data, &s), &Limits::default()) == data);
}

#[test]
fn long_matching_reaches_past_the_search_tables() {
    let block = sample(400_000);
    let once = [&block[..], &sample(3_000_000)[600_000..]].concat();
    let data = [&once[..], &block].concat();
    let mut s = Settings::new(1, None);
    s.params.window = 22;
    // What the second copy of the block costs, 2.4 MB after the first.
    let repeat = |s: &Settings| pack(&data, s).len() - pack(&once, s).len();
    let short = repeat(&s);
    s.long = Some(Long::new(27));
    let long = repeat(&s);
    assert!(long < 500 && short > 20 * long, "{long} {short}");
    assert!(unpack(&pack(&data, &s), &Limits::default()) == data);
}

#[test]
fn rsyncable_output_settles_after_a_change() {
    let data = sample(4_000_000);
    let changed = [b"one more line\n", &data[..]].concat();
    for workers in [1, 3] {
        let mut s = Settings::new(1, None);
        s.rsyncable = true;
        s.workers = workers;
        s.checksum = false;
        let (a, b) = (pack(&data, &s), pack(&changed, &s));
        let same = a.iter().rev().zip(b.iter().rev());
        let same = same.take_while(|(x, y)| x == y).count();
        assert!(same * 2 > a.len(), "{same} of {}", a.len());
        assert!(unpack(&b, &Limits::default()) == changed);
    }
}

#[test]
fn small_blocks_and_changing_levels_decode() {
    let data = sample(2_500_000);
    let mut s = Settings::new(3, None);
    s.block = 2000;
    assert!(unpack(&pack(&data[..200_000], &s), &Limits::default()) == data[..200_000]);
    let mut s = Settings::new(3, None);
    s.adapt = Some((3, 1, 6));
    assert!(unpack(&pack(&data, &s), &Limits::default()) == data);
}

#[test]
fn a_dictionary_is_needed_and_checked() {
    let old = sample(200_000);
    let new = [&old[..150_000], b"an edit", &old[150_000..]].concat();
    let dictionary = Dictionary::plain(old.clone());
    let limits = Limits {
        dictionary: Some(&dictionary),
        ..Limits::default()
    };
    // One window covers both, and the other is smaller than the input.
    for window in [18, 15] {
        let mut s = Settings::new(3, Some(new.len() as u64));
        s.params = Params {
            window,
            chain: 18,
            hash: 18,
            ..s.params
        };
        let alone = pack(&new, &s).len();
        s.dictionary = Some(&dictionary);
        let frame = pack(&new, &s);
        assert!(unpack(&frame, &limits) == new);
        if window == 18 {
            assert!(frame.len() * 20 < alone, "{} {alone}", frame.len());
            assert!(decode_with(&frame[..], std::io::sink(), &Limits::default()).is_err());
        }
    }
}

#[test]
fn faults_say_what_is_wrong() {
    let mut s = Settings::new(3, None);
    s.params.window = 28;
    let frame = pack(b"some data", &s);
    let fault = |frame: &[u8]| {
        let e = decode_with(frame, std::io::sink(), &Limits::default()).unwrap_err();
        fault_of(&e)
    };
    let (need, limit) = (1 << 28, 128 << 20);
    assert_eq!(fault(&frame), Some(Fault::Window { need, limit }));
    let mut frame = pack(b"some data", &Settings::new(3, None));
    assert_eq!(fault(&frame[..12]), Some(Fault::Truncated));
    assert_eq!(fault(b""), Some(Fault::Empty));
    let end = frame.len() - 1;
    frame[end] ^= 1;
    assert_eq!(fault(&frame), Some(Fault::Checksum));
    let e = encode_with(&b"abc"[..], std::io::sink(), &Settings::new(3, Some(2))).unwrap_err();
    assert_eq!(fault_of(&e), Some(Fault::Size));
}

#[test]
fn a_listing_adds_up_the_frames() {
    let one = pack(&sample(200_000), &Settings::new(3, Some(200_000)));
    let skip = b"\x50\x2a\x4d\x18\x02\0\0\0ab";
    let data = [&one[..], skip, &one].concat();
    let l = list(&mut std::io::Cursor::new(&data)).unwrap();
    assert_eq!((l.frames, l.skipped, l.size), (2, 1, Some(400_000)));
    assert_eq!((l.compressed, l.checked), (data.len() as u64, true));
    let l = list(&mut std::io::Cursor::new(&data[..data.len() - 2])).unwrap();
    assert_eq!((l.frames, l.fault), (1, Some(Fault::Truncated)));
}
