use super::*;
#[test]
fn byte_name_and_x_timing_order() {
    let mode=lookup(b"mode \"a \xff\"\n geometry 640 480 640 480 32\n timings 40000 48 16 33 10 96 2\nendmode\n",b"a \xff").unwrap();
    assert_eq!(mode.size, (640, 480));
    assert_eq!(
        mode.modeline().unwrap(),
        "Modeline \"640x480\" 25.000 640 656 752 800 480 490 492 525 -HSync -VSync\n"
    );
}
#[test]
fn reject_incomplete_or_virtual_geometry() {
    assert!(lookup(b"mode \"m\"\ngeometry 640 480 640 480 32\n", b"m").is_err());
    assert!(lookup(b"mode \"m\"\ngeometry 640 480 800 600 32\nendmode\n", b"m").is_err());
    assert!(lookup(
        b"mode \"m\"\ngeometry 640 480 640 480 32\nendmode\n",
        b"missing"
    )
    .is_err());
}
