//! Each expected table is the PIO_SCRNMAP or PIO_UNISCRNMAP record the
//! reference sent for the same file, and each message its words without the
//! source location, observed with its requests answered by a stand-in console
//! (suite/README.md).
use super::*;
use std::cell::RefCell;

fn identity() -> [u8; SCREEN_MAP] {
    std::array::from_fn(|i| i as u8)
}

fn direct(changes: &[(usize, u8)]) -> Map {
    let mut map = identity();
    for &(i, v) in changes {
        map[i] = v;
    }
    Map::Direct(Box::new(map))
}

fn unicode(changes: &[(usize, u16)]) -> Map {
    let mut map: [u16; SCREEN_MAP] = std::array::from_fn(|i| 0xf000 + i as u16);
    for &(i, v) in changes {
        map[i] = v;
    }
    Map::Unicode(Box::new(map))
}

#[test]
fn the_file_length_names_its_form() {
    assert_eq!(parse(&[0; 256]), Ok(Map::Direct(Box::new([0; 256]))));
    let reversed: Vec<u8> = (0..=255u8).rev().collect();
    assert_eq!(
        parse(&reversed),
        Ok(Map::Direct(Box::new(reversed.clone().try_into().unwrap())))
    );
    assert_eq!(parse(&[0; 512]), Ok(Map::Unicode(Box::new([0; 256]))));
    let mut little = vec![0u8; 512];
    little[2] = 0x41;
    little[3] = 0x01;
    let Ok(Map::Unicode(map)) = parse(&little) else {
        panic!()
    };
    assert_eq!(map[1], 0x0141);
    // Any other length is text, and NUL bytes are a line of one column.
    assert_eq!(parse(&[0; 255]), Ok(direct(&[])));
    assert_eq!(parse(&[0; 257]), Ok(direct(&[])));
    assert_eq!(parse(b""), Ok(direct(&[])));
}

#[test]
fn text_maps_take_every_form_of_value() {
    let ok = |text: &str| parse(text.as_bytes()).unwrap();
    for text in [
        "0x41 0x42\n",
        "'A' 'B'\n",
        "65 66\n",
        "# comment\n0x41 0x42 # trailing\n\n",
        "0x41 0x42 0x43\n",
        "0x41\t0x42\n",
        "0x41 0x42",
    ] {
        assert_eq!(ok(text), direct(&[(0x41, 0x42)]), "{text:?}");
    }
    assert_eq!(ok("0101 0x20\n"), direct(&[(0x41, 0x20)]));
    assert_eq!(ok("0x41 'é'\n"), direct(&[(0x41, 0xe9)]));
    assert_eq!(ok("0x05 0x42\n"), direct(&[(0x05, 0x42)]));
    // A line of one column, even one the reference cannot read, is skipped.
    assert_eq!(ok("0x41\n"), direct(&[]));
    assert_eq!(ok("0x41,0x42\n"), direct(&[]));
    assert_eq!(ok("' ' '''\n"), direct(&[(0x20, 0x27)]));
}

#[test]
fn unicode_values_make_a_unicode_map() {
    let ok = |text: &str| parse(text.as_bytes()).unwrap();
    assert_eq!(
        ok("65 66\n0x43 U+00e9\n"),
        unicode(&[(0x41, 0x42), (0x43, 0xe9)])
    );
    assert_eq!(ok("0x41 0x1ff\n"), unicode(&[(0x41, 0x1ff)]));
    assert_eq!(ok("0x41 '€'\n"), unicode(&[(0x41, 0x20ac)]));
    // mapscrn(8) allows U+ in either column: an index written U+ names its
    // byte and selects the Unicode map too.
    assert_eq!(ok("U+0041 66\n"), unicode(&[(0x41, 66)]));
    assert_eq!(ok("u+41 0x42\n"), unicode(&[(0x41, 0x42)]));
    assert_eq!(parse(b"U+0100 66\n"), Err(Unreadable(1)));
}

#[test]
fn unreadable_lines_are_named() {
    assert_eq!(parse(b"0x100 0x42\n"), Err(Unreadable(1)));
    assert_eq!(parse(b"zz 0x42\n"), Err(Unreadable(1)));
    assert_eq!(parse(b"0x41 0x42\n\n0x41 zz\n"), Err(Unreadable(3)));
    assert_eq!(parse(b"0x41 0x10000\n"), Err(Unreadable(1)));
    assert_eq!(parse(b"08 0x41\n"), Err(Unreadable(1)));
}

#[test]
fn saving_keeps_the_direct_map_while_unicode_adds_nothing() {
    let reversed: [u8; 256] = std::array::from_fn(|i| 255 - i as u8);
    let plain: [u16; 256] = std::array::from_fn(|i| 0xf000 + i as u16);
    assert_eq!(saved(&reversed, Some(&plain)), reversed.to_vec());
    assert_eq!(saved(&reversed, None), reversed.to_vec());
    let shifted: [u16; 256] = std::array::from_fn(|i| 0x20 + i as u16);
    let bytes = saved(&reversed, Some(&shifted));
    assert_eq!(bytes.len(), 512);
    assert_eq!(&bytes[..4], &[0x20, 0x00, 0x21, 0x00]);
}

#[derive(Default)]
struct Fake {
    refuse_unicode: bool,
    refuse_load: bool,
    loaded: RefCell<Option<Map>>,
}

impl Screen for Fake {
    fn direct(&self) -> io::Result<[u8; SCREEN_MAP]> {
        Ok(std::array::from_fn(|i| 255 - i as u8))
    }
    fn unicode(&self) -> io::Result<[u16; SCREEN_MAP]> {
        if self.refuse_unicode {
            return Err(io::Error::from_raw_os_error(22));
        }
        Ok(std::array::from_fn(|i| 0xf000 + i as u16))
    }
    fn load(&self, map: &Map) -> io::Result<()> {
        if self.refuse_load {
            return Err(io::Error::from_raw_os_error(22));
        }
        *self.loaded.borrow_mut() = Some(map.clone());
        Ok(())
    }
}

fn scratch(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("mapscrn-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir.join(name)
}

fn run_with(
    fake: &Fake,
    output: Option<&std::path::Path>,
    map: Option<&std::path::Path>,
) -> (u8, String) {
    let mut err = Vec::new();
    let status = run(
        fake,
        output.map(|p| p.as_os_str()),
        map.map(|p| p.as_os_str()),
        &mut err,
    );
    (status, String::from_utf8(err).unwrap())
}

#[test]
fn run_saves_loads_and_reports() {
    let text = scratch("text.map");
    std::fs::write(&text, "0x41 0x42\n").unwrap();
    let fake = Fake::default();
    assert_eq!(run_with(&fake, None, None), (0, String::new()));
    assert_eq!(fake.loaded.borrow().as_ref(), None);
    let out = scratch("out1.map");
    assert_eq!(run_with(&fake, Some(&out), Some(&text)), (0, String::new()));
    assert_eq!(std::fs::read(&out).unwrap()[..2], [0xff, 0xfe]);
    assert_eq!(
        fake.loaded.borrow().as_ref(),
        Some(&direct(&[(0x41, 0x42)]))
    );

    let fake = Fake {
        refuse_unicode: true,
        ..Fake::default()
    };
    let out = scratch("out2.map");
    let (status, err) = run_with(&fake, Some(&out), Some(&text));
    assert_eq!(
        (status, err.as_str()),
        (0, "mapscrn: ioctl(GIO_UNISCRNMAP): Invalid argument\n")
    );
    assert_eq!(std::fs::read(&out).unwrap().len(), 256);

    let fake = Fake::default();
    let nowhere = std::path::Path::new("/nonexistent/x");
    let (status, err) = run_with(&fake, Some(nowhere), Some(&text));
    assert_eq!(status, 65);
    assert_eq!(
        err,
        "mapscrn: Unable to open file: /nonexistent/x: No such file or directory\n"
    );
    assert_eq!(fake.loaded.borrow().as_ref(), None);

    let missing = scratch("missing.map");
    let (status, err) = run_with(&fake, None, Some(&missing));
    assert_eq!(
        (status, err),
        (
            65,
            format!("mapscrn: Unable to find file: {}\n", missing.display())
        )
    );

    let junk = scratch("junk.map");
    std::fs::write(&junk, "zz 0x42\n").unwrap();
    let (status, err) = run_with(&fake, None, Some(&junk));
    assert_eq!(
        (status, err),
        (
            1,
            format!(
                "mapscrn: Error parsing symbolic map from `{}', line 1\n",
                junk.display()
            )
        )
    );

    let fake = Fake {
        refuse_load: true,
        ..Fake::default()
    };
    let uni = scratch("textuni.map");
    std::fs::write(&uni, "65 66\n0x43 U+00e9\n").unwrap();
    let (status, err) = run_with(&fake, None, Some(&uni));
    assert_eq!(
        (status, err.as_str()),
        (1, "mapscrn: ioctl(PIO_UNISCRNMAP): Invalid argument\n")
    );
    let (status, err) = run_with(&fake, None, Some(&text));
    assert_eq!(
        (status, err.as_str()),
        (1, "mapscrn: ioctl(PIO_SCRNMAP): Invalid argument\n")
    );
}
