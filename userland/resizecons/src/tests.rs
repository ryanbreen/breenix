//! The operand cases and their messages are the reference's, observed in an
//! amd64 image without a console (suite/README.md); the console requests are
//! answered by a stand-in.
use super::*;
use std::cell::Cell;

fn args(list: &[&str]) -> Vec<OsString> {
    list.iter().map(OsString::from).collect()
}

#[test]
fn operands_are_read_as_the_reference_reads_them() {
    let size = |columns, rows| Request::Size { columns, rows };
    for (line, expected) in [
        (&["80x25"][..], size(80, 25)),
        (&["80x25x3"], size(80, 25)),
        (&[" 80x25"], size(80, 25)),
        (&["x25"], size(0, 25)),
        (&["axb"], size(0, 0)),
        (&["80x"], size(80, 0)),
        (&["-80x25"], size(-80, 25)),
        (&["132", "43"], size(132, 43)),
        (&["80x25", "extra"], size(80, 0)),
        (&["-lines", "50"], Request::Lines(50)),
        (&["-lines", "abc"], Request::Lines(0)),
        (&["80"], Request::Usage),
        (&["80X25"], Request::Usage),
        (&["-lines"], Request::Usage),
        (&["-Z"], Request::Usage),
        (&[], Request::Usage),
        (&["-C", "/dev/tty1", "80x25"], Request::Usage),
        (&["-h"], Request::Help),
        (&["--help"], Request::Help),
        (&["-V"], Request::Version),
        (&["--version"], Request::Version),
    ] {
        assert_eq!(request(&args(line)), expected, "{line:?}");
    }
    assert_eq!(atoi(b"99999999999"), i32::MAX);
}

#[test]
fn sizes_are_checked_columns_first() {
    assert_eq!(size(80, 25), Ok((80, 25)));
    assert_eq!(
        size(0, 0),
        Err("resizecons: resizecons: invalid columns number 0".into())
    );
    assert_eq!(
        size(-80, 25),
        Err("resizecons: resizecons: invalid columns number -80".into())
    );
    assert_eq!(
        size(80, 0),
        Err("resizecons: resizecons: invalid rows number 0".into())
    );
    assert_eq!(
        size(80, 70000),
        Err("resizecons: resizecons: invalid rows number 70000".into())
    );
}

struct Fake {
    columns: u16,
    refuse: bool,
    resized: Cell<Option<(u16, u16)>>,
}

impl Consoles for &Fake {
    fn columns(&self) -> io::Result<u16> {
        Ok(self.columns)
    }
    fn resize(&self, rows: u16, columns: u16) -> io::Result<()> {
        if self.refuse {
            return Err(io::Error::from_raw_os_error(1));
        }
        self.resized.set(Some((rows, columns)));
        Ok(())
    }
}

fn fake(refuse: bool) -> Fake {
    Fake {
        columns: 100,
        refuse,
        resized: Cell::new(None),
    }
}

#[test]
fn breenix_resizes_without_a_videomode_file() {
    let console = fake(false);
    let never = |_: &str| -> bool { panic!("no videomode file on Breenix") };
    assert_eq!(
        resize(Some(132), 43, true, never, || Ok(&console)),
        (0, String::new())
    );
    assert_eq!(console.resized.get(), Some((43, 132)));
    assert_eq!(
        resize(None, 50, true, never, || Ok(&console)),
        (0, String::new())
    );
    assert_eq!(console.resized.get(), Some((50, 100)));

    let refusing = fake(true);
    assert_eq!(
        resize(Some(80), 25, true, never, || Ok(&refusing)),
        (1, "resizecons: VT_RESIZE: Operation not permitted\n".into())
    );
    let unreachable = || {
        Err::<&Fake, _>(io::Error::other(
            "Couldn't get a file descriptor referring to the console.",
        ))
    };
    assert_eq!(
        resize(Some(80), 25, true, never, unreachable),
        (
            1,
            "Couldn't get a file descriptor referring to the console.\n".into()
        )
    );
}

#[test]
fn elsewhere_the_videomode_file_is_needed_and_nothing_changes() {
    let console = fake(false);
    let none = |_: &str| false;
    assert_eq!(
        resize(Some(80), 25, false, none, || Ok(&console)),
        (
            1,
            "resizecons: resizecons: cannot find videomode file 80x25\n".into()
        )
    );
    assert_eq!(
        resize(Some(0), 0, false, none, || Ok(&console)),
        (
            1,
            "resizecons: resizecons: invalid columns number 0\n".into()
        )
    );
    let (status, message) = resize(
        Some(80),
        25,
        false,
        |mode: &str| mode == "80x25",
        || Ok(&console),
    );
    assert_eq!(status, 1);
    assert!(
        message.starts_with("resizecons: cannot program the video card"),
        "{message}"
    );
    assert_eq!(console.resized.get(), None);
}

/// -lines keeps the columns the console has. With no console to ask, the
/// columns are 0 and the size check refuses them, as the lines-unlisted
/// capture shows the reference doing, before the row count is looked at.
#[test]
fn lines_without_a_console_have_no_columns() {
    let never = |_: &str| -> bool { panic!("the size is refused first") };
    for redraws in [true, false] {
        let unreachable = || {
            Err::<&Fake, _>(io::Error::other(
                "Couldn't get a file descriptor referring to the console.",
            ))
        };
        assert_eq!(
            resize(None, 99, redraws, never, unreachable),
            (
                1,
                "resizecons: resizecons: invalid columns number 0\n".into()
            ),
            "redraws {redraws}"
        );
    }
    // With a console, a row count the usage does not list is refused with
    // the help, and nothing is resized.
    let console = fake(false);
    let (status, message) = resize(None, 99, true, never, || Ok(&console));
    assert_eq!(status, 1);
    assert!(
        message.starts_with("resizecons: invalid number of lines 99\nUsage: resizecons"),
        "{message}"
    );
    assert_eq!(console.resized.get(), None);
}
