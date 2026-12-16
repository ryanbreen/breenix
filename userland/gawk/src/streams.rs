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
    buf: String,
    start: usize,
    eof: bool,
    pending: Vec<u8>,
}

impl Reader {
    pub(super) fn open(path: &str) -> Res<Self> {
        let name = if path == "/dev/stdin" { "-" } else { path };
        Ok(Self::new(bu_io::input(name.as_ref())?))
    }
    fn new(source: Box<dyn BufRead>) -> Self {
        Self {
            source,
            buf: String::new(),
            start: 0,
            eof: false,
            pending: Vec::new(),
        }
    }
    fn refill(&mut self, bytes: bool) -> Res<()> {
        if self.start > 0 {
            // Keep the preceding scalar for ^ and word assertions.
            let keep = self.buf[..self.start]
                .chars()
                .next_back()
                .unwrap()
                .len_utf8();
            self.buf.drain(..self.start - keep);
            self.start = keep;
        }
        // A prompt may have no newline when getline blocks on a tty.
        if io::stdout().is_terminal() {
            io::stdout().flush()?;
        }
        let chunk = self.source.fill_buf()?;
        self.eof = chunk.is_empty();
        if bytes {
            self.buf.extend(chunk.iter().copied().map(char::from));
        } else {
            // A buffer boundary may split the final UTF-8 scalar.
            self.pending.extend_from_slice(chunk);
            let mut n = self.pending.len();
            if !self.eof {
                if let Err(e) = std::str::from_utf8(&self.pending) {
                    if e.error_len().is_none() {
                        n = e.valid_up_to()
                    }
                }
            }
            self.buf
                .push_str(&String::from_utf8_lossy(&self.pending[..n]));
            self.pending.drain(..n);
        }
        let n = chunk.len();
        self.source.consume(n);
        Ok(())
    }
    pub(super) fn next(&mut self, vm: &Vm) -> Res<Option<(String, String)>> {
        let rs = vm.get("RS").text();
        let csv = vm.cfg.csv;
        let paragraph = !csv && rs.is_empty();
        let regex = if !csv && !vm.cfg.traditional && rs.chars().nth(1).is_some() {
            Some(vm.regex(&rs)?)
        } else {
            None
        };
        let mut paragraph_end = None;
        let (mut scanned, mut quoted, mut field_start) = (0, false, true);
        loop {
            if paragraph {
                self.start = self.buf.len() - self.buf[self.start..].trim_start_matches('\n').len();
            }
            let text = &self.buf[self.start..];
            let sep = if csv {
                csv_end(text, &mut scanned, &mut quoted, &mut field_start, self.eof)
                    .map(|i| i..i + 1)
            } else if paragraph {
                // A newline pair can straddle a refill. Once found, only
                // extend RT over newly arrived newlines.
                if paragraph_end.is_none() {
                    paragraph_end = text[scanned..].find("\n\n").map(|i| scanned + i);
                    scanned = paragraph_end
                        .unwrap_or_else(|| text.len() - usize::from(text.ends_with('\n')));
                }
                paragraph_end.map(|start| {
                    scanned = text.len() - text[scanned..].trim_start_matches('\n').len();
                    start..scanned
                })
            } else if let Some(rx) = &regex {
                let (span, live) = rx
                    .separator_at(&self.buf, self.start + scanned)
                    .map_err(|e| e.to_string())?;
                scanned = live - self.start;
                span.filter(|m| self.eof || m.start < live)
                    .map(|m| m.start - self.start..m.end - self.start)
            } else {
                let ch = rs.chars().next().unwrap_or('\n');
                let found = text[scanned..].find(ch).map(|i| scanned + i);
                scanned = text.len();
                found.map(|i| i..i + ch.len_utf8())
            };
            // A variable-length separator can continue in the next buffer.
            if let Some(span) =
                sep.filter(|s| self.eof || s.end < text.len() || (!paragraph && regex.is_none()))
            {
                let data = &text[..span.start];
                let record = if csv {
                    data.strip_suffix('\r')
                        .unwrap_or(data)
                        .replace("\r\n", "\n")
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
                    text.trim_end_matches('\n').to_owned()
                } else if csv {
                    text.replace("\r\n", "\n")
                } else {
                    text.to_owned()
                };
                return Ok(Some((record, String::new())));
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

fn csv_end(
    text: &str,
    scanned: &mut usize,
    quoted: &mut bool,
    field_start: &mut bool,
    eof: bool,
) -> Option<usize> {
    let bytes = text.as_bytes();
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
    path: String,
    input: Option<Reader>,
    output: Option<Box<dyn Write>>,
    child: Option<Child>,
}
fn shell(cmd: &str) -> Command {
    let mut sh = Command::new("/bin/sh");
    sh.arg("-c").arg(cmd);
    sh
}
impl Channel {
    fn open(kind: &'static str, path: &str, append: bool) -> Res<Self> {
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
                    "/dev/stdout" | "/dev/fd/1" => return Ok(channel),
                    "/dev/stderr" => Box::new(io::stderr()),
                    _ => Box::new(io::BufWriter::new(
                        OpenOptions::new()
                            .create(true)
                            .write(true)
                            .append(append)
                            .truncate(!append)
                            .open(path)?,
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
    fn close(&mut self, direction: &str) -> Res<i32> {
        if direction != "to" {
            self.input.take();
        }
        let result = if direction != "from" {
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
    fn channel(&mut self, kind: &'static str, path: &str, append: bool) -> Res<&mut Channel> {
        if let Some(i) = self
            .open
            .iter()
            .position(|c| c.kind == kind && c.path == path)
        {
            return Ok(&mut self.open[i]);
        }
        if kind.starts_with('|') {
            self.flush("/dev/stdout")?;
        }
        self.open.push(Channel::open(kind, path, append)?);
        Ok(self.open.last_mut().unwrap())
    }
    pub(super) fn reader(&mut self, op: &str, path: &str) -> Res<&mut Reader> {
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
    pub(super) fn output(
        &mut self,
        dest: Option<(&str, &str)>,
        text: &str,
        bytes: bool,
    ) -> Res<()> {
        let raw;
        let data = if bytes {
            raw = text.chars().map(|c| c as u8).collect::<Vec<_>>();
            &raw[..]
        } else {
            text.as_bytes()
        };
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
                if io::stdout().is_terminal() {
                    Box::new(io::stdout())
                } else {
                    Box::new(io::BufWriter::new(bu_sys::Stdout))
                }
            })
            .write_all(data)?;
        Ok(())
    }
    pub(super) fn close(&mut self, path: &str, direction: &str) -> Res<i32> {
        if !matches!(direction, "" | "to" | "from") {
            return Err("close: expected to or from".into());
        }
        // Explicit close publishes a heading before a child emits its results.
        if self
            .open
            .iter()
            .any(|c| c.path == path && (c.child.is_some() || c.kind == ">" && c.output.is_none()))
        {
            self.flush("/dev/stdout")?;
        }
        let mut status = -1;
        let mut i = 0;
        while i < self.open.len() {
            let c = &mut self.open[i];
            if c.path == path {
                status = c.close(if c.kind == "|&" { direction } else { "" })?;
                if c.input.is_none() && c.output.is_none() {
                    self.open.remove(i);
                    continue;
                }
            }
            i += 1;
        }
        Ok(status)
    }
    pub(super) fn flush(&mut self, path: &str) -> Res<i32> {
        let mut found =
            path.is_empty() || matches!(path, "/dev/stdout" | "/dev/fd/1" | "/dev/stderr");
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
    pub(super) fn system(&mut self, cmd: &str) -> Res<i32> {
        self.flush("")?;
        if cmd.is_empty() {
            return Ok(0);
        }
        Ok(shell(cmd).status()?.code().unwrap_or(-1))
    }
    pub(super) fn finish(&mut self) -> Res<()> {
        let mut result = Ok(());
        for mut c in self.open.drain(..) {
            result = result.and(c.close("").map(|_| ()));
        }
        result.and(self.flush("").map(|_| ()))
    }
}
