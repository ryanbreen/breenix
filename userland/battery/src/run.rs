//! Run a battery's steps in one fresh work directory and record each.
use crate::record::{escape, Step};
use crate::script::Script;
use std::{
    collections::BTreeMap,
    ffi::{OsStr, OsString},
    fs::{self, File, FileTimes},
    io::{self, BufRead, BufReader, Read},
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        fs::{MetadataExt, PermissionsExt},
        process::{CommandExt, ExitStatusExt},
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant, SystemTime},
};

/// Each input file and directory starts at 2026-01-01 00:00:00 UTC.
pub const EPOCH: u64 = 1_767_225_600;
/// The most a step may print on each stream.
const STREAM_LIMIT: u64 = 16 << 20;

pub struct Setup {
    /// PATH for the steps; it selects the implementation under test.
    pub path: OsString,
    /// The step interpreter, run as `SH -c STEP`.
    pub sh: PathBuf,
    pub fixtured: Option<PathBuf>,
    pub step_limit: Duration,
}

pub struct Outcome {
    pub steps: Vec<Step>,
    /// The steps' own wall time, spawn to exit, summed.
    pub elapsed: Duration,
}

fn context(what: impl std::fmt::Display) -> impl FnOnce(io::Error) -> String {
    move |e| format!("{what}: {e}")
}

/// Copy the battery's input tree, keeping only the execute bits of each
/// file's mode, and give each copy the fixed time.
fn stage(from: &Path, to: &Path) -> Result<(), String> {
    let times = FileTimes::new()
        .set_accessed(SystemTime::UNIX_EPOCH + Duration::from_secs(EPOCH))
        .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(EPOCH));
    if from.is_dir() {
        let mut entries: Vec<_> = fs::read_dir(from)
            .map_err(context(from.display()))?
            .collect::<Result<_, _>>()
            .map_err(context(from.display()))?;
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let source = entry.path();
            let dest = to.join(entry.file_name());
            let kind = entry.file_type().map_err(context(source.display()))?;
            if kind.is_dir() {
                fs::create_dir(&dest).map_err(context(dest.display()))?;
                stage(&source, &dest)?;
            } else if kind.is_file() {
                fs::copy(&source, &dest).map_err(context(dest.display()))?;
                let exec = entry.metadata().map_err(context(source.display()))?.mode() & 0o111;
                fs::set_permissions(&dest, fs::Permissions::from_mode(0o644 | exec))
                    .map_err(context(dest.display()))?;
                File::options()
                    .write(true)
                    .open(&dest)
                    .and_then(|f| f.set_times(times))
                    .map_err(context(dest.display()))?;
            } else {
                return Err(format!("{}: inputs are files and directories", source.display()));
            }
        }
    }
    File::open(to)
        .and_then(|f| f.set_times(times))
        .map_err(context(to.display()))
}

#[derive(Clone, PartialEq, Eq)]
enum Entry {
    File { mode: u32, sha: String },
    Dir { mode: u32 },
    Link { target: Vec<u8> },
}

impl Entry {
    fn record(&self, path: &[u8]) -> String {
        let path = escape(path);
        match self {
            Self::File { mode, sha } => format!("file {mode:04o} {sha} {path}"),
            Self::Dir { mode } => format!("dir {mode:04o} {path}"),
            Self::Link { target } => format!("link {} {path}", escape(target)),
        }
    }
}

fn sha256(path: &Path) -> io::Result<String> {
    let mut hash = bu_hash::new("sha256", None).ok_or_else(|| io::Error::other("no sha256"))?;
    let mut file = File::open(path)?;
    let mut buffer = vec![0; 1 << 16];
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
    }
    Ok(hash.finish().iter().map(|b| format!("{b:02x}")).collect())
}

type Tree = BTreeMap<Vec<u8>, Entry>;

/// Walk the work directory, hashing every file. No digest is reused from
/// an earlier walk: a step can rewrite a file and restore its size and
/// times (`cp -p`, `touch -r`, an extractor), so metadata cannot show that
/// the contents are unchanged. A file whose name ends in one of `encoded`
/// gets the digest `encoded`.
fn snapshot(root: &Path, encoded: &[String]) -> Result<Tree, String> {
    let mut tree = Tree::new();
    let mut pending = vec![(root.to_path_buf(), Vec::new())];
    while let Some((dir, prefix)) = pending.pop() {
        for entry in fs::read_dir(&dir).map_err(context(dir.display()))? {
            let entry = entry.map_err(context(dir.display()))?;
            let path = entry.path();
            let mut key = prefix.clone();
            if !key.is_empty() {
                key.push(b'/');
            }
            key.extend_from_slice(entry.file_name().as_bytes());
            let meta = fs::symlink_metadata(&path).map_err(context(path.display()))?;
            let mode = meta.mode() & 0o7777;
            let value = if meta.file_type().is_symlink() {
                let target = fs::read_link(&path).map_err(context(path.display()))?;
                Entry::Link { target: target.into_os_string().into_vec() }
            } else if meta.is_dir() {
                pending.push((path, key.clone()));
                Entry::Dir { mode }
            } else {
                let sha = if encoded.iter().any(|s| key.ends_with(s.as_bytes())) {
                    "encoded".into()
                } else {
                    sha256(&path).map_err(context(path.display()))?
                };
                Entry::File { mode, sha }
            };
            tree.insert(key, value);
        }
    }
    Ok(tree)
}

fn changes(before: &Tree, after: &Tree) -> Vec<String> {
    let mut out = Vec::new();
    let mut paths: Vec<&Vec<u8>> = before.keys().chain(after.keys()).collect();
    paths.sort();
    paths.dedup();
    for path in paths {
        let (old, new) = (before.get(path), after.get(path));
        match (old, new) {
            (_, Some(new)) => {
                if old.map(|o| o.record(path)) != Some(new.record(path)) {
                    out.push(new.record(path));
                }
            }
            (Some(_), None) => out.push(format!("gone {}", escape(path))),
            (None, None) => {}
        }
    }
    out
}

fn replace_all(bytes: &mut Vec<u8>, from: &[u8], to: &[u8]) {
    if from.is_empty() {
        return;
    }
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i..].starts_with(from) {
            out.extend_from_slice(to);
            i += from.len();
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    *bytes = out;
}

/// The fixture server, stopped when dropped.
struct Server(Child);
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start_server(program: &Path, fixture: &Path, limit: Duration) -> Result<Server, String> {
    let mut child = Command::new(program)
        .arg(fixture)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .map_err(context(program.display()))?;
    let stdout = child.stdout.take().expect("piped");
    let server = Server(child);
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut lines = BufReader::new(stdout).lines();
        let ready = lines.any(|l| l.is_ok_and(|l| l == "ready"));
        let _ = tx.send(ready);
        // Keep reading so the server cannot block on a full pipe.
        lines.for_each(drop);
    });
    match rx.recv_timeout(limit) {
        Ok(true) => Ok(server),
        _ => Err(format!("{} did not report ready", program.display())),
    }
}

/// The loopback address fixtured listens on by default.
pub fn loopback() -> String {
    std::net::Ipv4Addr::LOCALHOST.to_string()
}

fn status_text(status: std::process::ExitStatus) -> String {
    match (status.code(), status.signal()) {
        (Some(code), _) => code.to_string(),
        (None, Some(signal)) => format!("signal:{signal}"),
        _ => "unknown".into(),
    }
}

pub fn run(battery: &Path, script: &Script, setup: &Setup, root: &Path) -> Result<Outcome, String> {
    fs::create_dir(root).map_err(context(root.display()))?;
    fs::set_permissions(root, fs::Permissions::from_mode(0o700)).map_err(context(root.display()))?;
    let work = root.join("work");
    let tmp = root.join("tmp");
    for dir in [&work, &tmp] {
        fs::create_dir(dir).map_err(context(dir.display()))?;
    }
    stage(&battery.join("input"), &work)?;
    let host = loopback();
    let _server = match &script.fixture {
        Some(fixture) => {
            let program = setup
                .fixtured
                .as_deref()
                .ok_or("this battery needs --fixtured")?;
            Some(start_server(program, &battery.join(fixture), setup.step_limit)?)
        }
        None => None,
    };
    let mut env: Vec<(&str, OsString)> = vec![
        ("PATH", setup.path.clone()),
        ("HOME", work.clone().into_os_string()),
        ("TMPDIR", tmp.into_os_string()),
        ("TZ", "UTC".into()),
        ("LC_ALL", script.locale.clone().into()),
    ];
    if script.fixture.is_some() {
        env.push(("FIXTURE_HOST", host.clone().into()));
    }
    let mut tree = snapshot(&work, &script.encoded)?;
    let mut steps = Vec::new();
    let mut elapsed = Duration::ZERO;
    for (_, line) in &script.steps {
        let started = Instant::now();
        let mut child = Command::new(&setup.sh)
            .arg("-c")
            .arg(OsStr::from_bytes(line))
            .current_dir(&work)
            .env_clear()
            .envs(env.iter().map(|(k, v)| (k, v)))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0)
            .spawn()
            .map_err(context(setup.sh.display()))?;
        let pid = child.id();
        let (tx, rx) = mpsc::channel();
        for (index, stream) in [
            Box::new(child.stdout.take().expect("piped")) as Box<dyn Read + Send>,
            Box::new(child.stderr.take().expect("piped")),
        ]
        .into_iter()
        .enumerate()
        {
            let tx = tx.clone();
            thread::spawn(move || {
                let mut bytes = Vec::new();
                let result = stream.take(STREAM_LIMIT).read_to_end(&mut bytes);
                let _ = tx.send((index, result.map(|_| bytes)));
            });
        }
        drop(tx);
        let deadline = started + setup.step_limit;
        let mut streams = [Vec::new(), Vec::new()];
        for _ in 0..2 {
            let left = deadline.saturating_duration_since(Instant::now());
            match rx.recv_timeout(left) {
                Ok((index, Ok(bytes))) => streams[index] = bytes,
                Ok((_, Err(e))) => return Err(format!("reading a step's output: {e}")),
                Err(_) => {
                    let _ = bu_sys::kill_process_group(pid);
                    let _ = child.wait();
                    return Err(format!(
                        "step '{}' ran past {} seconds",
                        String::from_utf8_lossy(line),
                        setup.step_limit.as_secs()
                    ));
                }
            }
        }
        let status = child.wait().map_err(context("wait"))?;
        elapsed += started.elapsed();
        // Stop what the step left running in its process group.
        let _ = bu_sys::kill_process_group(pid);
        let [mut stdout, mut stderr] = streams;
        if script.masks.contains("loopback") {
            replace_all(&mut stdout, host.as_bytes(), b"{loopback}");
            replace_all(&mut stderr, host.as_bytes(), b"{loopback}");
        }
        let after = snapshot(&work, &script.encoded)?;
        steps.push(Step {
            line: line.clone(),
            status: status_text(status),
            stdout,
            stderr,
            files: changes(&tree, &after),
        });
        tree = after;
    }
    Ok(Outcome { steps, elapsed })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changes_name_new_changed_and_removed_paths() {
        let file = |sha: &str| Entry::File { mode: 0o644, sha: sha.into() };
        let before: Tree = [(b"a".to_vec(), file("1")), (b"b".to_vec(), file("2"))].into();
        let after: Tree = [
            (b"a".to_vec(), file("1")),
            (b"c\n".to_vec(), Entry::Dir { mode: 0o755 }),
            (b"d".to_vec(), Entry::Link { target: b"a".to_vec() }),
        ]
        .into();
        assert_eq!(changes(&before, &after), ["gone b", "dir 0755 c\\x0a", "link a d"]);
        let mut bytes = b"at host:5 and host".to_vec();
        replace_all(&mut bytes, b"host", b"{loopback}");
        assert_eq!(bytes, b"at {loopback}:5 and {loopback}");
    }

    /// `cp -p a b` rewrites b in place at b's own size and mtime; the step's
    /// record must still show b's new digest.
    #[test]
    fn an_overwrite_that_keeps_size_and_mtime_is_recorded() {
        let root = std::env::temp_dir().join(format!("battery-overwrite-{}", std::process::id()));
        let input = root.join("battery/input");
        fs::create_dir_all(&input).unwrap();
        fs::write(input.join("a"), b"aaaa").unwrap();
        fs::write(input.join("b"), b"bbbb").unwrap();
        let script = Script {
            locale: "C".into(),
            steps: vec![(1, b"cp -p a b".to_vec())],
            ..Default::default()
        };
        let setup = Setup {
            path: "/bin:/usr/bin".into(),
            sh: "/bin/sh".into(),
            fixtured: None,
            step_limit: Duration::from_secs(30),
        };
        let outcome = run(&root.join("battery"), &script, &setup, &root.join("run"));
        fs::remove_dir_all(&root).unwrap();
        let aaaa = "61be55a8e2f6b4e172338bddf184d6dbee29c98853e0a0485ecee7f27b9af0b4";
        assert_eq!(outcome.unwrap().steps[0].files, [format!("file 0644 {aaaa} b")]);
    }

    #[test]
    fn encoded_files_are_recorded_without_a_digest() {
        let root = std::env::temp_dir().join(format!("battery-snapshot-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        fs::write(root.join("a.gz"), b"x").unwrap();
        fs::write(root.join("b.txt"), b"x").unwrap();
        let tree = snapshot(&root, &[".gz".into()]);
        fs::remove_dir_all(&root).unwrap();
        let tree = tree.unwrap();
        let x = "2d711642b726b04401627ca9fbac32f5c8530fb1903cc4db02258717921a4881";
        assert_eq!(
            changes(&Tree::new(), &tree)
                .iter()
                .map(|l| l.split(' ').skip(2).collect::<Vec<_>>().join(" "))
                .collect::<Vec<_>>(),
            ["encoded a.gz".to_owned(), format!("{x} b.txt")]
        );
    }
}
