//! In-process gzip -cdfq for the search, comparison, and paging commands.
//! Keep the normal format dispatch, integrity checks, and byte diagnostics.
use super::*;
use std::os::unix::fs::FileExt;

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

    /// Whether `expand` copies the data unchanged. False if only reading a
    /// pipe could tell.
    pub fn is_plain(&self) -> bool {
        let mut magic = [0; 2];
        self.file
            .as_ref()
            .is_some_and(|file| match file.read_at(&mut magic, 0) {
                Ok(2) => !matches!(magic, [31, 30 | 31 | 139 | 157 | 160] | [b'P', b'K']),
                Ok(_) => true,
                Err(_) => false,
            })
    }

    /// Write the expanded data, or give the path to report with an error.
    pub fn expand(mut self, output: impl Write) -> Result<(), (PathBuf, io::Error)> {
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
        self.expand(output).map_err(refused)
    }
}

/// Report a failure in gzip's words.
pub fn report(name: &OsStr, e: io::Error) {
    Run::report_error(name, e);
}

fn refused((path, e): (PathBuf, io::Error)) -> io::Error {
    if e.kind() == io::ErrorKind::BrokenPipe {
        return e;
    }
    report(path.as_os_str(), e);
    io::Error::other("decompression failed")
}

pub fn filter(name: &OsStr, output: impl Write) -> io::Result<()> {
    Input::open(name).map_err(refused)?.filter(output)
}

/// zmore sends diagnostics to the pager alongside the expanded text.
pub fn page(name: &OsStr, output: &mut impl Write) -> io::Result<()> {
    match Input::open(name).and_then(|input| input.expand(&mut *output)) {
        Err((_, e)) if e.kind() == io::ErrorKind::BrokenPipe => Err(e),
        Err((path, e)) => Run::write_error(output, path.as_os_str(), e),
        Ok(()) => Ok(()),
    }
}
