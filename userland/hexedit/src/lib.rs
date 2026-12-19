//! hexedit(1). Keep edits in memory until an explicit save.
#![forbid(unsafe_code)]
use bu_screen::{Decoder, Input, InputMode, Key, Prompt, Screen, Terminal};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs::File,
    io::{self, Read, Seek, SeekFrom, Write},
    os::fd::AsFd,
    process::ExitCode,
    time::Duration,
};
struct Editor {
    saved_len: usize,
    bytes: Vec<u8>,
    changes: BTreeMap<usize, u8>,
    pos: usize,
    low: bool,
    ascii: bool,
}
fn digits(s: &[u8]) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    s.chunks_exact(2)
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok())
        .collect()
}
impl Editor {
    fn new(bytes: Vec<u8>) -> Self {
        Self {
            saved_len: bytes.len(),
            bytes,
            changes: BTreeMap::new(),
            pos: 0,
            low: false,
            ascii: false,
        }
    }
    fn seek(&mut self, n: usize) {
        self.pos = n.min(self.bytes.len());
        self.low = false
    }
    fn find(&mut self, needle: &[u8], reverse: bool) -> bool {
        if needle.is_empty() || self.bytes.is_empty() {
            return false;
        }
        let found = if reverse {
            self.bytes
                .windows(needle.len())
                .take(self.pos)
                .rposition(|s| s == needle)
        } else {
            let start = (self.pos + 1).min(self.bytes.len());
            self.bytes[start..]
                .windows(needle.len())
                .position(|s| s == needle)
                .map(|n| n + start)
        };
        if let Some(n) = found {
            self.seek(n);
            true
        } else {
            false
        }
    }
    fn put(&mut self, b: u8) {
        if self.pos == self.bytes.len() {
            self.bytes.push(b);
            self.changes.insert(self.pos, 0);
        } else if let Some(byte) = self.bytes.get_mut(self.pos) {
            let old = *self.changes.entry(self.pos).or_insert(*byte);
            *byte = b;
            if self.pos < self.saved_len && b == old {
                self.changes.remove(&self.pos);
            }
        }
    }
    fn save(&mut self, file: &mut File) -> io::Result<()> {
        // Keep the original inode and never rewrite unedited ranges.
        if self.changes.is_empty() {
            return Ok(());
        }
        let len = file.metadata()?.len();
        if len < self.saved_len as u64
            || (len > self.saved_len as u64 && self.bytes.len() > self.saved_len)
        {
            return Err(io::Error::other("file length changed"));
        }
        for &i in self.changes.keys() {
            file.seek(SeekFrom::Start(i as u64))?;
            file.write_all(&[self.bytes[i]])?;
        }
        file.flush()?;
        self.saved_len = self.bytes.len();
        self.changes.clear();
        Ok(())
    }
    fn line(&self, start: usize, width: usize) -> Vec<u8> {
        let mut line = format!("{start:08X}   ").into_bytes();
        for i in 0..width {
            if i > 0 && i % 4 == 0 {
                line.push(b' ')
            }
            if let Some(b) = self.bytes.get(start + i) {
                if self.changes.contains_key(&(start + i)) {
                    line.extend(b"\x1b[1m")
                }
                line.extend(format!("{b:02X} ").bytes());
                if self.changes.contains_key(&(start + i)) {
                    line.extend(b"\x1b[0m")
                }
            } else {
                line.extend(b"   ")
            }
        }
        line.push(b' ');
        line.extend(self.bytes.iter().skip(start).take(width).map(|&b| {
            if (32..127).contains(&b) {
                b
            } else {
                b'.'
            }
        }));
        line
    }
}
enum Dialog {
    Search(bool, bool, Prompt),
    Save(bool),
    Notice(&'static str),
    SaveError(io::Error),
}
fn session(mut file: File, path: &[u8], readonly: bool) -> io::Result<()> {
    let mut data = Vec::new();
    file.read_to_end(&mut data)?;
    let mut ed = Editor::new(data);
    let mut tty = Terminal::open_in(InputMode::Editor)?;
    // hexedit uses raw input and keeps the terminal's erase feedback bit.
    let input = io::stdin();
    let mut attrs = bu_sys::terminal_attributes(input.as_fd())?;
    attrs.c_lflag |= bu_sys::screen::ECHOE;
    bu_sys::set_terminal_attributes(input.as_fd(), bu_sys::terminal::TCSANOW, &attrs)?;
    let mut screen = Screen::new(io::stdout().lock(), false)?;
    let mut keys = Decoder::default();
    let mut dialog = None;
    let mut quote = false;
    loop {
        let (rows, cols) = tty.window();
        if rows < 3 || cols < 20 || rows * cols > 4_194_304 {
            return Err(io::Error::other("terminal size out of range"));
        }
        let width = match cols {
            80.. => 16,
            48.. => 8,
            32.. => 4,
            _ => 1,
        };
        let start = ed.pos / (width * (rows - 1)) * (width * (rows - 1));
        let mut lines: Vec<_> = (0..rows - 1)
            .map(|r| ed.line(start + r * width, width))
            .collect();
        let state = if readonly {
            "-%%"
        } else if ed.changes.is_empty() {
            "---"
        } else {
            "-**"
        };
        let mut status = format!("{state}  ").into_bytes();
        status.extend(
            path.iter()
                .copied()
                .filter(|c| !c.is_ascii_control())
                .take(cols.saturating_sub(30)),
        );
        status.extend(format!("  --0x{:x}/0x{:x}--", ed.pos, ed.bytes.len()).bytes());
        status.truncate(cols);
        lines.push(status);
        let x = ed.pos % width;
        let mut col = if ed.ascii {
            13 + 3 * width + (width - 1) / 4 + x
        } else {
            12 + 3 * x + x / 4 + usize::from(ed.low)
        };
        let mut row = 1 + (ed.pos - start) / width;
        if let Some(d) = &dialog {
            let mut msg = match d {
                Dialog::Search(_, ascii, prompt) => {
                    let mut msg = if *ascii {
                        b"ASCII string to search: ".to_vec()
                    } else {
                        b"Hexa string to search: ".to_vec()
                    };
                    msg.extend(
                        prompt
                            .line()
                            .iter()
                            .copied()
                            .filter(|c| !c.is_ascii_control()),
                    );
                    msg
                }
                Dialog::Save(_) => b"Save changes (Yes/No/Cancel) ?".to_vec(),
                Dialog::SaveError(e) => format!("Save failed: {e}").into_bytes(),
                Dialog::Notice(s) => s.as_bytes().to_vec(),
            };
            row = rows / 2;
            msg.truncate(cols);
            col = msg.len() + 1;
            lines[row - 1] = msg
        }
        screen.draw_at(rows, cols, &lines, row, col.min(cols))?;
        let key = match keys.read(&mut tty, Duration::from_secs(3600))? {
            Input::Key(k) => k,
            Input::Eof | Input::Signal(_) => break,
            Input::Suspend => {
                screen.suspend(&tty, false)?;
                continue;
            }
            _ => continue,
        };
        if key == Key::Byte(3) && !quote {
            break;
        }
        if let Some(d) = dialog.take() {
            match d {
                Dialog::Search(reverse, mut ascii, mut prompt) => {
                    if key == Key::Escape {
                        continue;
                    }
                    if key == Key::Byte(9) {
                        ascii = !ascii
                    } else if let Some(line) = prompt.edit(key) {
                        let needle = if ascii { Some(line) } else { digits(&line) };
                        if !needle.is_some_and(|v| ed.find(&v, reverse)) {
                            dialog = Some(Dialog::Notice("not found"))
                        }
                        continue;
                    }
                    dialog = Some(Dialog::Search(reverse, ascii, prompt))
                }
                Dialog::Save(quit) => {
                    match key {
                        Key::Byte(b'y' | b'Y') => {
                            if let Err(e) = ed.save(&mut file) {
                                dialog = Some(Dialog::SaveError(e));
                                continue;
                            }
                        }
                        Key::Byte(b'n' | b'N') => (),
                        _ => continue,
                    }
                    if quit {
                        break;
                    }
                    dialog = Some(Dialog::Search(false, ed.ascii, Prompt::default()))
                }
                Dialog::SaveError(_) | Dialog::Notice(_) => (),
            }
            continue;
        }
        if quote {
            quote = false;
            if let Some(b) = match key {
                Key::Byte(b) => Some(b),
                Key::Enter => Some(13),
                Key::Escape => Some(27),
                Key::Backspace => Some(127),
                _ => None,
            } {
                ed.put(b);
                ed.seek(ed.pos + 1)
            }
            continue;
        }
        match key {
            Key::Function(10) | Key::Byte(24) => {
                if ed.changes.is_empty() {
                    break;
                }
                dialog = Some(Dialog::Save(true))
            }
            Key::Function(2) | Key::Byte(23) => {
                if let Err(e) = ed.save(&mut file) {
                    dialog = Some(Dialog::SaveError(e));
                    continue;
                }
            }
            Key::Byte(9 | 20) => {
                ed.ascii = !ed.ascii;
                ed.low = false
            }
            Key::Byte(19 | 18 | b'/') => {
                dialog = Some(if ed.changes.is_empty() {
                    Dialog::Search(key == Key::Byte(18), ed.ascii, Prompt::default())
                } else {
                    Dialog::Save(false)
                })
            }
            Key::Left | Key::Byte(2) => ed.seek(ed.pos.saturating_sub(1)),
            Key::Right | Key::Byte(6) => ed.seek(ed.pos + 1),
            Key::Up | Key::Byte(16) => ed.seek(ed.pos.saturating_sub(width)),
            Key::Down | Key::Byte(14) => ed.seek(ed.pos + width),
            Key::Home | Key::Byte(1) => ed.seek(ed.pos - x),
            Key::End | Key::Byte(5) => ed.seek(ed.pos - x + width - 1),
            Key::PageDown => ed.seek(ed.pos + width * (rows - 1)),
            Key::PageUp => ed.seek(ed.pos.saturating_sub(width * (rows - 1))),
            Key::Byte(12) => screen.invalidate(),
            Key::Byte(21) => {
                for (i, b) in std::mem::take(&mut ed.changes) {
                    ed.bytes[i] = b
                }
                ed.bytes.truncate(ed.saved_len);
                ed.seek(ed.pos);
            }
            Key::Backspace => {
                ed.seek(ed.pos.saturating_sub(usize::from(!ed.low)));
                if ed.pos >= ed.saved_len {
                    ed.bytes.truncate(ed.pos);
                    ed.changes.split_off(&ed.pos);
                } else if let Some(b) = ed.changes.remove(&ed.pos) {
                    ed.bytes[ed.pos] = b
                }
            }
            Key::Byte(_) if readonly => dialog = Some(Dialog::Notice("File is read-only")),
            Key::Byte(17) => quote = true,
            Key::Byte(b) if ed.ascii => {
                ed.put(b);
                ed.seek(ed.pos + 1)
            }
            Key::Byte(b) if b.is_ascii_hexdigit() => {
                let n = (b as char).to_digit(16).unwrap() as u8;
                let byte = ed.bytes.get(ed.pos).copied().unwrap_or(0);
                if ed.low {
                    ed.put((byte & 240) | n);
                    ed.seek(ed.pos + 1)
                } else {
                    ed.put(byte & 15 | n << 4);
                    ed.low = true
                }
            }
            _ => screen.bell(),
        }
    }
    Ok(())
}
fn run(argv: impl Iterator<Item = OsString>) -> io::Result<()> {
    let mut args = argv.skip(1);
    let mut file = args.next();
    match file.as_deref().map(|s| s.as_encoded_bytes()) {
        Some(b"--help" | b"-h") => {
            println!("Usage: hexedit FILE\nUse arrows to move, Tab to switch columns, / to search, F2 to write, and Ctrl-X to quit. Ctrl-C discards unsaved edits.");
            return Ok(());
        }
        Some(b"--version" | b"-V") => {
            println!("hexedit {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        Some(b"--") => file = args.next(),
        _ => (),
    }
    let path = file
        .filter(|_| args.next().is_none())
        .ok_or_else(|| io::Error::other("expected one file"))?;
    let (f, ro) = match File::options().read(true).write(true).open(&path) {
        Ok(f) => (f, false),
        Err(_) => (File::open(&path)?, true),
    };
    if !f.metadata()?.is_file() {
        return Err(io::Error::other("expected a regular file"));
    }
    session(f, path.as_encoded_bytes(), ro)
}
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    match run(argv) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("hexedit: {e}");
            ExitCode::FAILURE
        }
    }
}
#[cfg(test)]
mod tests;
