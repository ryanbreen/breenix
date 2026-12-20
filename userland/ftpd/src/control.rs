//! RFC 959 §§4.1.3 and 5.2, RFC 1123 §4.1.2.12. Keep control parsing
//! incremental so a partial command cannot block a data transfer.
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    net::TcpStream,
    os::fd::AsFd,
    time::Instant,
};

pub(crate) fn remaining(deadline: Instant) -> io::Result<std::time::Duration> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|d| !d.is_zero())
        .ok_or(io::ErrorKind::TimedOut.into())
}

#[derive(Default)]
enum Telnet {
    #[default]
    Text,
    Command,
    Option(u8),
    Sub,
    SubCommand,
}

#[derive(Default)]
struct Decoder {
    state: Telnet,
    count: usize,
    interrupted: bool,
    // Complete lines retained during a transfer precede the current line.
    start: usize,
}

impl Decoder {
    fn feed(&mut self, b: u8, bytes: &mut Vec<u8>, mut stream: &TcpStream) -> io::Result<bool> {
        use Telnet::*;
        const IAC: u8 = 255;
        self.count += 1;
        if self.count > 4096 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        match std::mem::take(&mut self.state) {
            Text if b == IAC => self.state = Command,
            // Some peers send the second IAC itself as the urgent byte.
            Text if self.interrupted && b == 242 => self.interrupted = false,
            Command if (251..=254).contains(&b) => self.state = Option(b),
            Option(253) => stream.write_all(&[IAC, 252, b])?,
            Option(251) => stream.write_all(&[IAC, 254, b])?,
            Option(_) => (),
            Command if b == 250 => self.state = Sub,
            Sub if b == IAC => self.state = SubCommand,
            Sub => self.state = Sub,
            SubCommand if b != 240 => self.state = Sub,
            SubCommand => (),
            Command if b == 244 => {
                bytes.truncate(self.start);
                self.interrupted = true;
            }
            Command if (236..IAC).contains(&b) => self.interrupted = false,
            state => {
                // TCP can deliver DM out of band after IP. Keep the first
                // command byte in that case. IAC IAC encodes a literal IAC.
                if matches!(state, Command) && b != IAC && !self.interrupted {
                    bytes.push(IAC);
                }
                self.interrupted = false;
                if b == b'\n' {
                    self.count = 0;
                    if bytes.last() == Some(&b'\r') {
                        bytes.pop();
                    }
                    let line = &bytes[self.start..];
                    if line.contains(&0) || line.contains(&b'\r') {
                        return Err(io::ErrorKind::InvalidData.into());
                    }
                    return Ok(true);
                }
                bytes.push(b);
            }
        }
        Ok(false)
    }

    fn chunk(&mut self, input: &mut BufReader<TcpStream>, bytes: &mut Vec<u8>) -> io::Result<bool> {
        if input.fill_buf()?.is_empty() {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        while let Some(&b) = input.buffer().first() {
            input.consume(1);
            if self.feed(b, bytes, input.get_ref())? {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

pub(crate) fn login_line(
    input: &mut BufReader<TcpStream>,
    bytes: &mut Vec<u8>,
    deadline: Instant,
) -> io::Result<bool> {
    let mut decoder = Decoder::default();
    bytes.clear();
    loop {
        let left = remaining(deadline)?;
        if input.buffer().is_empty() && !bu_inet::ready(input.get_ref(), false, Some(left))?.0 {
            return Err(io::ErrorKind::TimedOut.into());
        }
        match decoder.chunk(input, bytes) {
            Ok(false) => continue,
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(false),
            result => return result,
        }
    }
}

pub(super) struct Control {
    pub input: BufReader<TcpStream>,
    decoder: Decoder,
    bytes: Vec<u8>,
    pub failed: bool,
}

impl Control {
    pub fn new(input: BufReader<TcpStream>) -> Self {
        Self {
            input,
            decoder: Decoder::default(),
            bytes: Vec::new(),
            failed: false,
        }
    }
    pub fn next(&mut self) -> io::Result<Option<Vec<u8>>> {
        if self.decoder.start != 0 {
            let end = self.bytes.iter().position(|&b| b == b'\n').unwrap();
            let line = self.bytes[..end].to_vec();
            self.bytes.drain(..=end);
            self.decoder.start -= end + 1;
            return Ok(Some(line));
        }
        loop {
            match self.decoder.chunk(&mut self.input, &mut self.bytes) {
                Ok(true) => return Ok(Some(std::mem::take(&mut self.bytes))),
                Ok(false) => (),
                Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
                Err(e) => return Err(e),
            }
        }
    }
    pub fn reply(&self, bytes: &[u8]) -> io::Result<()> {
        // RFC 3659 §2.2. Quote IAC on the control connection only.
        let mut stream = self.input.get_ref();
        for part in bytes.split_inclusive(|&b| b == 255) {
            stream.write_all(part)?;
            if part.last() == Some(&255) {
                stream.write_all(&[255])?
            }
        }
        Ok(())
    }
}

pub(super) struct Data<'a> {
    pub socket: TcpStream,
    pub control: &'a mut Control,
    pub aborted: bool,
    pub count: u64,
}

impl Data<'_> {
    fn command(&mut self) -> io::Result<()> {
        let ctl = &mut self.control;
        if !ctl.decoder.chunk(&mut ctl.input, &mut ctl.bytes)? {
            return Ok(());
        }
        let mut stream = ctl.input.get_ref();
        let line = &ctl.bytes[ctl.decoder.start..];
        if line.eq_ignore_ascii_case(b"ABOR") {
            self.aborted = true;
        } else if line.eq_ignore_ascii_case(b"STAT") {
            write!(stream, "213 {} bytes transferred\r\n", self.count)?;
        } else if ctl.bytes.len() < ctl.input.capacity() {
            // RFC 959 §4.1.1. Deliver QUIT and other ordinary commands
            // after the transfer result, retaining at most one buffer.
            ctl.bytes.push(b'\n');
            ctl.decoder.start = ctl.bytes.len();
        } else {
            stream.write_all(b"503 Transfer in progress\r\n")?;
        }
        ctl.bytes.truncate(ctl.decoder.start);
        Ok(())
    }

    fn perform(
        &mut self,
        writing: bool,
        mut op: impl FnMut(&mut TcpStream) -> io::Result<usize>,
    ) -> io::Result<usize> {
        let deadline = Instant::now() + super::BLOCK;
        loop {
            if self.aborted || self.control.failed {
                return Err(io::ErrorKind::ConnectionAborted.into());
            }
            let left = remaining(deadline)?;
            let input = &self.control.input;
            if !input.buffer().is_empty()
                || bu_inet::ready(input.get_ref(), false, Some(std::time::Duration::ZERO))?.0
            {
                if let Err(e) = self.command() {
                    self.control.failed = true;
                    return Err(e);
                }
                if self.aborted {
                    return Err(io::ErrorKind::ConnectionAborted.into());
                }
            }
            match op(&mut self.socket) {
                Ok(n) => {
                    self.count += n as u64;
                    return Ok(n);
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => (),
                Err(e) => return Err(e),
            }
            let input = &self.control.input;
            if input.buffer().is_empty() {
                wait(&self.socket, input.get_ref(), writing, left)?;
            }
        }
    }
}

fn wait(
    data: &TcpStream,
    control: &TcpStream,
    writing: bool,
    left: std::time::Duration,
) -> io::Result<()> {
    #[cfg(not(target_os = "breenix"))]
    {
        let (read, write, cmd) = bu_sys::terminal::poll_terminal(
            data.as_fd(),
            Some(control.as_fd()),
            writing,
            left.as_millis() as i32 + 1,
        )?;
        if writing && read && !write && !cmd {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
    }
    #[cfg(target_os = "breenix")]
    {
        use libbreenix::{
            error::Error,
            io::{
                poll_events::{POLLIN, POLLOUT},
                poll_ns, PollFd,
            },
            Fd,
        };
        use std::os::fd::AsRawFd;
        let fd = |s: &TcpStream| Fd::from_raw(s.as_fd().as_raw_fd() as u64);
        let mut fds = [
            PollFd::new(fd(data), if writing { POLLOUT } else { POLLIN }),
            PollFd::new(fd(control), POLLIN),
        ];
        poll_ns(&mut fds, Some(left.as_nanos() as u64))
            .map_err(|Error::Os(e)| io::Error::from_raw_os_error(e as i32))?;
    }
    Ok(())
}

impl Read for Data<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.perform(false, |s| s.read(buf))
    }
}
impl Write for Data<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.perform(true, |s| s.write(buf))
    }
    fn flush(&mut self) -> io::Result<()> {
        self.socket.flush()
    }
}
