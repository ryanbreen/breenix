#![forbid(unsafe_code)]

use bsync::remote::Destination;
use bsync::tree::{plan, scan, Action, Entry, Excludes, Tree};
use bsync::Result;
use libjson::{FromJson, ToJson, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::symlink;
use std::path::Path;
use std::process::{Command, ExitCode, Output, Stdio};
use std::time::{Duration, Instant};

/// Reads each struct from an object with a member for each field, named as the field is.
macro_rules! read_from_json {
    ($($name:ident { $($field:ident),+ })+) => {$(
        impl libjson::FromJson for $name {
            fn from_json(mut value: libjson::Value) -> std::result::Result<Self, libjson::Error> {
                Ok(Self { $($field: value.take(stringify!($field))?),+ })
            }
        }
    )+};
}

/// Writes each struct as an object with a member for each field, named as the field is.
macro_rules! write_to_json {
    ($($name:ident { $($field:ident),+ })+) => {$(
        impl libjson::ToJson for $name {
            fn to_json(&self) -> libjson::Value {
                libjson::json!({ $((stringify!($field)): self.$field),+ })
            }
        }
    )+};
}

mod testing;
#[cfg(test)]
mod tests;
mod transfer;
mod userland;
#[cfg(test)]
mod userland_tests;

const SSH: &str = "/usr/bin/ssh";
const STAMP: &str = ".btest-tree.json";
const TOOLCHAIN: &str = "/opt/breenix/rust";
const USAGE: &str =
    "usage: bdev [--config FILE | --host ALIAS] test [--installed] <prog>... | test --changed [--base REF]\n       bdev --host ALIAS sync [--delete] | build PACKAGE\n       bdev --host ALIAS sync-userland [COMMAND]... [--wonderland PATH|REF] [--guskit PATH|REF] [--breengel PATH|REF] [--commit REF] | sync-userland --status\n       bdev --host USER@HOST --source /BOX/SOURCE --cache /BOX/CACHE sync [--delete] | build PACKAGE";

/// The workspaces of the commands: Wonderland's, and Breenix's own.
const WORKSPACES: [&str; 2] = ["userland", "userspace/commands"];
/// The Wonderland worktree that userland and libs/libvt lead to (scripts/lanes.py).
const WONDERLAND: &str = "build/wonderland";
/// Gus Kit's worktree, where the link guskit leads, and its program's workspace.
const GUSKIT: &str = "build/guskit";
const GUSKIT_APP: &str = "guskit/app";
/// BreenGL's worktree, where the link breengel leads, and through it each library of libs/ that draws.
const BREENGEL: &str = "build/breengel";

read_from_json! {
    Metadata { packages, resolve }
    Resolve { nodes }
    ResolveNode { id, deps }
    Dependency { pkg, dep_kinds }
    DependencyKind { kind }
    MetadataPackage { id, name, version, manifest_path, source }
    SyncManifest { roots, excludes }
    GitState { commit, origin_main, ancestor_of_main, dirty }
    Pin { sha256 }
    Receipt { outputs }
}

struct Metadata {
    packages: Vec<MetadataPackage>,
    resolve: Resolve,
}

struct Resolve {
    nodes: Vec<ResolveNode>,
}

struct ResolveNode {
    id: String,
    deps: Vec<Dependency>,
}

struct Dependency {
    pkg: String,
    dep_kinds: Vec<DependencyKind>,
}

struct DependencyKind {
    kind: Option<String>,
}

struct MetadataPackage {
    id: String,
    name: String,
    version: String,
    manifest_path: String,
    source: Option<String>,
}

impl MetadataPackage {
    /// Whether an image has this package's program, as scripts/userland_programs.py says it.
    /// Cargo also finds programs in src/bin that only btest builds.
    fn installs(&self) -> bool {
        Path::new(&self.manifest_path).with_file_name("src").join("main.rs").is_file()
    }
}

impl Metadata {
    /// Not --locked: Cargo adds the libraries of Breenix's libbreenix to Wonderland's lock file.
    fn load(checkout: &Path, workspace: &str) -> Result<Self> {
        let output = checked(
            Command::new("cargo")
                .current_dir(checkout)
                .args(["metadata", "--format-version", "1", "--offline"])
                .args(["--all-features", "--manifest-path"])
                .arg(checkout.join(workspace).join("Cargo.toml"))
                .output()?,
            "cargo metadata",
        )?;
        Ok(libjson::from_slice(&output)?)
    }

    /// The directory in the checkout of each package that is not a registry's, by its id.
    fn directories(&self, checkout: &Path) -> Result<BTreeMap<&str, &str>> {
        let local = self.packages.iter().filter(|pkg| pkg.source.is_none());
        local
            .map(|package| {
                let directory = Path::new(&package.manifest_path)
                    .parent()
                    .ok_or("package manifest has no parent directory")?
                    .strip_prefix(checkout)?
                    .to_str()
                    .ok_or("package path is not UTF-8")?;
                Ok((package.id.as_str(), directory))
            })
            .collect()
    }

    /// The directories that each of `packages` is built from, and with `tests` also tested from.
    fn inputs(
        &self,
        packages: &[&MetadataPackage],
        directories: &BTreeMap<&str, &str>,
        tests: bool,
    ) -> Vec<BTreeSet<String>> {
        let nodes = self.resolve.nodes.iter();
        let graph: BTreeMap<_, _> = nodes.map(|node| (node.id.as_str(), &node.deps)).collect();
        let used = |dependency: &&Dependency| {
            let mut kinds = dependency.dep_kinds.iter();
            tests || kinds.any(|kind| kind.kind.as_deref() != Some("dev"))
        };
        let closure = |package: &&MetadataPackage| {
            let mut pending = vec![package.id.as_str()];
            let mut seen = BTreeSet::new();
            while let Some(id) = pending.pop() {
                if seen.insert(id) {
                    let deps = graph.get(id).into_iter().flat_map(|deps| deps.iter());
                    pending.extend(deps.filter(used).map(|dep| dep.pkg.as_str()));
                }
            }
            let found = seen.into_iter().filter_map(|id| directories.get(id));
            found.map(|path| (*path).to_owned()).collect()
        };
        packages.iter().map(closure).collect()
    }
}

struct SyncManifest {
    roots: Vec<String>,
    excludes: Vec<String>,
}

struct SourceLayout {
    roots: BTreeSet<String>,
    suites: BTreeMap<String, BTreeSet<String>>,
}

impl SyncManifest {
    fn load() -> Result<Self> {
        Ok(libjson::from_str(include_str!("../sync.json"))?)
    }

    fn layout(&self, checkout: &Path) -> Result<SourceLayout> {
        let present = |workspace: &str| checkout.join(workspace).join("Cargo.toml").is_file();
        let mut roots = self
            .roots
            .iter()
            .filter(|root| !WORKSPACES.contains(&root.as_str()) || present(root))
            .cloned()
            .collect::<BTreeSet<_>>();
        let mut suites = BTreeMap::new();
        for workspace in WORKSPACES.into_iter().filter(|name| present(name)) {
            let metadata = Metadata::load(checkout, workspace)?;
            let directories = metadata.directories(checkout)?;
            for directory in directories.values() {
                if directory.starts_with("libs/") {
                    roots.insert((*directory).into());
                } else if !WORKSPACES
                    .iter()
                    .any(|root| Path::new(directory).starts_with(root))
                {
                    return Err(
                        format!("path dependency outside the sync roots: {directory}").into(),
                    );
                }
            }
            let mut runnable: Vec<_> = metadata.packages.iter().collect();
            runnable.retain(|package| {
                directories.get(package.id.as_str()).is_some_and(|path| {
                    let suite = checkout.join(path).join("suite/manifest.json");
                    Path::new(path).starts_with(workspace) && suite.is_file()
                })
            });
            let inputs = metadata.inputs(&runnable, &directories, true);
            let names = runnable.iter().map(|package| package.name.clone());
            suites.extend(names.zip(inputs));
        }
        let included = roots.clone();
        roots.retain(|root| {
            !Path::new(root).ancestors().skip(1).any(|ancestor| {
                ancestor
                    .to_str()
                    .is_some_and(|path| included.contains(path))
            })
        });
        Ok(SourceLayout { roots, suites })
    }
}

struct GitState {
    commit: String,
    origin_main: String,
    ancestor_of_main: bool,
    dirty: bool,
}

impl GitState {
    /// Whether the checkout itself is the same. A fetch may move origin/main at any time.
    fn same_checkout(&self, other: &GitState) -> bool {
        self.commit == other.commit && self.dirty == other.dirty
    }
}

struct TreeStamp {
    git: GitState,
    roots: BTreeMap<String, String>,
}

/// One object has the roots and the members of the state.
impl FromJson for TreeStamp {
    fn from_json(mut value: Value) -> std::result::Result<Self, libjson::Error> {
        Ok(Self {
            roots: value.take("roots")?,
            git: GitState::from_json(value)?,
        })
    }
}

impl ToJson for TreeStamp {
    fn to_json(&self) -> Value {
        libjson::json!({
            "commit": self.git.commit,
            "origin_main": self.git.origin_main,
            "ancestor_of_main": self.git.ancestor_of_main,
            "dirty": self.git.dirty,
            "roots": self.roots,
        })
    }
}

fn git(checkout: &Path, args: &[&str]) -> Result<Vec<u8>> {
    checked(
        Command::new("git")
            .current_dir(checkout)
            .args(args)
            .output()?,
        &format!("git {}", args[0]),
    )
}

fn git_state(checkout: &Path) -> Result<GitState> {
    let commit = String::from_utf8(git(checkout, &["rev-parse", "HEAD"])?)?
        .trim_end()
        .to_owned();
    let origin_main = String::from_utf8(git(checkout, &["rev-parse", "origin/main"])?)?
        .trim_end()
        .to_owned();
    let status = Command::new("git")
        .current_dir(checkout)
        .args(["merge-base", "--is-ancestor", &commit, &origin_main])
        .status()?;
    let ancestor_of_main = match status.code() {
        Some(0) => true,
        Some(1) => false,
        _ => return Err(format!("git merge-base failed ({status})").into()),
    };
    let dirty = !git(
        checkout,
        &["status", "--porcelain=v1", "-z", "--untracked-files=normal"],
    )?
    .is_empty();
    Ok(GitState {
        commit,
        origin_main,
        ancestor_of_main,
        dirty,
    })
}

/// The state that a stamp of the checkout's sources names. They are not its commit's if BreenGL's are not (scripts/lanes.py).
fn stamp_state(checkout: &Path) -> Result<GitState> {
    let mut state = git_state(checkout)?;
    if checkout.join("breengel").is_symlink() {
        let named = Command::new(checkout.join("scripts/lanes.py")).arg("named").status()?;
        state.dirty |= !named.success();
    }
    Ok(state)
}

/// Copy the sources of `roots`. With `packages`, leave out every other package's suite.
fn stage(
    checkout: &Path,
    snapshot: &Path,
    roots: &BTreeSet<String>,
    packages: Option<&BTreeSet<String>>,
) -> Result<()> {
    for root in roots {
        fs::create_dir_all(snapshot.join(root))?;
    }
    let is_link = |root: &&str| checkout.join(root).is_symlink();
    let (linked, own): (Vec<_>, Vec<_>) = roots.iter().map(String::as_str).partition(is_link);
    let wonderland = checkout.join(WONDERLAND);
    for (checkout, roots) in [(checkout, own), (&wonderland, linked)] {
        if !roots.is_empty() {
            stage_from(checkout, snapshot, &roots, packages)?;
        }
    }
    // Cargo makes this one, and git ignores it.
    let lock = "userspace/commands/Cargo.lock";
    if roots.contains("userspace/commands") && checkout.join(lock).is_file() {
        fs::copy(checkout.join(lock), snapshot.join(lock))?;
    }
    Ok(())
}

fn stage_from(
    checkout: &Path,
    snapshot: &Path,
    roots: &[&str],
    packages: Option<&BTreeSet<String>>,
) -> Result<()> {
    let mut args = vec![
        "ls-files",
        "--cached",
        "--others",
        "--exclude-standard",
        "-z",
        "--",
    ];
    args.extend(roots);
    let files = String::from_utf8(git(checkout, &args)?)?;
    for name in files.split_terminator('\0').collect::<BTreeSet<_>>() {
        if let (Some(packages), Some((package, _))) = (packages, name.split_once("/suite/")) {
            if !packages.contains(package) {
                continue;
            }
        }
        let relative = Path::new(name);
        for parent in relative.ancestors().skip(1) {
            match fs::symlink_metadata(checkout.join(parent)) {
                Ok(metadata) if metadata.is_dir() => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                _ => return Err(format!("source parent is not a directory: {parent:?}").into()),
            }
        }
        let source = checkout.join(relative);
        let metadata = match fs::symlink_metadata(&source) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        let destination = snapshot.join(relative);
        fs::create_dir_all(destination.parent().ok_or("source file has no parent")?)?;
        if metadata.is_file() {
            fs::copy(&source, &destination)?;
        } else if metadata.is_symlink() && source.is_dir() {
            // libs/gpu-abi has BreenGL's check of drawing commands this way. The box gets the files.
            stage_from(&source, &destination, &["."], None)?;
        } else if metadata.is_symlink() {
            symlink(fs::read_link(source)?, destination)?;
        } else {
            return Err(format!("unsupported source type: {relative:?}").into());
        }
    }
    Ok(())
}

fn source_tree(source: &Path, excludes: &Excludes) -> Result<Tree> {
    let mut tree = scan(source, excludes)?;
    // A directory created while staging an excluded file has no payload.
    let mut directories = BTreeSet::from(["".to_owned()]);
    for (path, entry) in &tree {
        if matches!(entry, Entry::File { .. }) {
            for ancestor in Path::new(path).ancestors().skip(1) {
                directories.insert(ancestor.to_str().expect("valid bsync path").to_owned());
            }
        }
    }
    tree.retain(|path, entry| !matches!(entry, Entry::Dir(_)) || directories.contains(path));
    Ok(tree)
}

fn source_plan(
    local: &Tree,
    remote: &Tree,
    excludes: &Excludes,
    delete: bool,
) -> Result<Vec<Action>> {
    let actions = plan(local, remote, excludes, true)?;
    if let Some(action) = actions
        .iter()
        .find(|action| !delete && matches!(action, Action::RemoveFile(_) | Action::RemoveDir(_)))
    {
        return Err(format!("sync would remove unexpected box path {:?}", action.path()).into());
    }
    Ok(actions)
}

fn root_digest(tree: &Tree) -> String {
    let mut hash = Sha256::new();
    // Paths are sorted by bsync and contain no control characters.
    for (path, entry) in tree {
        match entry {
            Entry::Dir(mode) => hash.update(format!("d\t{mode:o}\t{path}\n")),
            Entry::File { size, mode, digest } => {
                hash.update(format!("f\t{mode:o}\t{size}\t{digest}\t{path}\n"));
            }
            Entry::Other => unreachable!("local bsync scan only returns files and directories"),
        }
    }
    format!("{:x}", hash.finalize())
}

struct BoxPaths<'a> {
    host: &'a str,
    source: &'a str,
    cache: &'a str,
    ssh_program: &'a Path,
    ssh_args: &'a [String],
}

impl BoxPaths<'_> {
    fn destination(&self, path: &str) -> Result<Destination> {
        Ok(Destination::parse(&format!("{}:{path}", self.host))?
            .with_ssh_args(self.ssh_args)
            .with_ssh_program(self.ssh_program))
    }

    fn ssh(&self, words: &[&str]) -> Command {
        // Bsh recognizes a direct command by its bare program name.
        // OpenSSH sends one exec string, so quote each following argument.
        let (program, arguments) = words.split_first().expect("SSH command has a program");
        let mut request = (*program).to_owned();
        for argument in arguments {
            request.push(' ');
            request.push_str(&format!("'{}'", argument.replace('\'', "'\\''")));
        }
        let mut command = Command::new(self.ssh_program);
        command.args(self.ssh_args);
        command.args(["-T", "-o", "BatchMode=yes", "--", self.host, &request]);
        command.stdin(Stdio::null());
        command
    }

    fn run(&self, words: &[&str]) -> Result<Vec<u8>> {
        checked(self.ssh(words).output()?, words[0])
    }

    fn put(&self, path: &str, bytes: &[u8]) -> Result<()> {
        let size = bytes.len().to_string();
        let digest = format!("{:x}", Sha256::digest(bytes));
        let mut child = self
            .ssh(&["/bin/bput", path, &size, &digest, "644"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()?;
        let written = child.stdin.take().unwrap().write_all(bytes);
        let status = child.wait()?;
        written?;
        if !status.success() {
            return Err(format!("publish tree stamp failed ({status})").into());
        }
        Ok(())
    }
}

fn checked(output: Output, step: &str) -> Result<Vec<u8>> {
    if !output.status.success() {
        return Err(format!(
            "{step} failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim_end()
        )
        .into());
    }
    Ok(output.stdout)
}

fn sync(
    checkout: &Path,
    remote: &BoxPaths<'_>,
    delete: bool,
    manifest: &SyncManifest,
    roots: &BTreeSet<String>,
    packages: Option<&BTreeSet<String>>,
    git: GitState,
) -> Result<Vec<u8>> {
    let excludes = Excludes::new(&manifest.excludes)?;
    let snapshot = tempfile::tempdir()?;
    stage(checkout, snapshot.path(), roots, packages)?;
    if !stamp_state(checkout)?.same_checkout(&git) {
        return Err("Git state changed while preparing the source snapshot".into());
    }

    let mut stamp = TreeStamp {
        git,
        roots: BTreeMap::new(),
    };
    remote.run(&["/bin/mkdir", "-p", remote.source])?;
    let names = roots.iter().map(String::as_str).collect::<Vec<_>>();
    let listing = transfer::inventory(remote, &names, &manifest.excludes)?;
    let (mut removed, mut sent) = (Vec::new(), Vec::new());
    for root in roots {
        let below = |path: &str| {
            let rest = path.strip_prefix(root.as_str())?;
            if rest.is_empty() {
                Some("")
            } else {
                rest.strip_prefix('/')
            }
            .map(str::to_owned)
        };
        let on_box = listing
            .iter()
            .filter_map(|(path, entry)| Some((below(path)?, entry.clone())))
            .collect();
        let tree = source_tree(&snapshot.path().join(root), &excludes)?;
        let actions = source_plan(&tree, &on_box, &excludes, delete)?;
        eprintln!("sync {root} ({} changes)", actions.len());
        for action in &actions {
            let path = match action.path() {
                "" => root.clone(),
                path => format!("{root}/{path}"),
            };
            match action {
                Action::RemoveFile(_) | Action::RemoveDir(_) => removed.push(path),
                // Its mode comes with DirMode, which plan adds for each new directory.
                Action::MakeDir(_) => {}
                _ => sent.push(path),
            }
        }
        stamp.roots.insert(root.clone(), root_digest(&tree));
    }
    publish_source(remote, || {
        if !removed.is_empty() {
            transfer::remove(remote, &removed)?;
        }
        if !sent.is_empty() {
            transfer::send(remote, snapshot.path(), &sent)?;
        }
        Ok(stamp)
    })
}

fn publish_source(
    remote: &BoxPaths<'_>,
    transfer: impl FnOnce() -> Result<TreeStamp>,
) -> Result<Vec<u8>> {
    let path = format!("{}/{STAMP}", remote.source);
    remote.run(&["/bin/rm", "-f", &path])?;
    let stamp = transfer()?;
    let bytes = format!("{:#}\n", stamp.to_json()).into_bytes();
    remote.put(&path, &bytes)?;
    Ok(bytes)
}

fn toolchain_id(contents: &str) -> Result<&str> {
    let id = contents.strip_suffix('\n').unwrap_or(contents);
    let valid = ["x86_64-", "aarch64-"]
        .iter()
        .find_map(|arch| id.strip_prefix(arch))
        .and_then(|suffix| suffix.split_once('-'))
        .is_some_and(|(commit, hash)| {
            [commit, hash]
                .iter()
                .all(|part| part.len() == 8 && part.bytes().all(|byte| byte.is_ascii_hexdigit()))
        });
    if !valid {
        return Err("invalid toolchain ID in CURRENT".into());
    }
    Ok(id)
}

/// The architecture a checked toolchain ID starts with.
fn toolchain_arch(id: &str) -> &str {
    id.split_once('-').map_or(id, |(arch, _)| arch)
}

fn selfhost_record(arch: &str) -> &'static str {
    if arch == "aarch64" {
        include_str!("../../../toolchain/rust-host/selfhost/aarch64-mac.json")
    } else {
        include_str!("../../../toolchain/rust-host/selfhost/x86_64-mac.json")
    }
}

fn cargo_words(source: &str, cache: &str, id: &str, package: &str) -> Vec<String> {
    let fixture = format!("{TOOLCHAIN}/{id}");
    // The self-host invocation in userspace/programs/src/suite_support/d1.rs.
    let flags = [
        format!("--sysroot={fixture}/sysroot"),
        format!("-Clinker={fixture}/bin/bld"),
        format!("-Clink-arg=-T{fixture}/lib/linker.ld"),
        format!("-Lnative={fixture}/lib"),
        "-Clink-arg=--allow-multiple-definition".into(),
        "-Cdefault-linker-libraries=no".into(),
        format!("--remap-path-prefix={source}=/breenix-src"),
    ];
    vec![
        "/bin/time".into(),
        "-p".into(),
        "/bin/env".into(),
        "-i".into(),
        "PATH=/bin".into(),
        format!("HOME={cache}/cargo-home"),
        format!("CARGO_HOME={cache}/cargo-home"),
        "CARGO_BUILD_JOBS=4".into(),
        "CARGO_TERM_COLOR=never".into(),
        format!("RUSTC={fixture}/bin/rustc"),
        format!("RUST_TARGET_PATH={fixture}/targets"),
        format!("CARGO_ENCODED_RUSTFLAGS={}", flags.join("\u{1f}")),
        format!("TMPDIR={cache}/tmp"),
        format!("{fixture}/bin/cargo"),
        // env on the box has no chdir option. Cargo's -C gives it the
        // suite's working directory before resolving config or the manifest.
        "-Z".into(),
        "unstable-options".into(),
        "-C".into(),
        format!("{source}/toolchain"),
        "build".into(),
        "--offline".into(),
        // See toolchain/Cargo.toml.
        format!("--lockfile-path={cache}/target/Cargo.lock"),
        "--profile".into(),
        "selfhost".into(),
        "--target".into(),
        format!("{fixture}/targets/{}-breenix.json", toolchain_arch(id)),
        "--manifest-path".into(),
        format!("{source}/toolchain/Cargo.toml"),
        "-p".into(),
        package.into(),
        "--target-dir".into(),
        format!("{cache}/target"),
    ]
}

fn elapsed_ms(log: &str) -> Option<u64> {
    let seconds = log
        .lines()
        .rev()
        .find_map(|line| line.strip_prefix("real "))?;
    let duration = Duration::try_from_secs_f64(seconds.trim().parse().ok()?).ok()?;
    duration.as_millis().try_into().ok()
}

struct Pin {
    sha256: String,
}

struct Receipt {
    outputs: BTreeMap<String, Pin>,
}

fn build(remote: &BoxPaths<'_>, package: &str) -> Result<ExitCode> {
    if package.is_empty()
        || package.starts_with('-')
        || !package
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte))
    {
        return Err("invalid Cargo package name".into());
    }
    let stamp_bytes = remote
        .run(&["/bin/cat", &format!("{}/{STAMP}", remote.source)])
        .map_err(|error| format!("sync the source tree before building: {error}"))?;
    let stamp: TreeStamp = libjson::from_slice(&stamp_bytes)?;
    if !stamp.roots.contains_key("toolchain") {
        return Err("the source stamp has no toolchain root".into());
    }

    let current = String::from_utf8(remote.run(&["/bin/cat", &format!("{TOOLCHAIN}/CURRENT")])?)?;
    let id = toolchain_id(&current)?;
    remote.run(&[
        "/bin/mkdir",
        "-p",
        &format!("{}/cargo-home/registry", remote.cache),
        &format!("{}/tmp", remote.cache),
        &format!("{}/target", remote.cache),
    ])?;
    let words = cargo_words(remote.source, remote.cache, id, package);
    let start = Instant::now();
    let output = remote
        .ssh(&words.iter().map(String::as_str).collect::<Vec<_>>())
        .output()?;
    let ssh_wall_ms = start.elapsed().as_millis() as u64;
    let stderr = String::from_utf8_lossy(&output.stderr);
    io::stderr().write_all(&output.stdout)?;
    io::stderr().write_all(&output.stderr)?;

    let artifact = if package == "bobj" {
        "libbobj.rlib"
    } else {
        package
    };
        let arch = toolchain_arch(id);
    let pins: Receipt = libjson::from_str(selfhost_record(arch))?;
    let mut sha256 = None;
    let mut digest_error = None;
    let pin = pins.outputs.get(artifact);
    if let Some(pin) = pin.filter(|_| output.status.success()) {
        let path = format!("{}/target/{arch}-breenix/selfhost/{artifact}", remote.cache);
        let result = remote.run(&["/bin/sha256sum", &path]).and_then(|bytes| {
            let text = String::from_utf8(bytes)?;
            let digest = text
                .split_whitespace()
                .next()
                .ok_or("missing artifact SHA-256")?;
            if digest.len() != 64 || !digest.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                return Err("invalid artifact SHA-256".into());
            }
            Ok(digest.to_owned())
        });
        match result {
            Ok(digest) => {
                if digest != pin.sha256 {
                    digest_error = Some("artifact SHA-256 differs from the E25 record".into());
                }
                sha256 = Some(digest);
            }
            Err(error) => digest_error = Some(error.to_string()),
        }
    }
    let ok = output.status.success() && digest_error.is_none();
    println!(
        "{}",
        libjson::json!({
            "package": package,
            "toolchain": id,
            "commit": stamp.git.commit,
            "ok": ok,
            "exit_code": output.status.code(),
            "wall_ms": elapsed_ms(&stderr),
            "ssh_wall_ms": ssh_wall_ms,
            "artifact": pin.map(|_| artifact),
            "sha256": sha256,
            "expected_sha256": pin.map(|pin| &pin.sha256),
            "digest_error": digest_error,
        })
    );
    Ok(if ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

fn validate_path(path: &str) -> Result<()> {
    if !path.starts_with('/')
        || !path[1..].split('/').all(|part| {
            !part.is_empty()
                && part != "."
                && part != ".."
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
        })
    {
        return Err(
            "box paths must be absolute and contain only letters, digits, /, -, _ or .".into(),
        );
    }
    Ok(())
}

fn run() -> Result<ExitCode> {
    let args = env::args().skip(1).collect::<Vec<_>>();
    if args == ["--help"] {
        println!("{USAGE}");
        return Ok(ExitCode::SUCCESS);
    }
    match args.as_slice() {
        [verb, options @ ..] if verb == "test" => return testing::test(None, options),
        [option, config, verb, options @ ..] if option == "--config" && verb == "test" => {
            return testing::test(Some(Path::new(config)), options);
        }
        [option, alias, verb, options @ ..] if option == "--host" && verb == "test" => {
            return testing::test(Some(&testing::host_config(alias)?), options);
        }
        [option, alias, verb, options @ ..] if option == "--host" && verb == "sync-userland" => {
            return userland::command(&testing::host_config(alias)?, options);
        }
        [option, alias, words @ ..]
            if option == "--host"
                && matches!(words, [verb, ..] if verb == "sync" || verb == "build") =>
        {
            return testing::with_host(&testing::host_config(alias)?, |remote| {
                source_command(remote, words)
            });
        }
        _ => {}
    }
    let [host_option, host, source_option, source, cache_option, cache, command @ ..] =
        args.as_slice()
    else {
        return Err(USAGE.into());
    };
    if host_option != "--host" || source_option != "--source" || cache_option != "--cache" {
        return Err(USAGE.into());
    }
    validate_box(source, cache)?;
    let remote = BoxPaths {
        host,
        source,
        cache,
        ssh_program: Path::new(SSH),
        ssh_args: &[],
    };
    source_command(&remote, command)
}

fn validate_box(source: &str, cache: &str) -> Result<()> {
    validate_path(source)?;
    validate_path(cache)?;
    if Path::new(source).starts_with(cache) || Path::new(cache).starts_with(source) {
        return Err("the source and cache must be separate directories".into());
    }
    Ok(())
}

fn source_command(remote: &BoxPaths<'_>, command: &[String]) -> Result<ExitCode> {
    remote.destination(remote.source)?;
    match command {
        [verb, options @ ..]
            if verb == "sync" && (options.is_empty() || options == ["--delete"]) =>
        {
            let directory =
                String::from_utf8(git(Path::new("."), &["rev-parse", "--show-toplevel"])?)?;
            let checkout = Path::new(directory.trim_end_matches('\n'));
            let manifest = SyncManifest::load()?;
            let layout = manifest.layout(checkout)?;
            let stamp = sync(
                checkout,
                remote,
                !options.is_empty(),
                &manifest,
                &layout.roots,
                None,
                stamp_state(checkout)?,
            )?;
            io::stdout().write_all(&stamp)?;
            Ok(ExitCode::SUCCESS)
        }
        [verb, package] if verb == "build" => build(remote, package),
        _ => Err(USAGE.into()),
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(status) => status,
        Err(error) => {
            eprintln!("bdev: {error}");
            ExitCode::FAILURE
        }
    }
}
