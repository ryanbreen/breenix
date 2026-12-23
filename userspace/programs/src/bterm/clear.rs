//! The terminal's Command K, built on libvt's public interface (libvt is imported from
//! Wonderland, so bterm keeps its own additions out of it).

use libvt::TermEmu;

/// Clear the history and the screen, keeping the cursor's line (the shell's prompt) as the top
/// row. A full-screen program's alternate screen is its own and stays as it is.
///
/// Line feeds on the bottom row raise the cursor's line to the top, an erase blanks the rows
/// below it, and the cursor returns to its column; the lines the feeds pushed into the history
/// go with the rest of it.
pub fn clear_history(vt: &mut TermEmu) {
    if vt.alternate_screen() {
        return;
    }
    let (x, y) = vt.cursor();
    let (_, rows) = vt.size();
    let mut out = format!("\x1b[{rows};1H");
    out.extend(std::iter::repeat_n('\n', y));
    if rows > 1 {
        out.push_str("\x1b[2;1H\x1b[J");
    }
    out.push_str(&format!("\x1b[1;{}H", x + 1));
    vt.feed(out.as_bytes());
    vt.scrollback.lines.clear();
    vt.scroll_view(isize::MIN);
}
