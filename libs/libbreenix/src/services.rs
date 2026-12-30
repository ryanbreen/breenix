//! The service table init supervises, the restart policy, and the state init
//! publishes under `/run` for `svc`.
//!
//! **The table**, `/etc/breenix/services`, plus any file in
//! `/run/breenix/services.d` (definitions that last until the next boot), is a
//! list of stanzas. A paired flash's uncommitted trial reads the table that
//! `etc_reconcile` staged under `/run/breenix/etc` instead of `/etc`'s:
//!
//! ```text
//! # comment
//! [sshd]
//! command = /usr/sbin/sshd -D
//! user = root
//! restart = always
//! needs = entropy
//! stop-timeout = 5
//! ```
//! claim-lint:ok: `parse_into` and its host tests in libs/libbreenix/src/services.rs.
//!
//! - `command` (required): an absolute program path and its arguments, split
//!   into words as a shell would without expanding anything: `'...'` is
//!   literal, `"..."` honours `\"` and `\\`, and `\` outside quotes keeps the
//!   next character.
//! - `user`: the account the service runs as (default `root`). init takes on
//!   its supplementary groups, gid and uid before running the command.
//! - `restart`: `always` (default), `on-failure` (after a nonzero exit or a
//!   signal) or `never`. claim-lint:ok: `Draft::set` in libs/libbreenix/src/services.rs.
//! - `needs`: what must hold before the service starts, separated by spaces or
//!   commas: `entropy` (the kernel's random pool is ready), `network-up` (the
//!   kernel's interface configuration is complete) or another service's name
//!   (that service is running, or ran to completion).
//! - `stop-timeout`: seconds between SIGTERM and SIGKILL when the service is
//!   stopped (1 to 300, default 5).
//! - `reload`: the signal (`HUP`, `USR1`, or `USR2`) that makes the service read
//!   its configuration again, for `svc reload NAME`. Some programs need no such
//!   line ([`RELOADS`]).
//! - `give-up`: an optional failure count and rolling window in seconds, e.g.
//!   `5 10`. Opted-in services retry at the base delay, then stop and report
//!   when that many failures occur within the window. An explicit start resets it.
//!
//! A malformed stanza disables only that service and is reported; so is a
//! service whose `needs` names no service in the table, or that depends on
//! itself through other services.
//!
//! **Restarts.** A run that fails (nonzero exit or a signal) within
//! [`STABLE_MS`] of starting is a quick failure. The first restart after an exit
//! waits [`BASE_DELAY_MS`]; each further consecutive quick failure doubles the
//! wait. At [`CRASH_LOOP_FAILURES`] consecutive quick failures the service is
//! reported as crash-looping and restarts every [`MAX_DELAY_MS`] until a run
//! lasts [`STABLE_MS`] or exits cleanly. claim-lint:ok: `after_exit` and its host tests in libs/libbreenix/src/services.rs.

use std::collections::BTreeSet;

/// The system's service table.
pub const TABLE: &str = "/etc/breenix/services";
/// The services that do not start on their own, a name on each line: `svc disable`.
pub const DISABLED: &str = "/etc/breenix/disabled";
/// Service definitions that last until the next boot (`/run` is emptied at boot).
pub const RUNTIME_TABLES: &str = "/run/breenix/services.d";
/// init's runtime directory.
pub const RUN_DIR: &str = "/run/breenix";
/// The state init publishes, one line per service, readable by any account.
pub const STATE: &str = "/run/breenix/services";
/// The control socket `svc` sends requests to.
pub const SOCKET: &str = "/run/breenix/svc.sock";

/// The end of init's answer to a request in whose place a later one came. That one decides what is so
/// now, and whoever gets this answer changes nothing back.
pub const OVERTAKEN: &str = "a later request overtook this one";

/// The first restart delay, and the delay after any run that did not fail quickly.
pub const BASE_DELAY_MS: u64 = 1_000;
/// The longest restart delay, used once a service is crash-looping.
pub const MAX_DELAY_MS: u64 = 60_000;
/// A failure this soon after starting counts toward the backoff and the crash loop.
pub const STABLE_MS: u64 = 10_000;
/// Consecutive quick failures that make a crash loop.
pub const CRASH_LOOP_FAILURES: u32 = 5;
/// The default time between SIGTERM and SIGKILL.
pub const DEFAULT_STOP_TIMEOUT_MS: u64 = 5_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Restart {
    Always,
    OnFailure,
    Never,
}

impl Restart {
    pub fn name(self) -> &'static str {
        match self {
            Restart::Always => "always",
            Restart::OnFailure => "on-failure",
            Restart::Never => "never",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Need {
    Entropy,
    NetworkUp,
    Service(String),
}

impl Need {
    pub fn name(&self) -> &str {
        match self {
            Need::Entropy => "entropy",
            Need::NetworkUp => "network-up",
            Need::Service(name) => name,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Service {
    pub name: String,
    pub command: Vec<String>,
    pub user: String,
    pub restart: Restart,
    pub needs: Vec<Need>,
    pub stop_timeout_ms: u64,
    pub give_up: Option<GiveUp>,
    /// The signal that makes it read its configuration again.
    pub reload: Option<i32>,
    /// Not named in [`DISABLED`].
    pub enabled: bool,
}

/// Programs of the system that read their configuration again on SIGHUP.
pub const RELOADS: [&str; 5] = ["sshd", "syslogd", "inetd", "teapot", "nginx"];

/// PID 1 owns machine daemons; a nested desktop starts only its display manager.
/// Neither desktop scope starts login terminals.
pub fn desktop_service(service: &Service, system: bool) -> bool {
    !service.command[0].ends_with("/getty") && (system || service.name == "bdm")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GiveUp {
    pub failures: usize,
    pub window_ms: u64,
}

/// Failure times for an opted-in service, bounded by its configured failure count.
#[derive(Default)]
pub struct FailureHistory(std::collections::VecDeque<u64>);

impl FailureHistory {
    /// Count failed starts and failed runs; successful runs consume no failure slot.
    pub fn record(&mut self, limit: GiveUp, now: u64, failed: bool) -> bool {
        while self.0.front().is_some_and(|t| now.saturating_sub(*t) >= limit.window_ms) {
            self.0.pop_front();
        }
        if failed && self.0.len() < limit.failures {
            self.0.push_back(now);
        }
        self.0.len() >= limit.failures
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }
}

/// A service name: a lowercase letter or digit, then up to 31 of those and `-`.
pub fn valid_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 32
        && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
        && bytes.iter().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
}

/// Split a command into words: quotes and backslashes as described in the
/// module documentation, no expansion. An unterminated quote or a trailing
/// backslash is an error.
pub fn split_words(text: &str) -> Result<Vec<String>, String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match c {
            ' ' | '\t' => {
                if in_word {
                    words.push(core::mem::take(&mut word));
                    in_word = false;
                }
            }
            '\'' => {
                in_word = true;
                loop {
                    match chars.next() {
                        Some('\'') => break,
                        Some(c) => word.push(c),
                        None => return Err("unterminated single quote".into()),
                    }
                }
            }
            '"' => {
                in_word = true;
                loop {
                    match chars.next() {
                        Some('"') => break,
                        Some('\\') => match chars.next() {
                            Some(c @ ('"' | '\\')) => word.push(c),
                            Some(c) => {
                                word.push('\\');
                                word.push(c);
                            }
                            None => return Err("unterminated double quote".into()),
                        },
                        Some(c) => word.push(c),
                        None => return Err("unterminated double quote".into()),
                    }
                }
            }
            '\\' => {
                in_word = true;
                match chars.next() {
                    Some(c) => word.push(c),
                    None => return Err("trailing backslash".into()),
                }
            }
            c => {
                in_word = true;
                word.push(c);
            }
        }
    }
    if in_word {
        words.push(word);
    }
    Ok(words)
}

#[derive(Default)]
struct Draft {
    name: String,
    line: usize,
    command: Option<Vec<String>>,
    user: Option<String>,
    restart: Option<Restart>,
    needs: Option<Vec<Need>>,
    stop_timeout_ms: Option<u64>,
    give_up: Option<GiveUp>,
    reload: Option<i32>,
    error: Option<String>,
}

impl Draft {
    fn set(&mut self, key: &str, value: &str) -> Result<(), String> {
        let duplicate = || Err(format!("'{}' is given twice", key));
        match key {
            "command" => {
                if self.command.is_some() {
                    return duplicate();
                }
                let words = split_words(value)?;
                match words.first() {
                    None => return Err("command is empty".into()),
                    Some(path) if !path.starts_with('/') => {
                        return Err(format!("command '{}' is not an absolute path", path))
                    }
                    Some(_) => {}
                }
                if words.iter().any(|w| w.contains('\0')) {
                    return Err("command contains NUL".into());
                }
                self.command = Some(words);
            }
            "user" => {
                if self.user.is_some() {
                    return duplicate();
                }
                if !crate::ssh::account::valid_name(value) {
                    return Err(format!("user '{}' is not an account name", value));
                }
                self.user = Some(value.to_string());
            }
            "restart" => {
                if self.restart.is_some() {
                    return duplicate();
                }
                self.restart = Some(match value {
                    "always" => Restart::Always,
                    "on-failure" => Restart::OnFailure,
                    "never" => Restart::Never,
                    _ => return Err(format!("restart '{}' is not always, on-failure or never", value)),
                });
            }
            "needs" => {
                if self.needs.is_some() {
                    return duplicate();
                }
                let mut needs: Vec<Need> = Vec::new();
                for word in value.split(|c: char| c == ',' || c.is_ascii_whitespace()).filter(|w| !w.is_empty()) {
                    let need = match word {
                        "entropy" => Need::Entropy,
                        "network-up" => Need::NetworkUp,
                        name if valid_name(name) => Need::Service(name.to_string()),
                        other => return Err(format!("need '{}' is not entropy, network-up or a service name", other)),
                    };
                    if !needs.contains(&need) {
                        needs.push(need);
                    }
                }
                self.needs = Some(needs);
            }
            "give-up" => {
                if self.give_up.is_some() {
                    return duplicate();
                }
                let words: Vec<&str> = value.split_ascii_whitespace().collect();
                if words.len() != 2 {
                    return Err("give-up needs a failure count and seconds".into());
                }
                let failures = words[0].parse::<usize>().ok().filter(|n| (1..=1024).contains(n))
                    .ok_or("give-up failure count must be 1 to 1024")?;
                let seconds = words[1].parse::<u64>().ok().filter(|n| (1..=300).contains(n))
                    .ok_or("give-up window must be 1 to 300 seconds")?;
                self.give_up = Some(GiveUp { failures, window_ms: seconds * 1000 });
            }
            "reload" => {
                if self.reload.is_some() {
                    return duplicate();
                }
                self.reload = Some(match value {
                    "HUP" => crate::signal::SIGHUP,
                    "USR1" => crate::signal::SIGUSR1,
                    "USR2" => crate::signal::SIGUSR2,
                    _ => return Err(format!("reload '{}' is not HUP, USR1, or USR2", value)),
                });
            }
            "stop-timeout" => {
                if self.stop_timeout_ms.is_some() {
                    return duplicate();
                }
                let seconds: u64 = value
                    .parse()
                    .ok()
                    .filter(|s| (1..=300).contains(s))
                    .ok_or_else(|| format!("stop-timeout '{}' is not 1 to 300 seconds", value))?;
                self.stop_timeout_ms = Some(seconds * 1000);
            }
            _ => return Err(format!("unknown key '{}'", key)),
        }
        Ok(())
    }

    fn finish(self, source: &str, services: &mut Vec<Service>, problems: &mut Vec<String>) {
        let at = format!("{}:{}: [{}]", source, self.line, self.name);
        if let Some(error) = self.error {
            problems.push(format!("{} disabled: {}", at, error));
            return;
        }
        let Some(command) = self.command else {
            problems.push(format!("{} disabled: no command", at));
            return;
        };
        if services.iter().any(|s| s.name == self.name) {
            problems.push(format!("{} disabled: the name is already defined", at));
            return;
        }
        let known = command[0].rsplit('/').next().is_some_and(|program| RELOADS.contains(&program));
        services.push(Service {
            reload: self.reload.or(known.then_some(crate::signal::SIGHUP)),
            enabled: true,
            name: self.name,
            command,
            user: self.user.unwrap_or_else(|| "root".to_string()),
            restart: self.restart.unwrap_or(Restart::Always),
            needs: self.needs.unwrap_or_default(),
            stop_timeout_ms: self.stop_timeout_ms.unwrap_or(DEFAULT_STOP_TIMEOUT_MS),
            give_up: self.give_up,
        });
    }
}

/// Add the stanzas of one table file (`source` names it in problems) to
/// `services`. A name already in `services` is refused.
pub fn parse_into(text: &str, source: &str, services: &mut Vec<Service>, problems: &mut Vec<String>) {
    let mut draft: Option<Draft> = None;
    for (index, raw) in text.lines().enumerate() {
        let number = index + 1;
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(rest) = line.strip_prefix('[') {
            if let Some(done) = draft.take() {
                done.finish(source, services, problems);
            }
            let Some(name) = rest.strip_suffix(']') else {
                problems.push(format!("{}:{}: a stanza header must be [name]", source, number));
                draft = Some(Draft { line: number, error: Some("malformed header".into()), ..Draft::default() });
                continue;
            };
            let mut next = Draft { name: name.to_string(), line: number, ..Draft::default() };
            if !valid_name(name) {
                next.error = Some(format!("'{}' is not a service name", name));
            }
            draft = Some(next);
            continue;
        }
        let Some(current) = draft.as_mut() else {
            problems.push(format!("{}:{}: a setting outside any [service] stanza is ignored", source, number));
            continue;
        };
        if current.error.is_some() {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            current.error = Some(format!("line {} is not key = value", number));
            continue;
        };
        if let Err(why) = current.set(key.trim(), value.trim()) {
            current.error = Some(format!("line {}: {}", number, why));
        }
    }
    if let Some(done) = draft {
        done.finish(source, services, problems);
    }
}

/// Disable each service whose `needs` names a service that is not defined, or
/// that depends on itself, until the remaining dependencies resolve.
pub fn check_needs(services: &mut Vec<Service>, problems: &mut Vec<String>) {
    loop {
        let names: BTreeSet<String> = services.iter().map(|s| s.name.clone()).collect();
        let missing = services.iter().position(|s| {
            s.needs.iter().any(|n| matches!(n, Need::Service(name) if !names.contains(name.as_str())))
        });
        if let Some(index) = missing {
            let service = services.remove(index);
            let absent: Vec<&str> = service
                .needs
                .iter()
                .filter_map(|n| match n {
                    Need::Service(name) if !names.contains(name.as_str()) => Some(name.as_str()),
                    _ => None,
                })
                .collect();
            problems.push(format!("[{}] disabled: needs {}, which is not defined", service.name, absent.join(", ")));
            continue;
        }
        if let Some(index) = (0..services.len()).find(|&i| depends_on(services, i, &services[i].name)) {
            let service = services.remove(index);
            problems.push(format!("[{}] disabled: its needs lead back to itself", service.name));
            continue;
        }
        return;
    }
}

fn depends_on(services: &[Service], start: usize, target: &str) -> bool {
    let mut seen = BTreeSet::new();
    let mut stack = vec![start];
    while let Some(index) = stack.pop() {
        for need in &services[index].needs {
            let Need::Service(name) = need else { continue };
            if name == target {
                return true;
            }
            if let Some(next) = services.iter().position(|s| &s.name == name) {
                if seen.insert(next) {
                    stack.push(next);
                }
            }
        }
    }
    false
}

/// Read the system table and the runtime definitions under `root` (`/` at
/// run time): the table first, then the runtime files in name order. Also
/// says which stanzas are wrong. What cannot be read whole is an error, and
/// never a shorter table: whoever asked keeps the services that it has. So is
/// a table without a service, such as one that was emptied to be written anew.
pub fn load(root: &std::path::Path) -> Result<(Vec<Service>, Vec<String>), String> {
    let mut services = Vec::new();
    let mut problems = Vec::new();
    let read = |shown: &str| {
        std::fs::read(root.join(shown.trim_start_matches('/'))).map(|text| String::from_utf8_lossy(&text).into_owned())
    };
    let absent = |e: &std::io::Error| e.kind() == std::io::ErrorKind::NotFound;
    // A paired flash's trial reads the table it staged until its pair commits.
    let staged = format!("{}/{}", crate::etc_reconcile::STAGE, TABLE.trim_start_matches("/etc/"));
    let (shown, table) = match read(&staged) {
        Err(e) if absent(&e) => (TABLE, read(TABLE)),
        table => (staged.as_str(), table),
    };
    parse_into(&table.map_err(|e| format!("{shown}: {e}"))?, shown, &mut services, &mut problems);
    let wrong = |e: std::io::Error| format!("{RUNTIME_TABLES}: {e}");
    let folder = || -> Result<Vec<(String, String)>, String> {
        let mut files = match std::fs::read_dir(root.join(RUNTIME_TABLES.trim_start_matches('/'))) {
            Ok(entries) => entries.map(|entry| Ok(entry?.file_name())).collect::<std::io::Result<Vec<_>>>().map_err(wrong)?,
            Err(e) if absent(&e) => Vec::new(),
            Err(e) => return Err(wrong(e)),
        };
        files.sort();
        files.iter().map(|name| {
            let shown = format!("{RUNTIME_TABLES}/{}", name.to_string_lossy());
            read(&shown).map_err(|e| format!("{shown}: {e}")).map(|text| (shown, text))
        }).collect()
    };
    // A file can go, or get another name, between the list and the reading. Then the list is made once more.
    for (shown, text) in folder().or_else(|_| folder())? {
        parse_into(&text, &shown, &mut services, &mut problems);
    }
    check_needs(&mut services, &mut problems);
    if services.is_empty() {
        let found = if problems.is_empty() { String::new() } else { format!(" ({})", problems.join("; ")) };
        return Err(format!("{shown} has no service{found}"));
    }
    let names = disabled(root).map_err(|e| format!("{DISABLED}: {e}"))?;
    for service in &mut services { service.enabled = !names.contains(&service.name); }
    Ok((services, problems))
}

/// Whether people sign in at this service: on a terminal, from another computer, or on the desktop.
pub fn signs_in(service: &Service) -> bool {
    let program = service.command[0].rsplit('/').next();
    program.is_some_and(|name| ["getty", "sshd", "bdm"].contains(&name))
}

fn disabled(root: &std::path::Path) -> std::io::Result<BTreeSet<String>> {
    match std::fs::read_to_string(root.join(DISABLED.trim_start_matches('/'))) {
        Ok(text) => Ok(text.lines().map(|line| line.trim().to_string()).filter(|line| !line.is_empty()).collect()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BTreeSet::new()),
        Err(e) => Err(e),
    }
}

/// Have `name` start on its own from the next boot on, or not. The file is replaced as a whole.
pub fn set_enabled(root: &std::path::Path, name: &str, enabled: bool) -> std::io::Result<()> {
    let mut names = disabled(root)?;
    if enabled != names.contains(name) { return Ok(()); }
    if enabled { names.remove(name); } else { names.insert(name.to_string()); }
    let path = root.join(DISABLED.trim_start_matches('/'));
    let staged = path.with_extension("new");
    let mut file = std::fs::File::create(&staged)?;
    std::io::Write::write_all(&mut file, names.iter().map(|name| format!("{name}\n")).collect::<String>().as_bytes())?;
    file.sync_all()?;
    std::fs::rename(&staged, &path)
}

/// What the supervisor does after a run ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AfterExit {
    /// Restart at all, by the service's policy.
    pub restart: bool,
    /// Wait this long before the restart.
    pub delay_ms: u64,
    /// Consecutive quick failures, including this run.
    pub quick_failures: u32,
    /// The service has failed quickly [`CRASH_LOOP_FAILURES`] times in a row.
    pub crash_loop: bool,
}

/// The restart decision for a run of `run_ms` that `failed` (nonzero exit or a
/// signal), after `quick_failures` consecutive quick failures before it.
pub fn after_exit(policy: Restart, run_ms: u64, failed: bool, quick_failures: u32) -> AfterExit {
    let quick_failures = if failed && run_ms < STABLE_MS { quick_failures.saturating_add(1) } else { 0 };
    let crash_loop = quick_failures >= CRASH_LOOP_FAILURES;
    let delay_ms = if crash_loop {
        MAX_DELAY_MS
    } else if quick_failures <= 1 {
        BASE_DELAY_MS
    } else {
        (BASE_DELAY_MS << (quick_failures - 1)).min(MAX_DELAY_MS)
    };
    let restart = match policy {
        Restart::Always => true,
        Restart::OnFailure => failed,
        Restart::Never => false,
    };
    AfterExit { restart, delay_ms, quick_failures, crash_loop }
}

/// A service's published state.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Status {
    pub name: String,
    /// waiting, running, backoff, crash-loop, stopping, stopped, done, failed.
    pub state: String,
    pub user: String,
    pub restart: String,
    pub needs: Vec<String>,
    /// The running process, or 0.
    pub pid: u32,
    /// Starts since boot.
    pub starts: u32,
    /// Monotonic milliseconds of the first start, of the current state, and of
    /// the next start (0: not scheduled).
    pub first_start_ms: u64,
    pub since_ms: u64,
    pub next_ms: u64,
    pub quick_failures: u32,
    /// How the last run ended: `-`, `code:N` or `signal:N`.
    pub last_exit: String,
    /// Whether a captured stream is still open. Once false, the supervisor has
    /// read the service's stdout and stderr to end of file into its log.
    pub output_open: bool,
    /// Whether it starts on its own, and whether `svc reload NAME` reaches it.
    pub enabled: bool,
    pub reload: bool,
    /// The main process of the last run, which `pid` is while it runs, and when that run began and
    /// ended (0: none, and not yet).
    pub main_pid: u32,
    pub started_ms: u64,
    pub ended_ms: u64,
}

/// The supervisor's own facts: when it began and when each condition first held (0: not yet).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Supervisor {
    pub pid: u32,
    pub began_ms: u64,
    pub entropy_ms: u64,
    pub network_ms: u64,
}

fn token(text: &str) -> String {
    if text.is_empty() {
        "-".into()
    } else {
        text.chars().map(|c| if c.is_ascii_whitespace() || c == '=' { '_' } else { c }).collect()
    }
}

/// The state file's text.
pub fn render(supervisor: &Supervisor, statuses: &[Status]) -> String {
    let mut text = format!(
        "supervisor pid={} began={} entropy={} network-up={}\n",
        supervisor.pid, supervisor.began_ms, supervisor.entropy_ms, supervisor.network_ms
    );
    for s in statuses {
        text.push_str(&format!(
            "service {} state={} user={} restart={} needs={} pid={} starts={} first={} since={} next={} quick-failures={} exit={} output={} \
             enabled={} reload={} main={} started={} ended={}\n",
            s.name,
            token(&s.state),
            token(&s.user),
            token(&s.restart),
            token(&s.needs.join(",")),
            s.pid,
            s.starts,
            s.first_start_ms,
            s.since_ms,
            s.next_ms,
            s.quick_failures,
            token(&s.last_exit),
            if s.output_open { "open" } else { "drained" },
            if s.enabled { "yes" } else { "no" },
            if s.reload { "yes" } else { "no" },
            s.main_pid,
            s.started_ms,
            s.ended_ms
        ));
    }
    text
}

/// Parse the state file's text; a malformed line is an error.
pub fn parse_state(text: &str) -> Result<(Supervisor, Vec<Status>), String> {
    let mut supervisor = None;
    let mut statuses = Vec::new();
    for line in text.lines() {
        let mut words = line.split(' ');
        let kind = words.next().unwrap_or("");
        let name = if kind == "service" { words.next().unwrap_or("").to_string() } else { String::new() };
        let mut fields = std::collections::BTreeMap::new();
        for word in words {
            let (key, value) = word.split_once('=').ok_or_else(|| format!("malformed state field '{}'", word))?;
            fields.insert(key, value);
        }
        let number = |key: &str| -> Result<u64, String> {
            fields.get(key).and_then(|v| v.parse().ok()).ok_or_else(|| format!("state line lacks {}", key))
        };
        let text_field = |key: &str| -> String {
            match fields.get(key) {
                Some(&"-") | None => String::new(),
                Some(value) => value.to_string(),
            }
        };
        match kind {
            "supervisor" => {
                supervisor = Some(Supervisor {
                    pid: number("pid")? as u32,
                    began_ms: number("began")?,
                    entropy_ms: number("entropy")?,
                    network_ms: number("network-up")?,
                })
            }
            "service" => statuses.push(Status {
                name,
                state: text_field("state"),
                user: text_field("user"),
                restart: text_field("restart"),
                needs: text_field("needs").split(',').filter(|n| !n.is_empty()).map(str::to_string).collect(),
                pid: number("pid")? as u32,
                starts: number("starts")? as u32,
                first_start_ms: number("first")?,
                since_ms: number("since")?,
                next_ms: number("next")?,
                quick_failures: number("quick-failures")? as u32,
                last_exit: text_field("exit"),
                output_open: match fields.get("output") {
                    Some(&"open") => true,
                    Some(&"drained") => false,
                    _ => return Err("state line lacks output".into()),
                },
                // An init from before these fields runs until the next boot.
                enabled: text_field("enabled") != "no",
                reload: text_field("reload") == "yes",
                main_pid: number("main").unwrap_or(0) as u32,
                started_ms: number("started").unwrap_or(0),
                ended_ms: number("ended").unwrap_or(0),
            }),
            "" => {}
            other => return Err(format!("unknown state line '{}'", other)),
        }
    }
    Ok((supervisor.ok_or("state has no supervisor line")?, statuses))
}

/// Whether `/proc/net/pnp`'s text says the interface configuration is
/// complete: a DHCP lease (its server is listed) or a manual configuration.
pub fn network_configured(pnp: &str) -> bool {
    pnp.lines().any(|line| line.trim() == "#MANUAL" || line.starts_with("bootserver "))
}

// This checks the stanza's success record; a suite running as PID 1 cannot
// establish that init ran it. Desktop acceptance reads the real state file.
pub fn shares_completed_once(text: &str) -> Result<(), String> {
    let (_, statuses) = parse_state(text)?;
    let shares = statuses.iter().find(|service| service.name == "shares")
        .ok_or("init did not report the shares service")?;
    if shares.state == "done" && shares.starts == 1 && shares.last_exit == "code:0" {
        Ok(())
    } else {
        Err(format!("shares service did not complete once: {shares:?}"))
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> (Vec<Service>, Vec<String>) {
        let mut services = Vec::new();
        let mut problems = Vec::new();
        parse_into(text, "t", &mut services, &mut problems);
        check_needs(&mut services, &mut problems);
        (services, problems)
    }

    #[test]
    fn stanzas_take_defaults_and_settings() {
        let (services, problems) = parse(
            "# table\n[sshd]\ncommand = /usr/sbin/sshd\nneeds = entropy\n\n[ntp]\ncommand=/usr/sbin/ntp_client\n\
             restart = on-failure\nneeds = network-up, sshd\nuser = nobody\nstop-timeout = 2\n",
        );
        assert!(problems.is_empty(), "{:?}", problems);
        assert_eq!(services[0].command, ["/usr/sbin/sshd"]);
        assert_eq!((services[0].user.as_str(), services[0].restart), ("root", Restart::Always));
        assert_eq!(services[0].stop_timeout_ms, DEFAULT_STOP_TIMEOUT_MS);
        assert_eq!(services[1].needs, [Need::NetworkUp, Need::Service("sshd".into())]);
        assert_eq!((services[1].user.as_str(), services[1].restart, services[1].stop_timeout_ms), ("nobody", Restart::OnFailure, 2000));
    }

    #[test]
    fn command_words_follow_quoting() {
        assert_eq!(split_words("/bin/sh -c 'trap \"\" TERM; exec sleep 9'").unwrap(), ["/bin/sh", "-c", "trap \"\" TERM; exec sleep 9"]);
        assert_eq!(split_words(r#"/bin/echo "a \"b\" \\ \n" c\ d '' x"#).unwrap(), ["/bin/echo", "a \"b\" \\ \\n", "c d", "", "x"]);
        assert!(split_words("/bin/echo 'open").is_err());
        assert!(split_words("/bin/echo \"open").is_err());
        assert!(split_words("/bin/echo \\").is_err());
    }

    #[test]
    fn a_bad_stanza_disables_only_itself() {
        let (services, problems) = parse(
            "stray = 1\n[ok]\ncommand = /bin/true\n[relative]\ncommand = true\n[twice]\ncommand = /bin/a\ncommand = /bin/b\n\
             [Bad]\ncommand = /bin/true\n[policy]\ncommand = /bin/true\nrestart = sometimes\n[nocommand]\nuser = root\n\
             [ok]\ncommand = /bin/false\n[timeout]\ncommand = /bin/true\nstop-timeout = 0\n[key]\ncommand = /bin/true\ncolour = red\n",
        );
        assert_eq!(services.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["ok"]);
        assert_eq!(services[0].command, ["/bin/true"]);
        assert_eq!(problems.len(), 9, "{:?}", problems);
        assert!(problems[0].contains("outside any"));
    }

    #[test]
    fn missing_and_circular_needs_disable_their_services() {
        let (services, problems) = parse(
            "[a]\ncommand = /bin/a\nneeds = b\n[b]\ncommand = /bin/b\nneeds = a\n[c]\ncommand = /bin/c\nneeds = ghost\n\
             [d]\ncommand = /bin/d\nneeds = c\n[e]\ncommand = /bin/e\nneeds = entropy\n[f]\ncommand = /bin/f\nneeds = e\n",
        );
        assert_eq!(services.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["e", "f"]);
        assert_eq!(problems.len(), 4, "{:?}", problems);
    }

    #[test]
    fn quick_failures_double_the_delay_until_a_crash_loop() {
        let mut quick = 0;
        let mut delays = Vec::new();
        for _ in 0..7 {
            let next = after_exit(Restart::Always, 50, true, quick);
            quick = next.quick_failures;
            delays.push((next.delay_ms, next.crash_loop));
        }
        assert_eq!(delays, [(1000, false), (2000, false), (4000, false), (8000, false), (60000, true), (60000, true), (60000, true)]);
        // A run that lasts, or a clean exit, starts over.
        assert_eq!(after_exit(Restart::Always, STABLE_MS, true, quick), AfterExit { restart: true, delay_ms: 1000, quick_failures: 0, crash_loop: false });
        assert_eq!(after_exit(Restart::Always, 5, false, quick).quick_failures, 0);
    }

    #[test]
    fn the_policy_decides_whether_to_restart() {
        assert!(after_exit(Restart::OnFailure, 5, true, 0).restart);
        assert!(!after_exit(Restart::OnFailure, 5, false, 0).restart);
        assert!(!after_exit(Restart::Never, 5, true, 0).restart);
        assert!(after_exit(Restart::Always, 50_000, false, 0).restart);
    }

    #[test]
    fn state_round_trips() {
        let supervisor = Supervisor { pid: 1, began_ms: 10, entropy_ms: 11, network_ms: 0 };
        let statuses = vec![Status {
            name: "sshd".into(),
            state: "running".into(),
            user: "root".into(),
            restart: "always".into(),
            needs: vec!["entropy".into(), "network-up".into()],
            pid: 42,
            starts: 2,
            first_start_ms: 12,
            since_ms: 900,
            next_ms: 0,
            quick_failures: 0,
            last_exit: "signal:9".into(),
            output_open: true,
            enabled: true,
            reload: true,
            main_pid: 42,
            started_ms: 900,
            ended_ms: 850,
        }];
        let text = render(&supervisor, &statuses);
        assert_eq!(parse_state(&text).unwrap(), (supervisor, statuses));
        assert!(parse_state(&text.replace(" output=open", "")).is_err());
        assert!(parse_state("service x state\n").is_err());
        assert!(parse_state("").is_err());
    }

    #[test]
    fn a_disabled_service_stays_in_the_table_and_reload_has_a_signal() {
        let root = std::env::temp_dir().join(format!("services-disabled-{}", std::process::id()));
        std::fs::create_dir_all(root.join("etc/breenix")).unwrap();
        std::fs::write(root.join("etc/breenix/services"),
            "[sshd]\ncommand = /usr/sbin/sshd -D\n[web]\ncommand = /srv/web\nreload = USR1\n[job]\ncommand = /srv/job\n").unwrap();
        let seen = || load(&root).unwrap().0.into_iter().map(|s| (s.name, s.enabled, s.reload)).collect::<Vec<_>>();
        let expected = |enabled| [("sshd", true, Some(1)), ("web", enabled, Some(crate::signal::SIGUSR1)), ("job", true, None)]
            .map(|(name, enabled, reload)| (name.to_string(), enabled, reload)).to_vec();
        assert_eq!(seen(), expected(true));
        for enabled in [false, false, true, true] {
            set_enabled(&root, "web", enabled).unwrap();
            assert_eq!(seen(), expected(enabled));
        }
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(parse("[a]\ncommand = /a\nreload = KILL\n").1.len(), 1);
    }

    #[test]
    fn what_cannot_be_read_whole_is_an_error_and_no_shorter_table() {
        let root = std::env::temp_dir().join(format!("services-whole-{}", std::process::id()));
        for folder in ["etc/breenix", "run/breenix/services.d"] { std::fs::create_dir_all(root.join(folder)).unwrap(); }
        assert!(load(&root).unwrap_err().starts_with("/etc/breenix/services: "));
        std::fs::write(root.join("etc/breenix/services"), "[sshd]\ncommand = /usr/sbin/sshd\n").unwrap();
        assert_eq!(load(&root).unwrap().0.len(), 1);
        // A folder in the place of a file can be opened and not read, by root too.
        for path in [&RUNTIME_TABLES[1..], &DISABLED[1..]] {
            let bad = if path == &DISABLED[1..] { root.join(path) } else { root.join(path).join("web") };
            std::fs::create_dir(&bad).unwrap();
            assert!(load(&root).unwrap_err().starts_with(&format!("/{path}")), "{path}");
            std::fs::remove_dir(&bad).unwrap();
        }
        // A link that leads nowhere is a file that the folder lists.
        let link = root.join(&RUNTIME_TABLES[1..]).join("web");
        std::os::unix::fs::symlink("/gone/web", &link).unwrap();
        assert!(load(&root).unwrap_err().starts_with("/run/breenix/services.d/web: "));
        std::fs::remove_file(&link).unwrap();
        // Emptied to be written anew, or cut off in the first service.
        for text in ["", "[sshd]\ncomm"] {
            std::fs::write(root.join("etc/breenix/services"), text).unwrap();
            assert!(load(&root).unwrap_err().contains("has no service"), "{text:?}");
        }
        // Whether people can sign in is init's to see, and no matter of the table.
        std::fs::write(root.join("etc/breenix/services"), "[blogd]\ncommand = /sbin/blogd\n").unwrap();
        assert_eq!(load(&root).unwrap().0.len(), 1);
        std::fs::remove_dir(root.join(&RUNTIME_TABLES[1..])).unwrap();
        std::fs::write(root.join(&RUNTIME_TABLES[1..]), "").unwrap();
        assert!(load(&root).unwrap_err().starts_with(RUNTIME_TABLES));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_file_that_goes_between_the_list_and_the_reading_is_looked_for_again() {
        let root = std::env::temp_dir().join(format!("services-moved-{}", std::process::id()));
        let folder = root.join(&RUNTIME_TABLES[1..]);
        for folder in [root.join("etc/breenix"), folder.clone()] { std::fs::create_dir_all(folder).unwrap(); }
        std::fs::write(root.join("etc/breenix/services"), "[sshd]\ncommand = /usr/sbin/sshd\n").unwrap();
        // The first file is a pipe: who reads it has made the list, and goes on when the pipe is closed.
        let pipe = folder.join("a");
        assert!(std::process::Command::new("mkfifo").arg(&pipe).status().unwrap().success());
        let load_while = |moves: Vec<(&'static str, &'static str)>| {
            let (folder, pipe) = (folder.clone(), pipe.clone());
            std::thread::spawn(move || for (from, to) in moves {
                let held = std::fs::File::options().write(true).open(&pipe).unwrap();
                if !from.is_empty() { std::fs::rename(folder.join(from), folder.join(to)).unwrap(); }
                drop(held);
                // The reader has to have the end before the next one opens the pipe.
                std::thread::sleep(std::time::Duration::from_millis(200));
            });
            load(&root).map(|(services, _)| services.len())
        };
        std::fs::write(folder.join("web"), "[web]\ncommand = /srv/web\n").unwrap();
        assert_eq!(load_while(vec![("web", "later"), ("", "")]), Ok(2));
        assert!(load_while(vec![("later", "web"), ("web", "later")]).unwrap_err().starts_with(RUNTIME_TABLES));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn network_configuration_reads_proc_net_pnp() {
        assert!(network_configured("#PROTO: DHCP\nnameserver 192.0.2.1\nbootserver 192.0.2.1\n"));
        assert!(network_configured("#MANUAL\n"));
        assert!(!network_configured("#PROTO: DHCP\n"));
    }

    #[test]
    fn desktop_session_does_not_restart_system_daemons() {
        let (table, problems) = parse(include_str!("service-tables/x86_64"));
        assert!(problems.is_empty());
        let session: Vec<_> = table.iter().filter(|s| desktop_service(s, false))
            .map(|s| s.name.as_str()).collect();
        assert_eq!(session, ["bdm"]);
        let system: Vec<_> = table.iter().filter(|s| desktop_service(s, true))
            .map(|s| s.name.as_str()).collect();
        assert!(system.contains(&"bdm"));
        assert!(system.contains(&"ntp"));
        assert!(system.contains(&"sshd"));
        assert!(!system.iter().any(|name| name.starts_with("getty")));
        let (arm, problems) = parse(include_str!("service-tables/aarch64"));
        assert!(problems.is_empty());
        assert_eq!(arm.iter().filter(|s| desktop_service(s, false))
            .map(|s| s.name.as_str()).collect::<Vec<_>>(), ["bdm"]);
    }

    #[test]
    fn optional_give_up_stops_on_five_failures_in_ten_seconds() {
        let (services, problems) = parse("[bdm]\ncommand = /usr/sbin/bdm\ngive-up = 5 10\n[daemon]\ncommand = /bin/daemon\n");
        assert!(problems.is_empty());
        let limit = services[0].give_up.expect("configured limit");
        assert_eq!(services[1].give_up, None);
        let mut history = FailureHistory::default();
        for now in [100, 1_100, 2_100, 3_100] {
            assert!(!history.record(limit, now, true));
        }
        assert!(!history.record(limit, 3_500, false));
        assert!(history.record(limit, 4_100, true));
        history.clear();
        for now in [100, 1_100, 2_100, 3_100, 10_100] {
            assert!(!history.record(limit, now, true));
        }
        assert!(history.record(limit, 10_101, true));
    }

    #[test]
    fn shipped_tables_parse_cleanly() {
        for (arch, text) in [("x86_64", include_str!("service-tables/x86_64")), ("aarch64", include_str!("service-tables/aarch64"))] {
            let (services, problems) = parse(text);
            assert!(problems.is_empty(), "{}: {:?}", arch, problems);
            assert!(services.iter().any(|s| s.name == "sshd" && s.needs == [Need::Entropy]), "{}", arch);
        }
    }
    #[test]
    fn shipped_tables_mount_shares_after_network() {
        for (arch, text) in [("x86_64", include_str!("service-tables/x86_64")), ("aarch64", include_str!("service-tables/aarch64"))] {
            let (services, problems) = parse(text);
            assert!(problems.is_empty(), "{}: {:?}", arch, problems);
            let shares = services.iter().find(|s| s.name == "shares").expect(arch);
            assert_eq!(shares.command, ["/sbin/init", "network-disks"]);
            assert_eq!(shares.restart, Restart::Never);
            assert_eq!(shares.needs, [Need::NetworkUp]);
        }
    }

    fn shares_record(state: &str, exit: &str, starts: u32) -> String {
        render(&Supervisor::default(), &[Status {
            name: "shares".into(), state: state.into(), starts,
            last_exit: exit.into(), ..Default::default()
        }])
    }

    #[test]
    fn shares_success_record() {
        assert!(shares_completed_once(&shares_record("done", "code:0", 1)).is_ok());
    }

    #[test]
    fn shares_missing_record() {
        assert!(shares_completed_once(&render(&Supervisor::default(), &[])).is_err());
    }

    #[test]
    fn shares_failed_record() {
        assert!(shares_completed_once(&shares_record("done", "code:1", 1)).is_err());
    }

    #[test]
    fn shares_running_record() {
        assert!(shares_completed_once(&shares_record("running", "-", 1)).is_err());
    }

    #[test]
    fn shares_repeated_record() {
        assert!(shares_completed_once(&shares_record("done", "code:0", 2)).is_err());
    }

}
