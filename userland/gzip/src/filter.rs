//! In-process gzip -cdfq for the search, comparison, and paging commands.
//! Keep the normal format dispatch, integrity checks, and byte diagnostics.
use super::*;

fn options() -> Options {
    let mut opts = Options::default();
    opts.decode = true;
    opts.stdout = true;
    opts.force = true;
    opts.quiet = true;
    opts.suffix = ".gz".into();
    opts
}

/// Comparisons strip the entire suffix, even for shortened tar names.
pub fn comparison_base(name: &OsStr) -> Option<&OsStr> {
    let suffix = options().suffix(Path::new(name))?;
    name.as_bytes().strip_suffix(suffix).map(OsStr::from_bytes)
}

/// Keep the resolved input open so comparisons can check both operands
/// before starting the child. Acquire the stdin lock on the decoding thread.
pub struct Input {
    state: Run,
    path: PathBuf,
    file: Option<File>,
}

impl Input {
    pub fn open(name: &OsStr) -> Result<Self, (PathBuf, io::Error)> {
        let state = Run {
            opts: options(),
            work: Work::default(),
            totals: Totals::default(),
            status: 0,
        };
        let (path, file) = if name == "-" {
            (PathBuf::from("-"), None)
        } else {
            let (path, meta) = state.resolve(Path::new(name));
            let file = meta.and_then(|m| {
                if m.is_dir() || (m.is_symlink() && path.is_dir()) {
                    Ok(None)
                } else {
                    File::open(&path).map(Some)
                }
            });
            match file {
                Ok(file) => (path, file),
                Err(e) => return Err((path, e)),
            }
        };
        Ok(Self { state, path, file })
    }

    fn stream(mut self, output: impl Write) -> Result<(), (PathBuf, io::Error)> {
        let mut out = BufWriter::new(output);
        let result = if let Some(file) = self.file {
            self.state.convert(file, &mut out, Some(&self.path), None)
        } else if self.path.as_os_str() == "-" {
            self.path = "stdin".into();
            bu_sys::stdin().and_then(|input| self.state.convert(input, &mut out, None, None))
        } else {
            return Ok(());
        };
        // Publish even the valid prefix of a stream with a corrupt trailer.
        let result = result.map(|_| ()).and(out.flush());
        let _ = out.into_parts();
        result.map_err(|e| (self.path, e))
    }

    pub fn filter(self, output: impl Write) -> io::Result<()> {
        self.stream(output).map_err(report)
    }
}

fn report((path, e): (PathBuf, io::Error)) -> io::Error {
    if e.kind() == io::ErrorKind::BrokenPipe {
        return e;
    }
    Run::report_error(path.as_os_str(), e);
    io::Error::other("decompression failed")
}

pub fn filter(name: &OsStr, output: impl Write) -> io::Result<()> {
    Input::open(name).map_err(report)?.filter(output)
}

/// zmore sends diagnostics to the pager alongside the expanded text.
pub fn page(name: &OsStr, output: &mut impl Write) -> io::Result<()> {
    match Input::open(name).and_then(|input| input.stream(&mut *output)) {
        Err((_, e)) if e.kind() == io::ErrorKind::BrokenPipe => Err(e),
        Err((path, e)) => Run::write_error(output, path.as_os_str(), e),
        Ok(()) => Ok(()),
    }
}
