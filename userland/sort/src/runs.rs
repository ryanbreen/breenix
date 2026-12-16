use super::Order;
use bu_sys::ScratchFile as Run;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};

struct Reader {
    stream: Box<dyn BufRead>,
    child: Option<Child>,
    line: Option<Vec<u8>>,
}
impl Reader {
    fn next(&mut self, end: u8) -> io::Result<()> {
        let mut line = self.line.take().unwrap_or_default();
        line.clear();
        if self.stream.read_until(end, &mut line)? != 0 {
            if line.last() == Some(&end) {
                line.pop();
            }
            self.line = Some(line);
        } else if let Some(c) = self.child.take() {
            finish(c)?
        }
        Ok(())
    }
}
impl Drop for Reader {
    fn drop(&mut self) {
        if let Some(mut c) = self.child.take() {
            self.stream = Box::new(io::empty());
            let _ = c.wait();
        }
    }
}
fn finish(mut child: Child) -> io::Result<()> {
    if !child.wait()?.success() {
        return Err(io::Error::other("temporary file compressor failed"));
    }
    Ok(())
}

pub struct Storage {
    pub dirs: Vec<PathBuf>,
    pub compressor: Option<std::ffi::OsString>,
    pub fan: usize,
    pub end: u8,
    serial: usize,
    levels: Vec<Vec<Run>>,
}
impl Default for Storage {
    fn default() -> Self {
        Self {
            dirs: vec![],
            compressor: None,
            fan: 8,
            end: b'\n',
            serial: 0,
            levels: vec![],
        }
    }
}
impl Storage {
    fn open(&self, r: &Run) -> io::Result<Reader> {
        let file = File::open(r.path())?;
        let mut reader = if let Some(cmd) = &self.compressor {
            let mut child = Command::new(cmd)
                .arg("-d")
                .stdin(file)
                .stdout(Stdio::piped())
                .spawn()?;
            Reader {
                stream: Box::new(BufReader::new(child.stdout.take().unwrap())),
                child: Some(child),
                line: None,
            }
        } else {
            Reader {
                stream: Box::new(BufReader::new(file)),
                child: None,
                line: None,
            }
        };
        reader.next(self.end)?;
        Ok(reader)
    }
    fn create(&mut self, write: impl FnOnce(&mut dyn Write) -> io::Result<()>) -> io::Result<Run> {
        let dir = &self.dirs[self.serial % self.dirs.len()];
        let mut bytes = [0; 8];
        #[cfg(target_os = "macos")]
        std::io::Read::read_exact(&mut File::open("/dev/urandom")?, &mut bytes)?;
        #[cfg(not(target_os = "macos"))]
        if !matches!(libbreenix::crypto::rand::getrandom_bytes(&mut bytes), Ok(8)) {
            return Err(io::Error::other("cannot obtain random bytes"));
        }
        let path = dir.join(format!(
            "sort-{:016x}-{}",
            u64::from_ne_bytes(bytes),
            self.serial
        ));
        self.serial += 1;
        let (run, f) = Run::create(path)?;
        if let Some(cmd) = &self.compressor {
            let mut child = match Command::new(cmd)
                .stdin(Stdio::piped())
                .stdout(f.try_clone()?)
                .spawn()
            {
                Ok(child) => child,
                Err(e) if e.kind() == io::ErrorKind::NotFound && self.serial == 1 => {
                    eprintln!(
                        "sort: warning: cannot run {}: {}",
                        bu_quote::diagnostic(cmd),
                        bu_diag::file_error(&e)
                    );
                    self.compressor = None;
                    bu_io::buffered(f, |w| write(w))?;
                    return Ok(run);
                }
                Err(e) => return Err(e),
            };
            bu_sys::ignore_sigpipe()?;
            let result = bu_io::buffered(child.stdin.take().unwrap(), |w| write(w));
            let status = finish(child);
            bu_sys::default_sigpipe()?;
            result.map_err(|e| {
                io::Error::other(format!("write failed: {}", bu_diag::file_error(&e)))
            })?;
            status?;
        } else {
            bu_io::buffered(f, |w| write(w))?
        }
        Ok(run)
    }
    fn readers(&self, runs: &[Run]) -> io::Result<Vec<Reader>> {
        runs.iter().map(|r| self.open(r)).collect()
    }
    fn combine(&mut self, runs: Vec<Run>, order: &Order) -> io::Result<Run> {
        let inputs = self.readers(&runs)?;
        let end = self.end;
        self.create(|out| merge(inputs, end, order, out, false))
    }
    // Each level holds fewer than fan adjacent runs. Higher levels are older.
    // Even with a one-byte limit, neither the open set nor the path list grows linearly.
    pub fn spill(
        &mut self,
        rows: &mut Vec<Vec<u8>>,
        order: &Order,
        presorted: bool,
    ) -> io::Result<()> {
        let end = self.end;
        let mut run = self.create(|out| write_rows(rows, order, end, presorted, out, false))?;
        rows.clear();
        for level in 0.. {
            if level == self.levels.len() {
                self.levels.push(vec![])
            }
            self.levels[level].push(run);
            if self.levels[level].len() < self.fan {
                break;
            }
            let full = std::mem::take(&mut self.levels[level]);
            run = self.combine(full, order)?;
        }
        Ok(())
    }
    pub fn spilled(&self) -> bool {
        !self.levels.is_empty()
    }
    pub fn prepare<'a>(
        &mut self,
        order: &'a Order,
    ) -> io::Result<impl FnOnce(&mut dyn Write) -> io::Result<()> + 'a> {
        let mut batch = vec![];
        for run in std::mem::take(&mut self.levels).into_iter().rev().flatten() {
            if batch.len() == self.fan {
                let one = self.combine(batch, order)?;
                batch = vec![one]
            }
            batch.push(run);
        }
        // The open descriptors keep the data alive. Drop the names before
        // writing stdout, where a closed pipe can terminate the process.
        let inputs = self.readers(&batch)?;
        let end = self.end;
        Ok(move |out: &mut dyn Write| merge(inputs, end, order, out, true))
    }
}

fn merge(
    mut readers: Vec<Reader>,
    end: u8,
    order: &Order,
    out: &mut dyn Write,
    final_pass: bool,
) -> io::Result<()> {
    let mut prev = None::<Vec<u8>>;
    loop {
        // min_by returns the first equal element, preserving run order.
        let Some((i, line)) = readers
            .iter()
            .enumerate()
            .filter_map(|(i, r)| r.line.as_ref().map(|l| (i, l)))
            .min_by(|a, b| order.cmp(a.1, b.1))
        else {
            return Ok(());
        };
        if prev.as_ref().is_none_or(|p| !order.cmp(p, line).is_eq()) {
            if final_pass {
                order.emit(out, line, end)?
            } else {
                out.write_all(line)?;
                out.write_all(&[end])?
            }
            if order.unique {
                prev = Some(line.clone())
            }
        }
        readers[i].next(end)?
    }
}
pub fn write_rows(
    rows: &mut Vec<Vec<u8>>,
    order: &Order,
    end: u8,
    presorted: bool,
    out: &mut dyn Write,
    final_pass: bool,
) -> io::Result<()> {
    if !presorted {
        rows.sort_by(|a, b| order.cmp(a, b))
    }
    if order.unique {
        rows.dedup_by(|a, b| order.cmp(a, b).is_eq())
    }
    for line in rows {
        if final_pass {
            order.emit(out, line, end)?
        } else {
            out.write_all(line)?;
            out.write_all(&[end])?
        }
    }
    Ok(())
}
