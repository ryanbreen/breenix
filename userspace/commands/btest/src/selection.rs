use super::*;

/// The build recipe, whose bytes each pass covers.
pub const BOOTSTRAP: [&str; 2] = [
    "userspace/commands/btest/bootstrap/bcargo",
    "userspace/commands/btest/bootstrap/workspace.sh",
];

struct Package {
    dir: PathBuf,
    inputs: BTreeSet<PathBuf>,
}

pub struct Graph {
    pub root: PathBuf,
    members: PathBuf,
    suites: BTreeMap<String, Package>,
    dirs: BTreeSet<PathBuf>,
}

fn field<'a>(value: &'a Json, key: &str) -> Result<&'a Json, String> {
    if let Json::Object(fields) = value {
        if let Some(value) = fields.get(key) {
            return Ok(value);
        }
    }
    Err(format!("missing metadata field {key}"))
}

fn string(value: &Json) -> Result<&str, String> {
    match value {
        Json::String(s) => Ok(s),
        _ => Err("expected metadata string".into()),
    }
}
fn array(value: &Json) -> Result<&[Json], String> {
    match value {
        Json::Array(a) => Ok(a),
        _ => Err("expected metadata array".into()),
    }
}

impl Graph {
    pub fn parse(root: &Path, members: &Path, metadata: &Json) -> Result<Self, String> {
        let mut dirs = BTreeMap::new();
        let mut runnable = Vec::new();
        for pkg in array(field(metadata, "packages")?)? {
            let id = string(field(pkg, "id")?)?;
            let name = string(field(pkg, "name")?)?;
            let manifest = Path::new(string(field(pkg, "manifest_path")?)?);
            let dir = manifest
                .parent()
                .and_then(|p| {
                    if p.is_absolute() {
                        p.strip_prefix(root).ok()
                    } else {
                        Some(p)
                    }
                })
                .filter(|p| {
                    ["libs", "userland", COMMANDS]
                        .iter()
                        .any(|top| p.starts_with(top))
                        && p.components()
                            .all(|c| matches!(c, std::path::Component::Normal(_)))
                })
                .ok_or_else(|| format!("package outside mirror: {name}"))?;
            dirs.insert(id, dir);
            if dir.starts_with(members)
                && root
                    .join(dir)
                    .join("suite/manifest.json")
                    .try_exists()
                    .map_err(|e| e.to_string())?
            {
                if !package_name(name) {
                    return Err(format!("invalid suite name {name}"));
                }
                runnable.push((id, name, dir));
            }
        }
        let mut edges = BTreeMap::new();
        for node in array(field(field(metadata, "resolve")?, "nodes")?)? {
            edges.insert(
                string(field(node, "id")?)?,
                array(field(node, "dependencies")?)?,
            );
        }
        let mut suites = BTreeMap::new();
        for (id, name, dir) in runnable {
            let mut inputs = BTreeSet::new();
            let mut pending = vec![id];
            while let Some(next) = pending.pop() {
                let dep = dirs
                    .get(next)
                    .ok_or_else(|| format!("missing package {next}"))?;
                if inputs.insert(dep.to_path_buf()) {
                    for edge in *edges
                        .get(next)
                        .ok_or_else(|| format!("missing node {next}"))?
                    {
                        pending.push(string(edge)?);
                    }
                }
            }
            if suites
                .insert(
                    name.to_owned(),
                    Package {
                        dir: dir.into(),
                        inputs,
                    },
                )
                .is_some()
            {
                return Err(format!("ambiguous suite {name}"));
            }
        }
        Ok(Self {
            root: root.into(),
            members: members.into(),
            suites,
            dirs: dirs.into_values().map(Path::to_path_buf).collect(),
        })
    }

    pub fn select(&self, paths: &[String]) -> (Vec<String>, Vec<String>) {
        let mut names = BTreeSet::new();
        let mut unknown = Vec::new();
        for raw in paths {
            let path = Path::new(raw);
            if ["Cargo.toml", "Cargo.lock"]
                .map(|file| self.members.join(file))
                .iter()
                .any(|file| file == path)
                || path.starts_with("userland/crates/bu-sys")
            {
                names.extend(self.suites.keys().cloned());
            } else if let Some(owner) = path.ancestors().find(|p| self.dirs.contains(*p)) {
                let mut reached = self
                    .suites
                    .iter()
                    .filter(|(_, s)| s.inputs.contains(owner))
                    .map(|(n, _)| n.clone())
                    .peekable();
                if reached.peek().is_none() {
                    unknown.push(raw.clone());
                }
                names.extend(reached);
            } else {
                unknown.push(raw.clone());
            }
        }
        (names.into_iter().collect(), unknown)
    }

    fn package(&self, name: &str) -> Result<&Package, String> {
        self.suites
            .get(name)
            .ok_or_else(|| format!("no suite for {name}"))
    }

    pub fn suite_dir(&self, name: &str) -> Result<PathBuf, String> {
        Ok(self.root.join(&self.package(name)?.dir).join("suite"))
    }

    pub fn plan(&self, name: &str, toolchain: &str, passed: &Path) -> Result<Pass, String> {
        let pkg = self.package(name)?;
        let mut files = BTreeSet::from(BOOTSTRAP.map(PathBuf::from));
        files.extend(["Cargo.lock", "Cargo.toml"].map(|file| self.members.join(file)));
        for dir in &pkg.inputs {
            self.collect(dir, &mut files)
                .map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        let digest = hash_inputs(&self.root, toolchain, files)
            .map_err(|e| format!("hash inputs for {name}: {e}"))?;
        Ok(Pass {
            dir: self.suite_dir(name)?,
            digest,
            record: passed.join(format!("{name}.json")),
        })
    }

    fn collect(&self, dir: &Path, files: &mut BTreeSet<PathBuf>) -> io::Result<()> {
        for entry in fs::read_dir(self.root.join(dir))? {
            let entry = entry?;
            let path = dir.join(entry.file_name());
            let kind = entry.file_type()?;
            if kind.is_dir() {
                let local_output = self.dirs.contains(dir)
                    && matches!(entry.file_name().to_str(), Some(".git" | "target"));
                if !self.dirs.contains(&path) && !local_output {
                    self.collect(&path, files)?;
                }
            } else if kind.is_file() {
                files.insert(path);
            } else {
                return Err(io::Error::other(format!(
                    "unsupported input {}",
                    path.display()
                )));
            }
        }
        Ok(())
    }
}

// Frame paths and contents separately so a rename or a file boundary changes the hash.
fn hash_inputs(root: &Path, toolchain: &str, files: BTreeSet<PathBuf>) -> io::Result<String> {
    let mut child = Command::new(if cfg!(test) {
        "sha256sum"
    } else {
        "/bin/sha256sum"
    })
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .spawn()?;
    let write = |mut pipe: process::ChildStdin| -> io::Result<()> {
        pipe.write_all(&(toolchain.len() as u64).to_be_bytes())?;
        pipe.write_all(toolchain.as_bytes())?;
        for path in files {
            let bytes = path.as_os_str().as_encoded_bytes();
            pipe.write_all(&(bytes.len() as u64).to_be_bytes())?;
            pipe.write_all(bytes)?;
            let mut file = File::open(root.join(&path))?;
            let len = file.metadata()?.len();
            pipe.write_all(&len.to_be_bytes())?;
            if io::copy(&mut file, &mut pipe)? != len {
                return Err(io::Error::other("short input"));
            }
        }
        Ok(())
    };
    let result = write(child.stdin.take().unwrap());
    let output = child.wait_with_output()?;
    result?;
    let text = String::from_utf8_lossy(&output.stdout);
    text.split_whitespace()
        .next()
        .filter(|s| output.status.success() && valid_hash(s))
        .map(str::to_owned)
        .ok_or_else(|| io::Error::other("sha256sum failed"))
}

pub(super) fn valid_hash(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Whether each case passed or is not for Breenix.
pub fn complete(counts: &BTreeMap<String, Json>, total: usize) -> bool {
    let count = |key| match counts.get(key) {
        Some(Json::Number(n)) => n.parse().ok(),
        _ => None,
    };
    let whole = count("passed").map(|passed: usize| passed + count("unsupported").unwrap_or(0));
    total > 0 && whole == Some(total) && count("failed") == Some(0)
}

pub struct Pass {
    pub dir: PathBuf,
    pub digest: String,
    record: PathBuf,
}

impl Pass {
    pub fn hit(&self) -> Result<bool, String> {
        Ok(self.passed_binary()?.is_some())
    }

    pub fn passed_binary(&self) -> Result<Option<String>, String> {
        let bytes = match fs::read_to_string(&self.record) {
            Ok(s) => s,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(format!("{}: {e}", self.record.display())),
        };
        if let Ok(Json::Object(mut obj)) = Json::parse(&bytes) {
            if matches!(obj.get("digest"),Some(Json::String(s)) if s==&self.digest) {
                if let Some(Json::String(hash)) = obj.remove("sha256") {
                    return Ok(Some(hash).filter(|s| valid_hash(s)));
                }
            }
        }
        Ok(None)
    }

    pub fn record(
        &self,
        counts: &BTreeMap<String, Json>,
        total: usize,
        binary: &str,
    ) -> Result<bool, String> {
        if complete(counts, total) {
            let record = Json::object([
                ("digest", self.digest.clone().into()),
                ("sha256", binary.into()),
            ]);
            save(&self.record, record.to_string().as_bytes())
                .map_err(|e| format!("{}: {e}", self.record.display()))?;
            return Ok(true);
        }
        Ok(false)
    }
}
