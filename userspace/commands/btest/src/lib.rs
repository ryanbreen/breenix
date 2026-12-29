mod accounts;
mod cases;
mod clock;
mod console;
mod display;
mod fixture;
mod install;
mod installed;
mod ipc;
mod keyboard;
mod kmsg;
mod leftovers;
mod selection;
mod vt;

use selection::BOOTSTRAP;

use bu_case::{identifier, json::Json, package_name, Suite};
use bu_fixture::peer;
use bu_harness::{process_fixture, terminal};
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions, Permissions};
use std::io::{self, BufRead, BufReader, Write};
use std::os::fd::AsFd;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{self, Command, ExitCode, Stdio};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

const USAGE: &str = "Usage: btest run <prog>...";
const STATE: &str = "/var/lib/btest";
const CURRENT: &str = "/opt/breenix/rust/CURRENT";

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let argv: Vec<_> = argv.collect();
    if let Some(code) = console::probe(&argv) {
        return code;
    }
    if argv.get(1).is_some_and(|arg| arg == "__pty-job") {
        return ExitCode::from(u8::from(terminal::job(argv.into_iter().skip(2)).is_err()));
    }
    // The management CLI expects UTF-8, including the name.
    let Ok(command) = argv
        .into_iter()
        .map(OsString::into_string)
        .collect::<Result<Vec<_>, _>>()
    else {
        eprintln!("btest: expected UTF-8 management arguments");
        return ExitCode::FAILURE;
    };
    let args = command.get(1..).unwrap_or_default();
    match args {
        [action] if action == "__fixture" => ExitCode::from(u8::from(process_fixture::worker().is_err())),
        [action, number] if action == "__vt-restore" => {
            ExitCode::from(u8::from(vt::restore(number).is_err()))
        }
        [action, args @ ..] if matches!(action.as_str(), "install" | "rollback" | "__publish") => {
            match install::command(action, args) {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => {
                    eprintln!("btest: {error}");
                    ExitCode::from(2)
                }
            }
        }
        [help] if help == "--help" => {
            bu_diag::Diagnostics("btest").report_help(&format!("{USAGE}\n"), 0)
        }
        [version] if version == "--version" => {
            bu_diag::Diagnostics("btest").report_version(env!("CARGO_PKG_VERSION"), 0)
        }
        [action, flag, _, options @ ..]
            if action == "select"
                && flag == "--changed"
                && (options.is_empty() || matches!(options,[opt,_] if opt=="--metadata")) =>
        {
            match select(&args[1..3], options.get(1))
                .and_then(|s| write_case_line(&s.event().to_string()))
            {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("btest: {e}");
                    ExitCode::from(2)
                }
            }
        }
        [action, args @ ..] if action == "run" && !args.is_empty() => {
            let json = args.last().is_some_and(|arg| arg == "--json");
            let args = &args[..args.len() - usize::from(json)];
            match args {
                [flag, args @ ..] if flag == "--installed" => report(args, true, json),
                _ => report(args, false, json),
            }
        }
        [action, stage, id, options @ ..]
            if action == "__case-supervisor"
                && identifier(id)
                && (options.is_empty() || options == ["--json"]) =>
        {
            // The goldens were captured under umask 022, and sudo can give an account 002.
            bu_sys::replace_umask(0o022);
            match cases::supervisor(Path::new(stage), id, !options.is_empty(), &command) {
                Ok(result) => {
                    println!("{result}");
                    ExitCode::SUCCESS
                }
                Err(error) => {
                    eprintln!("btest: {error}");
                    ExitCode::from(2)
                }
            }
        }
        _ => {
            eprintln!("btest: {USAGE}");
            ExitCode::from(2)
        }
    }
}

fn run_lock() -> Result<File, String> {
    let file = File::options()
        .read(true)
        .write(true)
        .open(Path::new(STATE).join("run.lock"))
        .map_err(|e| format!("open btest run lock: {e}"))?;
    bu_sys::lock_exclusive(file.as_fd()).map_err(|e| format!("acquire btest run lock: {e}"))?;
    Ok(file)
}

fn report(packages: &[String], installed: bool, json: bool) -> ExitCode {
    let started = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock before epoch");
    let wall = Instant::now();
    let id = format!(
        "{}-{:09}-{}",
        started.as_secs(),
        started.subsec_nanos(),
        process::id()
    );
    let path = Path::new(STATE).join("runs").join(format!("{id}.json"));
    let mut fields = BTreeMap::from([
        ("kind".into(), "summary".into()),
        ("startedAtUnixMs".into(), Json::number(started.as_millis())),
        ("path".into(), path.to_string_lossy().into_owned().into()),
    ]);
    if installed {
        fields.insert("installed".into(), Json::Bool(true));
    }
    let lock = run_lock();
    let mut code = match lock
        .as_ref()
        .map_err(Clone::clone)
        .and_then(|_| run(packages, installed, &id, json))
    {
        Ok(run) => {
            fields.insert(
                "selection".into(),
                Json::Array(run.selection.into_iter().map(Json::from).collect()),
            );
            fields.insert(
                "unknown".into(),
                Json::Array(run.unknown.into_iter().map(Json::from).collect()),
            );
            fields.insert("suites".into(), Json::Array(run.suites));
            fields.insert("toolchain".into(), run.toolchain.into());
            fields.insert("tree".into(), run.tree);
            if run.failed {
                ExitCode::FAILURE
            } else {
                ExitCode::SUCCESS
            }
        }
        Err(error) => {
            fields.insert("error".into(), error.into());
            ExitCode::from(2)
        }
    };
    fields.insert("wallMs".into(), Json::number(wall.elapsed().as_millis()));
    let mut result = Json::Object(fields);
    let mut line = format!("{result}\n");
    if let Err(error) = save(&path, line.as_bytes()) {
        // Preserve the run outcome and attach a publication error to it.
        if let Json::Object(fields) = &mut result {
            fields.insert("reportError".into(), error.to_string().into());
        }
        line = format!("{result}\n");
        code = ExitCode::from(2);
    }
    if let Err(error) = io::stdout().lock().write_all(line.as_bytes()) {
        eprintln!("btest: write summary: {error}");
        return ExitCode::from(2);
    }
    code
}

fn save(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let temp = path.with_extension("tmp");
    let mut out = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temp)?;
    let result = out.write_all(bytes).and_then(|()| out.sync_all());
    drop(out);
    if let Err(error) = result.and_then(|()| fs::rename(&temp, path)) {
        let _ = fs::remove_file(&temp);
        return Err(error);
    }
    // The file sync covers its contents. Commit the rename in the parent directory.
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("run report has no parent"))?;
    File::open(parent)?.sync_all()
}

struct Run {
    selection: Vec<String>,
    unknown: Vec<String>,
    suites: Vec<Json>,
    toolchain: String,
    tree: Json,
    failed: bool,
}

struct Selection {
    home: PathBuf,
    workspace: PathBuf,
    graph: selection::Graph,
    names: Vec<String>,
    unknown: Vec<String>,
}

impl Selection {
    fn event(&self) -> Json {
        Json::object([
            (
                "selection",
                Json::Array(self.names.iter().cloned().map(Json::from).collect()),
            ),
            (
                "unknown",
                Json::Array(self.unknown.iter().cloned().map(Json::from).collect()),
            ),
        ])
    }
}

/// Breenix's own commands have a workspace, and Wonderland's commands another beside it.
const COMMANDS: &str = "userspace/commands";

/// The source tree that holds this workspace.
fn source_root(workspace: &Path) -> Result<&Path, String> {
    let depth = if workspace.ends_with(COMMANDS) { 2 } else { 1 };
    workspace
        .ancestors()
        .nth(depth)
        .ok_or_else(|| "workspace must have a parent".into())
}

// Run the same unprivileged recipe whose bytes the pass digest covers.
// A deployed launcher may predate the synced workspace.
fn cargo(workspace: &Path) -> Result<Command, String> {
    let recipe = source_root(workspace)?.join(BOOTSTRAP[0]);
    let mut cmd = Command::new("/bin/nice");
    cmd.current_dir(workspace)
        .args(["-n", "15", "/bin/sh"])
        .arg(recipe);
    Ok(cmd)
}

fn select(packages: &[String], snapshot: Option<&String>) -> Result<Selection, String> {
    if packages.is_empty() {
        return Err(USAGE.into());
    }
    let paths = if let [flag, input] = packages {
        if flag == "--changed" {
            let reader: Box<dyn BufRead> = if input == "-" {
                Box::new(io::stdin().lock())
            } else {
                Box::new(BufReader::new(
                    File::open(input).map_err(|e| format!("{input}: {e}"))?,
                ))
            };
            Some(
                reader
                    .lines()
                    .collect::<io::Result<Vec<_>>>()
                    .map_err(|e| e.to_string())?,
            )
        } else {
            None
        }
    } else {
        None
    };
    if paths.is_none() {
        let mut seen = BTreeSet::new();
        for package in packages {
            if !package_name(package) || !seen.insert(package) {
                return Err(format!("invalid or repeated package {package:?}"));
            }
        }
    }
    let home = PathBuf::from(env::var_os("HOME").ok_or("HOME is unset")?);
    let workspace = env::var_os("BTEST_WORKSPACE")
        .map_or_else(|| home.join("src/breenix/userland"), PathBuf::from);
    let workspace = workspace
        .canonicalize()
        .map_err(|e| format!("{}: {e}", workspace.display()))?;
    let metadata = if let Some(path) = snapshot {
        Json::parse(&fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?)?
    } else {
        let output = cargo(&workspace)?
            .args([
                "metadata",
                "--offline",
                "--frozen",
                "--all-features",
                "--format-version",
                "1",
            ])
            .output()
            .map_err(|e| format!("bcargo metadata: {e}"))?;
        if !output.status.success() {
            return Err(format!(
                "bcargo metadata: {}",
                String::from_utf8_lossy(&output.stderr)
            ));
        }
        Json::parse(std::str::from_utf8(&output.stdout).map_err(|e| e.to_string())?)?
    };
    let root = source_root(&workspace)?;
    let members = workspace.strip_prefix(root).map_err(|e| e.to_string())?;
    let graph = selection::Graph::parse(root, members, &metadata)?;
    let (names, unknown) = match paths {
        Some(paths) => graph.select(&paths),
        None => (packages.to_vec(), vec![]),
    };
    Ok(Selection {
        home,
        workspace,
        graph,
        names,
        unknown,
    })
}

fn run(packages: &[String], installed: bool, id: &str, json: bool) -> Result<Run, String> {
    if installed && packages.iter().any(|name| !package_name(name)) {
        return Err("--installed takes package names".into());
    }
    let selected = select(packages, None)?;
    eprintln!("{}", selected.event());
    let Selection {
        home,
        workspace,
        graph,
        names,
        unknown,
    } = selected;
    let stamp = source_root(&workspace)?.join(".btest-tree.json");
    let tree =
        Json::parse(&fs::read_to_string(&stamp).map_err(|e| format!("{}: {e}", stamp.display()))?)?;
    if !matches!(tree, Json::Object(_)) {
        return Err("tree stamp must be a JSON object".into());
    }
    let toolchain = fs::read_to_string(CURRENT)
        .map_err(|e| format!("{CURRENT}: {e}"))?
        .trim()
        .to_owned();
    if toolchain.is_empty() {
        return Err("empty toolchain id".into());
    }
    let cache = home.join(".cache/btest/target");
    let helper = |package: &str| match package {
        "strace" => traced_program(&workspace, &cache).map(Some),
        _ => Ok(None),
    };
    if installed {
        let (suites, failed) = installed::run(&names, &graph, &helper, id, json)?;
        return Ok(Run {
            selection: names,
            unknown,
            suites,
            toolchain,
            tree,
            failed,
        });
    }
    let mut results = Vec::new();
    let mut suites = Vec::new();
    for package in &names {
        let pass = graph.plan(package, &toolchain, &Path::new(STATE).join("passed"))?;
        if pass.hit()? {
            results.push(Json::object([
                ("pkg", package.clone().into()),
                ("digest", pass.digest.into()),
                ("status", "already-passed".into()),
            ]));
            continue;
        }
        let dir = &pass.dir;
        let suite = named_suite(dir, package)?;
        suites.push((pass, suite));
    }
    let mut failed = false;
    if !suites.is_empty() {
        let mut builds = release_build(cargo(&workspace)?, &cache);
        for (_, suite) in &suites {
            builds.arg("-p").arg(&suite.program);
        }
        let (build_ms, build_error) = build(builds);
        let bin_dir = cache
            .join(format!("{}-breenix", env::consts::ARCH))
            .join("release");

        for (pass, suite) in suites {
            let mut build = BTreeMap::from([("ms".into(), Json::number(build_ms))]);
            let binary = bin_dir.join(&suite.binary);
            let digest = match &build_error {
                Some(error) => Err(error.clone()),
                None => sha256(&binary),
            };
            let mut result = BTreeMap::from([
                ("digest".into(), pass.digest.clone().into()),
                ("pkg".into(), suite.program.clone().into()),
            ]);
            match digest {
                Err(error) => {
                    build.insert("status".into(), "fail".into());
                    build.insert("error".into(), error.into());
                    failed = true;
                }
                Ok(digest) => {
                    build.insert("status".into(), "ok".into());
                    build.insert("sha256".into(), digest.clone().into());
                    let cases = helper(&suite.program).and_then(|helper| {
                        run_suite(&pass.dir, &suite, &binary, helper.as_deref(), false, id, json)
                    });
                    match cases {
                        Ok(cases) => {
                            match pass.record(&cases, suite.cases.len(), &digest) {
                                Ok(complete) => failed |= !complete,
                                Err(error) => {
                                    result.insert("recordError".into(), error.into());
                                    failed = true;
                                }
                            }
                            result.extend(cases);
                        }
                        Err(error) => {
                            result.insert("error".into(), error.into());
                            failed = true;
                        }
                    }
                }
            }
            result.insert("build".into(), Json::Object(build));
            results.push(Json::Object(result));
        }
    }
    Ok(Run {
        selection: names,
        unknown,
        suites: results,
        toolchain,
        tree,
        failed,
    })
}

/// Build what the cases of strace trace: an example of bu-sys that makes the system calls its
/// arguments name. It is no command, so no image has it.
fn traced_program(workspace: &Path, cache: &Path) -> Result<PathBuf, String> {
    let mut build_calls = release_build(cargo(workspace)?, cache);
    build_calls.args(["-p", "bu-sys", "--example", "calls"]);
    match build(build_calls).1 {
        Some(error) => Err(format!("the program that the cases trace: {error}")),
        None => Ok(cache.join(format!(
            "{}-breenix/release/examples/calls",
            env::consts::ARCH
        ))),
    }
}

fn release_build(mut cmd: Command, cache: &Path) -> Command {
    cmd.args([
        "build",
        "--release",
        "--offline",
        "--frozen",
        "--target-dir",
    ])
    .arg(cache);
    cmd
}

fn build(mut builds: Command) -> (u128, Option<String>) {
    let build_start = Instant::now();
    let output = builds.output();
    let build_ms = build_start.elapsed().as_millis();
    let build_error = match output {
        Ok(output) if output.status.success() => None,
        Ok(output) => {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let stdout = String::from_utf8_lossy(&output.stdout);
            eprint!("{stderr}{stdout}");
            let lines = || stderr.lines().chain(stdout.lines());
            let detail = lines()
                .find(|line| line.trim_start().starts_with("error"))
                .or_else(|| lines().find(|line| !line.trim().is_empty()));
            Some(format!(
                "bcargo {}: {}",
                output.status,
                detail.unwrap_or("no diagnostic")
            ))
        }
        Err(error) => Some(format!("launch bcargo: {error}")),
    };
    (build_ms, build_error)
}

fn sha256(path: &Path) -> Result<String, String> {
    let output = Command::new(if cfg!(test) {
        "sha256sum"
    } else {
        "/bin/sha256sum"
    })
    .arg(path)
    .output()
    .map_err(|e| format!("hash {}: {e}", path.display()))?;
    let text = String::from_utf8_lossy(&output.stdout);
    let digest = text
        .split_whitespace()
        .next()
        .filter(|digest| {
            output.status.success()
                && digest.len() == 64
                && digest.bytes().all(|b| b.is_ascii_hexdigit())
        })
        .ok_or_else(|| {
            format!(
                "cannot hash {}: {}",
                path.display(),
                String::from_utf8_lossy(&output.stderr).trim()
            )
        })?;
    Ok(digest.into())
}

pub(crate) fn load_suite(dir: &Path) -> Result<Suite, String> {
    let path = dir.join("manifest.json");
    let text = fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    Suite::parse(&text).map_err(|e| format!("{}: {e}", path.display()))
}

fn named_suite(dir: &Path, package: &str) -> Result<Suite, String> {
    let suite = load_suite(dir)?;
    if suite.program != package || suite.binary != package {
        return Err(format!(
            "{}: suite program and binary must match package {package}",
            dir.display()
        ));
    }
    Ok(suite)
}

struct Stage(PathBuf);

impl Drop for Stage {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn run_suite(
    dir: &Path,
    suite: &Suite,
    binary: &Path,
    helper: Option<&Path>,
    installed: bool,
    id: &str,
    json: bool,
) -> Result<BTreeMap<String, Json>, String> {
    let parent = Path::new(STATE)
        .join("stage")
        .join(format!("{id}-{}", suite.program));
    // Nobody else can enter it until all is in it.
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&parent)
        .map_err(|e| format!("{}: {e}", parent.display()))?;
    let stage = Stage(parent);
    let staged_bin = stage.0.join("bin");
    stage_dir(&staged_bin)?;
    let staged_suite = stage.0.join("suite");
    for name in ["", "fixtures", "golden", "inputs"] {
        stage_dir(&staged_suite.join(name))?;
    }
    copy(
        &dir.join("manifest.json"),
        &staged_suite.join("manifest.json"),
        0o444,
    )?;
    let hosts = match fs::read_to_string(dir.join("hosts.tsv")) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => String::new(),
        text => text.map_err(|e| format!("{}/hosts.tsv: {e}", dir.display()))?,
    };
    let mut lacking = String::new();
    for case in &suite.cases {
        let word = match lacks(&hosts, &case.id)? {
            None if !installed && case.env.contains_key(accounts::INSTALLED) => Some("installed-only"),
            word => word,
        };
        if let Some(word) = word {
            lacking += &format!("{}\t{word}\n", case.id);
        }
    }
    fs::write(staged_suite.join(LACKING), lacking).map_err(|e| format!("stage {LACKING}: {e}"))?;
    // Several cases can share a fixture. Its first staged copy is read-only.
    let mut staged_fixtures = BTreeSet::new();
    let mut staged_inputs = BTreeSet::new();
    for case in &suite.cases {
        for ext in ["out", "err", "status"]
            .into_iter()
            .chain((!case.tree.is_empty()).then_some("tree"))
        {
            let path = PathBuf::from("golden").join(format!("{}.{ext}", case.id));
            let dest = staged_suite.join(&path);
            let own = golden(&hosts, env::consts::ARCH, &case.id, ext);
            let source = if ext == "tree" {
                own.and_then(|own| own_tree(dir, env::consts::ARCH, own))
            } else {
                own
            };
            let source = source.unwrap_or(path);
            copy(&dir.join(source), &dest, 0o644)?;
            if matches!(ext, "out" | "err") {
                stage_versions(dir, &dest)?;
            }
            fs::set_permissions(&dest, Permissions::from_mode(0o444))
                .map_err(|e| format!("stage {}: {e}", dest.display()))?;
        }
        if let Some(fixture) = case.fixture.as_ref().filter(|f| staged_fixtures.insert(*f)) {
            let path = PathBuf::from("fixtures").join(format!("{fixture}.json"));
            copy(&dir.join(&path), &staged_suite.join(&path), 0o444)?;
        }
        let path = PathBuf::from("inputs").join(format!("{}.in", case.input_id()));
        if staged_inputs.insert(case.input_id())
            && (case.fuzz.is_some() || dir.join(&path).exists())
        {
            copy(&dir.join(&path), &staged_suite.join(&path), 0o444)?;
        }
    }
    let supervisor = stage.0.join("supervisor");
    let current = env::current_exe().map_err(|e| format!("current executable: {e}"))?;
    copy(&current, &supervisor, 0o555)?;
    let staged = staged_bin.join(&suite.binary);
    // The cases expect a program with the rights of its caller, as Debian's was when they were
    // recorded. A set-ID program has others, or refuses the runner, so its suite gets a copy.
    // A BTEST_INSTALLED case runs the program itself.
    let set_id = fs::metadata(binary).is_ok_and(|m| m.permissions().mode() & 0o6000 != 0);
    let link = |to: &Path| {
        std::os::unix::fs::symlink(binary, to)
            .map_err(|e| format!("stage {}: {e}", binary.display()))
    };
    if installed {
        link(&stage.0.join(ITSELF))?;
    }
    if installed && !set_id {
        link(&staged)?;
    } else {
        copy(binary, &staged, 0o555)?;
    }
    if let Some(helper) = helper {
        let name = helper.file_name().ok_or("a helper without a name")?;
        copy(helper, &staged_bin.join(name), 0o555)?;
    }
    fs::set_permissions(&stage.0, Permissions::from_mode(0o755))
        .map_err(|e| format!("stage permissions: {e}"))?;
    if suite.program == "losetup" {
        // Its cases find a free loop device. Only root can have the kernel make the first one.
        let made = Command::new("/usr/bin/sudo").args(["-n", "/usr/bin/losetup", "-f"]).output();
        let made = made.map_err(|e| format!("make a loop device: {e}"))?;
        if !made.status.success() {
            return Err(format!("make a loop device: {}", String::from_utf8_lossy(&made.stderr).trim()));
        }
    }
    let mut command = Command::new("/usr/bin/sudo");
    command.current_dir("/").arg("-n");
    if fixture::privileged(suite)? {
        if !env::var("BTEST_ALLOW_ROOT").is_ok_and(|names| {
            names.split(',').all(package_name) && names.split(',').any(|name| name == suite.program)
        }) {
            return Err("privileged suite requires BTEST_ALLOW_ROOT matching its package".into());
        }
    } else {
        command.args(["/usr/bin/sudo", "-n", "-u", "btest"]);
    }
    command
        .arg(supervisor)
        .arg("__case-supervisor")
        .arg(&stage.0)
        .arg(id);
    if json {
        command.arg("--json");
    }
    let mut child = command
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| format!("launch btest account: {e}"))?;
    let result = read_cases(BufReader::new(child.stdout.take().unwrap()));
    let status = child
        .wait()
        .map_err(|e| format!("wait for case supervisor: {e}"))?;
    if !status.success() {
        return Err(format!("case supervisor {status}"));
    }
    result
}

/// The link to the installed program in the stage of a run with `--installed`.
const ITSELF: &str = "installed";

/// The cases that Breenix leaves out, in the staged suite: `ID WORD` on each line.
const LACKING: &str = "lacking.tsv";

/// What Breenix does not have on purpose, by the words that hosts.tsv uses. The section "What
/// Breenix does not have" of docs/abi/kernel-user-abi.md names each of them. A fault has no word.
const LACKS: [&str; 4] = ["deadline-scheduling", "ip-tunnels", "noatime-attribute", "sysctl-keys"];

/// The word of a case that is not for Breenix, from its row `ID breenix-unsupported WORD`.
fn lacks<'a>(hosts: &'a str, id: &str) -> Result<Option<&'a str>, String> {
    let word = hosts.lines().find_map(|line| {
        let rest = line.strip_prefix(id)?.strip_prefix('\t')?;
        rest.strip_prefix("breenix-unsupported\t")
    });
    match word {
        Some(word) if !LACKS.contains(&word) => Err(format!("{id}: Breenix has no word {word:?}")),
        word => Ok(word),
    }
}

/// The file that hosts.tsv names in place of `golden/ID.EXT` on this architecture:
/// `ID golden ARCH` replaces the output, the errors, the status, and the tree if it has one, and
/// `ID stdout ARCH` the output alone. `ID golden breenix` is for both architectures.
fn golden(hosts: &str, arch: &str, id: &str, ext: &str) -> Option<PathBuf> {
    hosts.lines().find_map(|line| {
        let fields: Vec<_> = line.split('\t').collect();
        let whole = [arch, "breenix"]
            .into_iter()
            .find(|host| fields[..] == [id, "golden", host]);
        match (whole, ext) {
            (Some(host), "out" | "err" | "status" | "tree") => {
                Some(format!("hosts/{host}/golden/{id}.{ext}").into())
            }
            (None, "out") if fields[..] == [id, "stdout", arch] => {
                Some(format!("hosts/{arch}/{id}.out").into())
            }
            _ => None,
        }
    })
}

/// The tree of a host's golden, if it has one: `ID.ARCH.tree`, or `ID.tree` for both architectures.
fn own_tree(dir: &Path, arch: &str, own: PathBuf) -> Option<PathBuf> {
    [own.with_extension(format!("{arch}.tree")), own]
        .into_iter()
        .find(|path| dir.join(path).exists())
}

fn read_cases(stdout: impl BufRead) -> Result<BTreeMap<String, Json>, String> {
    let mut result = None;
    let mut stream_error = None;
    for line in stdout.lines() {
        let line = line.map_err(|e| format!("read case result: {e}"))?;
        match Json::parse(&line) {
            Ok(Json::Object(fields)) if matches!(fields.get("kind"), Some(Json::String(kind)) if kind == "case") => {
                if let Err(error) = write_case_line(&line) {
                    stream_error.get_or_insert(error);
                }
            }
            Ok(Json::Object(fields)) if result.is_none() => result = Some(fields),
            _ => {
                stream_error.get_or_insert_with(|| "invalid case supervisor result".into());
            }
        }
    }
    if let Some(error) = stream_error {
        return Err(error);
    }
    result.ok_or_else(|| "missing case supervisor result".into())
}

fn write_case_line(line: &str) -> Result<(), String> {
    let mut stdout = io::stdout().lock();
    writeln!(stdout, "{line}")
        .and_then(|()| stdout.flush())
        .map_err(|e| format!("write case line: {e}"))
}

fn stage_dir(path: &Path) -> Result<(), String> {
    fs::create_dir(path)
        .and_then(|()| fs::set_permissions(path, Permissions::from_mode(0o755)))
        .map_err(|e| format!("stage {}: {e}", path.display()))
}

/// The btest account cannot read the workspace's manifests, so the staged
/// goldens already hold the versions they name.
fn stage_versions(suite: &Path, golden: &Path) -> Result<(), String> {
    let context = |e| format!("stage {}: {e}", golden.display());
    let text = fs::read(golden).map_err(context)?;
    let expanded = bu_case::expand_versions(suite, text.clone())?;
    if expanded != text {
        fs::write(golden, expanded).map_err(context)?;
    }
    Ok(())
}

fn copy(source: &Path, dest: &Path, mode: u32) -> Result<(), String> {
    copy_bytes(source, dest, mode).map_err(|e| format!("stage {}: {e}", source.display()))
}

/// Copy the bytes of a file into a new one, which has its own mode from the start. fs::copy
/// gives it the source's for a moment, and so the set-ID bits of a program too.
fn copy_bytes(source: &Path, dest: &Path, mode: u32) -> io::Result<()> {
    let mut from = File::open(source)?;
    let mut to = File::options().write(true).create_new(true).mode(mode).open(dest)?;
    // Whatever the umask took away.
    to.set_permissions(Permissions::from_mode(mode))?;
    io::copy(&mut from, &mut to).map(drop)
}

#[cfg(test)]
mod tests;
