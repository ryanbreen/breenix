//! Single-owner terminal input and line-oriented xterm output.
#![forbid(unsafe_code)]
mod capabilities;
mod input;
mod keys;
pub use capabilities::{capability, entry, template, Entry};
pub use input::{Event, InputMode, Terminal};
pub use keys::{Decoder, Input, Key, Prompt};
use std::io::{self, Write};

// xterm terminfo(5) smcup/rmcup, sgr0, clear, el and cup.
// Exact mode, title stack and palette transitions from bcapture --linux
// (watch/suite, TERM=xterm). CSI parameters per console_codes(4).
const ENTER: &[u8] = b"\x1b[?1049h\x1b[22;0;0t";
const LEAVE: &[u8] = b"\x1b[?1049l\x1b[23;0;0t\r\x1b[?1l\x1b>";
const RESET: &[u8] = b"\x1b(B\x1b[m";

pub struct Screen<W: Write> {
    out: W,
    size: (usize, usize),
    previous: Vec<Vec<u8>>,
    color: bool,
    ring: bool,
    alternate: bool,
    paste: bool,
    margins: Option<(usize, usize)>,
}
impl<W: Write> Screen<W> {
    pub fn new(mut out: W, color: bool) -> io::Result<Self> {
        out.write_all(ENTER)?;
        let mut screen = Self::primary(out, color);
        screen.alternate = true;
        Ok(screen)
    }
    /// Draw on the primary terminal and retain the frame on exit.
    pub fn primary(out: W, color: bool) -> Self {
        Self {
            alternate: false,
            paste: false,
            margins: None,
            out,
            size: (0, 0),
            previous: Vec::new(),
            color,
            ring: false,
        }
    }
    /// A resize can discard terminal cells even if the size changes back.
    pub fn invalidate(&mut self) {
        self.size = (0, 0);
    }
    /// CUP and DECSTBM use one-based coordinates (XTerm Control Sequences).
    pub fn cursor(&mut self, row: usize, col: usize) -> io::Result<()> {
        write!(self.out, "\x1b[{row};{col}H")?;
        self.out.flush()
    }
    pub fn scroll_region(&mut self, top: usize, bottom: usize) -> io::Result<()> {
        self.margins = Some((top, bottom));
        write!(self.out, "\x1b[{top};{bottom}r")?;
        self.out.flush()
    }
    pub fn bracketed_paste(&mut self, enabled: bool) -> io::Result<()> {
        self.paste = enabled;
        self.out.write_all(if enabled {
            b"\x1b[?2004h"
        } else {
            b"\x1b[?2004l"
        })?;
        self.out.flush()
    }
    fn leave(&mut self) -> io::Result<()> {
        if self.paste {
            self.bracketed_paste(false)?;
        }
        if self.margins.is_some() && self.alternate {
            self.out.write_all(b"\x1b[r")?;
        }
        if !self.alternate {
            // LINES may have restricted scrolling to part of the terminal.
            // Reset margins before positioning the cursor since DECSTBM homes it.
            self.out.write_all(b"\x1b[r")?;
            if !self.previous.is_empty() {
                write!(self.out, "\x1b[{};1H\r\n", self.previous.len())?;
            }
            return self.out.flush();
        }
        write!(self.out, "\x1b[{};1H", self.size.0.max(1))?;
        self.out.write_all(LEAVE)?;
        self.out.flush()
    }
    pub fn suspend(&mut self, terminal: &Terminal, prompt: bool) -> io::Result<()> {
        let paste = self.paste;
        self.leave()?;
        terminal.suspend()?;
        if self.alternate {
            self.out.write_all(ENTER)?;
        }
        if paste {
            self.bracketed_paste(true)?;
        }
        let (rows, cols) = self.size;
        self.invalidate();
        if rows > 0 {
            let lines = std::mem::take(&mut self.previous);
            self.draw(rows, cols, &lines, prompt)?;
        }
        if let Some((top, bottom)) = self.margins {
            self.scroll_region(top, bottom)?;
        }
        self.out.flush()
    }
    pub fn bell(&mut self) {
        self.ring = true;
    }
    pub fn draw(
        &mut self,
        rows: usize,
        cols: usize,
        lines: &[Vec<u8>],
        prompt: bool,
    ) -> io::Result<()> {
        self.paint(rows, cols, lines, prompt)?;
        self.out.flush()
    }
    /// Flush the frame and its final cursor position together.
    pub fn draw_at(
        &mut self,
        rows: usize,
        cols: usize,
        lines: &[Vec<u8>],
        row: usize,
        col: usize,
    ) -> io::Result<()> {
        self.paint(rows, cols, lines, true)?;
        self.cursor(row, col)
    }
    fn paint(
        &mut self,
        rows: usize,
        cols: usize,
        lines: &[Vec<u8>],
        prompt: bool,
    ) -> io::Result<()> {
        let first = self.size != (rows, cols);
        if first {
            self.previous.clear();
            self.size = (rows, cols);
            write!(self.out, "\x1b[1;{rows}r\x1b(B\x1b[m\x1b[4l\x1b[?7h")?;
            if self.color {
                self.out.write_all(b"\x1b[39;49m")?;
            }
        }
        if std::mem::take(&mut self.ring) {
            self.out.write_all(b"\x07")?;
        }
        let lines = &lines[..lines.len().min(rows)];
        let mut changed = first;
        if first {
            if self.color {
                self.out.write_all(b"\x1b[39;49m\x1b(B\x1b[m")?;
            }
            self.out.write_all(b"\x1b[H\x1b[2J")?;
        }
        let mut pending_reset: &[u8] = &[];
        for i in 0..lines.len().max(self.previous.len()) {
            let old = self.previous.get(i).map_or(&[][..], Vec::as_slice);
            let new = lines.get(i).map_or(&[][..], Vec::as_slice);
            if old == new {
                continue;
            }
            changed = true;
            self.out.write_all(pending_reset)?;
            if i == 0 {
                if !first {
                    self.out.write_all(b"\x1b[H")?;
                }
            } else if first && prompt && lines[..i].iter().all(Vec::is_empty) {
                write!(self.out, "\x1b[{}d", i + 1)?;
            } else {
                write!(self.out, "\x1b[{};1H", i + 1)?;
            }
            // Defer a final rendition reset until after cursor placement,
            // but never let it spill into a following row or an erase.
            pending_reset = [RESET, b"\x1b[39m"]
                .into_iter()
                .find(|suffix| new.ends_with(suffix))
                .unwrap_or_default();
            self.out
                .write_all(&new[..new.len() - pending_reset.len()])?;
            if columns(new) < columns(old) {
                self.out.write_all(pending_reset)?;
                pending_reset = &[];
                self.out.write_all(b"\x1b[K")?;
            }
        }
        if changed {
            if !prompt {
                write!(self.out, "\x1b[{rows};{cols}H")?;
            }
            self.out.write_all(pending_reset)?;
            if self.color && !prompt && pending_reset != RESET {
                self.out.write_all(RESET)?;
            }
            self.previous = lines.to_vec();
        }
        Ok(())
    }
}
// Count display cells, skipping SGR and the xterm ASCII charset selector.
pub fn columns(mut row: &[u8]) -> usize {
    let mut width = 0;
    while !row.is_empty() {
        if let Some(rest) = row.strip_prefix(b"\x1b(B") {
            row = rest;
            continue;
        }
        if let Some(rest) = row.strip_prefix(b"\x1b[") {
            if let Some(i) = rest.iter().position(|&b| b == b'm') {
                row = &rest[i + 1..];
                continue;
            }
        }
        let n = row
            .iter()
            .skip(1)
            .position(|&b| b == 27)
            .map_or(row.len(), |i| i + 1);
        width += bu_locale::units(&row[..n])
            .map(|(c, _)| bu_locale::wcwidth(c).max(0) as usize)
            .sum::<usize>();
        row = &row[n..];
    }
    width
}
impl<W: Write> Drop for Screen<W> {
    fn drop(&mut self) {
        let _ = self.leave();
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn retain_last_frame() {
        let mut out = Vec::new();
        {
            let mut screen = Screen::primary(&mut out, false);
            screen.draw(10, 80, &[b"frame".to_vec()], false).unwrap();
        }
        assert!(!out.windows(4).any(|s| s == b"1049"));
        assert!(out.ends_with(b"\x1b[r\x1b[1;1H\r\n"));
        assert!(out.ends_with(b"\x1b[1;1H\r\n"));
    }
    #[test]
    fn edit_and_delete_skip_unchanged_rows() {
        let mut out = Vec::new();
        let mut screen = Screen::new(&mut out, false).unwrap();
        screen
            .draw(24, 80, &[b"unchanged".to_vec(), b"old".to_vec()], false)
            .unwrap();
        screen.out.clear();
        screen
            .draw(24, 80, &[b"unchanged".to_vec(), b"x".to_vec()], false)
            .unwrap();
        assert_eq!(screen.out.as_slice(), b"\x1b[2;1Hx\x1b[K\x1b[24;80H");
        screen.out.clear();
        screen
            .draw(24, 80, &[b"unchanged".to_vec()], false)
            .unwrap();
        assert_eq!(screen.out.as_slice(), b"\x1b[2;1H\x1b[K\x1b[24;80H");
    }
}
