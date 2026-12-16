//! Each open input owns its read-ahead so a change to RS between records
//! also affects data already read from a file or coprocess.
use super::*;
use std::{
    fs::OpenOptions,
    io::{self, BufRead, BufReader, IsTerminal, Write},
    process::{Child, Command, Stdio},
};

pub(super) struct Reader {
    source: Box<dyn BufRead>,
    buf: Vec<u8>,
    start: usize,
    eof: bool,
    pending: Vec<u8>,
}

impl Reader {
    pub(super) fn open(path: &[u8]) -> Res<Self> {
        let name = if path == b"/dev/stdin" { b"-" } else { path };
        Ok(Self::new(
            bu_io::input(OsStr::from_bytes(name)).map_err(|e| bu_diag::file_error(&e))?,
        ))
    }
    fn new(source: Box<dyn BufRead>) -> Self {
        Self {
            source,
            buf: Vec::new(),
            start: 0,
            eof: false,
            pending: Vec::new(),
        }
    }
    fn refill(&mut self, bytes: bool) -> Res<()> {
        if self.start > 0 {
            // Keep the preceding scalar for ^ and word assertions.
            let keep = if bytes {
                1
            } else {
                self.buf[..self.start].units().next_back().unwrap().width()
            };
            self.buf.drain(..self.start - keep);
            self.start = keep;
        }
        // A prompt may have no newline when getline blocks on a tty.
        if io::stdout().is_terminal() {
            io::stdout().flush()?;
        }
        let chunk = self.source.fill_buf()?;
        self.eof = chunk.is_empty();
        self.buf.append(&mut self.pending);
        self.buf.extend_from_slice(chunk);
        // Only a trailing, incomplete UTF-8 sequence can change on refill.
        // Earlier malformed bytes must not hide that suffix.
        if !self.eof && !bytes {
            let start = self.buf.len().saturating_sub(3);
            if let Some(i) = self.buf[start..].iter().rposition(|b| b & 0xc0 != 0x80) {
                let tail = start + i;
                if std::str::from_utf8(&self.buf[tail..]).is_err_and(|e| e.error_len().is_none()) {
                    self.pending.extend(self.buf.drain(tail..));
                }
            }
        }
        let n = chunk.len();
        self.source.consume(n);
        Ok(())
    }
    pub(super) fn next(&mut self, vm: &Vm) -> Res<Option<(Vec<u8>, Vec<u8>)>> {
        let rs = vm.get("RS").text();
        let csv = vm.cfg.csv;
        let paragraph = !csv && rs.is_empty();
        let regex = if !csv && !vm.cfg.traditional && units(&rs, vm.cfg.bytes).nth(1).is_some() {
            Some(vm.regex(&rs)?)
        } else {
            None
        };
        let mut paragraph_end = None;
        let (mut scanned, mut quoted, mut field_start) = (0, false, true);
        loop {
            if paragraph {
                self.start += skip_newlines(&self.buf[self.start..]);
            }
            let text = &self.buf[self.start..];
            let sep = if csv {
                csv_end(text, &mut scanned, &mut quoted, &mut field_start, self.eof)
                    .map(|i| i..i + 1)
            } else if paragraph {
                // A newline pair can straddle a refill. Once found, only
                // extend RT over newly arrived newlines.
                if paragraph_end.is_none() {
                    paragraph_end = text[scanned..]
                        .windows(2)
                        .position(|w| w == b"\n\n")
                        .map(|i| scanned + i);
                    scanned = paragraph_end
                        .unwrap_or_else(|| text.len() - usize::from(text.ends_with(b"\n")));
                }
                paragraph_end.map(|start| {
                    scanned += skip_newlines(&text[scanned..]);
                    start..scanned
                })
            } else if let Some(rx) = &regex {
                // In -b mode project only the unscanned suffix, retaining
                // one preceding byte for anchor and word assertions.
                let from = self.start + scanned;
                let base = if vm.cfg.bytes {
                    from.saturating_sub(1)
                } else {
                    0
                };
                let subject = Subject::new(&self.buf[base..], vm.cfg.bytes);
                let (span, live) = rx
                    .separator_at_bytes(&subject.text, subject.start(from - base))
                    .map_err(|e| e.to_string())?;
                scanned = base + subject.original(live) - self.start;
                span.filter(|m| self.eof || m.start < live)
                    .map(|m| subject.span(m))
                    .map(|m| base + m.start - self.start..base + m.end - self.start)
            } else {
                let width = units(&rs, vm.cfg.bytes).next().unwrap().width();
                let pos = text[scanned..]
                    .windows(width)
                    .enumerate()
                    .find(|(i, w)| {
                        *w == &rs[..width]
                            && (vm.cfg.bytes
                                || text.is_boundary(scanned + *i)
                                    && text.is_boundary(scanned + *i + width))
                    })
                    .map(|(i, _)| scanned + i);
                scanned = text.len();
                pos.map(|i| i..i + width)
            };
            // A variable-length separator can continue in the next buffer.
            if let Some(span) =
                sep.filter(|s| self.eof || s.end < text.len() || (!paragraph && regex.is_none()))
            {
                let data = &text[..span.start];
                let record = if csv {
                    csv_record(data.strip_suffix(b"\r").unwrap_or(data))
                } else {
                    data.to_owned()
                };
                let rt = text[span.clone()].to_owned();
                self.start += span.end;
                return Ok(Some((record, rt)));
            }
            if self.eof {
                if text.is_empty() {
                    return Ok(None);
                }
                self.start = self.buf.len();
                let record = if paragraph {
                    text[..text.len() - text.iter().rev().take_while(|&&b| b == b'\n').count()]
                        .to_vec()
                } else if csv {
                    csv_record(text)
                } else {
                    text.to_owned()
                };
                let rt = if paragraph {
                    text[record.len()..].to_vec()
                } else {
                    Vec::new()
                };
                return Ok(Some((record, rt)));
            }
            self.refill(vm.cfg.bytes)?;
        }
    }
}

#[test]
fn earlier_separator_can_win_after_refill() {
    let mut vm = Vm::new(Default::default(), Program::default());
    vm.set("RS", Str("abcde|b".into()));
    let mut r = Reader::new(Box::new(BufReader::with_capacity(4, &b"xabcde!"[..])));
    assert_eq!(r.next(&vm).unwrap(), Some(("x".into(), "abcde".into())));
}

#[test]
fn malformed_byte_before_split_separator() {
    let mut vm = Vm::new(Default::default(), Program::default());
    vm.set("RS", Str("é+".into()));
    let mut reader = Reader::new(Box::new(BufReader::with_capacity(
        2,
        &b"\xff\xc3\xa9\xc3\xa9!\xe2\x82"[..],
    )));
    assert_eq!(reader.next(&vm).unwrap(), Some((vec![0xff], "éé".into())));
    assert_eq!(
        reader.next(&vm).unwrap(),
        Some((b"!\xe2\x82".to_vec(), Vec::new()))
    );
}

fn skip_newlines(s: &[u8]) -> usize {
    s.iter().take_while(|&&b| b == b'\n').count()
}
fn csv_record(s: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len());
    for &b in s {
        if b == b'\n' && out.last() == Some(&b'\r') {
            out.pop();
        }
        out.push(b);
    }
    out
}
fn csv_end(
    bytes: &[u8],
    scanned: &mut usize,
    quoted: &mut bool,
    field_start: &mut bool,
    eof: bool,
) -> Option<usize> {
    while let Some(&b) = bytes.get(*scanned) {
        match b {
            // A doubled quote can straddle the next refill.
            b'"' if *quoted && *scanned + 1 == bytes.len() && !eof => break,
            b'"' if *quoted && bytes.get(*scanned + 1) == Some(&b'"') => *scanned += 1,
            b'"' if *field_start || *quoted => *quoted = !*quoted,
            b'\n' if !*quoted => return Some(*scanned),
            _ => {}
        }
        *field_start = b == b',' && !*quoted;
        *scanned += 1;
    }
    None
}

#[derive(Default)]
pub(super) struct Streams {
    open: Vec<Channel>,
    stdout: Option<Box<dyn Write>>,
}
struct Channel {
    kind: &'static str,
    path: Vec<u8>,
    input: Option<Reader>,
    output: Option<Box<dyn Write>>,
    child: Option<Child>,
}
fn shell(cmd: &[u8]) -> Command {
    let mut sh = Command::new("/bin/sh");
    sh.arg("-c").arg(OsStr::from_bytes(cmd));
    sh
}
impl Channel {
    fn open(kind: &'static str, path: &[u8], append: bool) -> Res<Self> {
        let mut channel = Self {
            kind,
            path: path.to_owned(),
            input: None,
            output: None,
            child: None,
        };
        match kind {
            "<" => channel.input = Some(Reader::open(path)?),
            ">" => {
                channel.output = Some(match path {
                    // Track close() by path, but share the ordinary stdout writer.
                    b"-" | b"/dev/stdout" | b"/dev/fd/1" => return Ok(channel),
                    b"/dev/stderr" => Box::new(io::stderr()),
                    _ => Box::new(io::BufWriter::new(
                        OpenOptions::new()
                            .create(true)
                            .write(true)
                            .append(append)
                            .truncate(!append)
                            .open(OsStr::from_bytes(path))?,
                    )),
                });
            }
            _ => {
                let mut command = shell(path);
                if kind != "|in" {
                    command.stdin(Stdio::piped());
                }
                if kind != "|out" {
                    command.stdout(Stdio::piped());
                }
                let mut child = command.spawn()?;
                if let Some(input) = child.stdout.take() {
                    channel.input = Some(Reader::new(Box::new(BufReader::new(input))))
                }
                if let Some(output) = child.stdin.take() {
                    channel.output = Some(Box::new(output))
                }
                channel.child = Some(child);
            }
        }
        Ok(channel)
    }
    fn close(&mut self, direction: &[u8]) -> Res<i32> {
        if direction != b"to" {
            self.input.take();
        }
        let result = if direction != b"from" {
            self.output.take().map(|mut writer| writer.flush())
        } else {
            None
        };
        let status = if self.input.is_none() && self.output.is_none() {
            self.child
                .take()
                .map(|mut child| child.wait())
                .transpose()?
                .map_or(0, |s| s.code().unwrap_or(-1))
        } else {
            0
        };
        result.transpose()?;
        Ok(status)
    }
}

impl Streams {
    fn channel(&mut self, kind: &'static str, path: &[u8], append: bool) -> Res<&mut Channel> {
        if let Some(i) = self
            .open
            .iter()
            .position(|c| c.kind == kind && c.path == path)
        {
            return Ok(&mut self.open[i]);
        }
        if kind.starts_with('|') {
            self.flush(b"/dev/stdout")?;
        }
        self.open.push(Channel::open(kind, path, append)?);
        Ok(self.open.last_mut().unwrap())
    }
    pub(super) fn reader(&mut self, op: &str, path: &[u8]) -> Res<&mut Reader> {
        let kind = match op {
            "|" => "|in",
            "|&" => "|&",
            _ => "<",
        };
        self.channel(kind, path, false)?
            .input
            .as_mut()
            .ok_or_else(|| "input end already closed".into())
    }
    pub(super) fn output(&mut self, dest: Option<(&str, &[u8])>, data: &[u8]) -> Res<()> {
        if let Some((op, path)) = dest {
            let kind = match op {
                "|" => "|out",
                "|&" => "|&",
                _ => ">",
            };
            let c = self.channel(kind, path, op == ">>")?;
            if let Some(out) = &mut c.output {
                out.write_all(data)?;
                return Ok(());
            }
            if kind != ">" {
                return Err("output end already closed".into());
            }
        }
        // Implicit close at exit drains pipes before buffered stdout.
        self.stdout
            .get_or_insert_with(|| {
                if io::stdout().is_terminal() && std::env::var_os("_STDBUF_O").is_none() {
                    Box::new(io::stdout())
                } else {
                    Box::new(bu_io::Output::stdout(bu_sys::Stdout))
                }
            })
            .write_all(data)?;
        Ok(())
    }
    pub(super) fn close(&mut self, path: &[u8], direction: &[u8]) -> Res<i32> {
        if !matches!(direction, b"" | b"to" | b"from") {
            return Err("close: expected to or from".into());
        }
        // Explicit close publishes a heading before a child emits its results.
        if self
            .open
            .iter()
            .any(|c| c.path == path && (c.child.is_some() || c.kind == ">" && c.output.is_none()))
        {
            self.flush(b"/dev/stdout")?;
        }
        let mut status = -1;
        let mut i = 0;
        while i < self.open.len() {
            let c = &mut self.open[i];
            if c.path == path {
                status = c.close(if c.kind == "|&" { direction } else { b"" })?;
                if c.input.is_none() && c.output.is_none() {
                    self.open.remove(i);
                    continue;
                }
            }
            i += 1;
        }
        Ok(status)
    }
    pub(super) fn flush(&mut self, path: &[u8]) -> Res<i32> {
        let mut found =
            path.is_empty() || matches!(path, b"/dev/stdout" | b"/dev/fd/1" | b"/dev/stderr");
        if found {
            if let Some(out) = &mut self.stdout {
                out.flush()?
            }
            io::stderr().flush()?
        }
        for c in &mut self.open {
            if path.is_empty() || c.path == path {
                if let Some(out) = &mut c.output {
                    out.flush()?;
                    found = true
                }
            }
        }
        Ok(if found { 0 } else { -1 })
    }
    pub(super) fn system(&mut self, cmd: &[u8]) -> Res<i32> {
        self.flush(b"")?;
        if cmd.is_empty() {
            return Ok(0);
        }
        use std::os::unix::process::ExitStatusExt;
        let status = shell(cmd).status()?;
        Ok(status
            .code()
            .unwrap_or_else(|| status.signal().map_or(-1, |sig| 256 + sig)))
    }
    pub(super) fn finish(&mut self) -> Res<()> {
        let mut result = Ok(());
        for mut c in self.open.drain(..) {
            result = result.and(c.close(b"").map(|_| ()));
        }
        result.and(self.flush(b"").map(|_| ()))
    }
}
