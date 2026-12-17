//! GNU tar 1.35 §6.4. Rules live for one depth-first walk and are
//! discarded as soon as the next path leaves their directory.
use super::*;
use std::fs;

pub(super) enum Source {
    File(Vec<u8>),
    Vcs,
}

enum Rule {
    Glob(Vec<u8>),
    Regex(bu_regex::Regex),
}

struct Directory {
    prefix: Vec<u8>,
    id: Identity,
    rules: Vec<Rule>,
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
            rules: vec![],
            charge: self.0.last().map_or(0, |d| d.charge),
        };
        for source in sources {
            match source {
                Source::File(file) => dir.load(p, file, false)?,
                Source::Vcs => {
                    for file in [
                        b".cvsignore".as_slice(),
                        b".gitignore",
                        b".hgignore",
                        b".bzrignore",
                    ] {
                        dir.load(p, file, true)?;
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
            for rule in &dir.rules {
                if rule.matches(name, relative)? {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }
}

impl Rule {
    fn matches(&self, name: &[u8], relative: &[u8]) -> Result<bool> {
        match self {
            // GNU tar 1.35 scopes both options to the subtree, but a slash
            // anchors the glob at the start of the original operand.
            Self::Glob(p) if p.contains(&b'/') => {
                Ok(selection::match_components(p, name, false, true))
            }
            Self::Glob(p) => {
                let leaf = name.rsplit(|&b| b == b'/').next().unwrap_or_default();
                Ok(bu_walk::matches_bytes(p, leaf, false))
            }
            Self::Regex(re) => re
                .is_match_bytes(relative)
                .map_err(|_| bad("ignore expression too complex")),
        }
    }
}

impl Directory {
    fn load(&mut self, dir: &Path, file: &[u8], vcs: bool) -> Result<()> {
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
            self.rules.push(rule);
        }
        Ok(())
    }
}
