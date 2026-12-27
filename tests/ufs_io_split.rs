#[path = "../kernel/src/fs/ufs/io_split.rs"]
mod io_split;

#[test]
fn chunks_respect_payload_limits_and_stop_on_short_reply() {
    let mut read = io_split::Transfer::new(150_000, 65_536);
    assert_eq!(read.next(), Some(65_536));
    assert!(read.complete(65_536).unwrap());
    assert_eq!(read.next(), Some(65_536));
    assert!(!read.complete(12).unwrap());
    assert_eq!(read.next(), None);
    let mut write = io_split::Transfer::new(150_000, 65_520);
    assert_eq!(write.next(), Some(65_520));
    assert!(write.complete(65_520).unwrap());
    assert_eq!(write.next(), Some(65_520));
    assert!(write.complete(65_521).is_err());
}

/// telldir(3) and seekdir(3) use a record's d_off: after `.` it was that of
/// the start, and after `..` too, so a program that went back there read the
/// dot records again.
#[test]
fn each_place_in_a_listing_has_a_position_of_its_own() {
    use io_split::Place;
    let start = Place::at(0);
    let after_dot = Place { dots: 1, ..start };
    let after_dots = Place { dots: 2, ..start };
    let named = after_dots.after(1).unwrap();
    let positions = [start, after_dot, after_dots, named].map(Place::position);
    assert_eq!(positions.map(Place::at), [start, after_dot, after_dots, named]);
    assert!((1..4).all(|i| !positions[..i].contains(&positions[i])));
    assert!(positions.iter().all(|position| i64::try_from(*position).is_ok()));
    // A daemon's cookie is itself, and cannot be one of the kernel's places.
    assert_eq!(positions[3], 1);
    for next in [0, 1, positions[1], positions[2], u64::MAX] {
        assert_eq!(named.after(next), None, "{next:#x}");
    }
}

#[test]
fn dirent_records_are_aligned_and_keep_the_resume_cookie() {
    let mut out = [0xa5; 64];
    let n = io_split::pack_dirent(&mut out, 42, 73, 8, b"name").unwrap();
    assert_eq!(n, 24);
    assert_eq!(u64::from_ne_bytes(out[0..8].try_into().unwrap()), 42);
    assert_eq!(u64::from_ne_bytes(out[8..16].try_into().unwrap()), 73);
    assert_eq!(u16::from_ne_bytes(out[16..18].try_into().unwrap()), 24);
    assert_eq!(out[18], 8);
    assert_eq!(&out[19..24], b"name\0");
    assert!(io_split::pack_dirent(&mut out[..23], 42, 73, 8, b"name").is_none());
}
