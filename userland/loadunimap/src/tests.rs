//! What kbd 2.7.1's loadunimap did on a stand-in console (suite/README.md).
use super::*;
use std::{cell::RefCell, fs, path::PathBuf};

/// A console that holds a map, or refuses to give or take one.
#[derive(Default)]
struct Fake {
    map: Vec<[u16; 2]>,
    refuse: bool,
    loaded: RefCell<Vec<Vec<[u16; 2]>>>,
}

impl Screen for Fake {
    fn map(&self) -> io::Result<Vec<[u16; 2]>> {
        if self.refuse {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        Ok(self.map.clone())
    }
    fn load(&self, pairs: &[[u16; 2]]) -> io::Result<()> {
        if self.refuse {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        self.loaded.borrow_mut().push(pairs.to_vec());
        Ok(())
    }
}

/// A directory of its own for each test.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let name = format!("loadunimap-{name}-{}", std::process::id());
        let path = std::env::temp_dir().join(name);
        fs::create_dir(&path).unwrap();
        Self(path)
    }
    fn file(&self, name: &str) -> OsString {
        self.0.join(name).into_os_string()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Load `map`: the status, the messages with the directory left out, and the
/// pairs given to the console.
fn load(scratch: &Scratch, map: &str) -> (u8, String, Vec<Vec<[u16; 2]>>) {
    let path = scratch.file("t.uni");
    fs::write(&path, map).unwrap();
    let console = Fake::default();
    let mut err = Vec::new();
    let status = run(&console, None, Some(&path), &mut err);
    let err = String::from_utf8(err).unwrap();
    let directory = format!("{}/", scratch.0.display());
    (status, err.replace(&directory, ""), console.loaded.take())
}

#[test]
fn maps_load_as_pairs() {
    let scratch = Scratch::new("pairs");
    for (map, pairs) in [
        (
            "0-3 U+0041-U+0044\n",
            &[[0x41, 0], [0x42, 1], [0x43, 2], [0x44, 3]][..],
        ),
        ("0-1 idem\n", &[[0, 0], [1, 1]]),
        ("300 U+0041\n", &[[0x41, 300]]),
        ("01 U+0041 U+0042 # x\n", &[[0x41, 1], [0x42, 1]]),
        ("0 U+0041", &[[0x41, 0]]),
        // The last position given for a character is the one it keeps.
        ("2 U+0041\n1 U+0041\n", &[[0x41, 1]]),
        ("0-1 U+0041\n", &[[0x41, 1]]),
    ] {
        let want = (0, String::new(), vec![pairs.to_vec()]);
        assert_eq!(load(&scratch, map), want, "{map}");
    }
}

#[test]
fn junk_is_reported_and_skipped() {
    let scratch = Scratch::new("junk");
    let (status, err, loaded) = load(&scratch, "0 U+0041,U+0301 U+0043\n");
    assert_eq!(status, 0);
    let junk = "loadunimap: t.uni: trailing junk (,U+0301 U+0043) ignored\n";
    assert_eq!(err, junk);
    assert_eq!(loaded, [[[0x41, 0]]]);
    let empty = "loadunimap: not loading empty unimap\n";
    for (map, junk) in [
        (
            "0 65 66\n",
            "loadunimap: t.uni: trailing junk (65 66) ignored\n",
        ),
        ("# c\n", ""),
        ("", ""),
    ] {
        let want = (0, format!("{junk}{empty}"), vec![]);
        assert_eq!(load(&scratch, map), want, "{map}");
    }
}

#[test]
fn a_bad_line_loads_nothing() {
    let scratch = Scratch::new("bad");
    for (map, message) in [
        ("0 U+0041\nx\n", "Unable to parse number: x"),
        (
            "0x200 U+0041\n",
            "Glyph number (0x200) larger than font length",
        ),
        ("3-2 idem\n", "Bad end of range (0x2)"),
        (
            "0-1 U+0041-U+0043\n",
            "Unicode range U+41-U+43 not of the same length as font position range 0x0-0x1",
        ),
    ] {
        let want = (65, format!("loadunimap: t.uni: {message}\n"), vec![]);
        assert_eq!(load(&scratch, map), want, "{map}");
    }
}

#[test]
fn the_old_map_is_saved_first_and_loads_again() {
    let scratch = Scratch::new("save");
    let console = Fake {
        map: vec![[0x41, 0], [0x391, 0], [0x20ac, 0x1ff]],
        ..Fake::default()
    };
    let old = scratch.file("old.uni");
    let missing = scratch.file("missing");
    let mut err = Vec::new();
    // The save happens even when the new map is not there.
    let status = run(&console, Some(&old), Some(&missing), &mut err);
    assert_eq!(status, 66);
    let err = String::from_utf8(err).unwrap();
    assert!(
        err.starts_with("loadunimap: unable to find unimap: "),
        "{err}"
    );
    assert!(
        err.ends_with("/missing: No such file or directory\n"),
        "{err}"
    );
    let saved = fs::read_to_string(&old).unwrap();
    assert_eq!(saved, "0x00\tU+0041\n0x00\tU+0391\n0x1ff\tU+20ac\n");
    // The .uni may be left off, and what was saved loads as it was.
    let short = scratch.file("old");
    assert_eq!(run(&console, None, Some(&short), &mut Vec::new()), 0);
    assert_eq!(console.loaded.take(), [console.map]);
}

#[test]
fn a_map_that_cannot_be_saved_stops_the_load() {
    let scratch = Scratch::new("unsaved");
    let map = scratch.file("t.uni");
    fs::write(&map, "0 U+0041\n").unwrap();
    let console = Fake::default();
    let output = scratch.file("missing/old");
    let mut err = Vec::new();
    assert_eq!(run(&console, Some(&output), Some(&map), &mut err), 65);
    let err = String::from_utf8(err).unwrap();
    assert!(
        err.starts_with("loadunimap: Unable to open file: "),
        "{err}"
    );
    assert!(console.loaded.take().is_empty());
}

#[test]
fn refused_requests_name_themselves() {
    let scratch = Scratch::new("refused");
    let map = scratch.file("t.uni");
    fs::write(&map, "0 U+0041\n").unwrap();
    let console = Fake {
        refuse: true,
        ..Fake::default()
    };
    let mut err = Vec::new();
    assert_eq!(run(&console, None, Some(&map), &mut err), 1);
    assert_eq!(run(&console, Some(&scratch.file("old")), None, &mut err), 1);
    assert_eq!(
        String::from_utf8(err).unwrap(),
        "loadunimap: ioctl(PIO_UNIMAP): Invalid argument\n\
         loadunimap: ioctl(GIO_UNIMAP): Invalid argument\n"
    );
}

#[test]
fn a_bare_name_is_looked_up_with_the_maps() {
    let names = |map| candidates(OsStr::new(map));
    assert_eq!(
        names("def"),
        [
            "def",
            "/usr/share/unimaps/def",
            "/usr/share/unimaps/def.uni"
        ]
    );
    assert_eq!(names("./def"), ["./def", "./def.uni"]);
}
