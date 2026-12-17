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

/// Stream a single operand to a consumer. A short reader (grep -q or
/// cmp -n, for example) may close its end before the decoder is done.
pub fn filter(name: &OsStr, output: impl Write) -> io::Result<()> {
    let mut state = Run {
        opts: options(),
        work: Work::default(),
        totals: Totals::default(),
        status: 0,
    };
    let mut out = BufWriter::new(output);
    let path;
    let result = if name == "-" {
        path = "stdin".into();
        bu_sys::stdin().and_then(|input| state.convert(input, &mut out, None, None))
    } else {
        let meta;
        (path, meta) = state.resolve(Path::new(name));
        if meta
            .as_ref()
            .is_ok_and(|m| m.is_dir() || (m.is_symlink() && path.is_dir()))
        {
            return Ok(());
        }
        meta.and_then(|_| File::open(&path))
            .and_then(|file| state.convert(file, &mut out, Some(&path), None))
    };
    // Publish even the valid prefix of a stream with a corrupt trailer.
    let result = result.map(|_| ()).and(out.flush());
    let _ = out.into_parts();
    match result {
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => Err(e),
        Err(e) => {
            state.error(path.as_os_str(), e);
            Err(io::Error::other("decompression failed"))
        }
        Ok(()) => Ok(()),
    }
}
