//! Terminal profiles from the navigate and start PTY captures. bu-screen
//! owns signal handling and restores saved attributes when dropped.
use super::{
    input::Source,
    layout::{printable, Page},
    options::Options,
};
use bu_screen::{InputMode, Screen, Terminal};
use bu_sys::termios::{cc, lflag, Termios, TCSANOW};
use std::{
    io::{self, Write},
    os::fd::AsFd,
};

pub(crate) struct Display {
    pub tty: Terminal,
    attrs: Termios,
    screen: Option<Screen<io::Stdout>>,
    more: bool,
    drawn: bool,
}

fn os(libbreenix::error::Error::Os(e): libbreenix::error::Error) -> io::Error {
    io::Error::from_raw_os_error(e as i32)
}

impl Display {
    pub fn new(more: bool) -> io::Result<Self> {
        let mut attrs = bu_sys::tcgetattr(io::stdout().as_fd()).map_err(os)?;
        let tty = Terminal::open_in(InputMode::Prompt)?;
        // more(1) takes commands on the diagnostic terminal. If it has
        // been redirected, leave the line discipline unchanged.
        if !more || bu_sys::isatty(io::stderr().as_fd()) {
            attrs.c_lflag &= !(lflag::ICANON | lflag::ECHO | lflag::ECHONL);
            attrs.c_cc[cc::VMIN] = 1;
            attrs.c_cc[cc::VTIME] = 0;
        }
        if !more {
            // termios(3) TAB3 and VDISCARD, TCGETS values in navigate.out.
            const TAB3: u32 = 0x1800;
            const VDISCARD: usize = 13;
            attrs.c_lflag &= !(lflag::ECHOE | lflag::ECHOK);
            attrs.c_oflag |= TAB3;
            for slot in [cc::VSTART, cc::VSTOP, VDISCARD, cc::VLNEXT] {
                attrs.c_cc[slot] = 0;
            }
        }
        let display = Self {
            tty,
            attrs,
            screen: None,
            more,
            drawn: false,
        };
        display.resume()?;
        Ok(display)
    }
    pub fn resume(&self) -> io::Result<()> {
        if !self.tty.stopping() {
            bu_sys::tcsetattr(io::stdout().as_fd(), TCSANOW, &self.attrs).map_err(os)?;
        }
        Ok(())
    }
    pub fn suspend(&mut self) -> io::Result<()> {
        if let Some(screen) = &mut self.screen {
            screen.suspend(&self.tty, true)?;
        } else {
            bu_sys::process::kill(std::process::id() as i32, bu_sys::signals::SIGSTOP)?;
        }
        self.resume()
    }

    pub fn show(
        &mut self,
        opt: &Options,
        src: &Source,
        page: &Page,
        prompt: &[u8],
        edit: bool,
    ) -> io::Result<()> {
        let (rows, cols) = self.tty.size();
        if !opt.primary && self.screen.is_none() {
            self.screen = Some(Screen::new(io::stdout(), true)?);
        }
        if self.more {
            let mut out = io::stdout().lock();
            if self.drawn {
                out.write_all(b"\r\x1b[K")?;
            }
            // ECMA-48 ED, EL and CUP for more -p / -c.
            if opt.clear {
                out.write_all(b"\x1b[H\x1b[2J")?;
            } else if opt.over {
                out.write_all(b"\x1b[H")?;
            }
            for row in &page.rows {
                out.write_all(row)?;
                if opt.over {
                    out.write_all(b"\x1b[K")?;
                }
                out.write_all(b"\r\n")?;
            }
            if !(opt.quit && page.end && !page.pause) {
                let mut label = b"--More--".to_vec();
                if !src.pipe && src.len > 0 {
                    let percent = page.next.byte as u128 * 100 / src.len as u128;
                    write!(label, "({percent}%)")?;
                }
                if opt.hint {
                    label.extend_from_slice(b"[Press space to continue, 'q' to quit.]");
                }
                out.write_all(b"\x1b[7m")?;
                out.write_all(&label)?;
                out.write_all(b"\x1b[m")?;
            }
            self.drawn = true;
            return out.flush();
        }
        let mut lines = page.rows.clone();
        lines.resize(rows.saturating_sub(1), b"~".to_vec());
        let mut label = printable(prompt);
        let column = bu_screen::columns(&label).saturating_add(1).min(cols);
        if !edit && label != b":" {
            label.splice(..0, b"\x1b[7m".iter().copied());
            label.extend_from_slice(b"\x1b[m");
        }
        lines.push(label);
        if let Some(screen) = &mut self.screen {
            screen.draw(rows, cols, &lines, true)?;
            screen.cursor(rows, column)?;
        } else {
            let mut out = io::stdout().lock();
            if self.drawn {
                write!(out, "\r\x1b[{}A", rows.saturating_sub(1))?;
            }
            for (i, line) in lines.iter().enumerate() {
                if i != 0 {
                    out.write_all(b"\r\n")?;
                }
                out.write_all(line)?;
                out.write_all(b"\x1b[K")?;
            }
            out.flush()?;
        }
        self.drawn = true;
        Ok(())
    }

    pub fn prompt(&mut self, text: &[u8]) -> io::Result<()> {
        // The line editor writes directly over the cached status row.
        if let Some(screen) = &mut self.screen {
            screen.invalidate();
        }
        let mut out = io::stdout().lock();
        out.write_all(b"\r\x1b[K")?;
        out.write_all(&printable(text))?;
        out.flush()
    }
}
impl Drop for Display {
    fn drop(&mut self) {
        if self.drawn && self.screen.is_none() {
            let _ = self.prompt(b"");
        }
    }
}
