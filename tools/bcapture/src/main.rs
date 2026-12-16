use bu_case::{Case, Fixture, Goldens, Stdout, Suite, MAX_OUTPUT};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use tempfile::{tempdir, NamedTempFile};
use wait_timeout::ChildExt;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const DEBIAN: &str =
    "debian@sha256:e67eeead736ff7bbe258ef088bff683635c561b1fcfefad0806c1df4ab49ce0e";

enum Oracle {
    Brew(PathBuf),
    Debian(String),
}

impl Oracle {
    fn new(binary: &str, debian: bool) -> Result<Self> {
        let name = match binary {
            "gawk" => "awk",
            "bracket" => "[",
            _ => binary,
        };
        if debian {
            let name = if name == "awk" { "gawk" } else { name };
            return Ok(Self::Debian(format!("/usr/bin/{name}")));
        }
        if matches!(name, "xargs" | "env" | "nice" | "nohup") {
            return Err(format!("{name} can launch host commands, use --debian").into());
        }
        let formula = match name {
            "bc" | "dc" => "bc",
            "find" | "locate" | "updatedb" => "findutils",
            "grep" | "egrep" | "fgrep" => "grep",
            "sed" => "gnu-sed",
            "awk" => "gawk",
            "diff" | "diff3" | "sdiff" | "cmp" => "diffutils",
            "clear" | "tput" | "tset" => "ncurses",
            "which" => "gnu-which",
            "tree" => "tree",
            _ => "coreutils",
        };
        let executable = if matches!(name, "bc" | "dc" | "clear" | "tput" | "tset" | "tree") {
            name.to_owned()
        } else {
            format!("g{name}")
        };
        let custom = std::env::var("HOMEBREW_PREFIX").ok();
        for prefix in custom
            .iter()
            .map(String::as_str)
            .chain(["/opt/homebrew", "/usr/local"])
        {
            let path = Path::new(prefix).join(format!("opt/{formula}/bin/{executable}"));
            if path.is_file() {
                return Ok(Self::Brew(path));
            }
        }
        Err(format!("install Homebrew {formula} for {executable}").into())
    }

    fn image(&self) -> &'static str {
        match self.name() {
            // The optional column image adds bsdextrautils to bookworm-slim.
            "column" => option_env!("BCAPTURE_COLUMN_IMAGE").unwrap_or(DEBIAN),
            "cal" => "breenix-p2c-util",
            "patch" => "breenix-w2f-patch",
            "hexdump" | "hd" | "xxd" | "dos2unix" | "unix2dos" | "strings" | "getopt" => {
                "breenix-p2c-oracle"
            }
            _ => DEBIAN,
        }
    }

    fn name(&self) -> &str {
        self.path().rsplit('/').next().unwrap()
    }

    fn path(&self) -> &str {
        match self {
            Self::Brew(path) => path.to_str().unwrap(),
            Self::Debian(path) => path,
        }
    }

    fn command(&self, scratch: &Path, case: Option<&Case>) -> Result<Command> {
        let mut env = vec![
            "PATH=/usr/bin:/bin".to_owned(),
            "HOME=.".into(),
            "TZ=UTC".into(),
        ];
        let mut locale = "C.UTF-8";
        if let Some(case) = case {
            for (key, value) in &case.env {
                if key == "LC_ALL" && matches!(value.as_str(), "C" | "C.UTF-8") {
                    locale = value;
                } else if matches!(key.as_str(), "PATH" | "HOME" | "TZ" | "LC_ALL") {
                    if !env.contains(&format!("{key}={value}")) {
                        return Err(format!("cannot override {key}").into());
                    }
                } else if key == "TMPDIR" {
                    return Err("TMPDIR is reserved for scratch files".into());
                } else if key.starts_with("DYLD_") || key.starts_with("LD_") {
                    return Err("loader variables are unsupported".into());
                } else {
                    env.push(format!("{key}={value}"));
                }
            }
        }
        env.push(format!("LC_ALL={locale}"));
        match self {
            Self::Brew(path) => {
                let mut cmd = Command::new("/usr/bin/sandbox-exec");
                cmd.current_dir(scratch).env_clear();
                for entry in env {
                    let (key, value) = entry.split_once('=').unwrap();
                    cmd.env(key, value);
                }
                // Keep sort's spill files out of the fixture directory.
                let tmp = scratch.with_file_name("tmp");
                cmd.env("TMPDIR", &tmp)
                    .arg("-D")
                    .arg(format!("ORACLE={}", path.canonicalize()?.display()))
                    .arg("-D")
                    .arg(format!("TMP={}", tmp.display()))
                    .arg("-D")
                    .arg(format!("ROOT={}", scratch.display()))
                    .arg("-p")
                    .arg(
                        r#"(version 1)
                        (allow default)
                        (deny network* process-fork process-exec file-write*)
                        (allow process-exec (literal (param "ORACLE")))
                        (allow file-write* (subpath (param "ROOT"))
                            (subpath (param "TMP")) (literal "/dev/null"))"#,
                    )
                    .arg(path);
                if let Some(case) = case {
                    cmd.args(&case.argv);
                }
                Ok(cmd)
            }
            Self::Debian(path) => {
                let mut cmd = Command::new("docker");
                cmd.args([
                    "run",
                    "--rm",
                    "-i",
                    "--network=none",
                    "--read-only",
                    "--cap-drop=ALL",
                    "--security-opt=no-new-privileges",
                    "--pids-limit=16",
                    "--tmpfs=/work",
                    "--tmpfs=/tmp",
                    "--mount",
                ])
                .arg(format!(
                    "type=bind,src={},dst=/fixture,readonly",
                    scratch.display()
                ))
                .args([
                    "-w",
                    "/work",
                    self.image(),
                    "/bin/sh",
                    "-c",
                    if case.is_some_and(|c| c.argv.iter().any(|a| a.to_str().is_none())) {
                        include_str!("byte-args.sh")
                    } else {
                        r#"cp -a /fixture/. . || exit 125; exec /usr/bin/env -i "$@""#
                    },
                    "bcapture",
                ])
                .args(env);
                if let Some(case) = case {
                    if !matches!(case.stdout, Stdout::Capture) {
                        return Err("pipe-specific cases require Homebrew".into());
                    }
                    cmd.args(["/usr/bin/timeout", "-s", "KILL"])
                        .arg(format!("{}s", case.timeout.as_secs_f64()));
                }
                cmd.arg(path);
                if let Some(case) = case.filter(|c| c.argv.iter().any(|a| a.to_str().is_none())) {
                    // Docker transports argv as JSON. Encode every operand so
                    // literal backslashes cannot be confused with escapes.
                    cmd.arg(case.argv.len().to_string());
                    for arg in &case.argv {
                        use std::fmt::Write;
                        let mut encoded = String::new();
                        for b in arg.as_encoded_bytes() {
                            write!(encoded, "\\0{b:03o}")?;
                        }
                        cmd.arg(encoded);
                    }
                } else if let Some(case) = case {
                    cmd.args(&case.argv);
                }
                Ok(cmd)
            }
        }
    }

    fn version(&self) -> Result<String> {
        let scratch = tempdir()?;
        let ncurses = matches!(self.name(), "clear" | "tput" | "tset");
        // test treats --version as an expression. Its companion [ in the
        // same coreutils installation reports the release.
        let companion;
        let reporter = if matches!(self.name(), "test" | "gtest") {
            companion = Self::new("bracket", matches!(self, Self::Debian(_)))?;
            &companion
        } else {
            self
        };
        let output = reporter
            .command(&scratch_tree(scratch.path())?, None)?
            .arg(if ncurses {
                "-V"
            } else if self.name() == "xxd" {
                "-v"
            } else {
                "--version"
            })
            .output()?;
        let banner = std::str::from_utf8(
            if matches!(self.name(), "xxd" | "dos2unix" | "unix2dos") && output.stdout.is_empty() {
                &output.stderr
            } else {
                &output.stdout
            },
        )?;
        let version = banner.lines().next().unwrap_or("");
        let dd_prefix = "dd (coreutils) ";
        let verified = if matches!(self.name(), "cal" | "hexdump" | "hd" | "getopt") {
            version.contains("util-linux")
        } else if matches!(self.name(), "dos2unix" | "unix2dos" | "xxd") {
            version.starts_with(&format!("{} ", self.name()))
        } else if ncurses {
            version.starts_with("ncurses ")
        } else if matches!(self.name(), "bc" | "dc") {
            version.starts_with(&format!("{} ", self.name()))
                && banner.contains("Free Software Foundation")
        } else if matches!(self, Self::Debian(_)) && matches!(self.name(), "column" | "rev") {
            version.starts_with(&format!("{} from util-linux ", self.name()))
        } else if self.name() == "getconf" {
            version.starts_with("getconf (Debian GLIBC ")
                || version.starts_with("getconf (GNU libc) ")
        } else if self.name() == "tree" {
            version.starts_with("tree v")
        } else if matches!(self.name(), "dd" | "gdd") && version.starts_with(dd_prefix) {
            // Some dd releases omit the vendor. Require the exact release
            // reported by GNU cp alongside this executable.
            let cp = match self {
                Self::Brew(path) => Self::Brew(path.with_file_name("gcp")),
                Self::Debian(_) => Self::Debian("/usr/bin/cp".into()),
            };
            cp.version()?.ends_with(&format!(
                "cp (GNU coreutils) {}",
                &version[dd_prefix.len()..]
            ))
        } else {
            version.contains("GNU")
        };
        // GNU false returns failure even when printing its version.
        let expected = i32::from(matches!(self.name(), "false" | "gfalse"));
        if output.status.code() != Some(expected)
            || !verified
            || !version.bytes().any(|b| b.is_ascii_digit())
        {
            return Err(format!(
                "cannot verify {} {} ({}, {version:?}): {}",
                if ncurses { "ncurses" } else { "GNU" },
                self.name(),
                output.status,
                String::from_utf8_lossy(&output.stderr)
            )
            .into());
        }
        let source = match self {
            Self::Brew(_) => "Homebrew",
            Self::Debian(_) => self.image(),
        };
        Ok(format!("{source} {}\t{version}", self.name()))
    }
}

fn scratch_tree(parent: &Path) -> io::Result<PathBuf> {
    let work = parent.join("work");
    fs::create_dir(&work)?;
    fs::create_dir(parent.join("tmp"))?;
    work.canonicalize()
}

fn drain(reader: impl Read, limit: usize) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reader.take(limit as u64).read_to_end(&mut bytes)?;
    if bytes.len() > MAX_OUTPUT {
        return Err(io::Error::other("output exceeds 1 MiB"));
    }
    Ok(bytes)
}

fn capture(suite: &Path, oracle: &Oracle, case: &Case) -> Result<Goldens> {
    if oracle.name() == "gfind"
        && case.argv.iter().any(|arg| {
            matches!(
                arg.to_str().unwrap_or_default(),
                "-exec" | "-execdir" | "-ok" | "-okdir"
            )
        })
    {
        return Err("find actions requiring subprocesses need --debian".into());
    }
    if case.argv.iter().any(|arg| {
        matches!(
            arg.to_str().unwrap_or_default(),
            "--help" | "--hel" | "--he" | "--h" | "-help"
        ) || (oracle.name() == "gawk" && arg == "-h")
    }) {
        return Err("write help cases manually".into());
    }
    let tmp = tempdir()?;
    let root = scratch_tree(tmp.path())?;
    if let Some(name) = &case.fixture {
        let spec = fs::read_to_string(suite.join("fixtures").join(format!("{name}.json")))?;
        Fixture::parse(&spec)?.materialize(&root)?;
    }
    let stdin = match File::open(suite.join("inputs").join(format!("{}.in", case.id))) {
        Ok(file) => Stdio::from(file),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Stdio::null(),
        Err(e) => return Err(e.into()),
    };
    let stdout = match case.stdout {
        Stdout::Closed => Stdio::from(io::pipe()?.0),
        _ => Stdio::piped(),
    };
    let mut child = oracle
        .command(&root, Some(case))?
        .stdin(stdin)
        .stdout(stdout)
        .stderr(Stdio::piped())
        .spawn()?;
    let limit = match case.stdout {
        Stdout::Prefix(n) => n,
        _ => MAX_OUTPUT + 1,
    };
    let stdout = child.stdout.take();
    let stderr = child.stderr.take().unwrap();
    // Drop the prefix pipe immediately after the requested bytes, before waiting for SIGPIPE.
    let out = thread::spawn(move || stdout.map_or(Ok(Vec::new()), |r| drain(r, limit)));
    let err = thread::spawn(move || drain(stderr, MAX_OUTPUT + 1));
    let status = match oracle {
        Oracle::Brew(_) => match child.wait_timeout(case.timeout)? {
            Some(status) => status,
            None => {
                child.kill()?;
                child.wait()?;
                return Err("oracle timed out".into());
            }
        },
        Oracle::Debian(_) => child.wait()?,
    };
    let out = out.join().unwrap()?;
    let raw = err.join().unwrap()?;
    let diagnostic = String::from_utf8_lossy(&raw);
    if diagnostic.contains("Operation not permitted")
        || diagnostic.contains("Read-only file system")
        || diagnostic.contains("failed to run command")
    {
        return Err(format!("possible sandbox restriction: {diagnostic}").into());
    }
    if [&out, &raw].iter().any(|stream| {
        stream
            .split(|&b| b == b'\n')
            .any(|line| line.starts_with(b"Usage: ") || line.starts_with(b"usage: "))
    }) {
        return Err("usage text must be written manually".into());
    }
    if matches!(oracle, Oracle::Debian(_)) && !matches!(status.code(), Some(0..=123)) {
        return Err(format!(
            "container or command failed ({status}): {}",
            String::from_utf8_lossy(&raw)
        )
        .into());
    }
    let status = match status.code() {
        Some(code) => code.to_string(),
        None => format!("signal:{}", status.signal().ok_or("unknown status")?),
    };
    let err = bu_case::normalize_stderr(&raw, Path::new(oracle.path()));
    Ok(Goldens { out, err, status })
}

mod revisions;
fn run() -> Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let (debian, dir) = match args.as_slice() {
        [dir] => (false, dir),
        [flag, dir] if flag == "--debian" => (true, dir),
        _ => return Err("usage: bcapture [--debian] SUITE_DIR".into()),
    };
    let dir = Path::new(dir);
    let suite = Suite::parse(&fs::read_to_string(dir.join("manifest.json"))?)?;
    let cases: Vec<_> = suite.cases.iter().filter(|c| c.source == "gnu").collect();
    if cases.is_empty() {
        return Err("suite has no GNU cases".into());
    }
    let oracle = Oracle::new(&suite.binary, debian)?;
    let version = oracle.version()?;
    let golden = dir.join("golden");
    if !golden.exists() {
        fs::create_dir(&golden)?;
    }
    if !golden.symlink_metadata()?.is_dir() {
        return Err("expected a golden directory".into());
    }
    let mut staged = Vec::new();
    let mut stage = |name: String, bytes: &[u8]| -> Result<()> {
        let mut file = NamedTempFile::new_in(&golden)?;
        file.write_all(bytes)?;
        staged.push((file, golden.join(name)));
        Ok(())
    };
    let mut records = String::new();
    let mut batch = if debian
        && suite.binary == "diff"
        && std::env::var_os("BCAPTURE_DIFF_HISTORY").is_some()
    {
        Some(revisions::capture(dir, &cases)?.into_iter())
    } else {
        None
    };
    for case in cases {
        let id = &case.id;
        let result = if let Some(results) = &mut batch {
            results.next().ok_or("missing revision")?
        } else {
            capture(dir, &oracle, case).map_err(|e| format!("{id}: {e}"))?
        };
        stage(format!("{id}.out"), &result.out)?;
        stage(format!("{id}.err"), &result.err)?;
        stage(
            format!("{id}.status"),
            format!("{}\n", result.status).as_bytes(),
        )?;
        records.push_str(&format!("{id}\t{version}\n"));
    }
    stage("ORACLE".into(), records.as_bytes())?;
    for (file, path) in staged {
        file.persist(path)?;
    }
    Ok(())
}

fn main() {
    if let Err(error) = run() {
        eprintln!("bcapture: {error}");
        std::process::exit(1);
    }
}
