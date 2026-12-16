//! stdbuf(1) exports canonical decimal byte counts or L. Keep ordinary
//! streams on their existing paths when the caller makes no request.
use std::{
    fs::File,
    io::{self, BufRead, BufWriter, LineWriter, Read, Write},
    os::fd::AsFd,
    sync::{Arc, Mutex, OnceLock},
};

fn size(value: &str) -> Option<usize> {
    value.parse().ok().filter(|&n| n <= isize::MAX as usize)
}

pub enum Output<W: Write> {
    Block(BufWriter<W>),
    Line(LineWriter<W>),
}
impl<W: Write> Output<W> {
    pub fn stdout(sink: W) -> Self {
        Self::new(sink, "_STDBUF_O", false)
    }
    fn new(sink: W, key: &str, unbuffered: bool) -> Self {
        let mode = std::env::var(key).unwrap_or_default();
        if mode == "L" {
            return Self::Line(LineWriter::new(sink));
        }
        Self::Block(match size(&mode) {
            Some(n) => BufWriter::with_capacity(n, sink),
            None if unbuffered => BufWriter::with_capacity(0, sink),
            None => BufWriter::new(sink),
        })
    }
}
impl<W: Write> Write for Output<W> {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        match self {
            Self::Block(w) => w.write(b),
            Self::Line(w) => w.write(b),
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Block(w) => w.flush(),
            Self::Line(w) => w.flush(),
        }
    }
}
pub fn stderr() -> io::Result<Output<io::StderrLock<'static>>> {
    Ok(Output::new(bu_sys::stderr()?, "_STDBUF_E", true))
}
pub fn standard_output<W: Write>(
    sink: W,
    f: impl FnOnce(&mut Output<W>) -> io::Result<()>,
) -> io::Result<()> {
    let _lock = io::stdout().lock();
    let mut out = Output::stdout(sink);
    let result = f(&mut out).and(out.flush());
    if let Output::Block(w) = out {
        let _ = w.into_parts();
    }
    result
}
pub fn stdout(f: impl FnOnce(&mut Output<bu_sys::Stdout>) -> io::Result<()>) -> io::Result<()> {
    standard_output(bu_sys::Stdout, f)
}

// Multiple "-" operands can be alive together. Share the descriptor and
// read cursor. Each fill_buf borrower retains the backing block until consume.
struct Input {
    file: File,
    block: Arc<[u8]>,
    start: usize,
    end: usize,
}
static INPUT: OnceLock<Mutex<Input>> = OnceLock::new();
struct Reader {
    input: &'static Mutex<Input>,
    view: Option<Arc<[u8]>>,
}
impl BufRead for Reader {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        self.view = None;
        let mut guard = self.input.lock().unwrap();
        let Input {
            file,
            block,
            start,
            end,
        } = &mut *guard;
        if start == end {
            *end = file.read(Arc::make_mut(block))?;
            *start = 0;
        }
        Ok(&self.view.insert(block.clone())[*start..*end])
    }
    fn consume(&mut self, n: usize) {
        let mut input = self.input.lock().unwrap();
        input.start = (input.start + n).min(input.end);
        self.view = None;
    }
}
impl Read for Reader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        self.view = None;
        let mut input = self.input.lock().unwrap();
        if input.start == input.end && buf.len() >= input.block.len() {
            return input.file.read(buf);
        }
        drop(input);
        let n = self.fill_buf()?.read(buf)?;
        self.consume(n);
        Ok(n)
    }
}
pub fn stdin() -> io::Result<Box<dyn BufRead>> {
    let lock = bu_sys::stdin()?;
    let Some(n) = std::env::var("_STDBUF_I").ok().and_then(|v| size(&v)) else {
        return Ok(Box::new(lock));
    };
    if INPUT.get().is_none() {
        let file = File::from(lock.as_fd().try_clone_to_owned()?);
        let _ = INPUT.set(Mutex::new(Input {
            file,
            block: vec![0; n.max(1)].into(),
            start: 0,
            end: 0,
        }));
    }
    Ok(Box::new(Reader {
        input: INPUT.get().unwrap(),
        view: None,
    }))
}
