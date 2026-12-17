//! GNU tar 1.35 §6.4. Rules live for one depth-first walk and are
//! discarded as soon as the next path leaves their directory.
use super::*;
use std::fs;

pub(super) enum Source {
    Local(Vec<u8>),
    Recursive(Vec<u8>),
    Vcs,
}

enum Rule {
    Glob(Vec<u8>),
    Regex(bu_regex::Regex),
}

struct Directory {
    prefix: Vec<u8>,
    id: Identity,
    local: Vec<Rule>,
    inherited: Vec<Rule>,
    charge: usize,
}

#[derive(Default)]
pub(super) struct Walk(Vec<Directory>);

impl Walk {
    pub fn parent(&mut self, name: &[u8]) {
        while self.0.last().is_some_and(|d| !name.starts_with(&d.prefix)) {
            self.0.pop();
        }
    }

    pub fn check_cycle(&self, id: Identity) -> Result<()> {
        if self.0.iter().any(|d| d.id == id) {
            return Err(bad("directory cycle while following symbolic link"));
        }
        Ok(())
    }

    pub fn enter(
        &mut self,
        o: &Options,
        root: &selection::Operand,
        p: &Path,
        name: &[u8],
        id: Identity,
    ) -> Result<()> {
        let sources = root.ignore_sources(&o.selection);
        if sources.is_empty() && !o.dereference {
            return Ok(());
        }
        let mut prefix = name.to_vec();
        if !prefix.ends_with(b"/") {
            prefix.push(b'/');
        }
        let mut dir = Directory {
            prefix,
            id,
            local: vec![],
            inherited: vec![],
            charge: self.0.last().map_or(0, |d| d.charge),
        };
        for source in sources {
            match source {
                Source::Local(file) => dir.load(p, file, false, false)?,
                Source::Recursive(file) => dir.load(p, file, true, false)?,
                Source::Vcs => {
                    for file in [
                        b".cvsignore".as_slice(),
                        b".gitignore",
                        b".hgignore",
                        b".bzrignore",
                    ] {
                        dir.load(p, file, file != b".cvsignore", true)?;
                    }
                }
            }
        }
        self.0.push(dir);
        Ok(())
    }

    pub fn ignored(&self, name: &[u8]) -> Result<bool> {
        for dir in &self.0 {
            let Some(relative) = name.strip_prefix(dir.prefix.as_slice()) else {
                continue;
            };
            for rule in &dir.inherited {
                if rule.matches(relative)? {
                    return Ok(true);
                }
            }
            // GNU 1.35 ignore-here also matches a nested path against a
            // local glob. Inherited rules additionally match each basename.
            for rule in &dir.local {
                if rule.matches_full(relative)? {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }
}

impl Rule {
    fn matches_full(&self, name: &[u8]) -> Result<bool> {
        match self {
            Self::Glob(p) => Ok(bu_walk::matches_bytes(p, name, false)),
            Self::Regex(re) => re
                .is_match_bytes(name)
                .map_err(|_| bad("ignore expression too complex")),
        }
    }
    fn matches(&self, name: &[u8]) -> Result<bool> {
        if self.matches_full(name)? {
            return Ok(true);
        }
        if let Self::Glob(p) = self {
            if !p.contains(&b'/') && name.contains(&b'/') {
                return self.matches_full(name.rsplit(|&c| c == b'/').next().unwrap_or_default());
            }
        }
        Ok(false)
    }
}

impl Directory {
    fn load(&mut self, dir: &Path, file: &[u8], recursive: bool, vcs: bool) -> Result<()> {
        let p = dir.join(path(file));
        // Check for a regular file before reading rules so a FIFO cannot stall the walk.
        match fs::symlink_metadata(&p) {
            Ok(m) if !m.is_file() => return Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e),
            _ => (),
        }
        let mut data = Vec::new();
        fs::File::open(p)?
            .take(EXT_LIMIT as u64 + 1)
            .read_to_end(&mut data)?;
        self.charge += data.len();
        if self.charge > EXT_LIMIT {
            return Err(bad("ignore files too large"));
        }
        let hg = vcs && file == b".hgignore";
        let mut regex = hg;
        for mut line in data.split(|&b| b == b'\n') {
            if vcs && file != b".cvsignore" && line.starts_with(b"#") {
                continue;
            }
            if hg {
                line = line
                    .split(|&c| c == b'#')
                    .next()
                    .unwrap_or_default()
                    .trim_ascii();
                if let Some(kind) = line.strip_prefix(b"syntax:") {
                    regex = kind.trim_ascii() != b"glob";
                    continue;
                }
            }
            if line.is_empty() {
                continue;
            }
            // Charge per rule as well as per byte to bound tiny patterns.
            self.charge += std::mem::size_of::<Rule>();
            if self.charge > EXT_LIMIT {
                return Err(bad("too many ignore patterns"));
            }
            let bzr = vcs && file == b".bzrignore" && line.starts_with(b"RE:");
            let rule = if regex || bzr {
                let expr = if bzr { &line[3..] } else { line };
                Rule::Regex(
                    bu_regex::Regex::new_bytes(
                        expr,
                        bu_regex::Options {
                            extended: true,
                            ..Default::default()
                        },
                    )
                    .map_err(|_| bad("invalid ignore expression"))?,
                )
            } else {
                Rule::Glob(line.to_vec())
            };
            if recursive {
                self.inherited.push(rule);
            } else {
                self.local.push(rule);
            }
        }
        Ok(())
    }
}
