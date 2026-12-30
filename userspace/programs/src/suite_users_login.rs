// Login, SSH, su and sudo cases (`docs/users/design.md`, sections 3 and 6). Each case
// makes its accounts through the accounts library (useradd -m, then a random password
// set as root), runs the installed programs as they run for a person: getty and login
// on a fresh pseudo-terminal line, su, sudo and passwd typed into a terminal as the
// caller's account, sshd and ssh over loopback. The accounts' login shell
// is the probe (`users_login_probe.rs`), which prints one `PROBE` line describing the
// session it was given. A refusal case also shows the same step succeeding once the one
// condition it tests is lifted, so the refusal has that cause.
use libbreenix::accounts::session as ses;

const PROBE: &str = "/usr/libexec/breenix/users-login-probe_test";
const AUTH_LOG: &str = "/var/log/auth.log";
const TEST_KEY: &str = "/etc/breenix/test-ssh/id_ed25519";
const TEST_KEY_PUBLIC: &str = "/etc/breenix/test-ssh/home/.ssh/authorized_keys";
const SSH_PORT: u16 = 2299;
const O_NOCTTY: u32 = 0o400;
const TTY_GID: u32 = 5;

/// /etc files a case changes, put back byte for byte (and mode) when it ends.
struct EtcGuard(Vec<(&'static str, Vec<u8>, u32)>);

impl EtcGuard {
    fn save(paths: &[&'static str]) -> Result<EtcGuard, String> {
        let mut saved = Vec::new();
        for path in paths {
            let bytes = fs::read(path).map_err(|e| format!("{path}: {e}"))?;
            saved.push((*path, bytes, mode_of(path)? & 0o7777));
        }
        Ok(EtcGuard(saved))
    }
}

impl Drop for EtcGuard {
    fn drop(&mut self) {
        for (path, bytes, mode) in &self.0 {
            let _ = fs::write(path, bytes);
            let _ = chmod(path, *mode);
        }
    }
}

/// Append `line` to the /etc file `path` (the caller's guard restores it).
fn append_etc(path: &str, line: &str) -> Checked {
    let mut text = fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
    if !text.ends_with('\n') && !text.is_empty() { text.push('\n'); }
    text.push_str(line);
    text.push('\n');
    fs::write(path, text).map_err(|e| format!("{path}: {e}"))
}

/// The probe listed as a login shell, for the case's lifetime.
fn probe_shells() -> Result<EtcGuard, String> {
    let guard = EtcGuard::save(&["/etc/shells"])?;
    append_etc("/etc/shells", PROBE)?;
    Ok(guard)
}

fn random_word(n: usize) -> Result<String, String> {
    let mut bytes = vec![0u8; n];
    let mut at = 0;
    while at < n {
        at += libbreenix::crypto::rand::getrandom_bytes(&mut bytes[at..]).map_err(|e| format!("getrandom: {e}"))?;
    }
    Ok(bytes.iter().map(|b| b"abcdefghijklmnopqrstuvwxyz0123456789"[(*b % 36) as usize] as char).collect())
}

/// A per-case account with a home, a password and the probe (or `shell`) as login shell.
struct User { name: String, password: String, uid: u32, gid: u32, groups: Vec<u32>, home: String }

impl User {
    fn add(tag: &str, groups: &[&str], shell: &str) -> Result<User, String> {
        User::named(&format!("{tag}{}", pid()), groups, shell)
    }

    /// An account with exactly this name (the boot host's operator account).
    fn named(name: &str, groups: &[&str], shell: &str) -> Result<User, String> {
        let root = Path::new("/");
        let name = name.to_string();
        let options = ac::UserAdd {
            groups: groups.iter().map(|g| g.to_string()).collect(),
            shell: Some(shell.into()),
            create_home: true,
            ..Default::default()
        };
        let account = ac::useradd(root, &name, &options)?;
        let password = random_word(14)?;
        ac::change_password(root, &name, b"", password.as_bytes())?;
        Ok(User { name, password, uid: account.uid, gid: account.gid, groups: account.groups, home: account.home })
    }

    fn probe(tag: &str, groups: &[&str]) -> Result<User, String> { User::add(tag, groups, PROBE) }

    /// Become this account for good, as become_account does for the ID-only fixtures.
    fn become_it(&self) -> Checked {
        ok("setgroups", setgroups(&self.groups))?;
        ok("setresgid", setresgid(self.gid, self.gid, self.gid))?;
        ok("setresuid", setresuid(self.uid, self.uid, self.uid))?;
        refused("setuid(0) after becoming the account", setuid(0), EPERM)
    }

    fn groups_text(&self) -> String {
        let mut groups = self.groups.clone();
        groups.sort_unstable();
        groups.dedup();
        groups.iter().map(u32::to_string).collect::<Vec<_>>().join(",")
    }
}

impl Drop for User {
    fn drop(&mut self) {
        let _ = ac::userdel(Path::new("/"), &self.name, true);
        let _ = ac::groupdel(Path::new("/"), &self.name);
    }
}

/// A pseudo-terminal line: the master, the slave's name and a slave descriptor the
/// suite keeps open so the line outlives each session on it.
struct Pty { master: Fd, keeper: Fd, path: String }

impl Pty {
    fn open() -> Result<Pty, String> {
        let (master, path) = libbreenix::pty::openpty().map_err(|e| format!("openpty: {e}"))?;
        let path = String::from_utf8_lossy(libbreenix::pty::slave_path_bytes(&path)).into_owned();
        let keeper = libbreenix::fs::open(&path, libbreenix::fs::O_RDWR | O_NOCTTY).map_err(|e| format!("open {path}: {e}"))?;
        Ok(Pty { master, keeper, path })
    }

    /// The line's name as getty takes it: `pts/N`.
    fn line(&self) -> &str { self.path.trim_start_matches("/dev/") }

    fn owner(&self) -> Result<(u32, u32, u32), String> {
        let st = stat(&self.path)?;
        Ok((st.st_uid, st.st_gid, st.st_mode & 0o7777))
    }
}

impl Drop for Pty {
    fn drop(&mut self) { let _ = io::close(self.keeper); let _ = io::close(self.master); }
}

/// What a program run on the line printed, and how it ended.
struct Run { output: String, status: i32 }

impl Run {
    /// The probe's report as `key -> value`.
    fn probe(&self) -> Result<HashMap<String, String>, String> {
        let line = self.output.lines().map(|l| l.trim_matches('\r')).find(|l| l.starts_with("PROBE "))
            .ok_or_else(|| format!("no probe report ({}); output: {}", status_text(self.status), self.tail()))?;
        Ok(line.split_whitespace().skip(1).filter_map(|w| w.split_once('=')).map(|(k, v)| (k.into(), v.into())).collect())
    }

    fn tail(&self) -> String {
        let flat: String = self.output.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
        let flat = flat.split_whitespace().collect::<Vec<_>>().join(" ");
        flat.chars().rev().take(120).collect::<Vec<_>>().into_iter().rev().collect()
    }

    fn exited(&self, code: i32) -> Checked {
        want(self.status & 0x7f == 0 && (self.status >> 8) & 0xff == code,
            format!("ended with {}, expected exit {code}; output: {}", status_text(self.status), self.tail()))
    }

    fn says(&self, text: &str) -> Checked {
        want(self.output.contains(text), format!("expected '{text}'; output: {}", self.tail()))
    }
}

/// Require each `key=value` of `expected` in a probe report.
fn report_has(report: &HashMap<String, String>, expected: &[(&str, String)]) -> Checked {
    for (key, value) in expected {
        let got = report.get(*key).map(String::as_str).unwrap_or("(none)");
        want(got == value, format!("{key} is {got}, expected {value}"))?;
    }
    Ok(())
}

/// How a run's process starts.
enum Start<'a> {
    /// getty serves the line itself (it makes the session and takes the terminal).
    Getty,
    /// A new session on the line as its controlling terminal, as `who` (root without
    /// one), in `cwd`, with exactly `env`.
    Session { who: Option<&'a User>, cwd: &'a str, env: &'a [String] },
}

/// Run `argv` on `pty`, answering each `(prompt, reply)` of `script` in order once the
/// output since the last answer shows the prompt, until the process ends.
fn run_on(pty: &Pty, start: Start, argv: &[&str], script: &[(&str, &str)]) -> Result<Run, String> {
    let child = match process::fork().map_err(|e| format!("fork: {e}"))? {
        ForkResult::Child => {
            let result = (|| -> Checked {
                if let Start::Session { who, cwd, .. } = &start {
                    process::setsid().map_err(|e| format!("setsid: {e}"))?;
                    let fd = libbreenix::fs::open(&pty.path, libbreenix::fs::O_RDWR).map_err(|e| format!("open line: {e}"))?;
                    libbreenix::termios::set_controlling_terminal(fd).map_err(|e| format!("controlling terminal: {e}"))?;
                    for n in 0..3 { io::dup2(fd, Fd::from_raw(n)).map_err(|e| format!("dup2: {e}"))?; }
                    if fd.raw() > 2 { let _ = io::close(fd); }
                    if let Some(who) = who { who.become_it()?; }
                    ok("chdir", chdir(cwd))?;
                }
                let _ = io::close(pty.master);
                let _ = io::close(pty.keeper);
                let env: Vec<String> = match &start { Start::Session { env, .. } => env.to_vec(), Start::Getty => Vec::new() };
                let argv: Vec<CString> = argv.iter().map(|a| cpath(a)).collect();
                ses::exec(argv[0].to_str().unwrap_or(""), &argv, &env).map(|_| ())
            })();
            if let Err(msg) = result { let _ = io::write(Fd::from_raw(2), msg.as_bytes()); }
            process::exit(127)
        }
        ForkResult::Parent(child) => child.raw() as i32,
    };
    let mut output = Vec::new();
    let mut answered = 0;
    let mut step = 0;
    let mut status = None;
    let mut quiet_since = None;
    loop {
        if breenix_suite::suite::case_ms_left() < 400 {
            kill(child, SIGKILL);
            let _ = wait(child);
            return Err(format!("{} did not finish; output: {}", argv[0],
                Run { output: String::from_utf8_lossy(&output).into_owned(), status: 0 }.tail()));
        }
        let mut fds = [io::PollFd::new(pty.master, io::poll_events::POLLIN)];
        let ready = io::poll(&mut fds, 20).unwrap_or(0);
        if ready > 0 && fds[0].revents & io::poll_events::POLLIN != 0 {
            let mut buf = [0u8; 512];
            match io::read(pty.master, &mut buf) {
                Ok(n) if n > 0 => { output.extend_from_slice(&buf[..n]); quiet_since = None; }
                _ => {}
            }
        }
        while let Some((prompt, reply)) = script.get(step) {
            let seen = String::from_utf8_lossy(&output[answered..]).into_owned();
            let Some(at) = seen.find(prompt) else { break };
            answered += at + prompt.len();
            io::write(pty.master, format!("{reply}\n").as_bytes()).map_err(|e| format!("type: {e}"))?;
            step += 1;
        }
        if status.is_none() {
            let mut s = 0;
            if sc(nr::WAIT4, &[child as i64 as u64, &mut s as *mut i32 as u64, WNOHANG as u64, 0]) == child as i64 {
                status = Some(s);
            }
        }
        if let Some(status) = status {
            // The process ended: keep reading until the line has been quiet for 100 ms.
            let since = *quiet_since.get_or_insert(breenix_suite::suite::case_ms_left());
            if since.saturating_sub(breenix_suite::suite::case_ms_left()) >= 100 {
                return Ok(Run { output: String::from_utf8_lossy(&output).into_owned(), status });
            }
        }
    }
}

/// A login on a fresh line through getty: name, then password.
fn getty_login(pty: &Pty, name: &str, password: &str) -> Result<Run, String> {
    run_on(pty, Start::Getty, &["/bin/getty", pty.line()], &[("login: ", name), ("Password: ", password)])
}

/// A caller's environment for su and sudo runs.
fn caller_env(user: &User, extra: &[&str]) -> Vec<String> {
    let mut env = vec![
        format!("HOME={}", user.home), format!("USER={}", user.name), format!("LOGNAME={}", user.name),
        "PATH=/usr/bin:/bin".to_string(), "TERM=vt100".to_string(),
    ];
    env.extend(extra.iter().map(|e| e.to_string()));
    env
}

/// Run `argv` on a fresh line as `user`, answering `script`.
fn as_caller(user: &User, argv: &[&str], extra_env: &[&str], cwd: &str, script: &[(&str, &str)]) -> Result<Run, String> {
    let pty = Pty::open()?;
    let env = caller_env(user, extra_env);
    run_on(&pty, Start::Session { who: Some(user), cwd, env: &env }, argv, script)
}

/// The authentication log's records from `program` for `user` acting on `target`
/// with `result` (`ok` or `refused:<reason>`).
fn logged(program: &str, user: &str, target: &str, result: &str) -> Checked {
    let log = fs::read_to_string(AUTH_LOG).map_err(|e| format!("{AUTH_LOG}: {e}"))?;
    let found = log.lines().any(|l| {
        l.contains(&format!(" {program}[")) && l.contains(&format!(" user={user} "))
            && l.contains(&format!(" target={target} ")) && l.contains(&format!(" result={result} "))
    });
    want(found, format!("{AUTH_LOG} has no {program} record user={user} target={target} result={result}"))
}

/// Give root `password` (the caller's guard on /etc/shadow restores root's line).
fn root_password(password: &str) -> Checked {
    ac::change_password(Path::new("/"), "root", b"", password.as_bytes())
}

fn identity(user: &User) -> Vec<(&'static str, String)> {
    let ids = |n: u32| format!("{n},{n},{n}");
    vec![("uid", ids(user.uid)), ("gid", ids(user.gid)), ("groups", user.groups_text())]
}

// ---------------------------------------------------------------------------
// login

fn login_user() -> CaseResult {
    let _shells = probe_shells()?;
    let user = User::probe("lgu", &["ug", "users"])?;
    let pty = Pty::open()?;
    let run = getty_login(&pty, &user.name, &user.password)?;
    let report = run.probe()?;
    let mut expected = identity(&user);
    expected.extend([
        ("HOME", user.home.clone()), ("USER", user.name.clone()), ("LOGNAME", user.name.clone()),
        ("SHELL", PROBE.to_string()), ("cwd", user.home.clone()),
        ("argv0", "-users-login-probe_test".to_string()), ("TERM", "vt102".to_string()),
        ("PATH", "/usr/bin:/bin:/usr/local/bin".to_string()),
    ]);
    report_has(&report, &expected)?;
    want(user.groups.contains(&2100) && user.groups.contains(&100), "the account lacks its supplementary groups")?;
    Ok(logged("login", &user.name, &user.name, "ok")?)
}

fn login_bad_password() -> CaseResult {
    let _shells = probe_shells()?;
    let user = User::probe("lgb", &[])?;
    let pty = Pty::open()?;
    let run = getty_login(&pty, &user.name, "not-the-password")?;
    run.says("Login incorrect")?;
    want(run.probe().is_err(), "a wrong password started a session")?;
    logged("login", &user.name, &user.name, "refused:password")?;
    Ok(report_has(&getty_login(&pty, &user.name, &user.password)?.probe()?, &identity(&user))?)
}

fn login_root_refused() -> CaseResult {
    let _shells = probe_shells()?;
    let _etc = EtcGuard::save(&["/etc/shadow", "/etc/passwd", "/etc/login.defs"])?;
    let password = random_word(14)?;
    root_password(&password)?;
    ac::usermod(Path::new("/"), "root", &ac::UserMod { shell: Some(PROBE.into()), ..Default::default() })?;
    // A pseudo-terminal line is a remote login's: root is refused there under the
    // shipped default, and logs in only on the local console and virtual terminals
    // (ruling S14; the console suite's getty/root-login-on-vt).
    let pty = Pty::open()?;
    let run = getty_login(&pty, "root", &password)?;
    run.says("Login incorrect")?;
    want(run.probe().is_err(), "root logged in on a pseudo-terminal under ROOT_LOGIN no")?;
    logged("login", "root", "root", "refused:root-login")?;
    // The same password and shell log in on that line once login.defs permits root.
    let defs = fs::read_to_string("/etc/login.defs").map_err(|e| e.to_string())?;
    want(defs.lines().any(|l| l.split_whitespace().collect::<Vec<_>>() == ["ROOT_LOGIN", "no"]), "login.defs does not say ROOT_LOGIN no")?;
    fs::write("/etc/login.defs", defs.replace("ROOT_LOGIN no", "ROOT_LOGIN yes")).map_err(|e| e.to_string())?;
    Ok(report_has(&getty_login(&pty, "root", &password)?.probe()?, &[("uid", "0,0,0".to_string())])?)
}

fn login_locked_refused() -> CaseResult {
    let _shells = probe_shells()?;
    let user = User::probe("lgl", &[])?;
    let root = Path::new("/");
    ac::usermod(root, &user.name, &ac::UserMod { lock: true, ..Default::default() })?;
    let pty = Pty::open()?;
    let run = getty_login(&pty, &user.name, &user.password)?;
    run.says("Login incorrect")?;
    want(run.probe().is_err(), "a locked account logged in")?;
    logged("login", &user.name, &user.name, "refused:password")?;
    ac::usermod(root, &user.name, &ac::UserMod { unlock: true, ..Default::default() })?;
    Ok(report_has(&getty_login(&pty, &user.name, &user.password)?.probe()?, &identity(&user))?)
}

fn login_expired_refused() -> CaseResult {
    let _shells = probe_shells()?;
    let user = User::probe("lge", &[])?;
    let root = Path::new("/");
    ac::usermod(root, &user.name, &ac::UserMod { expire: Some(Some(1)), ..Default::default() })?;
    let pty = Pty::open()?;
    let run = getty_login(&pty, &user.name, &user.password)?;
    run.says("Your account has expired; please contact your system administrator.")?;
    want(run.probe().is_err(), "an expired account logged in")?;
    logged("login", &user.name, &user.name, "refused:account-expired")?;
    ac::usermod(root, &user.name, &ac::UserMod { expire: Some(None), ..Default::default() })?;
    Ok(report_has(&getty_login(&pty, &user.name, &user.password)?.probe()?, &identity(&user))?)
}

fn login_tty_owned() -> CaseResult {
    let _shells = probe_shells()?;
    let user = User::probe("lgt", &[])?;
    let pty = Pty::open()?;
    let (uid, gid, mode) = pty.owner()?;
    want(uid == 0 && mode == 0o620, format!("the fresh line is {uid}:{gid} {mode:o}, expected root's 0620"))?;
    let report = getty_login(&pty, &user.name, &user.password)?.probe()?;
    report_has(&report, &[("tty", format!("{}:{TTY_GID}:620", user.uid))])?;
    // The session is over, but the line stays the account's until getty serves it again.
    Ok(want(pty.owner()? == (user.uid, TTY_GID, 0o620), "the line was not the account's during its session")?)
}

/// Each fixture account has a group of its own, which then gets the bits that
/// the account keeps for itself (login.defs(5), USERGROUPS_ENAB).
fn login_umask() -> CaseResult {
    let _shells = probe_shells()?;
    let _etc = EtcGuard::save(&["/etc/login.defs"])?;
    let user = User::probe("lgm", &[])?;
    let pty = Pty::open()?;
    report_has(&getty_login(&pty, &user.name, &user.password)?.probe()?, &[("umask", "0002".to_string())])?;
    let defs = fs::read_to_string("/etc/login.defs").map_err(|e| e.to_string())?;
    let kept: String = defs.lines().filter(|l| !l.starts_with("UMASK")).map(|l| format!("{l}\n")).collect();
    fs::write("/etc/login.defs", kept + "UMASK 027\n").map_err(|e| e.to_string())?;
    Ok(report_has(&getty_login(&pty, &user.name, &user.password)?.probe()?, &[("umask", "0007".to_string())])?)
}

fn logout_tty_restored() -> CaseResult {
    let _shells = probe_shells()?;
    let user = User::probe("lgo", &[])?;
    let pty = Pty::open()?;
    getty_login(&pty, &user.name, &user.password)?.probe()?;
    want(pty.owner()?.0 == user.uid, "the session did not own its line")?;
    // S24 (#2415): serving the line restores it; an empty name reprompts in place.
    let child = match process::fork().map_err(|e| format!("fork: {e}"))? {
        ForkResult::Child => {
            let _ = io::close(pty.master);
            let _ = io::close(pty.keeper);
            let argv = [cpath("/bin/getty"), cpath(pty.line())];
            let _ = ses::exec("/bin/getty", &argv, &[]);
            process::exit(127)
        }
        ForkResult::Parent(child) => child.raw() as i32,
    };
    let outcome = (|| -> Checked {
        let mut output = Vec::new();
        for prompt in 0..2 {
            loop {
                want(breenix_suite::suite::case_ms_left() >= 400,
                    format!("getty did not show login prompt {}; output: {}", prompt + 1, String::from_utf8_lossy(&output)))?;
                let mut fds = [io::PollFd::new(pty.master, io::poll_events::POLLIN)];
                if io::poll(&mut fds, 20).unwrap_or(0) > 0 && fds[0].revents & io::poll_events::POLLIN != 0 {
                    let mut buf = [0u8; 512];
                    let n = io::read(pty.master, &mut buf).map_err(|e| format!("read getty: {e}"))?;
                    output.extend_from_slice(&buf[..n]);
                }
                if output.windows(b"login: ".len()).any(|w| w == b"login: ") { break; }
            }
            if prompt == 0 {
                let (uid, gid, mode) = pty.owner()?;
                want((uid, gid, mode) == (0, TTY_GID, 0o620), format!("after logout the line is {uid}:{gid} {mode:o}, expected 0:5 620"))?;
                logged("getty", &user.name, &user.name, "ok")?;
                output.clear();
                io::write(pty.master, b"\n").map_err(|e| format!("type empty name: {e}"))?;
            }
        }
        Ok(())
    })();
    let stopped = ok("stop getty", kill(child, SIGTERM));
    let reaped = wait(child);
    outcome?;
    stopped?;
    let status = reaped?;
    Ok(want(status & 0x7f == SIGTERM, format!("getty ended with {}, expected signal {SIGTERM}", status_text(status)))?)
}

/// A process the first session leaves behind keeps the line open for reading and
/// writing; getty serving the line for the next login revokes it from that
/// descriptor, so the next login's input does not reach the old session.
fn logout_revokes_terminal() -> CaseResult {
    let _shells = probe_shells()?;
    let first = User::probe("lgv", &[])?;
    let second = User::probe("lgw", &[])?;
    let pty = Pty::open()?;
    getty_login(&pty, &first.name, &first.password)?.probe()?;
    want(pty.owner()?.0 == first.uid, "the first session did not own its line")?;
    let (r, w) = io::pipe().map_err(|e| format!("pipe: {e}"))?;
    let holder = match process::fork().map_err(|e| format!("fork: {e}"))? {
        ForkResult::Child => {
            let _ = io::close(r);
            let report = (|| -> Result<String, String> {
                first.become_it()?;
                let fd = libbreenix::fs::open(&pty.path, libbreenix::fs::O_RDWR | O_NOCTTY)
                    .map_err(|e| format!("open line as {}: {e}", first.name))?;
                io::write(w, b"ready\n").map_err(|e| e.to_string())?;
                let mut buf = [0u8; 256];
                let read = match io::read(fd, &mut buf) {
                    Ok(n) => format!("{n}:{}", String::from_utf8_lossy(&buf[..n]).trim()),
                    Err(e) => format!("error:{e}"),
                };
                let wrote = write_fd(fd.raw() as i64, b"spoofed login: ");
                let reopened = open(&pty.path, 2 | u64::from(O_NOCTTY), 0);
                Ok(format!("read={read} write={} reopen={}", shown(wrote), shown(reopened.min(0))))
            })();
            let line = report.unwrap_or_else(|why| format!("failed {why}"));
            let _ = io::write(w, format!("{line}\n").as_bytes());
            process::exit(0)
        }
        ForkResult::Parent(child) => child.raw() as i32,
    };
    let _ = io::close(w);
    let lines = Lines::new(r);
    let outcome = (|| -> Checked {
        want(lines.next(2000)?.as_deref() == Some("ready"), "the left-behind process did not open the line")?;
        // getty serves the line again; the next account logs in on it.
        let run = getty_login(&pty, &second.name, &second.password)?;
        report_has(&run.probe()?, &identity(&second))?;
        let report = lines.next(2000)?.ok_or("the left-behind process did not report")?;
        want(report == "read=0: write=EIO reopen=EACCES",
            format!("the old session's descriptor still reached the line: {report}"))
    })();
    if outcome.is_err() { kill(holder, SIGKILL); }
    let _ = wait(holder);
    let _ = io::close(r);
    Ok(outcome?)
}

/// Lines from a pipe, each waited for up to a deadline.
struct Lines { fd: Fd, pending: std::cell::RefCell<Vec<u8>> }

impl Lines {
    fn new(fd: Fd) -> Lines { Lines { fd, pending: std::cell::RefCell::new(Vec::new()) } }

    /// The next line, or no line once the writer closed; an error after `ms`.
    fn next(&self, ms: u64) -> Result<Option<String>, String> {
        let until = breenix_suite::suite::case_ms_left().saturating_sub(ms);
        loop {
            let mut pending = self.pending.borrow_mut();
            if let Some(at) = pending.iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = pending.drain(..=at).collect();
                return Ok(Some(String::from_utf8_lossy(&line[..at]).into_owned()));
            }
            let left = breenix_suite::suite::case_ms_left();
            if left <= until || left < 300 {
                return Err("timed out waiting for a line from the pipe".into());
            }
            let mut fds = [io::PollFd::new(self.fd, io::poll_events::POLLIN)];
            if io::poll(&mut fds, 20).unwrap_or(0) > 0 {
                let mut buf = [0u8; 256];
                match io::read(self.fd, &mut buf) {
                    Ok(0) => return Ok(None),
                    Ok(n) => pending.extend_from_slice(&buf[..n]),
                    Err(e) => return Err(format!("read pipe: {e}")),
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// ssh

/// A sshd on the loopback port, killed when the case ends.
struct Sshd { pid: i32 }

impl Sshd {
    fn start() -> Result<Sshd, String> { Sshd::start_on(SSH_PORT) }

    fn start_on(port: u16) -> Result<Sshd, String> {
        Self::launch(port, || Ok(()))
    }

    fn launch(port: u16, prepare: fn() -> Result<(), libbreenix::error::Error>) -> Result<Sshd, String> {
        let pid = match process::fork().map_err(|e| format!("fork: {e}"))? {
            ForkResult::Child => {
                if prepare().is_err() { process::exit(126); }
                // -D keeps sshd in the foreground, so the case's pid is the server's.
                let argv = [cpath("/usr/sbin/sshd"), cpath("-D"), cpath("-p"), cpath(&port.to_string())];
                let _ = ses::exec("/usr/sbin/sshd", &argv, &[]);
                process::exit(127)
            }
            ForkResult::Parent(child) => child.raw() as i32,
        };
        let sshd = Sshd { pid };
        while breenix_suite::suite::case_ms_left() > 6000 {
            if libbreenix::socket::TcpStream::connect(&([127, 0, 0, 1], port).into()).is_ok() { return Ok(sshd); }
            let _ = libbreenix::time::sleep_ms(50);
        }
        Err("sshd did not listen on the loopback port".into())
    }
}

impl Drop for Sshd {
    fn drop(&mut self) { kill(self.pid, SIGKILL); let _ = wait(self.pid); }
}

/// The test key authorized for `user`: `~/.ssh` 0700 and `authorized_keys` at `mode`.
fn authorize(user: &User, mode: u32) -> Checked {
    let key = fs::read_to_string(TEST_KEY_PUBLIC).map_err(|e| format!("{TEST_KEY_PUBLIC}: {e}"))?;
    authorize_key(user, &key, mode)
}

/// `key`, one public key line, authorized for `user` as `authorize` does.
fn authorize_key(user: &User, key: &str, mode: u32) -> Checked {
    let ssh = format!("{}/.ssh", user.home);
    ok("mkdir .ssh", mkdir(&ssh, 0o700))?;
    let keys = format!("{ssh}/authorized_keys");
    fs::write(&keys, format!("{}\n", key.trim_end())).map_err(|e| e.to_string())?;
    for path in [&ssh, &keys] { ok("chown", chown(path, user.uid, user.gid))?; }
    ok("chmod", chmod(&ssh, 0o700))?;
    ok("chmod", chmod(&keys, mode)).map(|_| ())
}

/// ssh to the loopback sshd as `name` with the test key, running `command` (an interactive
/// shell on a PTY without one). Its own stdout and stderr are the run's output.
fn ssh(name: &str, command: Option<&str>) -> Result<Run, String> {
    let known = format!("UserKnownHostsFile=/tmp/users-{}-known_hosts", pid());
    let port = SSH_PORT.to_string();
    let mut argv = vec!["/usr/bin/ssh", "-F", "none", "-p", port.as_str(), "-l", name, "-i", TEST_KEY,
        "-o", "IdentitiesOnly=yes", "-o", "BatchMode=yes", "-o", "StrictHostKeyChecking=accept-new", "-o", known.as_str()];
    argv.extend(match command { Some(command) => ["127.0.0.1", command], None => ["-tt", "127.0.0.1"] });
    let (r, w) = io::pipe().map_err(|e| format!("pipe: {e}"))?;
    let (hold_r, hold_w) = io::pipe().map_err(|e| format!("pipe: {e}"))?;
    let child = match process::fork().map_err(|e| format!("fork: {e}"))? {
        ForkResult::Child => {
            let _ = io::close(r);
            let _ = io::close(hold_w);
            let _ = io::dup2(hold_r, Fd::from_raw(0));
            let _ = io::dup2(w, Fd::from_raw(1));
            let _ = io::dup2(w, Fd::from_raw(2));
            let argv: Vec<CString> = argv.iter().map(|a| cpath(a)).collect();
            let _ = ses::exec(argv[0].to_str().unwrap_or(""), &argv, &[]);
            process::exit(127)
        }
        ForkResult::Parent(child) => child.raw() as i32,
    };
    let _ = io::close(w);
    let _ = io::close(hold_r);
    let output = read_all(r);
    let _ = io::close(r);
    let _ = io::close(hold_w);
    let status = wait(child)?;
    Ok(Run { output: String::from_utf8_lossy(&output).into_owned(), status })
}

/// sshd refused the key: ssh ends with 255 for that and for a lost connection, so its words count.
fn key_refused(run: &Run) -> Checked {
    run.exited(255)?;
    want(run.output.contains("Permission denied (publickey)"), run.tail())
}

/// Run the original vi/hangup script and compare all its goldens via
/// btest's unprivileged supervisor. The guest's test root is disposable.
fn ssh_vi_hangup() -> CaseResult {
    use std::os::unix::fs::symlink;
    let user = User::named("btest", &[], "/bin/sh")?;
    authorize(&user, 0o600)?;
    let stage = format!("/tmp/vi-hangup-{}", pid());
    let work = "/var/lib/btest/work";
    let stage_files = || -> std::io::Result<()> {
        fs::create_dir(&stage)?;
        for dir in ["bin", "suite/golden", "suite/fixtures"] {
            fs::create_dir_all(format!("{stage}/{dir}"))?;
        }
        fs::create_dir_all(work)?;
        symlink("/bin/vi", format!("{stage}/bin/vi"))?;
        let mut manifest: libjson::Value = libjson::from_str(
            include_str!("../../../userland/vi/suite/manifest.json")).expect("vi manifest");
        let cases = manifest["cases"].as_array_mut().unwrap();
        cases.retain(|case| case["id"] == "hangup");
        assert_eq!(cases.len(), 1);
        fs::write(format!("{stage}/suite/manifest.json"), manifest.to_string())?;
        // btest's list of the cases that ask for what Breenix has not: none.
        fs::write(format!("{stage}/suite/lacking.tsv"), "")?;
        for (path, bytes) in [
            ("fixtures/lines.json", include_bytes!("../../../userland/vi/suite/fixtures/lines.json").as_slice()),
            ("golden/hangup.out", include_bytes!("../../../userland/vi/suite/golden/hangup.out").as_slice()),
            ("golden/hangup.err", include_bytes!("../../../userland/vi/suite/golden/hangup.err").as_slice()),
            ("golden/hangup.status", include_bytes!("../../../userland/vi/suite/golden/hangup.status").as_slice()),
        ] {
            fs::write(format!("{stage}/suite/{path}"), bytes)?;
        }
        Ok(())
    };
    stage_files().map_err(|e| e.to_string())?;
    ok("chown work", chown(work, user.uid, user.gid))?;
    let result = (|| -> Checked {
        let _sshd = Sshd::launch(SSH_PORT, || {
            // Reproduce init's detach_console before exec of the real daemon.
            use libbreenix::signal::{self, Sigaction};
            let ignored = Sigaction { handler: signal::SIG_IGN, ..Sigaction::default() };
            signal::sigaction(signal::SIGHUP, Some(&ignored), None)
        })?;
        let cmd = format!("/usr/bin/btest __case-supervisor {stage} hangup");
        let run = ssh(&user.name, Some(&cmd))?;
        run.exited(0)?;
        let pass = run.output.lines().filter_map(|line| libjson::from_str::<libjson::Value>(line).ok())
            .any(|report| report["passed"] == 1 && report["failed"] == 0
                && report["cases"][0]["id"] == "hangup" && report["cases"][0]["status"] == "pass");
        want(pass, run.tail())
    })();
    // What went wrong comes before what it left behind.
    let removed = fs::remove_dir_all(stage).and(fs::remove_dir(work));
    result?;
    Ok(removed.map_err(|e| format!("{work}: {e}"))?)
}

fn ssh_identity() -> CaseResult {
    let _shells = probe_shells()?;
    let user = User::probe("ssi", &[])?;
    authorize(&user, 0o600)?;
    let _sshd = Sshd::start()?;
    let run = ssh(&user.name, Some("id"))?;
    let mut expected = identity(&user);
    expected.extend([("HOME", user.home.clone()), ("USER", user.name.clone()), ("cwd", user.home.clone()),
        ("args", "-c_id".to_string())]);
    report_has(&run.probe()?, &expected)?;
    Ok(logged("sshd", &user.name, &user.name, "ok")?)
}

fn ssh_root_refused() -> CaseResult {
    let _shells = probe_shells()?;
    let user = User::probe("ssr", &[])?;
    authorize(&user, 0o600)?;
    // The image lists the same test key for root.
    let root_keys = fs::read_to_string("/root/.ssh/authorized_keys").map_err(|e| format!("root's keys: {e}"))?;
    let key = fs::read_to_string(TEST_KEY_PUBLIC).map_err(|e| e.to_string())?;
    want(root_keys.contains(key.trim()), "root's authorized keys do not list the test key")?;
    let _sshd = Sshd::start()?;
    let run = ssh("root", Some("id"))?;
    key_refused(&run)?;
    want(run.probe().is_err(), "root ran a command over SSH")?;
    // The same key logs in as an ordinary account.
    Ok(report_has(&ssh(&user.name, Some("id"))?.probe()?, &identity(&user))?)
}

fn ssh_groups() -> CaseResult {
    let _shells = probe_shells()?;
    let user = User::probe("ssg", &["ug", "wheel", "users"])?;
    authorize(&user, 0o600)?;
    let _sshd = Sshd::start()?;
    want(user.groups.len() == 4, format!("the account has groups {:?}", user.groups))?;
    Ok(report_has(&ssh(&user.name, Some("id"))?.probe()?, &identity(&user))?)
}

fn ssh_pty_owner() -> CaseResult {
    let _shells = probe_shells()?;
    let user = User::probe("ssp", &[])?;
    authorize(&user, 0o600)?;
    let _sshd = Sshd::start()?;
    let report = ssh(&user.name, None)?.probe()?;
    Ok(report_has(&report, &[("tty", format!("{}:{TTY_GID}:620", user.uid)), ("argv0", "-users-login-probe_test".into()),
        ("uid", format!("{0},{0},{0}", user.uid))])?)
}

fn ssh_bad_key_mode_refused() -> CaseResult {
    let _shells = probe_shells()?;
    let user = User::probe("ssk", &[])?;
    authorize(&user, 0o622)?;
    let _sshd = Sshd::start()?;
    let run = ssh(&user.name, Some("id"))?;
    key_refused(&run)?;
    want(run.probe().is_err(), "an authorized_keys that others can write granted a login")?;
    // With the umask 002 a file has this mode, and the user's own group has nobody else.
    ok("chmod", chmod(&format!("{}/.ssh/authorized_keys", user.home), 0o664))?;
    Ok(report_has(&ssh(&user.name, Some("id"))?.probe()?, &identity(&user))?)
}

// The boot host's OpenSSH (on the R240). The bare-metal boot loop stages the
// operator's account name and public key on the test root; a case starts sshd on
// port 22 with this machine's host key and asks the boot host, through a HOSTSSH
// record carrying the address and the key's fingerprint, to log in with its own
// client and the operator's key, pinning that fingerprint with strict host-key
// checking. The host's login runs `report <what it saw>` as the account; the
// probe writes that session's report into the account's home, where the case reads it.

const OPERATOR_FIXTURE: &str = "/etc/breenix/test-ssh/operator-account";
const HOST_REPORT: &str = "users-probe-report";

/// The operator account the boot loop staged: its name and public key line.
struct Operator { name: String, key: String }

impl Operator {
    fn staged() -> Result<Operator, String> {
        let text = fs::read_to_string(OPERATOR_FIXTURE)
            .map_err(|e| format!("no boot-host OpenSSH on this target: {OPERATOR_FIXTURE}: {e}"))?;
        let field = |prefix: &str| text.lines().find_map(|l| l.strip_prefix(prefix)).map(str::to_string);
        match (field("user "), field("key ")) {
            (Some(name), Some(key)) if name != "root" && !key.is_empty() => Ok(Operator { name, key }),
            _ => Err(format!("{OPERATOR_FIXTURE} does not name an account and a key")),
        }
    }
}

/// This machine's address on the boot host's network: the source a UDP socket
/// connected toward a configured network peer is given. DHCP boots use their
/// server; ARM64 manual-address boots use the configured resolver as a route probe.
fn lan_address() -> Result<[u8; 4], String> {
    let server = loop {
        let pnp = fs::read_to_string("/proc/net/pnp").map_err(|e| format!("/proc/net/pnp: {e}"))?;
        let found = pnp.lines().find_map(|l| l.strip_prefix("bootserver ")).and_then(|a| {
            let parts: Vec<u8> = a.split('.').filter_map(|p| p.parse().ok()).collect();
            <[u8; 4]>::try_from(parts).ok()
        });
        // QEMU's ARM64 network is deliberately static. Its #MANUAL record has
        // no bootserver; resolve the socket's real source through the image's
        // configured resolver instead. A DHCP interface still requires its lease.
        #[cfg(target_arch = "aarch64")]
        let found = if found.is_none() && pnp.lines().any(|line| line == "#MANUAL") {
            let resolv = fs::read_to_string("/etc/resolv.conf").map_err(|e| format!("/etc/resolv.conf: {e}"))?;
            resolv.lines().find_map(|line| line.strip_prefix("nameserver ")).and_then(|address| {
                let parts: Vec<u8> = address.trim().split('.').filter_map(|part| part.parse().ok()).collect();
                <[u8; 4]>::try_from(parts).ok()
            })
        } else { found };
        if let Some(server) = found.filter(|a| *a != [0; 4]) { break server; }
        if breenix_suite::suite::case_ms_left() < 25_000 { return Err("no DHCP lease".into()); }
        let _ = libbreenix::time::sleep_ms(100);
    };
    let fd = libbreenix::socket::socket(libbreenix::socket::AF_INET, libbreenix::socket::SOCK_DGRAM, 0)
        .map_err(|e| format!("socket: {e}"))?;
    let result = (|| -> Result<[u8; 4], String> {
        libbreenix::socket::connect_inet(fd, &libbreenix::socket::SockAddrIn::new(server, 67))
            .map_err(|e| format!("connect toward the network peer: {e}"))?;
        let mut name = [0u8; 16];
        let mut length = name.len() as u32;
        ok("getsockname", sc(nr::GETSOCKNAME, &[fd.raw(), name.as_mut_ptr() as u64, &mut length as *mut u32 as u64]))?;
        let addr = [name[4], name[5], name[6], name[7]];
        want(addr != [0; 4], "the connected socket has no source address")?;
        Ok(addr)
    })();
    let _ = io::close(fd);
    result
}

fn fill_random(buffer: &mut [u8]) -> Result<(), &'static str> {
    let mut at = 0;
    while at < buffer.len() {
        match libbreenix::crypto::rand::getrandom_bytes(&mut buffer[at..]) {
            Ok(0) | Err(_) => return Err("getrandom failed"),
            Ok(n) => at += n,
        }
    }
    Ok(())
}

/// sshd on port 22 for the boot host, the fingerprint of its host key and the
/// address the boot host reaches it at. The key is loaded (or made) before
/// sshd starts, so sshd loads the same key.
struct HostSshd { _sshd: Sshd, fingerprint: String, addr: [u8; 4] }

impl HostSshd {
    fn start() -> Result<HostSshd, String> {
        let (key, _) = libbreenix::ssh::host_keys::load_or_generate(Path::new("/"), fill_random)
            .map_err(|e| format!("host key: {e}"))?;
        let fingerprint = libbreenix::ssh::keys::fingerprint_text(&key.public_key_blob());
        let addr = lan_address()?;
        Ok(HostSshd { _sshd: Sshd::start_on(22)?, fingerprint, addr })
    }
}

/// The report the boot host's login as `user` left in its home.
fn host_report(user: &User) -> Result<HashMap<String, String>, String> {
    let path = format!("{}/{HOST_REPORT}", user.home);
    while breenix_suite::suite::case_ms_left() > 500 {
        if let Ok(text) = fs::read_to_string(&path) {
            if text.ends_with('\n') {
                return Run { output: text, status: 0 }.probe();
            }
        }
        let _ = libbreenix::time::sleep_ms(50);
    }
    Err(format!("the boot host's OpenSSH did not log in as {}; run scripts/metal/users-hostssh beside this boot", user.name))
}

/// Wait for the account's processes (its SSH session) to end, so it can be removed.
fn sessions_ended(uid: u32) -> Checked {
    while breenix_suite::suite::case_ms_left() > 300 {
        let running = fs::read_dir("/proc").map_err(|e| e.to_string())?.flatten().any(|entry| {
            entry.file_name().to_str().is_some_and(|n| n.bytes().all(|b| b.is_ascii_digit()))
                && fs::read_to_string(entry.path().join("status")).is_ok_and(|status| status.lines()
                    .any(|l| l.strip_prefix("Uid:").is_some_and(|ids| ids.split_whitespace().next() == Some(&uid.to_string()))))
        });
        if !running { return Ok(()); }
        let _ = libbreenix::time::sleep_ms(50);
    }
    Err(format!("uid {uid} still has processes after its SSH session"))
}

fn openssh_operator() -> CaseResult {
    let operator = Operator::staged()?;
    let _shells = probe_shells()?;
    let user = User::named(&operator.name, &[], PROBE)?;
    authorize_key(&user, &operator.key, 0o600)?;
    let host = HostSshd::start()?;
    breenix_suite::suite::hostssh("account", host.addr, 22, &user.name, &host.fingerprint)?;
    let report = host_report(&user)?;
    let mut expected = identity(&user);
    expected.extend([("HOME", user.home.clone()), ("USER", user.name.clone()), ("cwd", user.home.clone()),
        ("SHELL", PROBE.to_string()), ("args", "-c_report_wrong-host-key_refused".to_string())]);
    report_has(&report, &expected)?;
    logged("sshd", &user.name, &user.name, "ok")?;
    Ok(sessions_ended(user.uid)?)
}

fn openssh_root_refused() -> CaseResult {
    let operator = Operator::staged()?;
    let _shells = probe_shells()?;
    // The operator's key is listed for root too, so a refusal is root's own.
    let _root_keys = EtcGuard::save(&["/root/.ssh/authorized_keys"])?;
    append_etc("/root/.ssh/authorized_keys", &operator.key)?;
    let user = User::named(&operator.name, &[], PROBE)?;
    authorize_key(&user, &operator.key, 0o600)?;
    let host = HostSshd::start()?;
    let root_sessions = || fs::read_to_string(AUTH_LOG).map(|log| log.lines()
        .filter(|l| l.contains(" sshd[") && l.contains(" user=root ")).count()).unwrap_or(0);
    let before = root_sessions();
    breenix_suite::suite::hostssh("root", host.addr, 22, &user.name, &host.fingerprint)?;
    // The host tried root first; the same key then logged in as the account.
    let report = host_report(&user)?;
    let mut expected = identity(&user);
    expected.push(("args", "-c_report_root_refused".to_string()));
    report_has(&report, &expected)?;
    want(root_sessions() == before, "a root session over SSH was recorded")?;
    Ok(sessions_ended(user.uid)?)
}

// ---------------------------------------------------------------------------
// su and passwd

fn su_wrong_password() -> CaseResult {
    let _shells = probe_shells()?;
    let caller = User::probe("suc", &[])?;
    let target = User::probe("sut", &[])?;
    let run = as_caller(&caller, &["/bin/su", &target.name], &[], "/", &[("Password: ", "not-the-password")])?;
    run.exited(1)?;
    run.says("Authentication failure")?;
    want(run.probe().is_err(), "a wrong password ran the target's shell")?;
    logged("su", &caller.name, &target.name, "refused:password")?;
    let run = as_caller(&caller, &["/bin/su", &target.name], &[], "/", &[("Password: ", &target.password)])?;
    Ok(report_has(&run.probe()?, &identity(&target))?)
}

fn su_root_ok() -> CaseResult {
    let _shells = probe_shells()?;
    let caller = User::probe("sur", &["wheel"])?;
    let _etc = EtcGuard::save(&["/etc/shadow"])?;
    let password = random_word(14)?;
    root_password(&password)?;
    let run = as_caller(&caller, &["/bin/su", "-c", PROBE], &[], "/", &[("Password: ", &password)])?;
    run.says("Password: ")?;
    report_has(&run.probe()?, &[("uid", "0,0,0".into()), ("gid", "0,0,0".into()), ("USER", "root".into())])?;
    run.exited(0)?;
    Ok(logged("su", &caller.name, "root", "ok")?)
}

fn su_nonwheel_ok() -> CaseResult {
    let _shells = probe_shells()?;
    let caller = User::probe("sun", &[])?;
    let target = User::probe("suo", &[])?;
    let _etc = EtcGuard::save(&["/etc/shadow"])?;
    let password = random_word(14)?;
    root_password(&password)?;
    let run = as_caller(&caller, &["/bin/su", "-c", PROBE], &[], "/", &[("Password: ", &password)])?;
    run.says("Password: ")?;
    report_has(&run.probe()?, &[("uid", "0,0,0".into()), ("USER", "root".into())])?;
    run.exited(0)?;
    logged("su", &caller.name, "root", "ok")?;
    // The same caller may become another ordinary account with its password.
    let run = as_caller(&caller, &["/bin/su", &target.name], &[], "/", &[("Password: ", &target.password)])?;
    Ok(report_has(&run.probe()?, &identity(&target))?)
}

fn su_dash_env() -> CaseResult {
    let _shells = probe_shells()?;
    let caller = User::probe("sud", &[])?;
    let target = User::probe("sue", &[])?;
    let keep = ["USERS_SUITE_KEEP=kept"];
    let script = [("Password: ", target.password.as_str())];
    let login = as_caller(&caller, &["/bin/su", "-", &target.name], &keep, "/tmp", &script)?.probe()?;
    report_has(&login, &[("HOME", target.home.clone()), ("USER", target.name.clone()), ("LOGNAME", target.name.clone()),
        ("cwd", target.home.clone()), ("argv0", "-users-login-probe_test".into()), ("USERS_SUITE_KEEP", "-".into()),
        ("TERM", "vt100".into()), ("umask", "0002".into())])?;
    let plain = as_caller(&caller, &["/bin/su", &target.name], &keep, "/tmp", &script)?.probe()?;
    Ok(report_has(&plain, &[("HOME", target.home.clone()), ("USER", target.name.clone()), ("cwd", "/tmp".into()),
        ("argv0", "users-login-probe_test".into()), ("USERS_SUITE_KEEP", "kept".into())])?)
}

fn su_logged() -> CaseResult {
    let _shells = probe_shells()?;
    let caller = User::probe("sul", &[])?;
    let target = User::probe("sum", &[])?;
    as_caller(&caller, &["/bin/su", &target.name], &[], "/", &[("Password: ", &target.password)])?.probe()?;
    as_caller(&caller, &["/bin/su", &target.name], &[], "/", &[("Password: ", "not-the-password")])?.exited(1)?;
    logged("su", &caller.name, &target.name, "ok")?;
    logged("su", &caller.name, &target.name, "refused:password")?;
    let log = fs::read_to_string(AUTH_LOG).map_err(|e| e.to_string())?;
    want(!log.contains(&target.password), "the auth log holds a password")?;
    Ok(attrs(Path::new(AUTH_LOG), 0o640, 0, 4, false)?)
}

fn passwd_command() -> CaseResult {
    let _shells = probe_shells()?;
    let user = User::probe("pwc", &[])?;
    let caller = User::probe("pwd", &[])?;
    let new = random_word(14)?;
    let run = as_caller(&user, &["/usr/bin/passwd"], &[], "/", &[("Current password: ", &user.password),
        ("New password: ", &new), ("Retype new password: ", &new)])?;
    run.exited(0)?;
    run.says("password updated")?;
    logged("passwd", &user.uid.to_string(), &user.name, "ok")?;
    // The new password now authenticates the account; the old one does not.
    let su = |password: &str| as_caller(&caller, &["/bin/su", &user.name], &[], "/", &[("Password: ", password)]);
    report_has(&su(&new)?.probe()?, &identity(&user))?;
    su(&user.password)?.exited(1)?;
    // Another account's password is not the caller's to change.
    let run = as_caller(&user, &["/usr/bin/passwd", &caller.name], &[], "/", &[("Current password: ", &new),
        ("New password: ", "another-password"), ("Retype new password: ", "another-password")])?;
    Ok(run.exited(1)?)
}

// ---------------------------------------------------------------------------
// sudo

const SUDOERS: &str = "/etc/sudoers";

fn sudo_prompt(user: &User) -> String { format!("[sudo] password for {}: ", user.name) }

fn sudo_password_policy() -> Result<EtcGuard, String> {
    sudoers("%wheel ALL=(root) ALL\n")
}

/// `rules` as the whole policy, until the guard drops.
fn sudoers(rules: &str) -> Result<EtcGuard, String> {
    let guard = EtcGuard::save(&[SUDOERS])?;
    fs::write(SUDOERS, rules).map_err(|e| e.to_string())?;
    Ok(guard)
}

fn sudo_wheel_ok() -> CaseResult {
    let _shells = probe_shells()?;
    let caller = User::probe("sdw", &["wheel"])?;
    let run = as_caller(&caller, &["/usr/bin/sudo", "-n", PROBE], &[], "/", &[])?;
    report_has(&run.probe()?, &[("uid", "0,0,0".into()), ("gid", "0,0,0".into()), ("SUDO_USER", caller.name.clone())])?;
    Ok(run.exited(0)?)
}

fn sudo_nonwheel_refused() -> CaseResult {
    let _shells = probe_shells()?;
    let caller = User::probe("sdn", &[])?;
    let prompt = sudo_prompt(&caller);
    let run = as_caller(&caller, &["/usr/bin/sudo", PROBE], &[], "/", &[(&prompt, &caller.password)])?;
    run.exited(1)?;
    run.says(&format!("{} is not in the sudoers file.", caller.name))?;
    run.says(&prompt)?;
    want(run.probe().is_err(), "a caller outside wheel ran a command as root")?;
    Ok(logged("sudo", &caller.name, "root", "refused:policy")?)
}

fn sudo_wrong_password() -> CaseResult {
    let _shells = probe_shells()?;
    let _policy = sudo_password_policy()?;
    let caller = User::probe("sdp", &["wheel"])?;
    let prompt = sudo_prompt(&caller);
    let run = as_caller(&caller, &["/usr/bin/sudo", PROBE], &[], "/", &[(prompt.as_str(), "not-the-password"); 3])?;
    run.exited(1)?;
    run.says("Sorry, try again.")?;
    run.says("3 incorrect password attempts")?;
    want(run.probe().is_err(), "a wrong password ran a command as root")?;
    Ok(logged("sudo", &caller.name, "root", "refused:password")?)
}

/// The umask is the caller's with 022 added, unless login.defs(5) names one.
fn sudo_env_reset() -> CaseResult {
    let _shells = probe_shells()?;
    let _etc = EtcGuard::save(&["/etc/login.defs"])?;
    let defs = fs::read_to_string("/etc/login.defs").map_err(|e| e.to_string())?;
    let kept: String = defs.lines().filter(|l| !l.starts_with("UMASK")).map(|l| format!("{l}\n")).collect();
    fs::write("/etc/login.defs", kept).map_err(|e| e.to_string())?;
    let caller = User::probe("sde", &["wheel"])?;
    let prompt = sudo_prompt(&caller);
    let passwd = fs::read_to_string("/etc/passwd").map_err(|e| e.to_string())?;
    let shell = passwd.lines().find(|l| l.starts_with("root:")).and_then(|l| l.rsplit(':').next()).ok_or("no root account")?;
    let script = format!("umask 027; PATH=/tmp/elsewhere:/usr/bin; exec /usr/bin/sudo {PROBE}");
    let run = as_caller(&caller, &["/bin/sh", "-c", &script], &["USERS_SUITE_KEEP=kept"], "/tmp", &[(&prompt, &caller.password)])?;
    Ok(report_has(&run.probe()?, &[
        ("PATH", ses::SECURE_PATH.into()), ("HOME", "/root".into()), ("USER", "root".into()), ("LOGNAME", "root".into()),
        ("TERM", "vt100".into()), ("SUDO_USER", caller.name.clone()), ("SUDO_COMMAND", PROBE.into()),
        ("USERS_SUITE_KEEP", "-".into()), ("umask", "0027".into()), ("cwd", "/tmp".into()), ("SHELL", shell.into()),
    ])?)
}

fn sudo_bad_policy_mode() -> CaseResult {
    let _shells = probe_shells()?;
    let _etc = EtcGuard::save(&[SUDOERS])?;
    let caller = User::probe("sdb", &["wheel"])?;
    ok("chmod", chmod(SUDOERS, 0o466))?;
    let run = as_caller(&caller, &["/usr/bin/sudo", "-n", PROBE], &[], "/", &[])?;
    run.exited(1)?;
    run.says("/etc/sudoers is world writable")?;
    want(run.probe().is_err(), "sudo ran under a policy any user may write")?;
    logged("sudo", &caller.name, "root", "refused:policy")?;
    ok("chmod", chmod(SUDOERS, 0o440))?;
    // sudo goes on after a line that it cannot read. That line grants nothing.
    fs::write(SUDOERS, "root ALL=(ALL:ALL) ALL\n%wheel ALL=(root\n").map_err(|e| e.to_string())?;
    let run = as_caller(&caller, &["/usr/bin/sudo", "-n", PROBE], &[], "/", &[])?;
    run.exited(1)?;
    run.says("/etc/sudoers:2:17: syntax error")?;
    run.says("a password is required")?;
    want(run.probe().is_err(), "sudo ran under a policy that does not parse")?;
    // The shipped policy, at its mode, permits the same call.
    drop(_etc);
    Ok(report_has(&as_caller(&caller, &["/usr/bin/sudo", "-n", PROBE], &[], "/", &[])?.probe()?, &[("uid", "0,0,0".into())])?)
}

fn sudo_cache_session() -> CaseResult {
    let _shells = probe_shells()?;
    let _policy = sudo_password_policy()?;
    let caller = User::probe("sdc", &["wheel"])?;
    let prompt = sudo_prompt(&caller);
    let both = format!("/usr/bin/sudo {PROBE} && /usr/bin/sudo -n {PROBE}");
    let run = as_caller(&caller, &["/bin/sh", "-c", &both], &[], "/", &[(&prompt, &caller.password)])?;
    run.exited(0)?;
    let reports = run.output.matches("PROBE uid=0,0,0").count();
    want(reports == 2, format!("{reports} root reports from two sudo runs in one session; output: {}", run.tail()))?;
    want(run.output.matches(&prompt).count() == 1, "the session's second sudo asked for the password again")?;
    // Another session on another terminal has no remembered authentication.
    let run = as_caller(&caller, &["/usr/bin/sudo", "-n", PROBE], &[], "/", &[])?;
    run.exited(1)?;
    run.says("a password is required")?;
    Ok(logged("sudo", &caller.name, "root", "refused:password-required")?)
}

fn sudo_policy_rules() -> CaseResult {
    let _shells = probe_shells()?;
    let caller = User::probe("sdr", &[])?;
    let target = User::probe("sds", &[])?;
    let prompt = sudo_prompt(&caller);
    let _etc = sudoers(&format!("{} ALL=({}) NOPASSWD: {PROBE}\n%wheel ALL=(root) ALL\n", caller.name, target.name))?;
    let run = as_caller(&caller, &["/usr/bin/sudo", "-n", "-u", &target.name, PROBE], &[], "/", &[])?;
    report_has(&run.probe()?, &identity(&target))?;
    // The rule names one command and one target.
    let run = as_caller(&caller, &["/usr/bin/sudo", "-u", &target.name, "/bin/sh", "-c", "true"], &[], "/", &[(&prompt, &caller.password)])?;
    run.exited(1)?;
    run.says(&format!("is not allowed to execute '/bin/sh -c true' as {} on ", target.name))?;
    let run = as_caller(&caller, &["/usr/bin/sudo", PROBE], &[], "/", &[(&prompt, &caller.password)])?;
    run.exited(1)?;
    want(run.probe().is_err(), "a rule for another target ran a command as root")?;
    Ok(run.says(&format!("is not allowed to execute '{PROBE}' as root on "))?)
}

/// Two rules both permit the caller to run the probe as root, one without a
/// password: the last decides, in each order.
fn sudo_last_match() -> CaseResult {
    let _shells = probe_shells()?;
    let caller = User::probe("sdf", &["wheel"])?;
    let prompt = sudo_prompt(&caller);
    let nopass = format!("{} ALL=(root) NOPASSWD: {PROBE}", caller.name);
    let wheel = "%wheel ALL=(root) ALL";
    let _etc = sudoers(&format!("{wheel}\n{nopass}\n"))?;
    let run = as_caller(&caller, &["/usr/bin/sudo", "-n", PROBE], &[], "/", &[])?;
    report_has(&run.probe()?, &[("uid", "0,0,0".into())])?;
    fs::write(SUDOERS, format!("{nopass}\n{wheel}\n")).map_err(|e| e.to_string())?;
    let run = as_caller(&caller, &["/usr/bin/sudo", "-n", PROBE], &[], "/", &[])?;
    run.exited(1)?;
    run.says("a password is required")?;
    want(run.probe().is_err(), "an earlier NOPASSWD rule overrode the last matching rule")?;
    // The same order runs the probe once the caller's password is typed.
    let run = as_caller(&caller, &["/usr/bin/sudo", PROBE], &[], "/", &[(&prompt, &caller.password)])?;
    Ok(report_has(&run.probe()?, &[("uid", "0,0,0".into())])?)
}

/// The permitted command gets its arguments as they were given. With -i they pass
/// through root's shell, which is /bin/sh for this case, and the words it could
/// read as another command or a substitution start no other program.
fn sudo_argv_no_shell() -> CaseResult {
    let _shells = probe_shells()?;
    let caller = User::probe("sda", &[])?;
    let _etc = EtcGuard::save(&["/etc/passwd"])?;
    let passwd = fs::read_to_string("/etc/passwd").map_err(|e| e.to_string())?;
    let passwd: String = passwd.lines().map(|l| match l.rsplit_once(':') {
        Some((root, _)) if l.starts_with("root:") => format!("{root}:/bin/sh\n"),
        _ => format!("{l}\n"),
    }).collect();
    fs::write("/etc/passwd", passwd).map_err(|e| e.to_string())?;
    let _policy = sudoers(&format!("{} ALL=(root) NOPASSWD: {PROBE}, /bin/sh -c *\n", caller.name))?;
    let substitution = format!("$({PROBE})");
    let words = [";", PROBE, "injected", substitution.as_str(), "&&", "id"];
    let args: String = words.join(" ").chars().map(|c| if c == ' ' || c == '=' { '_' } else { c }).collect();
    for (login, cwd) in [(true, "/root"), (false, "/")] {
        let mut argv = vec!["/usr/bin/sudo", "-n"];
        if login { argv.push("-i"); }
        argv.push(PROBE);
        argv.extend(words);
        let run = as_caller(&caller, &argv, &[], "/", &[])?;
        run.exited(0)?;
        let reports = run.output.matches("PROBE uid=").count();
        want(reports == 1, format!("sudo{} ran {reports} probes from one command; output: {}", if login { " -i" } else { "" }, run.tail()))?;
        report_has(&run.probe()?, &[("uid", "0,0,0".into()), ("argv0", PROBE.into()), ("args", args.clone()), ("cwd", cwd.into())])?;
    }
    Ok(logged("sudo", &caller.name, "root", "ok")?)
}

fn sudo_logged() -> CaseResult {
    let _shells = probe_shells()?;
    let caller = User::probe("sdl", &["wheel"])?;
    let prompt = sudo_prompt(&caller);
    as_caller(&caller, &["/usr/bin/sudo", "-n", PROBE], &[], "/", &[])?.probe()?;
    let _policy = sudo_password_policy()?;
    as_caller(&caller, &["/usr/bin/sudo", PROBE], &[], "/", &[(prompt.as_str(), "not-the-password"); 3])?.exited(1)?;
    let log = fs::read_to_string(AUTH_LOG).map_err(|e| e.to_string())?;
    let mine: Vec<&str> = log.lines().filter(|l| l.contains(" sudo[") && l.contains(&format!(" user={} ", caller.name))).collect();
    want(mine.iter().any(|l| l.contains(" result=ok ") && l.ends_with(&format!(" cmd={PROBE}"))),
        format!("no successful sudo record naming the command: {mine:?}"))?;
    want(mine.iter().any(|l| l.contains(" result=refused:password ")), "no refused sudo record")?;
    want(!log.contains(&caller.password), "the auth log holds a password")?;
    Ok(attrs(Path::new(AUTH_LOG), 0o640, 0, 4, false)?)
}
