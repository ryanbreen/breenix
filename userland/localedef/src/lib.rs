#![forbid(unsafe_code)]
mod compiler;
#[cfg(test)]
mod tests;
use bu_locale::charset::Charset;
use bu_opt::{Arg, Parsed, Spec};
use compiler::{locate, Compiler};
use locale::database::{
    self, decode, encode, filename, Database, Values, ARCHIVE, CATEGORIES, SYSTEM,
};
use std::{
    env,
    ffi::{OsStr, OsString},
    fs,
    io::{self, Read, Write},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::ExitCode,
};

const OPTIONS: &[Spec] = &[
    Spec::new("inputfile", Some('i'), Arg::Required),
    Spec::new("charmap", Some('f'), Arg::Required),
    Spec::new("repertoire-map", Some('u'), Arg::Required),
    Spec::new("alias-file", Some('A'), Arg::Required),
    Spec::new("force", Some('c'), Arg::Flag),
    Spec::new("verbose", Some('v'), Arg::Flag),
    Spec::new("prefix", None, Arg::Required),
    Spec::new("warnings", None, Arg::Required),
    Spec::new("no-warnings", None, Arg::Required),
    Spec::new("posix", None, Arg::Flag),
    Spec::new("quiet", None, Arg::Flag),
    Spec::new("big-endian", None, Arg::Flag),
    Spec::new("little-endian", None, Arg::Flag),
    Spec::new("no-hard-links", None, Arg::Flag),
    Spec::new("no-archive", None, Arg::Flag),
    Spec::new("replace", None, Arg::Flag),
    Spec::new("add-to-archive", None, Arg::Flag),
    Spec::new("delete-from-archive", None, Arg::Flag),
    Spec::new("list-archive", None, Arg::Flag),
    Spec::new("help", Some('?'), Arg::Flag),
    Spec::new("usage", None, Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
];
const USAGE:&str="Usage: localedef [OPTION ...] OUTPUT\n       localedef --list-archive | --add-to-archive DIR ... | --delete-from-archive NAME ...\n";
const HELP: &str = "Usage: localedef [OPTION ...] OUTPUT
Compile a locale for Wonderland. Use a pathname for a directory of categories.
  -i, --inputfile=FILE       locale source (default standard input)
  -f, --charmap=MAP          named encoding or character map file
  -u, --repertoire-map=FILE  add symbolic Unicode names
  -A, --alias-file=FILE      add alternate names to an archive
  -c, --force                emit output despite warnings
  -v, --verbose, --posix     diagnose additional input problems
      --quiet                suppress warnings
      --warnings=LIST, --no-warnings=LIST  control ascii and intcurrsym
      --big-endian, --little-endian        set the record byte order
      --no-archive           write under /usr/lib/locale
      --no-hard-links        store separate files (the default)
      --prefix=DIR           relocate the installation root
      --add-to-archive       import category directories
      --delete-from-archive  remove named entries
      --list-archive         show the installed archive names
      --replace              allow existing entries to change
  -?, --help                 describe the options
      --usage                show the synopsis
  -V, --version              print the release
Default search paths are /usr/share/i18n/locales, /usr/share/i18n/charmaps,
and /usr/share/i18n/repertoiremaps.
";

fn invalid(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, reason)
}
fn source(file: &OsStr, kind: &str, label: &str) -> io::Result<Vec<u8>> {
    fs::read(locate(file, kind)).map_err(|e| {
        let _ = io::stderr().write_all(
            &[
                b"[error] cannot open ",
                label.as_bytes(),
                b" \x60",
                file.as_bytes(),
                b"': ",
                bu_diag::file_error(&e).as_bytes(),
                b"\n",
            ]
            .concat(),
        );
        io::Error::other("")
    })
}
fn entries(db: Database, big: bool) -> io::Result<Values> {
    let mut out = Values::new();
    for (key, values) in db {
        out.insert(key.clone(), encode(&Database::from([(key, values)]), big)?);
    }
    Ok(out)
}

fn install(dir: &Path, db: Database, big: bool) -> io::Result<()> {
    if !dir.exists() {
        fs::create_dir(dir)?
    }
    if dir.symlink_metadata()?.file_type().is_symlink() {
        return Err(invalid("output directory is a symbolic link"));
    }
    let msgs = dir.join("LC_MESSAGES");
    if !msgs.exists() {
        fs::create_dir(&msgs)?
    }
    if msgs.symlink_metadata()?.file_type().is_symlink() {
        return Err(invalid("message directory is a symbolic link"));
    }
    for &category in CATEGORIES {
        database::read(&dir.join(filename(category)))?;
    }
    for (key, value) in db {
        let name = std::str::from_utf8(&key).map_err(|_| invalid("invalid category"))?;
        let path = dir.join(filename(name));
        database::save(&path, &Database::from([(key, value)]), big)?;
    }
    Ok(())
}

fn load_directory(path: &Path) -> io::Result<Values> {
    let mut out = Values::new();
    for &category in CATEGORIES {
        let bytes = fs::read(path.join(filename(category)))?;
        if !decode(&bytes)?.contains_key(category.as_bytes()) {
            return Err(invalid("missing locale category"));
        }
        out.insert(category.as_bytes().to_vec(), bytes);
    }
    Ok(out)
}

fn execute(p: &Parsed<'_>) -> io::Result<u8> {
    let has = |key: &str| p.options.iter().any(|o| o.name == key);
    let val = |key| p.options.iter().rfind(|o| o.name == key)?.value;
    let root = val("prefix")
        .map(|v| Path::new(v).join("usr/lib/locale"))
        .unwrap_or_else(|| SYSTEM.into());
    let archive = root.join(ARCHIVE);
    let mut big = cfg!(target_endian = "big");
    let (mut ascii, mut currency) = (true, true);
    for opt in &p.options {
        match opt.name {
            "big-endian" => big = true,
            "little-endian" => big = false,
            "warnings" | "no-warnings" => {
                let enabled = opt.name == "warnings";
                for flag in opt.value.unwrap().as_bytes().split(|&b| b == b',') {
                    match flag {
                        b"ascii" => ascii = enabled,
                        b"intcurrsym" => currency = enabled,
                        _ => return Err(invalid("unknown warning")),
                    }
                }
            }
            _ => {}
        }
    }
    let modes = ["list-archive", "delete-from-archive", "add-to-archive"];
    if modes.iter().filter(|s| has(s)).count() > 1 {
        return Err(invalid("conflicting archive operations"));
    }
    if has("list-archive") {
        let db = database::read(&archive)?;
        bu_diag::stdout(|out| {
            for name in db.keys() {
                out.write_all(name)?;
                out.write_all(b"\n")?;
            }
            Ok(())
        })?;
        return Ok(0);
    }
    if p.operands.is_empty() {
        return Err(invalid("missing output name"));
    }
    let mut status = 0;
    let mut additions = Database::new();
    if has("delete-from-archive") {
        let mut db = database::read(&archive)?;
        for name in &p.operands {
            db.remove(name.as_bytes())
                .ok_or_else(|| invalid("locale is not in archive"))?;
        }
        database::save(&archive, &db, big)?;
        return Ok(0);
    } else if has("add-to-archive") {
        for dir in &p.operands {
            let dir = Path::new(dir);
            let key = dir
                .file_name()
                .ok_or_else(|| invalid("missing locale name"))?;
            additions.insert(key.as_bytes().to_vec(), load_directory(dir)?);
        }
    } else {
        if p.operands.len() != 1 {
            return Err(invalid("too many arguments"));
        }
        let output = p.operands[0];
        let mut compiler = Compiler::new(Charset::Ascii);
        compiler.warn_ascii = ascii;
        compiler.verbose =
            has("verbose") || has("posix") || env::var_os("POSIXLY_CORRECT").is_some();
        if let Some(file) = val("charmap") {
            if let Some(cs) = file
                .to_str()
                .and_then(Charset::parse)
                .filter(|_| !locate(file, "charmaps").is_file())
            {
                compiler.encoding = cs;
                compiler.name = cs.name().as_bytes().to_vec();
            } else {
                compiler.map(&source(file, "charmaps", "character map file")?, false)?;
            }
        }
        if let Some(file) = val("repertoire-map") {
            compiler.map(
                &source(file, "repertoiremaps", "repertoire map file")?,
                true,
            )?
        }
        let data = match val("inputfile") {
            Some(file) if file != "-" => source(file, "locales", "locale definition file")?,
            _ => {
                let mut v = Vec::new();
                bu_io::stdin()?.read_to_end(&mut v)?;
                v
            }
        };
        let mut db = compiler.parse(&data, 0)?;
        for &category in CATEGORIES {
            let values = db.entry(category.as_bytes().to_vec()).or_insert_with(|| {
                compiler.warnings.push(format!(
                    "{category}: No definition for {category} category found"
                ));
                Values::new()
            });
            values.insert(b"charmap".to_vec(), compiler.name.clone());
            if currency
                && values.get(b"int_curr_symbol".as_slice()).is_some_and(|s| {
                    !s.is_empty()
                        && (s.len() != 4
                            || s[3] != b' '
                            || !s[..3].iter().all(u8::is_ascii_uppercase))
                })
            {
                compiler
                    .warnings
                    .push("invalid international currency symbol".into());
            }
        }
        if !compiler.warnings.is_empty() {
            if !has("quiet") {
                for warning in compiler.warnings {
                    let _ = writeln!(io::stderr(), "[warning] {warning}");
                }
            }
            if !has("force") {
                return Err(invalid(
                    "no output file produced because warnings were issued",
                ));
            }
            status = 1;
        }
        if output.as_bytes().contains(&b'/') || has("no-archive") {
            let dir = if output.as_bytes().contains(&b'/') {
                PathBuf::from(output)
            } else {
                if output == "." || output == ".." || output.is_empty() {
                    return Err(invalid("invalid output name"));
                }
                root.join(output)
            };
            install(&dir, db, big)?;
            return Ok(status);
        }
        additions.insert(output.as_bytes().to_vec(), entries(db, big)?);
    }
    if let Some(alias) = val("alias-file") {
        for line in fs::read(alias)?.split(|&b| b == b'\n') {
            let mut fields = line
                .split(u8::is_ascii_whitespace)
                .filter(|f| !f.is_empty());
            if let (Some(key), Some(name)) = (fields.next(), fields.next()) {
                if !key.starts_with(b"#") {
                    if let Some(data) = additions.get(name) {
                        additions.insert(key.to_vec(), data.clone());
                    }
                }
            }
        }
    }
    let mut db = database::read(&archive)?;
    for (name, locale) in additions {
        if !has("replace") && db.contains_key(&name) {
            return Err(invalid("locale already in archive"));
        }
        db.insert(name, locale);
    }
    database::save(&archive, &db, big)?;
    Ok(status)
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let diag = bu_diag::Diagnostics("localedef");
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 4);
    }
    let args: Vec<_> = argv.skip(1).collect();
    let p = match bu_opt::getopt_native(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => return locale::option_error("localedef", &e),
    };
    for opt in &p.options {
        match opt.name {
            "help" => return diag.help(HELP, 0),
            "usage" => return diag.help(USAGE, 0),
            "version" => return diag.version(env!("CARGO_PKG_VERSION"), 0),
            _ => {}
        }
    }
    match execute(&p) {
        Ok(status) => status.into(),
        Err(err) => {
            let message = bu_diag::file_error(&err);
            if !message.is_empty() {
                let _ = writeln!(io::stderr(), "[error] {message}");
            }
            4.into()
        }
    }
}
