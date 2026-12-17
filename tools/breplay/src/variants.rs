//! Host declarations live beside the manifest so guest replay and capture
//! continue to use the original cases and goldens.
use crate::{host, Result};
use bu_case::{Case, Goldens, Suite, MAX_OUTPUT};
use std::{
    collections::BTreeMap,
    env,
    ffi::OsStr,
    fs::{self, File},
    io::{self, Read},
    path::Path,
};

#[derive(Default)]
pub struct Variant<'a> {
    stdout: bool,
    creates: Vec<&'a OsStr>,
}

pub fn load<'a>(dir: &Path, suite: &'a Suite) -> Result<BTreeMap<&'a str, Variant<'a>>> {
    let mut variants = BTreeMap::new();
    let text = match fs::read_to_string(dir.join("hosts.tsv")) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(variants),
        result => result?,
    };
    for line in text.lines() {
        let mut fields = line.split('\t');
        let id = fields.next().unwrap();
        let case = suite
            .cases
            .iter()
            .find(|c| c.id == id)
            .ok_or_else(|| format!("hosts.tsv: unknown case {id}"))?;
        let variant = variants
            .entry(case.id.as_str())
            .or_insert_with(Variant::default);
        match (fields.next(), fields.next(), fields.next()) {
            (Some("stdout"), Some(os @ ("linux" | "macos" | "freebsd")), None) => {
                variant.stdout |= os == env::consts::OS;
            }
            (Some("create"), Some(index), None) => {
                let name = case
                    .argv
                    .get(index.parse::<usize>()?)
                    .ok_or_else(|| format!("{id}: missing output argument {index}"))?;
                // A single component keeps fixture symlinks out of the parent path.
                if Path::new(name).file_name() != Some(name.as_os_str()) {
                    return Err(format!("{id}: expected a single output filename").into());
                }
                variant.creates.push(name);
            }
            _ => return Err(format!("hosts.tsv: invalid declaration {line:?}").into()),
        }
    }
    Ok(variants)
}

impl Variant<'_> {
    pub fn goldens(&self, suite: &Path, case: &Case) -> Result<Goldens> {
        let mut golden = Goldens::for_case(suite, case)?;
        if self.stdout {
            let path = suite
                .join("hosts")
                .join(env::consts::OS)
                .join(format!("{}.out", case.id));
            let file = File::open(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            golden.out.clear();
            file.take(MAX_OUTPUT as u64 + 1)
                .read_to_end(&mut golden.out)?;
            if golden.out.len() > MAX_OUTPUT {
                return Err("host golden exceeds 1 MiB".into());
            }
        }
        Ok(golden)
    }

    pub fn names_supported(&self, dir: &Path) -> Result<bool> {
        let mut supported = true;
        for name in &self.creates {
            let path = dir.join(name);
            match File::create_new(&path) {
                Ok(_) => fs::remove_file(path)?,
                Err(e) if host::invalid_name(&e) => supported = false,
                Err(e) => return Err(format!("create {name:?}: {e}").into()),
            }
        }
        Ok(supported)
    }
}
