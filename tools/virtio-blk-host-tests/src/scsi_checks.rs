//! The SCSI commands a disk is given, and what its answers mean.

use crate::blk_queue::request_type;
use crate::scsi_command::{
    caching, capacity_10, capacity_16, judge, reported_luns, request, Command, Disk, Judgment, Lost, Unit, Verdict,
    ANSWER_BYTES, REQUEST_BYTES,
};

fn answer(status: u8, response: u8, residual: u32, sense: &[u8]) -> [u8; ANSWER_BYTES] {
    let mut out = [0; ANSWER_BYTES];
    out[..4].copy_from_slice(&(sense.len() as u32).to_le_bytes());
    out[4..8].copy_from_slice(&residual.to_le_bytes());
    out[10] = status;
    out[11] = response;
    out[12..12 + sense.len()].copy_from_slice(sense);
    out
}

/// Sense data in both forms that says the same.
fn sense(deferred: bool, key: u8, code: u8, qualifier: u8) -> [Vec<u8>; 2] {
    let mut fixed = vec![0; 18];
    (fixed[0], fixed[2], fixed[12], fixed[13]) = (0x70 + u8::from(deferred), key, code, qualifier);
    [fixed, vec![0x72 + u8::from(deferred), key, code, qualifier, 0, 0, 0, 0]]
}

#[test]
fn requests_have_the_layout_of_the_standards() {
    let unit = Unit { target: 5, lun: 0x123 };
    let bytes = request(unit, 0x0102_0304, &Command::read(0x0a0b_0c0d, 0x80));
    assert_eq!(bytes.len(), REQUEST_BYTES);
    assert_eq!(bytes[..19], [1, 5, 0x41, 0x23, 0, 0, 0, 0, 4, 3, 2, 1, 0, 0, 0, 0, 0, 0, 0]);
    assert_eq!(bytes[19..29], [0x28, 0, 0x0a, 0x0b, 0x0c, 0x0d, 0, 0, 0x80, 0]);
    // A block past 32 bits takes the 16-byte form.
    let bytes = request(unit, 0, &Command::write(1 << 32, 8));
    assert_eq!(bytes[19..35], [0x8a, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 8, 0, 0]);
    // Commands count in the disk's blocks, whatever their size.
    let disk = Disk::new(unit, true, 4096).unwrap();
    assert_eq!(disk.request(1, request_type::OUT, 80, 8192)[19..29], [0x2a, 0, 0, 0, 0, 10, 0, 0, 2, 0]);
    let flush = disk.request(1, request_type::FLUSH, 0, 0);
    // All blocks, and no answer before they are on the medium.
    assert_eq!(flush[19..29], [0x35, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
}

#[test]
fn an_answer_is_good_only_when_everything_says_so() {
    let verdict = |answer: &[u8; ANSWER_BYTES]| judge(answer, true).verdict;
    assert_eq!(verdict(&answer(0, 0, 0, &[])), Verdict::Good);
    assert!(matches!(verdict(&answer(0, 0, 1, &[])), Verdict::Failed(_)), "fewer bytes than asked");
    assert_eq!(judge(&answer(0, 0, 1, &[]), false).verdict, Verdict::Good);
    // What the driver writes there before the command: no answer came.
    assert!(matches!(verdict(&[0xff; ANSWER_BYTES]), Verdict::Failed(_)));
    for response in 1..=255 {
        assert_ne!(verdict(&answer(0, response, 0, &[])), Verdict::Good, "response {response}");
    }
    for status in 1..=255 {
        assert_ne!(verdict(&answer(status, 0, 0, &[])), Verdict::Good, "status {status}");
    }
    // CHECK CONDITION is good for a recovered error alone.
    for key in 0..16 {
        for form in sense(false, key, 0, 0) {
            assert_eq!(verdict(&answer(2, 0, 0, &form)) == Verdict::Good, key < 2, "sense key {key}");
        }
    }
}

#[test]
fn sense_data_in_either_form_means_the_same() {
    let cases = [
        (false, 0x6, 0x29, 0x00, Verdict::Again, Lost::Cache),
        (false, 0x6, 0x2a, 0x09, Verdict::Again, Lost::Nothing),
        (true, 0x3, 0x0c, 0x00, Verdict::Again, Lost::Write),
        (false, 0x2, 0x04, 0x01, Verdict::Later, Lost::Nothing),
        (false, 0x5, 0x20, 0x00, Verdict::Unsupported, Lost::Nothing),
        (false, 0x5, 0x25, 0x00, Verdict::Absent, Lost::Nothing),
        (false, 0xb, 0x00, 0x00, Verdict::Again, Lost::Nothing),
    ];
    for (deferred, key, code, qualifier, verdict, lost) in cases {
        for form in sense(deferred, key, code, qualifier) {
            assert_eq!(judge(&answer(2, 0, 0, &form), true), Judgment { verdict, lost }, "{form:x?}");
        }
    }
    // More sense data than there is room for, and none.
    let mut long = answer(2, 0, 0, &sense(false, 3, 0x11, 0)[0]);
    long[..4].copy_from_slice(&u32::MAX.to_le_bytes());
    assert!(matches!(judge(&long, true).verdict, Verdict::Failed(_)));
    assert!(matches!(judge(&answer(2, 0, 0, &[]), true).verdict, Verdict::Failed(_)));
}

/// A disk with blocks of 512 bytes, and what happens to it.
struct Unlucky(Disk);

impl Unlucky {
    fn new(cached: bool) -> Self {
        Self(Disk::new(Unit { target: 0, lun: 0 }, cached, 512).unwrap())
    }
    fn give(&self, kind: u32, sector: u64, answer: &[u8; ANSWER_BYTES]) -> Verdict {
        self.0.given(kind, sector, 512);
        self.0.settle(kind, sector, 512, answer)
    }
    fn write(&self, sector: u64) {
        assert_eq!(self.give(request_type::OUT, sector, &answer(0, 0, 0, &[])), Verdict::Good);
    }
    fn flush(&self) {
        self.0.given(request_type::FLUSH, 0, 0);
        assert_eq!(self.0.settle(request_type::FLUSH, 0, 0, &answer(0, 0, 0, &[])), Verdict::Good);
    }
    /// The host's own reset, which it reports in its response to a read.
    fn reset(&self) {
        assert_eq!(self.give(request_type::IN, 0, &answer(0, 4, 0, &[])), Verdict::Again);
    }
}

#[test]
fn a_reset_is_no_loss_without_a_write_cache() {
    for cached in [true, false] {
        let disk = Unlucky::new(cached);
        disk.write(0);
        disk.reset();
        disk.flush();
        assert_eq!(disk.0.lost_since(0, 0..8), cached);
    }
}

#[test]
fn a_loss_is_news_to_each_holder_of_the_sectors() {
    let disk = Unlucky::new(true);
    let told = || disk.0.hold(0..100);
    let lost = |known| disk.0.lost_since(known, 0..100);
    let first = told();
    disk.write(0);
    disk.reset();
    // Nobody was told yet, so it is news to one that comes now also.
    let second = told();
    assert!(lost(first) && lost(second) && lost(first));
    let third = told();
    assert!(!lost(third));
    // A flush that the medium refused, for all that hold the sectors.
    disk.write(0);
    disk.0.given(request_type::FLUSH, 0, 0);
    let refused = answer(2, 0, 0, &sense(false, 3, 0x0c, 0)[0]);
    assert!(matches!(disk.0.settle(request_type::FLUSH, 0, 0, &refused), Verdict::Failed(_)));
    disk.flush();
    assert!(lost(third) && lost(first));
}

/// Writes go on beside a flush. It covers those that ended before it began;
/// one that ended beside it is still in the cache afterwards.
#[test]
fn a_flush_makes_only_the_writes_before_it_safe() {
    let disk = Unlucky::new(true);
    let (before, beside) = (0..50, 50..100);
    let (at_before, at_beside) = (disk.0.hold(before.clone()), disk.0.hold(beside.clone()));
    disk.write(10);
    disk.0.given(request_type::FLUSH, 0, 0);
    disk.write(60);
    assert_eq!(disk.0.settle(request_type::FLUSH, 0, 0, &answer(0, 0, 0, &[])), Verdict::Good);
    disk.reset();
    assert!(!disk.0.lost_since(at_before, before.clone()) && disk.0.lost_since(at_beside, beside));
    // A loss during the flush takes what the flush had not finished.
    let at_before = disk.0.hold(before.clone());
    disk.write(10);
    disk.0.given(request_type::FLUSH, 0, 0);
    disk.reset();
    assert!(disk.0.lost_since(at_before, before));
}

#[test]
fn a_loss_is_no_news_to_a_holder_of_other_sectors() {
    let disk = Unlucky::new(true);
    let (root, home) = (10..50, 50..100);
    let (at_root, at_home) = (disk.0.hold(root.clone()), disk.0.hold(home.clone()));
    let lost = || (disk.0.lost_since(at_root, root.clone()), disk.0.lost_since(at_home, home.clone()));
    // What was flushed is safe, whoever flushed it.
    disk.write(60);
    disk.flush();
    disk.write(49);
    disk.reset();
    assert_eq!(lost(), (true, false));
    // A holder of the whole disk has lost it also.
    assert!(disk.0.lost_since(0, 0..100));
    // The disk may have done a write that is still out, and lost it.
    disk.0.given(request_type::OUT, 50, 512);
    disk.reset();
    assert_eq!(lost(), (true, true));
    disk.0.settle(request_type::OUT, 50, 512, &answer(0, 0, 0, &[]));
    // An error of a write that nobody knows of can be anyone's.
    let (at_root, at_home) = (disk.0.hold(root.clone()), disk.0.hold(home.clone()));
    assert!(!disk.0.lost_since(at_root, root.clone()) && !disk.0.lost_since(at_home, home.clone()));
    disk.flush();
    disk.give(request_type::IN, 0, &answer(2, 0, 0, &sense(true, 3, 0x0c, 0)[0]));
    assert!(disk.0.lost_since(at_root, root) && disk.0.lost_since(at_home, home));
}

/// More partitions than have a device number, with sectors between them, on a
/// disk that is open as a whole.
#[test]
fn many_partitions_keep_their_losses() {
    let disk = Unlucky::new(true);
    disk.0.hold(0..10_000);
    let place = |part: u64| part * 10 + 5..part * 10 + 10;
    let known: Vec<u32> = (0..600).map(|part| disk.0.hold(place(part))).collect();
    disk.write(2547);
    disk.reset();
    let lost: Vec<u64> = (0..600).filter(|&part| disk.0.lost_since(known[part as usize], place(part))).collect();
    assert_eq!(lost, [254]);
}

/// The parts of an old partition table are gone with the last holder of each,
/// however often the table changes. Two partitions in the place of one have
/// their losses apart, and one that stayed open has its own.
#[test]
fn partitions_in_the_place_of_old_ones_keep_their_losses() {
    let disk = Unlucky::new(true);
    disk.0.hold(0..1_000_000);
    let stayed = 900_000..900_100;
    let at_stayed = disk.0.hold(stayed.clone());
    disk.write(900_050);
    for table in 0..100 {
        let place = |part: u64| part * 1000 + table..part * 1000 + 900;
        let known: Vec<u32> = (0..255).map(|part| disk.0.hold(place(part))).collect();
        assert!((0..255).all(|part| !disk.0.lost_since(known[part as usize], place(part))));
        (0..255).for_each(|part| disk.0.release(place(part)));
    }
    assert!(disk.0.parts() < 2 * 512, "{}", disk.0.parts());
    let (one, two) = (3100..3400, 3400..3800);
    let (at_one, at_two) = (disk.0.hold(one.clone()), disk.0.hold(two.clone()));
    assert!(!disk.0.lost_since(at_stayed, stayed.clone()));
    disk.flush();
    disk.write(3399);
    disk.reset();
    assert!(disk.0.lost_since(at_one, one) && !disk.0.lost_since(at_two, two));
    assert!(!disk.0.lost_since(at_stayed, stayed.clone()));
    // One of two holders that is gone takes nothing from the other.
    disk.0.hold(stayed.clone());
    disk.0.release(stayed.clone());
    let beside = 900_100..900_200;
    let at_beside = disk.0.hold(beside.clone());
    disk.write(900_100);
    disk.reset();
    assert!(!disk.0.lost_since(at_stayed, stayed) && disk.0.lost_since(at_beside, beside));
}

/// Nobody was open when the disk lost a write, or nobody flushed since. The next
/// holder of those sectors is told, and no other is.
#[test]
fn a_loss_that_nobody_was_told_of_stays_where_it_is() {
    let disk = Unlucky::new(true);
    let (root, home) = (10..50, 50..100);
    for write_before in [true, false] {
        for part in [&root, &home] {
            disk.0.hold(part.clone());
        }
        disk.write(60);
        if write_before {
            disk.reset();
        }
        for part in [&root, &home] {
            disk.0.release(part.clone());
        }
        // One that comes and goes elsewhere changes nothing.
        disk.0.hold(200..300);
        disk.0.release(200..300);
        if !write_before {
            disk.reset();
        }
        let (at_root, at_home) = (disk.0.hold(root.clone()), disk.0.hold(home.clone()));
        assert!(!disk.0.lost_since(at_root, root.clone()) && disk.0.lost_since(at_home, home.clone()));
        disk.0.release(root.clone());
        disk.0.release(home.clone());
        disk.flush();
        let at_disk = disk.0.hold(0..100);
        assert!(!disk.0.lost_since(at_disk, 0..100));
        disk.0.release(0..100);
    }
}

#[test]
fn data_of_a_disk_is_read_as_the_standards_have_it() {
    assert_eq!(capacity_10(&[0, 0x40, 0, 0, 0, 0, 2, 0]), (Some(0x40_0001), 512));
    assert_eq!(capacity_10(&[0xff, 0xff, 0xff, 0xff, 0, 0, 2, 0]), (None, 512));
    let mut long = [0; 32];
    long[3] = 1;
    long[10] = 0x10;
    assert_eq!(capacity_16(&long), (Some((1 << 32) + 1), 4096));

    // Units 0 and 5, unit 0x123 in the flat form, one in a form this skips, and
    // one past the length.
    let mut list = vec![0, 0, 0, 32, 0, 0, 0, 0];
    for lun in [[0, 0], [0, 5], [0x41, 0x23], [0xc1, 1], [0, 9]] {
        list.extend([lun[0], lun[1], 0, 0, 0, 0, 0, 0]);
    }
    assert_eq!(reported_luns(&list).collect::<Vec<_>>(), [0, 5, 0x123]);
    assert_eq!(reported_luns(&[]).count(), 0);

    let page = [0x08, 0x12, 0x04, 0, 0];
    assert_eq!(caching(&[&[23, 0, 0x90, 0][..], &page].concat()), (true, Some(true)));
    assert_eq!(caching(&[&[31, 0, 0, 8][..], &[0; 8], &[0x88, 0x12, 0, 0]].concat()), (false, Some(false)));
    assert_eq!(caching(&[3, 0, 0, 0]), (false, None));
    assert_eq!(caching(&[]), (false, None));
}
