//! znew(1) — convert compress files to gzip.
#![forbid(unsafe_code)]
use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use std::process::ExitCode;
const HELP: &str = r#"Usage: znew [OPTION]... FILE.Z...
Replace each .Z stream with a .gz file. A gzip stream renamed to .Z can
also be recompressed. Conversion uses no uncompressed temporary file.
  -f  Replace an existing destination after conversion succeeds.
  -t  Verify the new stream before removing the source.
  -K  Verify and retain the original instead if it uses fewer disk blocks.
  -9  Use the highest compression level.
  -v  Report the change in size.
  --help  Show usage    --version  Show release
"#;
const OPTIONS: &[Spec] = &[
    Spec::short_only("f", 'f'),
    Spec::short_only("t", 't'),
    Spec::short_only("K", 'K'),
    Spec::short_only("9", '9'),
    Spec::short_only("v", 'v'),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    let diag = Diagnostics("znew");
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let args: Vec<_> = argv.skip(1).collect();
    let parsed = match bu_opt::getopt_native(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => return diag.usage_os(&e, 1),
    };
    for o in &parsed.options {
        match o.name {
            "help" => return diag.help(HELP, 0),
            "version" => return diag.version(env!("CARGO_PKG_VERSION"), 0),
            _ => {}
        }
    }

    if parsed.operands.is_empty() {
        return diag.usage("missing file operand", 1);
    }
    let has = |key| parsed.options.iter().any(|v| v.name == key);
    let options = Options {
        force: has("f"),
        test: has("t") || has("K"),
        keep: has("K"),
        level: if has("9") { 9 } else { 6 },
        verbose: has("v"),
    };
    let mut failed = false;
    for name in parsed.operands {
        if let Err(e) = options.convert(Path::new(name)) {
            failed = true;
            diag.operand(name, bu_diag::file_error(&e));
        }
    }
    ExitCode::from(u8::from(failed))
}
use bu_flate::{Format, Work};
use std::{
    fs::{self, File},
    io::{self, BufReader, Write},
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, PermissionsExt},
    },
    path::Path,
};
struct Options {
    force: bool,
    test: bool,
    keep: bool,
    level: u8,
    verbose: bool,
}

fn gunzip(mut data: &[u8]) -> io::Result<Vec<u8>> {
    let mut plain = Vec::new();
    let result = bu_flate::decode(&mut data, &mut plain, Format::Gzip, &mut Work::default())?;
    if result.trailing {
        return Err(io::Error::other("trailing data"));
    }
    Ok(plain)
}
impl Options {
    fn convert(&self, path: &Path) -> io::Result<()> {
        let mut source = path.to_owned();
        if !source.as_os_str().as_bytes().ends_with(b".Z") {
            source.as_mut_os_string().push(".Z");
        }
        let dst = source.with_extension("gz");
        let meta = source.symlink_metadata()?;
        if !meta.is_file() {
            return Err(io::Error::other("not a regular file"));
        }
        if !self.force && dst.try_exists()? {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        let input = fs::read(&source)?;
        let plain = if input.starts_with(&[31, 157]) {
            let mut data = Vec::new();
            bu_lzw::decode(&mut input.as_slice(), &mut data, |_| Ok(()))?;
            data
        } else {
            gunzip(&input)?
        };
        let (tmp, mut file) = bu_sys::ScratchFile::create(
            source.with_file_name(format!(".znew-{}", std::process::id())),
        )?;
        let name = source.file_stem().unwrap_or_default().as_bytes();
        bu_flate::encode(
            &mut plain.as_slice(),
            &mut file,
            Format::Gzip,
            self.level,
            Some(name),
            meta.mtime().try_into().unwrap_or(0),
        )?;
        file.flush()?;
        let size = file.metadata()?.len();
        if self.test {
            let mut recovered = Vec::new();
            bu_flate::decode(
                &mut BufReader::new(File::open(tmp.path())?),
                &mut recovered,
                Format::Gzip,
                &mut Work::default(),
            )?;
            if recovered != plain {
                return Err(io::Error::other("verification failed"));
            }
        }
        if self.verbose {
            let saved = 100.0 * (1.0 - size as f64 / meta.len().max(1) as f64);
            let mut err = io::stderr().lock();
            err.write_all(source.as_os_str().as_bytes())?;
            writeln!(err, ": {saved:.1}%")?;
        }
        if self.keep && file.metadata()?.blocks() > meta.blocks() {
            let mut out = io::stdout().lock();
            out.write_all(source.as_os_str().as_bytes())?;
            out.write_all(b" smaller than ")?;
            out.write_all(dst.as_os_str().as_bytes())?;
            return out.write_all(b" -- unchanged\n");
        }
        let created = file.metadata()?;
        if created.uid() != meta.uid() || created.gid() != meta.gid() {
            std::os::unix::fs::fchown(&file, Some(meta.uid()), Some(meta.gid()))?;
        }
        file.set_permissions(fs::Permissions::from_mode(meta.mode() & 0o777))?;
        file.set_modified(meta.modified()?)?;
        let current = source.symlink_metadata()?;
        if (current.dev(), current.ino()) != (meta.dev(), meta.ino()) {
            return Err(io::Error::other("input changed"));
        }
        if self.force {
            fs::rename(tmp.path(), dst)?;
        } else {
            fs::hard_link(tmp.path(), dst)?;
        }
        fs::remove_file(source)
    }
}
