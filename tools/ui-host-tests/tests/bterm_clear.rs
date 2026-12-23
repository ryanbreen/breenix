//! The terminal's Command K (`userspace/programs/src/bterm/clear.rs`) on libvt.

#[path = "../../../userspace/programs/src/bterm/clear.rs"]
mod clear;

use libvt::TermEmu;

fn row(vt: &TermEmu, y: usize) -> String {
    let (cols, _) = vt.size();
    (0..cols).map(|x| vt.cell(x, y).ch).collect()
}

/// The cursor's line becomes the top row with the cursor in its column, the rest of the screen
/// and the history are blank, output continues from there, and a full-screen program's
/// alternate screen is left as it is.
#[test]
fn command_k_keeps_the_prompt_line() {
    let mut vt = TermEmu::new(4, 3);
    vt.feed(b"one\r\ntwo\r\ntri\r\n$ ");
    assert_eq!(vt.scrollback.lines.len(), 1);
    clear::clear_history(&mut vt);
    assert!(vt.scrollback.lines.is_empty());
    assert_eq!(vt.cursor(), (2, 0));
    assert_eq!([row(&vt, 0), row(&vt, 1), row(&vt, 2)], ["$   ", "    ", "    "]);
    vt.feed(b"ls\r\nok");
    assert_eq!([row(&vt, 0), row(&vt, 1)], ["$ ls", "ok  "]);

    vt.feed(b"\x1b[?1049h\x1b[Hfull");
    clear::clear_history(&mut vt);
    assert_eq!(row(&vt, 0), "full");
}
