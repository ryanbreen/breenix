//! sysctl.conf(5) line syntax and sysctl(8) system file precedence.
use super::{diagnostic, Settings};
use bu_regex::Regex;
use std::{
    collections::BTreeMap,
    ffi::OsStr,
    fs,
    io::{self, BufRead, BufReader},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};

// sysctl(8), FILES, in descending directory precedence.
const DIRS: [&str; 5] = [
    "etc/sysctl.d",
    "run/sysctl.d",
    "usr/local/lib/sysctl.d",
    "usr/lib/sysctl.d",
    "lib/sysctl.d",
];
const LOCAL: &str = "etc/sysctl.conf";

impl Settings<'_> {
    pub(super) fn assignment(
        &mut self,
        line: &[u8],
        source: &[u8],
        number: usize,
    ) -> io::Result<bool> {
        let line = line.trim_ascii();
        if number != 0 && matches!(line.first(), None | Some(b'#' | b';')) {
            return Ok(true);
        }
        let optional = line.starts_with(b"-");
        let line = line.strip_prefix(b"-").unwrap_or(line);
        let mut parts = line.splitn(2, |&c| c == b'=');
        let key = parts.next().unwrap_or_default().trim_ascii();
        let Some(value) = parts.next().filter(|_| !key.is_empty()) else {
            diagnostic(&[
                source,
                format!("({number}): invalid syntax, continuing...").as_bytes(),
            ]);
            // A syntax warning in a file doesn't stop subsequent lines.
            return Ok(number != 0);
        };
        self.access(key, Some(value.trim_ascii()), optional)
    }

    fn lines(&mut self, path: &Path, input: impl BufRead) -> io::Result<bool> {
        let mut ok = true;
        for (i, line) in input.split(b'\n').enumerate() {
            ok &= self.assignment(&line?, path.as_os_str().as_bytes(), i + 1)?;
        }
        Ok(ok)
    }

    fn file(&mut self, path: &Path) -> io::Result<bool> {
        if path == Path::new("-") {
            return self.lines(path, io::stdin().lock());
        }
        match fs::File::open(path) {
            Ok(file) => self.lines(path, BufReader::new(file)),
            Err(e) => {
                diagnostic(&[
                    b"cannot open \"",
                    path.as_os_str().as_bytes(),
                    b"\": ",
                    bu_diag::file_error(&e).as_bytes(),
                ]);
                Ok(false)
            }
        }
    }

    pub(super) fn load(&mut self, files: &[&OsStr]) -> io::Result<bool> {
        if files.is_empty() {
            return self.file(&self.root.join(LOCAL));
        }
        let mut ok = true;
        for file in files {
            for path in expand(Path::new(file))? {
                ok &= self.file(&path)?;
            }
        }
        Ok(ok)
    }

    pub(super) fn system(&mut self) -> io::Result<bool> {
        // Mask lower-priority copies before sorting by basename.
        let mut selected = BTreeMap::new();
        for dir in DIRS {
            let entries = match fs::read_dir(self.root.join(dir)) {
                Ok(entries) => entries,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e),
            };
            for entry in entries {
                let entry = entry?;
                let name = entry.file_name();
                if name.as_bytes().ends_with(b".conf") {
                    selected.entry(name).or_insert_with(|| entry.path());
                }
            }
        }
        let local = self.root.join(LOCAL);
        let mut ok = true;
        for path in selected
            .into_values()
            .chain(local.try_exists()?.then_some(local))
        {
            if !self.quiet {
                self.out.write_all(b"* Applying ")?;
                self.out.write_all(path.as_os_str().as_bytes())?;
                self.out.write_all(b" ...\n")?;
            }
            ok &= self.file(&path)?;
        }
        Ok(ok)
    }
}

// Accept a literal path first. sysctl(8) permits a filename expression,
// and the reference also expands shell-style *.conf operands itself.
fn expand(path: &Path) -> io::Result<Vec<PathBuf>> {
    let literal = || vec![path.to_owned()];
    let Some(name) = path.file_name() else {
        return Ok(literal());
    };
    let name = name.as_bytes();
    if !name.iter().any(|b| b"*?[(^$|+\\".contains(b)) || path.exists() {
        return Ok(literal());
    }
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let entries = match fs::read_dir(parent) {
        Ok(entries) => entries,
        Err(_) => return Ok(literal()),
    };
    let mut pattern = b"^(".to_vec();
    if name.iter().any(|b| b"(^$|+\\".contains(b)) || name.windows(2).any(|w| w == b".*") {
        pattern.extend_from_slice(name);
    } else {
        for &b in name {
            match b {
                b'*' => pattern.extend_from_slice(b".*"),
                b'?' => pattern.push(b'.'),
                b'.' => pattern.extend_from_slice(br"\."),
                _ => pattern.push(b),
            }
        }
    }
    pattern.extend_from_slice(b")$");
    let Ok(re) = Regex::new_bytes(&pattern, Default::default()) else {
        return Ok(literal());
    };
    let mut paths = vec![];
    for entry in entries {
        let entry = entry?;
        let file = entry.file_name();
        if !name.starts_with(b".") && file.as_bytes().starts_with(b".") {
            continue;
        }
        if re
            .is_match_bytes(file.as_bytes())
            .map_err(io::Error::other)?
        {
            paths.push(path.with_file_name(file));
        }
    }
    paths.sort();
    if paths.is_empty() {
        return Ok(literal());
    }
    Ok(paths)
}
