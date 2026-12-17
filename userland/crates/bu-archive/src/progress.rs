//! GNU tar 1.35 §§3.7–3.8 and Blocking. Count the uncompressed records
//! between the archive buffer and its filter, independent of short I/O.
use super::*;
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

static REQUEST: AtomicBool = AtomicBool::new(false);

extern "C" fn request(_: i32) {
    REQUEST.store(true, Ordering::Relaxed);
}

#[derive(Default)]
pub struct Progress {
    interval: u64,
    dots: bool,
    totals: bool,
    signal: Option<i32>,
    start: Option<Instant>,
    bytes: Cell<u64>,
    pub skipped: Cell<u64>,
}

impl Progress {
    pub fn checkpoint(&mut self, arg: Option<&[u8]>) -> Result<()> {
        // GNU tar, Checkpoints: a leading dot selects the short display.
        let value = arg.unwrap_or(b"10");
        self.dots = value.starts_with(b".");
        let count = value.strip_prefix(b".").unwrap_or(value);
        self.interval = if count.is_empty() {
            0
        } else {
            digits(count, 10).map_err(|_| {
                bad("--checkpoint value is not an integer\ntar: Error is not recoverable: exiting now")
            })?
        };
        Ok(())
    }

    pub fn totals(&mut self, arg: Option<&[u8]>) -> Result<()> {
        use bu_sys::signals::*;
        let Some(name) = arg else {
            self.totals = true;
            return Ok(());
        };
        // signal(7) and Darwin signal(3) differ for the user signals.
        #[cfg(target_os = "macos")]
        let (usr1, usr2) = (30, 31);
        #[cfg(not(target_os = "macos"))]
        let (usr1, usr2) = (SIGUSR1, SIGUSR2);
        self.signal = Some(match name.strip_prefix(b"SIG").unwrap_or(name) {
            b"HUP" => SIGHUP,
            b"QUIT" => SIGQUIT,
            b"INT" => SIGINT,
            b"USR1" => usr1,
            b"USR2" => usr2,
            _ => {
                io::stderr().write_all(&[b"tar: Unknown signal name: ", name, b"\n"].concat())?;
                return Err(bad("Error is not recoverable: exiting now"));
            }
        });
        Ok(())
    }

    pub fn start(&mut self) -> Result<()> {
        if let Some(sig) = self.signal {
            #[cfg(target_os = "breenix")]
            {
                use bu_sys::signals::{sigaction, Sigaction};
                sigaction(sig, Some(&Sigaction::new(request)), None)
                    .map_err(|_| bad("Cannot install totals signal handler"))?;
            }
            #[cfg(not(target_os = "breenix"))]
            {
                extern "C" {
                    fn signal(sig: i32, handler: extern "C" fn(i32)) -> usize;
                }
                // SAFETY: static C handler, doing only a lock-free atomic store.
                if unsafe { signal(sig, request) } == usize::MAX {
                    return Err(io::Error::last_os_error());
                }
            }
        }
        if self.totals || self.signal.is_some() {
            self.start = Some(Instant::now());
        }
        Ok(())
    }

    pub fn report(&self, writing: bool, finished: bool) -> Result<()> {
        let Some(start) = self.start else {
            return Ok(());
        };
        let requested = self.signal.is_some() && REQUEST.swap(false, Ordering::Relaxed);
        if requested || self.totals && finished {
            let bytes = u128::from(self.bytes.get()) + u128::from(self.skipped.get());
            let rate = bytes * 1_000_000_000 / start.elapsed().as_nanos().max(1);
            let verb = if writing { "written" } else { "read" };
            let scale = bu_fmt::Scale::IecI;
            writeln!(
                io::stderr(),
                "Total bytes {verb}: {bytes} ({}B, {}B/s)",
                scale.format(bytes),
                scale.format(rate)
            )?;
        }
        Ok(())
    }
}

pub struct Records<'a, T> {
    pub inner: T,
    pub options: &'a Options,
}

#[test]
fn reblock_standard_input_without_progress() {
    // Reading stdin implies -B. Split a header across two pipe reads.
    let options = Options {
        tar: true,
        archive: b"-".to_vec(),
        ..Options::default()
    };
    let mut input = Records {
        inner: (&b"m"[..]).chain(&[0; 511][..]),
        options: &options,
    };
    let mut record = vec![0; options.blocking.size];
    assert_eq!(input.read(&mut record).unwrap(), 512);
    assert_eq!(record[0], b'm');
}

impl<T> Records<'_, T> {
    fn chunk(&self, len: usize, writing: bool) -> Result<usize> {
        let p = &self.options.progress;
        if len == 0 || !self.options.tar {
            return Ok(len);
        }
        let size = self.options.blocking.size;
        let pos = p.bytes.get();
        let offset = (pos % size as u64) as usize;
        if offset == 0 {
            p.report(writing, false)?;
            let record = pos / size as u64 + 1;
            if p.interval != 0 && record % p.interval == 0 {
                if p.dots {
                    let mut out = self.options.messages();
                    out.write_all(b".")?;
                    out.flush()?;
                } else {
                    let verb = if writing { "Write" } else { "Read" };
                    writeln!(io::stderr(), "tar: {verb} checkpoint {record}")?;
                }
            }
        }
        Ok(len.min(size - offset))
    }
}
impl<T: Write> Write for Records<'_, T> {
    fn write(&mut self, data: &[u8]) -> Result<usize> {
        let len = self.chunk(data.len(), true)?;
        let n = self.inner.write(&data[..len])?;
        let bytes = &self.options.progress.bytes;
        bytes.set(bytes.get() + n as u64);
        Ok(n)
    }

    fn flush(&mut self) -> Result<()> {
        self.inner.flush()
    }
}
impl<T: Read> Read for Records<'_, T> {
    fn read(&mut self, data: &mut [u8]) -> Result<usize> {
        let len = self.chunk(data.len().min(self.options.blocking.buffer()), false)?;
        if !self.options.tar {
            return self.inner.read(&mut data[..len]);
        }
        let p = &self.options.progress;
        let full = self.options.blocking.full
            || self.options.archive == b"-"
            || p.interval != 0
            || p.start.is_some();
        let mut used = 0;
        // GNU tar 1.35, Blocking and Totals. Each requested record counts
        // in full, including a short final record and a separate EOF probe.
        // Coalesce short reads from the format probe and decompressor pipe.
        while used < len {
            match self.inner.read(&mut data[used..len]) {
                Ok(0) => break,
                Ok(n) => {
                    used += n;
                    // Ordinary file reads can stop at a block boundary.
                    // A split block needs another read to distinguish it from EOF.
                    // The member decoder must see the last header on this
                    // volume before a continuation can be checked.
                    if (!full || self.options.volume.multi) && used.is_multiple_of(512) {
                        return Ok(used);
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => p.report(false, false)?,
                Err(e) => return Err(e),
            }
        }
        let size = self.options.blocking.size as u64;
        let charged = if used < len {
            size - p.bytes.get() % size
        } else {
            len as u64
        };
        p.bytes.set(p.bytes.get().saturating_add(charged));
        // A final fragment is not a header or a payload block. A member
        // still missing data will fail its exact read (partial and i-tail).
        if used < len {
            used -= used % 512;
        }
        Ok(used)
    }
}
