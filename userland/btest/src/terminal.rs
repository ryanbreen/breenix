//! Shared by the guest supervisor and the static Linux bcapture driver.
use bu_case::{Script, Step, MAX_OUTPUT};
use libbreenix::{
    error::Error,
    io::{
        poll_events::{POLLIN, POLLOUT},
        poll_ns, PollFd,
    },
    signal::kill,
    termios::*,
    Errno, Fd,
};
use libvt::TermEmu;
use std::{
    fs::File,
    io::{self, Read, Write},
    os::fd::{AsFd, AsRawFd},
    process::{Child, Command, ExitStatus, Stdio},
    time::Instant,
};

fn fd(file: &impl AsRawFd) -> Fd {
    Fd::from_raw(file.as_raw_fd() as u64)
}
fn os(Error::Os(e): Error) -> io::Error {
    io::Error::from_raw_os_error(e as i32)
}

// Initial PTY attributes from the pinned Linux image (stty -g, termios(3)
// and the libbreenix TCGETS layout). Keep host defaults out of comparisons.
fn initial() -> Termios {
    let mut t = Termios {
        c_iflag: 0x500,
        c_oflag: 5,
        c_cflag: 0xbf,
        c_lflag: 0x8a3b,
        ..Termios::default()
    };
    t.c_cc[..17].copy_from_slice(&[3, 28, 127, 21, 4, 0, 1, 0, 17, 19, 26, 0, 18, 15, 23, 22, 0]);
    t
}

fn settings(master: &File, out: &mut Vec<u8>, phase: &str) -> io::Result<()> {
    let t = bu_sys::tcgetattr(master.as_fd()).map_err(os)?;
    let w = get_winsize(fd(master)).map_err(os)?;
    write!(
        out,
        "{phase} {}x{} {:x}:{:x}:{:x}:{:x}:{}",
        w.ws_row, w.ws_col, t.c_iflag, t.c_oflag, t.c_cflag, t.c_lflag, t.c_line
    )?;
    for c in IoctlTermios::from(t).c_cc {
        write!(out, ":{c:x}")?;
    }
    writeln!(out)
}

fn matches_text(vt: &TermEmu, row: usize, mut col: usize, text: &str) -> bool {
    let (cols, rows) = vt.size();
    for c in text.chars() {
        if row >= rows
            || col >= cols
            || vt.cell(col, row).raw_byte.is_some()
            || vt.cell(col, row).ch != c
        {
            return false;
        }
        col += bu_locale::wcwidth(c).max(1) as usize;
    }
    true
}

fn screen(vt: &TermEmu, colors: bool) -> String {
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

struct Session(Child);
impl Drop for Session {
    fn drop(&mut self) {
        let _ = bu_sys::kill_process_group(self.0.id());
        let _ = self.0.wait();
    }
}

pub fn run(
    command: &mut Command,
    script: &Script,
    deadline: Instant,
    input: Option<&[u8]>,
) -> io::Result<(ExitStatus, Vec<u8>, Vec<u8>)> {
    let (mut master, slave) = bu_sys::process::terminal_pair()?;
    bu_sys::tcsetattr(slave.as_fd(), TCSANOW, &initial()).map_err(os)?;
    bu_sys::nonblocking(master.as_fd())?;
    let mut out = Vec::new();
    settings(&master, &mut out, "before")?;
    let mut pipe = if let Some(bytes) = input {
        let (reader, writer) = io::pipe()?;
        bu_sys::nonblocking(writer.as_fd())?;
        command.stdin(reader);
        Some((writer, bytes))
    } else {
        command.stdin(slave.try_clone()?);
        None
    };
    command.stdout(slave).stderr(Stdio::piped());
    bu_sys::launch::controlling_stdout(command);
    let mut child = Session(command.spawn()?);
    command.stdin(Stdio::null()).stdout(Stdio::null());
    let mut stderr = child.0.stderr.take().unwrap();
    bu_sys::nonblocking(stderr.as_fd())?;
    let mut err = Vec::new();
    let mut vt = TermEmu::new_wide(80, 24);
    let mut index = 0;
    let mut count = 0;
    let mut buffer = [0; 8192];
    let mut closed = false;
    let mut err_closed = false;
    let mut status = None;
    loop {
        let step = &script.steps[index];
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("timeout at {step:?}\n{}", screen(&vt, false)),
            ));
        }
        if !closed {
            match master.read(&mut buffer) {
                Ok(0) => closed = true,
                Ok(n) => {
                    count += n;
                    vt.feed(&buffer[..n]);
                }
                Err(e) if e.raw_os_error() == Some(Errno::EIO as i32) => closed = true,
                Err(e) if transient(&e) => (),
                Err(e) => return Err(e),
            }
        }
        if !err_closed {
            match stderr.read(&mut buffer) {
                Ok(0) => err_closed = true,
                Ok(n) => err.extend_from_slice(&buffer[..n]),
                Err(e) if transient(&e) => (),
                Err(e) => return Err(e),
            }
        }
        if closed {
            vt.finish_utf8();
        }
        if count > MAX_OUTPUT || err.len() > MAX_OUTPUT || out.len() > MAX_OUTPUT {
            return Err(io::Error::other("terminal capture exceeds 1 MiB"));
        }
        if status.is_none() {
            status = child.0.try_wait()?;
        }
        if let Some((writer, bytes)) = &mut pipe {
            match writer.write(bytes) {
                Ok(n) => *bytes = &bytes[n..],
                Err(e) if e.kind() == io::ErrorKind::BrokenPipe => *bytes = &[],
                Err(e) if transient(&e) => (),
                Err(e) => return Err(e),
            }
            if bytes.is_empty() {
                pipe = None;
            }
        }
        if !closed && !vt.replies.is_empty() {
            match master.write(vt.replies.make_contiguous()) {
                Ok(n) => {
                    vt.replies.drain(..n);
                }
                Err(e) if transient(&e) => (),
                Err(e) => return Err(e),
            }
        }
        let done = closed && err_closed && status.is_some();
        if closed && !vt.replies.is_empty() {
            return Err(io::Error::other("terminal closed before input was sent"));
        }
        if vt.replies.is_empty() {
            match step {
                Step::Wait { row, col, text } if matches_text(&vt, *row, *col, text) => {
                    settings(&master, &mut out, "during")?;
                    index += 1;
                    continue;
                }
                Step::Exit if done => {
                    settings(&master, &mut out, "after")?;
                    out.extend_from_slice(screen(&vt, false).as_bytes());
                    if out.len() > MAX_OUTPUT {
                        return Err(io::Error::other("screen too large"));
                    }
                    return Ok((status.unwrap(), out, err));
                }
                Step::Wait { .. } if done => {
                    return Err(io::Error::other(format!(
                        "missed {step:?}\n{}",
                        screen(&vt, false)
                    )))
                }
                Step::Wait { .. } | Step::Exit => (),
                action => {
                    match action {
                        Step::Send(keys) => vt.replies.extend(keys),
                        Step::Resize { rows, cols } => {
                            set_winsize(
                                fd(&master),
                                &Winsize {
                                    ws_row: *rows,
                                    ws_col: *cols,
                                    ..Winsize::default()
                                },
                            )
                            .map_err(os)?;
                            vt.resize(*cols as usize, *rows as usize);
                        }
                        Step::Signal(n) => kill(child.0.id() as i32, *n).map_err(os)?,
                        Step::Screen { colors } => {
                            out.extend_from_slice(screen(&vt, *colors).as_bytes())
                        }
                        _ => unreachable!(),
                    }
                    index += 1;
                    continue;
                }
            }
        }
        if closed && err_closed {
            status = child.0.try_wait()?;
            continue;
        }
        let mut fds = Vec::new();
        if !closed {
            let events = if vt.replies.is_empty() {
                POLLIN
            } else {
                POLLIN | POLLOUT
            };
            fds.push(PollFd::new(fd(&master), events));
        }
        if !err_closed {
            fds.push(PollFd::new(fd(&stderr), POLLIN));
        }
        if let Some((writer, _)) = &pipe {
            fds.push(PollFd::new(fd(writer), POLLOUT));
        }
        let left = deadline.saturating_duration_since(Instant::now());
        match poll_ns(&mut fds, Some(left.as_nanos() as u64)) {
            Ok(_) | Err(Error::Os(Errno::EINTR)) => (),
            Err(e) => return Err(os(e)),
        }
    }
}
fn transient(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
    )
}
