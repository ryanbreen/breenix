use super::{checked, git, sync, validate_box, validate_path, BoxPaths, SyncManifest, SSH, USAGE};
use super::{WONDERLAND, WORKSPACES};
use bsync::tree::Excludes;
use bsync::Result;
use libjson::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, BufReader, Seek, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

struct Config {
    host: String,
    jump: Option<String>,
    ssh_config: Option<PathBuf>,
    source: String,
    cache: Option<String>,
    btest_path: Option<String>,
    cloud: Option<bool>,
}

impl Config {
    fn load(path: &Path) -> Result<Self> {
        let bytes = fs::read(path).map_err(|error| format!("{}: {error}", path.display()))?;
        let mut value: Value = libjson::from_slice(&bytes)?;
        let config = Self {
            host: value.take("host")?,
            jump: value.take("jump")?,
            ssh_config: value.take::<Option<String>>("ssh_config")?.map(Into::into),
            source: value.take("source")?,
            cache: value.take("cache")?,
            btest_path: value.take("btest_path")?,
            cloud: value.take("cloud")?,
        };
        if let Some(name) = value.as_object().and_then(|rest| rest.keys().next()) {
            return Err(format!("unknown field {name}").into());
        }
        if !identifier(&config.host) || config.jump.as_deref().is_some_and(|jump| !identifier(jump))
        {
            return Err("host and jump must be SSH aliases".into());
        }
        validate_path(&config.source)?;
        if let Some(path) = &config.btest_path {
            validate_path(path).map_err(|error| format!("btest_path: {error}"))?;
        }
        Ok(config)
    }
}

fn home() -> Result<PathBuf> {
    Ok(PathBuf::from(env::var_os("HOME").ok_or("HOME is unset")?))
}

/// The configuration `--host ALIAS` names.
pub(super) fn host_config(alias: &str) -> Result<PathBuf> {
    if !identifier(alias) {
        return Err("--host without --source takes the name of a host configuration".into());
    }
    Ok(home()?.join(format!(".config/breenix-devbox/{alias}.json")))
}

/// The commit record of the development VM that this configuration reaches.
/// scripts/devvm.py keeps it beside the SSH configuration it writes.
pub(super) fn vm_image_record(config_path: &Path) -> Result<Option<PathBuf>> {
    let config = Config::load(config_path)?;
    Ok(config
        .ssh_config
        .map(|path| path.with_file_name("vm").join("source-commit"))
        .filter(|path| path.is_file()))
}

/// Whether the box is a machine on the internet, which takes no test and no other machine's /etc.
pub(super) fn cloud(config_path: &Path) -> Result<bool> {
    Ok(Config::load(config_path)?.cloud.unwrap_or(false))
}

pub(super) fn lock(cache: &Path, name: &str) -> Result<fs::File> {
    fs::create_dir_all(cache)?;
    let lock = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(cache.join(name))?;
    lock.lock()?;
    Ok(lock)
}

/// Run a sync or build on a configured host over one SSH ControlMaster.
pub(super) fn with_host(
    config_path: &Path,
    action: impl FnOnce(&BoxPaths<'_>) -> Result<ExitCode>,
) -> Result<ExitCode> {
    let config = Config::load(config_path)?;
    let cache = config
        .cache
        .as_deref()
        .ok_or_else(|| format!("{}: cache is not set", config_path.display()))?;
    validate_box(&config.source, cache)?;
    let (connection, peer) = Connection::open(&config)?;
    action(&BoxPaths {
        host: &peer,
        source: &config.source,
        cache,
        ssh_program: Path::new(SSH),
        ssh_args: &connection.options,
    })
}

fn identifier(value: &str) -> bool {
    value
        .as_bytes()
        .first()
        .is_some_and(u8::is_ascii_alphanumeric)
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
}

struct Connection<'a> {
    config: &'a Config,
    directory: tempfile::TempDir,
    options: Vec<String>,
    /// One command at a time uses a box, by whatever alias. Other boxes do not wait for it.
    _lock: fs::File,
}

impl<'a> Connection<'a> {
    fn open(config: &'a Config) -> Result<(Self, String)> {
        let mut options = vec![
            "-o".into(),
            "BatchMode=yes".into(),
            "-o".into(),
            "ConnectTimeout=10".into(),
        ];
        if let Some(path) = &config.ssh_config {
            options.extend([
                "-F".into(),
                path.to_str().ok_or("SSH config path must be UTF-8")?.into(),
            ]);
        }
        if let Some(jump) = &config.jump {
            options.extend(["-J".into(), jump.clone()]);
        }
        let settings = checked(
            Command::new(SSH)
                .args(&options)
                .args(["-G", "--", &config.host])
                .output()?,
            "resolve SSH alias",
        )?;
        let settings = std::str::from_utf8(&settings)?;
        let setting = |name: &str| {
            settings
                .lines()
                .find_map(|line| line.strip_prefix(name)?.strip_prefix(' '))
                .unwrap_or_default()
        };
        let user = Some(setting("user"))
            .filter(|user| identifier(user))
            .ok_or("ssh -G did not return a usable user")?;
        let name = format!("{}-{}.lock", setting("hostname"), setting("port"));
        let lock = lock(
            &home()?.join("Library/Caches/breenix-devbox/boxes"),
            &name.replace('/', "_"),
        )?;
        let peer = format!("{user}@{}", config.host);
        // macOS limits UNIX socket path length. Give each master a short, private path.
        let directory = tempfile::tempdir_in("/tmp")?;
        options.extend([
            "-S".into(),
            directory.path().join("sock").display().to_string(),
        ]);
        let status = Command::new(SSH)
            .args(&options)
            .args([
                "-MNf",
                "-o",
                "ControlPersist=no",
                "-o",
                "ClearAllForwardings=yes",
                "--",
                &config.host,
            ])
            .stdin(Stdio::null())
            .status()?;
        if !status.success() {
            return Err(format!("open SSH ControlMaster for {} ({status})", config.host).into());
        }
        // A client may only use this master. A lost socket must fail rather
        // than silently open a fresh connection midway through a sync.
        let options = vec![
            "-o".into(),
            "BatchMode=yes".into(),
            "-o".into(),
            "ControlMaster=no".into(),
            "-o".into(),
            "ProxyCommand=false".into(),
            "-S".into(),
            directory.path().join("sock").display().to_string(),
        ];
        Ok((
            Self {
                config,
                directory,
                options,
                _lock: lock,
            },
            peer,
        ))
    }
}

impl Drop for Connection<'_> {
    fn drop(&mut self) {
        let _ = Command::new(SSH)
            .arg("-S")
            .arg(self.directory.path().join("sock"))
            .args(["-O", "exit", "--", &self.config.host])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

pub(super) fn changed_paths(checkout: &Path, base: &str) -> Result<BTreeSet<String>> {
    let mut paths = BTreeSet::new();
    for args in [
        &[
            "diff",
            "--name-only",
            "--no-renames",
            "-z",
            &format!("{base}...HEAD"),
            "--",
        ][..],
        &["diff", "--name-only", "--no-renames", "-z", "HEAD", "--"],
        &["ls-files", "--others", "--exclude-standard", "-z", "--"],
    ] {
        let names = String::from_utf8(git(checkout, args)?)?;
        paths.extend(names.split_terminator('\0').map(str::to_owned));
    }
    Ok(paths)
}

pub(super) fn select_suites(
    paths: &BTreeSet<String>,
    roots: &BTreeSet<String>,
    suites: &BTreeMap<String, BTreeSet<String>>,
) -> Result<Vec<String>> {
    let excludes = Excludes::new(&SyncManifest::load()?.excludes)?;
    let inputs: Vec<_> = paths
        .iter()
        .map(Path::new)
        .filter(|path| {
            roots.iter().any(|root| {
                path.strip_prefix(root)
                    .ok()
                    .and_then(Path::to_str)
                    .is_some_and(|relative| !excludes.matches(relative))
            })
        })
        .collect();
    let workspace_change = inputs.iter().any(|path| {
        let shared = ["Cargo.toml", "Cargo.lock"];
        path.starts_with("userland/crates/bu-sys")
            || WORKSPACES.iter().any(|workspace| {
                path.strip_prefix(workspace)
                    .is_ok_and(|file| shared.iter().any(|name| file == Path::new(name)))
            })
    });
    Ok(suites
        .iter()
        .filter(|(_, dependencies)| {
            workspace_change
                || inputs
                    .iter()
                    .any(|path| dependencies.iter().any(|dep| path.starts_with(dep)))
        })
        .map(|(name, _)| name.clone())
        .collect())
}

pub(super) fn test(config_path: Option<&Path>, selectors: &[String]) -> Result<ExitCode> {
    let (links, selectors) = match selectors {
        [flag, dir, names @ ..] if flag == "--links" => (Some(dir.as_str()), names),
        _ => (None, selectors),
    };
    if let Some(dir) = links {
        validate_path(dir).map_err(|error| format!("--links: {error}"))?;
    }
    let base = match selectors {
        _ if links.is_some() => None,
        [flag] if flag == "--changed" => Some("origin/main"),
        [flag, opt, base]
            if flag == "--changed"
                && opt == "--base"
                && !base.starts_with('-')
                && !base.is_empty() =>
        {
            Some(base.as_str())
        }
        _ => None,
    };
    let valid_program = |name: &String| {
        name.split(['-', '_']).all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        })
    };
    if base.is_none() && (selectors.is_empty() || !selectors.iter().all(valid_program)) {
        return Err(USAGE.into());
    }

    let home = home()?;
    let default_config = home.join(".config/breenix-devbox/bdev.json");
    let config_path = config_path.unwrap_or(&default_config);
    let config = Config::load(config_path)?;

    let checkout = String::from_utf8(git(Path::new("."), &["rev-parse", "--show-toplevel"])?)?;
    let checkout = Path::new(checkout.trim_end_matches('\n'));
    if !checkout.join("userland/Cargo.toml").is_file() {
        return Err("missing local workspace manifest userland/Cargo.toml".into());
    }
    let state = super::git_state(checkout)?;
    let manifest = SyncManifest::load()?;
    let layout = manifest.layout(checkout)?;
    let changed = |base: &str| -> Result<_> {
        let mut paths = changed_paths(checkout, base)?;
        let wonderland = checkout.join(WONDERLAND);
        if wonderland.exists() {
            let mut theirs = changed_paths(&wonderland, "origin/main")?;
            // lanes.py replaces its libbreenix, and Cargo then adds to its lock file.
            theirs.retain(|path| !path.starts_with("libs/libbreenix"));
            theirs.remove("userland/Cargo.lock");
            paths.append(&mut theirs);
        }
        Ok(paths)
    };
    let paths = base.map(changed).transpose()?;
    let programs = if let Some(paths) = &paths {
        if paths.iter().any(|p| p.contains(['\r', '\n'])) {
            return Err("changed path cannot be represented on one line".into());
        }
        select_suites(paths, &layout.roots, &layout.suites)?
    } else {
        if let Some(program) = selectors.iter().find(|program| {
            // Only btest --links runs the dispatcher's own suite.
            !layout.suites.contains_key(*program) && (links.is_none() || *program != "bu")
        }) {
            return Err(format!("no local btest suite for package {program:?}").into());
        }
        selectors.to_vec()
    };
    if programs.is_empty() {
        for path in paths.into_iter().flatten() {
            eprintln!("No matching suite for {path}");
        }
        println!("No changed btest suites");
        return Ok(ExitCode::SUCCESS);
    }
    eprintln!("btest suites: {}", programs.join(", "));

    let cache = home.join("Library/Caches/breenix-devbox");
    let runs = cache.join("runs");
    fs::create_dir_all(&runs)?;
    let (connection, peer) = Connection::open(&config)?;
    let remote = BoxPaths {
        host: &peer,
        source: &config.source,
        cache: "",
        ssh_program: Path::new(SSH),
        ssh_args: &connection.options,
    };
    // Breenix exposes total and idle ticks per CPU. Sample across the sync.
    let ticks = || -> Result<(u64, u64)> {
        let data = remote.run(&["/bin/cat", "/proc/breenix/stat"])?;
        let mut ticks = (0, 0);
        for line in std::str::from_utf8(&data)?.lines() {
            let mut parts = line.split_whitespace();
            if parts
                .next()
                .and_then(|s| s.strip_prefix("cpu"))
                .is_some_and(|s| s.parse::<usize>().is_ok())
            {
                ticks.0 += parts.next().ok_or("missing total ticks")?.parse::<u64>()?;
                ticks.1 += parts.next().ok_or("missing idle ticks")?.parse::<u64>()?;
            }
        }
        Ok(ticks)
    };
    let before = ticks();
    // btest reads the workspaces and the suites it runs. The toolchain is for bdev build.
    let mut roots = layout.roots.clone();
    roots.remove("toolchain");
    let inputs = programs.iter().filter_map(|name| layout.suites.get(name));
    let packages = inputs.flatten().cloned().collect();
    sync(
        checkout,
        &remote,
        true,
        &manifest,
        &roots,
        Some(&packages),
        state,
    )?;
    match (before, ticks()) {
        (Ok(before), Ok(after)) if after.0 > before.0 => {
            let elapsed = after.0 - before.0;
            let busy = elapsed.saturating_sub(after.1.saturating_sub(before.1));
            eprintln!("Box CPU during sync: {}% busy", 100 * busy / elapsed);
        }
        _ => eprintln!("Box CPU during sync unavailable"),
    }
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?;
    let own = |name: &String| {
        let inputs = layout.suites.get(name);
        inputs.is_some_and(|inputs| inputs.contains(&format!("{}/{name}", WORKSPACES[1])))
    };
    let (own, wonderland) = programs.into_iter().partition(own);
    let programs = [(WORKSPACES[0], wonderland), (WORKSPACES[1], own)];
    let receipt = runs.join(format!("{}-{:09}.json", now.as_secs(), now.subsec_nanos()));
    run_btest(
        &remote,
        config.btest_path.as_deref().unwrap_or("btest"),
        links,
        &programs,
        paths.as_ref(),
        &receipt,
        &mut io::stdout().lock(),
    )
}

/// The box's shell refuses a command of 64 or more words, and btest passes
/// Cargo two words for each package. The release sweep ran batches of 25.
const BATCH: usize = 25;

pub(super) fn run_btest(
    remote: &BoxPaths<'_>,
    runner: &str,
    links: Option<&str>,
    programs: &[(&str, Vec<String>)],
    paths: Option<&BTreeSet<String>>,
    receipt: &Path,
    output: &mut impl Write,
) -> Result<ExitCode> {
    let mut words: Vec<&str> = Vec::new();
    // Only pass the operator's explicit package approval for a named run.
    // btest still verifies the manifest and exact package before elevation.
    let approval;
    if let Ok(name) = env::var("BTEST_ALLOW_ROOT") {
        if paths.is_some()
            || !name.split(',').all(|package| {
                identifier(package)
                    && programs
                        .iter()
                        .any(|(_, names)| names.iter().any(|selected| selected == package))
            })
        {
            return Err("BTEST_ALLOW_ROOT requires an explicitly selected package".into());
        }
        approval = format!("BTEST_ALLOW_ROOT={name}");
        words.push(&approval);
    }
    words.extend([runner, "run"]);
    if let Some(dir) = links {
        words.extend(["--links", dir]);
    }
    let mut code = 0;
    // Each run takes the workspace and the packages of one batch. With paths, btest selects them.
    let mut runs = Vec::new();
    // btest refuses a repeated name, but it sees only its own batch.
    let mut seen = BTreeSet::new();
    for (workspace, names) in programs {
        if let Some(name) = names.iter().find(|name| !seen.insert(*name)) {
            return Err(format!("repeated package {name}").into());
        }
        let size = if paths.is_some() { usize::MAX } else { BATCH };
        runs.extend(names.chunks(size).map(|names| (workspace, names)));
    }
    let mut summaries = Vec::new();
    let mut failure = None;
    for (index, (workspace, names)) in runs.iter().enumerate() {
        let workspace = format!("BTEST_WORKSPACE={}/{workspace}", remote.source);
        let mut words = [&["/bin/env", workspace.as_str()], &words[..]].concat();
        let mut input = Stdio::null();
        if let Some(paths) = paths {
            words.extend(["--changed", "-"]);
            let mut file = tempfile::tempfile()?;
            for path in paths {
                writeln!(file, "{path}")?;
            }
            file.rewind()?;
            input = file.into();
        } else {
            words.extend(names.iter().map(String::as_str));
        }
        words.push("--json");
        match run_batch(remote, &words, input, output, &mut code) {
            Ok(summary) => summaries.push(summary),
            Err(error) => {
                let left: Vec<_> = runs[index..]
                    .iter()
                    .map(|(_, names)| names.join(", "))
                    .collect();
                failure = Some(format!("{error}. Not run to the end: {}", left.join(", ")));
                break;
            }
        }
    }
    let mut report = match failure {
        Some(error) if summaries.is_empty() => Err(error.into()),
        failure => {
            code = code.max(failure.is_some().into());
            merge(summaries, failure)
        }
    };
    if let Ok(bytes) = &report {
        if let Err(error) = output.write_all(bytes).and_then(|()| output.flush()) {
            eprintln!("bdev: could not stream btest output: {error}");
        }
    }
    report = report.and_then(|bytes| {
        let mut file =
            tempfile::NamedTempFile::new_in(receipt.parent().ok_or("missing run directory")?)?;
        file.write_all(&bytes)?;
        file.persist_noclobber(receipt)?;
        Ok(bytes)
    });
    match report {
        Ok(_) => eprintln!("Saved {}", receipt.display()),
        Err(error) if code == 0 => return Err(error),
        Err(error) => eprintln!("bdev: could not save the btest summary: {error}"),
    }
    Ok(ExitCode::from(code))
}

/// Run btest once. Keep the highest exit status in `code`.
fn run_batch(
    remote: &BoxPaths<'_>,
    words: &[&str],
    stdin: Stdio,
    output: &mut impl Write,
    code: &mut u8,
) -> Result<Vec<u8>> {
    let mut child = remote
        .ssh(words)
        .stdin(stdin)
        .stdout(Stdio::piped())
        .spawn()?;
    let stdout = BufReader::new(child.stdout.take().unwrap());
    let report = collect_summary(stdout, output);
    let status = child.wait()?;
    let status = status
        .code()
        .and_then(|code| u8::try_from(code).ok())
        .unwrap_or(1);
    *code = status.max(*code);
    report
}

/// Join the batches' summaries into the one that a single run would give.
/// `error` marks a run that stopped early, which release_records.py refuses.
fn merge(mut summaries: Vec<Vec<u8>>, error: Option<String>) -> Result<Vec<u8>> {
    if summaries.len() == 1 && error.is_none() {
        return Ok(summaries.remove(0));
    }
    let mut merged = libjson::Map::new();
    let mut paths = Vec::new();
    for bytes in &summaries {
        let mut next: libjson::Map = libjson::from_slice(bytes)?;
        paths.extend(next.remove("path"));
        for (key, value) in next {
            let Some(old) = merged.get_mut(&key) else {
                merged.insert(key, value);
                continue;
            };
            match (key.as_str(), old, value) {
                ("selection" | "unknown" | "suites", Value::Array(old), Value::Array(value)) => {
                    old.extend(value);
                }
                ("wallMs", old, value) => {
                    *old = (old.as_u64().unwrap_or(0) + value.as_u64().unwrap_or(0)).into();
                }
                // The first batch's start is the run's, and one error is enough.
                ("startedAtUnixMs" | "error" | "reportError", ..) => {}
                (_, old, value) if *old == value => {}
                _ => return Err(format!("the box's {key} changed between batches").into()),
            }
        }
    }
    merged.insert("paths".into(), paths.into());
    if let Some(error) = error {
        merged.insert("error".into(), error.into());
    }
    Ok(format!("{}\n", Value::from(merged)).into_bytes())
}

/// Pass the case lines through, and return the summary instead of printing it.
fn collect_summary(mut stdout: impl BufRead, output: &mut impl Write) -> Result<Vec<u8>> {
    let mut summary = None;
    let mut stream_error = None;
    let mut line = Vec::new();
    while stdout.read_until(b'\n', &mut line)? != 0 {
        if libjson::from_slice::<Value>(&line)
            .is_ok_and(|record| record.get("kind").and_then(Value::as_str) == Some("summary"))
        {
            summary = Some(std::mem::take(&mut line));
        } else if let Err(error) = output.write_all(&line).and_then(|()| output.flush()) {
            stream_error.get_or_insert(error);
        }
        line.clear();
    }
    if let Some(error) = stream_error {
        eprintln!("bdev: could not stream btest output: {error}");
    }
    summary.ok_or_else(|| "btest did not return a JSON summary".into())
}
