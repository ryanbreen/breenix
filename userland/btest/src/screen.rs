use bu_case::Step;
use libvt::TermEmu;

#[test]
fn replay_history_waits_for_recall() {
    let suite = bu_case::Suite::parse(include_str!("../../less/suite/manifest.json")).unwrap();
    let case = suite.cases.iter().find(|c| c.id == "history").unwrap();
    let wait = case
        .script
        .as_ref()
        .unwrap()
        .steps
        .windows(3)
        .find_map(|steps| match steps {
            [Step::Send(keys), wait, Step::Screen { .. }] if keys.starts_with(b"/red\r/fox") => {
                Some(wait)
            }
            _ => None,
        })
        .unwrap();
    let mut vt = TermEmu::new_wide(64, 6);
    vt.feed(b"red\x1b[5;1Hred fox\x1b[6;1H/fox");
    assert!(!wait_matches(&vt, wait), "first search, before recall");
    vt.feed(b"\x1b[1;1Hred fox\x1b[6;1H/red");
    assert!(!wait_matches(&vt, wait), "previous history entry");
    vt.feed(b"\x1b[6;1H/fox");
    assert!(wait_matches(&vt, wait));
}

fn text_end(vt: &TermEmu, row: usize, mut col: usize, text: &str) -> Option<usize> {
    let (cols, rows) = vt.size();
    for c in text.chars() {
        if row >= rows
            || col >= cols
            || vt.cell(col, row).raw_byte.is_some()
            || vt.cell(col, row).ch != c
        {
            return None;
        }
        col += bu_locale::wcwidth(c).max(1) as usize;
    }
    Some(col)
}

pub(super) fn wait_matches(vt: &TermEmu, step: &Step) -> bool {
    let Step::Wait {
        row,
        col,
        text,
        prompt,
    } = step
    else {
        return false;
    };
    if let Some(prompt) = prompt {
        if vt.cursor() != (prompt.cursor_col, prompt.row) {
            return false;
        }
        let Some(end) = text_end(vt, prompt.row, 0, &prompt.text) else {
            return false;
        };
        for x in end..vt.size().0 {
            let cell = vt.cell(x, prompt.row);
            if cell.ch != ' ' || cell.raw_byte.is_some() {
                return false;
            }
        }
    }
    match col {
        Some(col) => text_end(vt, *row, *col, text).is_some(),
        None => (0..vt.size().0).any(|x| text_end(vt, *row, x, text).is_some()),
    }
}

pub(super) fn screen(vt: &TermEmu, colors: bool) -> String {
    use std::fmt::Write;
    let (cols, rows) = vt.size();
    let (x, y) = vt.cursor();
    let mut result = format!(
        "screen {rows}x{cols} cursor {} {} visible {}\n",
        y + 1,
        x + 1,
        vt.cursor_visible()
    );
    for row in 0..rows {
        let mut line = String::new();
        for col in 0..cols {
            let cell = vt.cell(col, row);
            if let Some(b) = cell.raw_byte {
                let _ = writeln!(result, "byte {} {} {b:02x}", row + 1, col + 1);
                line.push(' ');
            } else {
                line.push(cell.ch);
            }
        }
        if !line.trim_end_matches(' ').is_empty() {
            let _ = writeln!(result, "{}|{}", row + 1, line.trim_end_matches(' '));
        }
        if colors {
            let mut prev = None;
            for col in 0..cols {
                let c = vt.cell(col, row);
                let style = (c.fg, c.bg, c.bold, c.underline, c.inverse);
                if prev != Some(style) {
                    let _ = writeln!(result, "style {} {} {style:?}", row + 1, col + 1);
                    prev = Some(style);
                }
            }
        }
    }
    result
}

/// The PTY's output as hex, for sequences that leave no mark on the screen.
pub fn bytes(received: &[u8]) -> Vec<u8> {
    let mut line = String::from("output ");
    for b in received {
        line.push_str(&format!("{b:02x}"));
    }
    line.push('\n');
    line.into_bytes()
}
