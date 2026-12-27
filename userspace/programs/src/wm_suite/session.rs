//! The desktop session (`docs/users/login.md`, "Desktop logins"): bdm, started by
//! the case, honours the test-only login switch and runs the fixture account `ud`'s
//! session, bsession, bwm, and the bterm its autostart list names, as `ud`. The
//! case drives that desktop only as a user would, through input devices, and reads
//! what it leaves behind: processes, the seat, the input stream, utmp, and wtmp.
use super::desktop::{listed, now, until, DesktopTree, Child, Client, Screen};
use super::input::Virtual;
use breenix_suite::suite::{case_ms_left, check, hostpointer_acked, spawn, CaseResult, Run};
use libbreenix::types::Fd;
use libbreenix::window::abi::{self, win_flags};
use libbreenix::{gpu, graphics, io, signal};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::fd::FromRawFd;
use std::os::unix::fs::{chown, symlink, MetadataExt, OpenOptionsExt, PermissionsExt};

const BDM: &[u8] = b"/usr/sbin/bdm\0";
const SWITCH_DIR: &str = "/run/breenix";
const SWITCH: &str = "/run/breenix/test-login";
const SEAT: &str = "/dev/seat0";
/// The fixture account a session runs as (`scripts/install-layout.sh`).
const UD: u32 = 2004;
const HOME: &str = "/etc/breenix/test-users/ud";
/// Another fixture account, whose window `ud`'s desktop must not show.
const UA: u32 = 2001;
const GREETER: u32 = 101;
const PROBE: &str = "/usr/libexec/breenix/users-login-probe_test";
/// Where bdm puts the session's output: `ud`'s runtime directory.
const SESSION_LOG: &str = "/run/user/2004/session.log";
/// Enter's key code.
const ENTER: u16 = 28;
/// What a case keeps of its time for the steps after its session's window shows.
const AFTER_START_MS: u64 = 3_000;

/// One process as `/proc/<pid>/status` shows it.
struct Proc {
    pid: i32,
    ppid: i32,
    name: String,
    uid: Vec<u32>,
    gid: Vec<u32>,
    groups: Vec<u32>,
}

fn processes() -> Vec<Proc> {
    let Ok(entries) = fs::read_dir("/proc") else { return Vec::new() };
    entries.flatten().filter_map(|entry| {
        let pid = entry.file_name().to_str()?.parse::<i32>().ok()?;
        let status = fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
        let field = |key: &str| status.lines().find_map(|line| line.strip_prefix(key)).map(str::trim).unwrap_or("");
        let numbers = |key: &str| field(key).split_whitespace().filter_map(|n| n.parse().ok()).collect::<Vec<u32>>();
        if field("State:").starts_with('Z') {
            return None;
        }
        Some(Proc {
            pid,
            ppid: field("PPid:").parse().ok()?,
            name: field("Name:").to_string(),
            uid: numbers("Uid:"),
            gid: numbers("Gid:"),
            groups: numbers("Groups:"),
        })
    }).collect()
}

/// The live descendants of `root`.
fn descendants(table: &[Proc], root: i32) -> Vec<&Proc> {
    let mut found: Vec<&Proc> = Vec::new();
    let mut parents = vec![root];
    while let Some(parent) = parents.pop() {
        for p in table.iter().filter(|p| p.ppid == parent) {
            if !found.iter().any(|f| f.pid == p.pid) {
                found.push(p);
                parents.push(p.pid);
            }
        }
    }
    found
}

/// The first word of `pid`'s command line.
fn argv0(pid: i32) -> Vec<u8> {
    let line = fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
    line.split(|&b| b == 0).next().unwrap_or_default().to_vec()
}

fn describe(p: &Proc) -> String {
    format!("{} pid {} uid {:?} gid {:?} groups {:?}", p.name, p.pid, p.uid, p.gid, p.groups)
}

/// Empty `ud`'s fixture home, which a session fills with its files.
fn empty_home() -> Result<(), String> {
    for entry in fs::read_dir(HOME).map_err(|e| format!("{HOME}: {e}"))?.flatten() {
        let path = entry.path();
        let directory = fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir());
        let removed = if directory { fs::remove_dir_all(&path) } else { fs::remove_file(&path) };
        removed.map_err(|e| format!("remove {}: {e}", path.display()))?;
    }
    Ok(())
}

/// A directory of `ud`'s.
fn own_dir(path: &str, mode: u32) -> Result<(), String> {
    fs::create_dir(path).map_err(|e| format!("create {path}: {e}"))?;
    chown(path, Some(UD), Some(UD)).map_err(|e| format!("chown {path}: {e}"))?;
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).map_err(|e| format!("chmod {path}: {e}"))
}

/// `ud`'s home for a session: its autostart list names only bterm, and `~/bin` holds
/// `sessionprobe`.
fn ud_home() -> Result<(), String> {
    own_dir(&format!("{HOME}/.config"), 0o700)?;
    own_dir(&format!("{HOME}/.config/breenix"), 0o700)?;
    let list = format!("{HOME}/.config/breenix/autostart");
    fs::write(&list, "/usr/bin/bterm\n").map_err(|e| format!("{list}: {e}"))?;
    chown(&list, Some(UD), Some(UD)).map_err(|e| format!("chown {list}: {e}"))?;
    own_dir(&format!("{HOME}/bin"), 0o755)?;
    symlink(PROBE, format!("{HOME}/bin/sessionprobe")).map_err(|e| format!("sessionprobe: {e}"))
}

/// The test switch and `ud`'s home for one case; dropping it removes both and
/// gives the seat back to root.
pub(super) struct Fixture;

impl Fixture {
    /// bdm logs `ud` in.
    pub(super) fn login() -> Result<Self, String> {
        Self::new(b"ud\n", (0, 0), 0o600, true)
    }
    /// The switch file holding `contents`, owned by `owner` at `mode`. With `home`,
    /// `ud`'s autostart list names only bterm, and `~/bin` holds `sessionprobe`.
    fn new(contents: &[u8], owner: (u32, u32), mode: u32, home: bool) -> Result<Self, String> {
        let fixture = Fixture;
        empty_home()?;
        if home {
            ud_home()?;
        }
        if fs::symlink_metadata(SWITCH_DIR).is_err() {
            fs::create_dir(SWITCH_DIR).map_err(|e| format!("create {SWITCH_DIR}: {e}"))?;
            fs::set_permissions(SWITCH_DIR, fs::Permissions::from_mode(0o755)).map_err(|e| e.to_string())?;
        }
        let _ = fs::remove_file(SWITCH);
        let mut file = OpenOptions::new().write(true).create_new(true).mode(0o600).open(SWITCH)
            .map_err(|e| format!("create {SWITCH}: {e}"))?;
        file.write_all(contents).map_err(|e| format!("write {SWITCH}: {e}"))?;
        fs::set_permissions(SWITCH, fs::Permissions::from_mode(mode)).map_err(|e| format!("chmod {SWITCH}: {e}"))?;
        chown(SWITCH, Some(owner.0), Some(owner.1)).map_err(|e| format!("chown {SWITCH}: {e}"))?;
        Ok(fixture)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_file(SWITCH);
        let _ = empty_home();
        let _ = chown(SEAT, Some(0), Some(0));
    }
}

/// bdm, run by the case, with its output (and its session's) on a pipe.
struct Bdm {
    child: Child,
    log: File,
    text: Vec<u8>,
    exit: Option<i32>,
}

impl Bdm {
    fn start() -> Result<Self, String> {
        let (r, w) = io::pipe2(io::status_flags::O_NONBLOCK).map_err(|e| e.to_string())?;
        let pid = spawn(&[(w, Fd::STDOUT), (w, Fd::STDERR)], Run::Exec(BDM, &[b"bdm\0"]));
        let _ = io::close(w);
        let pid = pid.map_err(|e| {
            let _ = io::close(r);
            format!("spawn bdm: {e}")
        })?;
        // SAFETY: the read end has one owner, this File.
        let log = unsafe { File::from_raw_fd(r.raw() as i32) };
        Ok(Bdm { child: pid.into(), log, text: Vec::new(), exit: None })
    }

    /// Read what has arrived; the session's programs block if the pipe fills.
    fn drain(&mut self) {
        let mut buffer = [0; 4096];
        while let Ok(n) = self.log.read(&mut buffer) {
            if n == 0 {
                break;
            }
            self.text.extend_from_slice(&buffer[..n]);
        }
        if self.text.len() > 256 * 1024 {
            self.text.drain(..self.text.len() - 128 * 1024);
        }
        if self.exit.is_none() {
            if let Ok(Some(status)) = self.child.status() {
                self.exit = Some(status);
            }
        }
    }

    fn lines(&self) -> impl Iterator<Item = &[u8]> {
        self.text.split(|&b| b == b'\n')
    }

    fn line(&self, prefix: &str) -> Option<String> {
        self.lines().find(|l| l.starts_with(prefix.as_bytes()))
            .map(|l| String::from_utf8_lossy(&l[prefix.len()..]).into_owned())
    }

    fn tail(&self) -> String {
        let from = self.text.len().saturating_sub(900);
        String::from_utf8_lossy(&self.text[from..]).replace('\n', " | ")
    }

    /// The rest of the first line that starts with `prefix`, within `ms`.
    fn wait_line(&mut self, prefix: &str, ms: u64) -> Result<String, String> {
        let mut found = None;
        let waited = until(ms, prefix, || {
            self.drain();
            found = self.line(prefix);
            if found.is_none() {
                if let Some(status) = self.exit {
                    return Err(format!("bdm exited with wait status {status}"));
                }
            }
            Ok(found.is_some())
        });
        waited.map_err(|e| format!("{e}; output: {}", self.tail()))?;
        Ok(found.unwrap_or_default())
    }

    /// SIGTERM bdm and return its wait status once it has exited.
    fn stop(&mut self, ms: u64) -> Result<i32, String> {
        if self.exit.is_none() {
            self.child.signal(signal::SIGTERM)?;
        }
        let waited = until(ms, "bdm exit after SIGTERM", || {
            self.drain();
            Ok(self.exit.is_some())
        });
        waited.map_err(|e| format!("{e}; output: {}", self.tail()))?;
        Ok(self.exit.unwrap_or(-1))
    }

    fn pid(&self) -> i32 {
        self.child.pid
    }
}

impl Drop for Bdm {
    fn drop(&mut self) {
        // bdm ends the session it runs before it exits; past this bound, Child's drop kills it.
        let end = now() + 8_000_000_000;
        if self.exit.is_none() && self.child.signal(signal::SIGTERM).is_ok() {
            while self.exit.is_none() && now() < end {
                self.drain();
                let _ = libbreenix::time::sleep_ms(10);
            }
        }
    }
}

/// A running session of `ud`: bdm, the leader it reported, and the session's own
/// output, read through a descriptor that outlives the log's removal at logout.
struct Session {
    bdm: Bdm,
    leader: i32,
    log: File,
    output: Vec<u8>,
}

impl Session {
    fn read_log(&mut self) {
        let _ = self.log.read_to_end(&mut self.output);
    }

    fn logged(&mut self, line: &str) -> bool {
        self.read_log();
        self.output.split(|&b| b == b'\n').any(|l| l == line.as_bytes())
    }

    /// The session's output, then bdm's, for a failure; the session's comes first
    /// because a long failure line keeps only its start.
    fn tail(&mut self) -> String {
        self.read_log();
        let from = self.output.len().saturating_sub(600);
        format!("session: {}; bdm: {}", String::from_utf8_lossy(&self.output[from..]).replace('\n', " | "), self.bdm.tail())
    }

    /// Start bdm on a switch naming `ud` and wait for its session's bterm window to
    /// be composed and focused.
    fn start() -> Result<(Fixture, Session, abi::WinInfo), String> {
        // The display goes back to this root case when the session's bwm lets it go.
        graphics::take_over_display().map_err(|e| format!("case display: {e}"))?;
        let fixture = Fixture::login()?;
        let mut bdm = Bdm::start()?;
        let leader = bdm.wait_line("[bdm] session ud leader ", 4000)?;
        let leader = leader.trim().parse::<i32>().map_err(|_| format!("bdm reported leader '{leader}'"))?;
        let mut log = None;
        until(2000, "the session's log", || {
            log = File::open(SESSION_LOG).ok();
            Ok(log.is_some())
        }).map_err(|e| format!("{e}; output: {}", bdm.tail()))?;
        let log = log.ok_or("no session log")?;
        let mut session = Session { bdm, leader, log, output: Vec::new() };
        let mut found = None;
        // bwm's start and then bterm's: the case's time less what its later steps need.
        let window_ms = case_ms_left().saturating_sub(AFTER_START_MS);
        let shown = until(window_ms, "ud's bterm window composed and focused", || {
            session.bdm.drain();
            if let Some(status) = session.bdm.exit {
                return Err(format!("bdm exited with wait status {status}"));
            }
            let windows = listed()?;
            let Some(w) = windows.into_iter().find(|w| w.owner_uid == UD && w.commit_id != 0) else {
                return Ok(false);
            };
            let composed = Screen::read().is_ok_and(|s| s.contains(w.id, w.commit_id));
            found = Some(w);
            Ok(composed && w.flags & win_flags::FOCUSED != 0)
        });
        shown.map_err(|e| format!("{e}; window {:?}; {}",
            found.map(|w| (w.id, w.owner_uid, w.commit_id, w.flags)), session.tail()))?;
        Ok((fixture, session, found.ok_or("no bterm window")?))
    }

    /// The session's processes: bdm's descendants.
    fn members(&self) -> Vec<(i32, String)> {
        let table = processes();
        descendants(&table, self.bdm.pid()).into_iter().map(|p| (p.pid, p.name.clone())).collect()
    }
}

/// The seat's owner, group, and mode.
fn seat() -> Result<(u32, u32, u32), String> {
    let m = fs::metadata(SEAT).map_err(|e| format!("{SEAT}: {e}"))?;
    Ok((m.uid(), m.gid(), m.mode() & 0o7777))
}

/// Press and release the pointer at a desktop part.
fn press(reader: &DesktopTree, key: &str) -> CaseResult {
    let mode = gpu::current_mode().map_err(|e| format!("display mode: {e}"))?;
    let tree = reader.read()?;
    let (x, y) = libuitest::desktop::desktop_point(&tree, key)?;
    hostpointer_acked(x as u32, y as u32, mode.width, mode.height, 1, 0)?;
    hostpointer_acked(x as u32, y as u32, mode.width, mode.height, 0, 0)?;
    Ok(())
}

/// A reader of bwm's desktop tree that has seen a published scene: bwm publishes
/// at the end of a turn once a reader is attached, so the pointer moves once.
fn tree_reader() -> Result<DesktopTree, String> {
    let reader = DesktopTree::open()?;
    let mode = gpu::current_mode().map_err(|e| format!("display mode: {e}"))?;
    let (x, y) = (mode.width - 40, mode.height - 100);
    for x in [x - 1, x] {
        hostpointer_acked(x, y, mode.width, mode.height, 0, 0)?;
    }
    Ok(reader)
}

/// The session's bwm: the leader's child of that name.
fn bwm_pid(session: &Session) -> Result<i32, String> {
    processes().into_iter().find(|p| p.ppid == session.leader && p.name == "bwm").map(|p| p.pid)
        .ok_or_else(|| format!("bsession {} has no bwm child", session.leader))
}

/// `switch-login`: the switch starts `ud`'s session. bsession, bwm, bterm, and the
/// tab's shell run as `ud` with its groups; a command typed into the tab runs with
/// `ud`'s HOME, USER, LOGNAME, SHELL, and `~/bin` on PATH; the shell is a login
/// shell; no process of the session runs as root; and the session's output goes to
/// its own log, not to bdm's.
pub fn switch_login() -> CaseResult {
    let (_fixture, mut session, window) = Session::start()?;
    check(session.logged(&format!("[bsession] bwm {}", bwm_pid(&session)?)),
        &format!("the session log lacks bsession's start of bwm: {}", session.tail()))?;
    check(!session.bdm.text.windows(10).any(|w| w == b"[bsession]"),
        &format!("the session's output reached bdm's log: {}", session.bdm.tail()))?;
    let table = processes();
    let members = descendants(&table, session.bdm.pid());
    for name in ["bsession", "bwm", "bterm"] {
        check(members.iter().any(|p| p.name == name), &format!("the session has no {name}: {}",
            members.iter().map(|p| describe(p)).collect::<Vec<_>>().join("; ")))?;
    }
    check(members.iter().any(|p| p.pid == session.leader && p.name == "bsession"),
        &format!("leader {} is not bsession", session.leader))?;
    let window_owner = members.iter().find(|p| p.pid == window.owner as i32);
    check(window_owner.is_some_and(|p| p.name == "bterm"),
        &format!("the session's window belongs to pid {}, not its bterm", window.owner))?;
    // The tab's shell: a login bsh, which must be reading its terminal before keys arrive.
    let mut shell = None;
    until(4000, "the tab's login shell", || {
        let table = processes();
        shell = descendants(&table, session.bdm.pid()).into_iter()
            .find(|p| argv0(p.pid) == b"-bsh").map(|p| p.pid);
        Ok(shell.is_some())
    })?;
    let shell = shell.unwrap_or(0);
    let mut keyboard = Virtual::keyboard(&[ENTER])?;
    keyboard.text(b"sessionprobe -c report", now())?;
    keyboard.batch(&[(1, ENTER, 1)], now())?;
    keyboard.batch(&[(1, ENTER, 0)], now())?;
    let report_path = format!("{HOME}/users-probe-report");
    let mut report = String::new();
    let wrote = until(5000, "the typed command's report", || {
        session.bdm.drain();
        report = fs::read_to_string(&report_path).unwrap_or_default();
        Ok(report.ends_with('\n'))
    });
    wrote.map_err(|e| format!("{e}; output: {}", session.tail()))?;
    let fields: std::collections::HashMap<&str, &str> = report.split_whitespace()
        .filter_map(|word| word.split_once('=')).collect();
    let expect = [("uid", "2004,2004,2004"), ("gid", "2004,2004,2004"), ("groups", "2004"), ("HOME", HOME),
        ("USER", "ud"), ("LOGNAME", "ud"), ("SHELL", "/bin/bsh")];
    for (key, value) in expect {
        let got = fields.get(key).copied().unwrap_or("(none)");
        check(got == value, &format!("the typed command saw {key}={got}, expected {value}; report: {report}"))?;
    }
    let bin = format!("{HOME}/bin");
    check(fields.get("PATH").is_some_and(|path| path.split(':').any(|dir| dir == bin)),
        &format!("PATH lacks {bin}; report: {report}"))?;
    // The session's processes, the shell and the command's included, are ud's.
    let table = processes();
    let members = descendants(&table, session.bdm.pid());
    check(members.iter().any(|p| p.pid == shell), "the login shell left the session")?;
    for p in &members {
        let ud = p.uid.len() == 4 && p.uid.iter().all(|&id| id == UD) && p.gid.len() == 4
            && p.gid.iter().all(|&id| id == UD) && p.groups == [UD];
        check(ud, &format!("a session process is not ud with only ud's group: {}", describe(p)))?;
    }
    Ok(())
}

/// `logout`: the session menu's Log out ends the session's processes, gives
/// the seat back to `greeter`, ends an input descriptor a process of the account
/// still held outside the session, and records the logout in utmp and wtmp.
pub fn logout() -> CaseResult {
    let (_fixture, mut session, _window) = Session::start()?;
    let members = session.members();
    // An input reader of ud's that escaped the session: a child of this case.
    let (ready_r, ready_w) = io::pipe2(io::status_flags::O_NONBLOCK).map_err(|e| e.to_string())?;
    let reader = spawn(&[(ready_w, Fd::from_raw(3))], Run::Call(&mut || {
        if bu_sys::accounts::session::take_identity("ud", UD, UD, &[]).is_err() {
            return 2;
        }
        let Ok(mut events) = File::open("/dev/input/events") else { return 3 };
        if io::write(Fd::from_raw(3), &[1]).is_err() {
            return 4;
        }
        let mut buffer = [0; 32 * 64];
        loop {
            match events.read(&mut buffer) {
                Ok(0) => return 0,
                Ok(_) => continue,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => return 5,
            }
        }
    }));
    let _ = io::close(ready_w);
    // SAFETY: the read end has one owner, this File.
    let mut ready = unsafe { File::from_raw_fd(ready_r.raw() as i32) };
    let mut reader: Child = reader.map_err(|e| format!("spawn the escaped reader: {e}"))?.into();
    let mut opened = false;
    until(2000, "ud's escaped input reader opened the stream", || {
        let mut byte = [0];
        opened = matches!(ready.read(&mut byte), Ok(1));
        if !opened {
            if let Some(status) = reader.status()? {
                return Err(format!("the escaped reader exited first, wait status {status}"));
            }
        }
        Ok(opened)
    })?;
    let tree = tree_reader()?;
    press(&tree, "session-menu")?;
    until(2000, "the open session menu's Log out item", || {
        Ok(tree.read()?.children.iter().any(|n| n.key == "log-out"))
    })?;
    press(&tree, "log-out")?;
    drop(tree);
    session.bdm.wait_line("[bdm] session ud ended", 6000)?;
    let logged_out = session.logged("[bwm] log out");
    check(logged_out, &format!("bwm did not log out: {}", session.tail()))?;
    let status = session.bdm.line("[bdm] session ud leader exited, wait status ").unwrap_or_default();
    check(status.trim() == "0", &format!("bsession ended with wait status '{status}'"))?;
    let alive: Vec<_> = {
        let table = processes();
        members.iter().filter(|(pid, _)| table.iter().any(|p| p.pid == *pid)).cloned().collect()
    };
    check(alive.is_empty(), &format!("session processes outlived the logout: {alive:?}"))?;
    let (uid, gid, mode) = seat()?;
    check((uid, gid, mode) == (GREETER, GREETER, 0o600),
        &format!("after logout the seat is {uid}:{gid} mode {mode:o}, not greeter's"))?;
    let mut ended = None;
    until(2000, "the escaped reader's end of file", || {
        ended = reader.status()?;
        Ok(ended.is_some())
    })?;
    check(ended == Some(0), &format!("the escaped reader ended with wait status {ended:?}, not at end of file"))?;
    let live = bu_utmp::read(&fs::read(bu_utmp::LIVE).map_err(|e| format!("{}: {e}", bu_utmp::LIVE))?)
        .map_err(|e| format!("{}: {e}", bu_utmp::LIVE))?;
    check(!live.iter().any(|r| r.active() && r.line == b"seat0"), "utmp still shows a session on seat0")?;
    let history = bu_utmp::read(&fs::read(bu_utmp::HISTORY).map_err(|e| format!("{}: {e}", bu_utmp::HISTORY))?)
        .map_err(|e| format!("{}: {e}", bu_utmp::HISTORY))?;
    let login = history.iter().rposition(|r| r.kind == bu_utmp::USER && r.line == b"seat0"
        && r.user == b"ud" && r.pid == session.leader);
    check(login.is_some(), &format!("wtmp has no login of ud on seat0 by leader {}", session.leader))?;
    let logout = history[login.unwrap_or(0) + 1..].iter().any(|r| r.kind == bu_utmp::DEAD && r.line == b"seat0");
    check(logout, "wtmp has no logout on seat0 after ud's login")?;
    let stopped = session.bdm.stop(3000)?;
    check(stopped == 0, &format!("bdm exited with wait status {stopped}"))
}

/// A refused switch: its contents, its owner, its mode, and the reason bdm gives.
type RefusedSwitch = (&'static [u8], (u32, u32), u32, &'static str);

/// `switch-refused`: a switch naming an account the fixtures do not list, one owned
/// by another account, and one other accounts may read each start no session, and
/// the seat stays `greeter`'s.
pub fn switch_refused() -> CaseResult {
    let cases: [RefusedSwitch; 3] = [
        (b"nobody\n", (0, 0), 0o600, "not a test fixture account"),
        (b"ud\n", (UD, UD), 0o600, "not owned by root:root"),
        (b"ud\n", (0, 0), 0o644, "mode is not 0600 or stricter"),
    ];
    for (contents, owner, mode, reason) in cases {
        let _fixture = Fixture::new(contents, owner, mode, false)?;
        let mut bdm = Bdm::start()?;
        let why = bdm.wait_line("[bdm] test-login ignored: ", 3000)?;
        check(why == reason, &format!("the switch was ignored because '{why}', expected '{reason}'"))?;
        bdm.wait_line("[bdm] greeter started", 4000)?;
        check(bdm.line("[bdm] test login").is_none() && bdm.line("[bdm] session").is_none(),
            &format!("a refused switch started a session: {}", bdm.tail()))?;
        let table = processes();
        let other: Vec<String> = descendants(&table, bdm.pid()).into_iter()
            .filter(|p| !p.uid.iter().all(|&id| id == GREETER)).map(describe).collect();
        check(other.is_empty(), &format!("with no session bdm runs processes that are not greeter's: {other:?}"))?;
        let (uid, gid, _) = seat()?;
        check((uid, gid) == (GREETER, GREETER), &format!("the seat is {uid}:{gid}, not greeter's"))?;
        let status = bdm.stop(2000)?;
        check(status == 0 && bdm.line("[bdm] stopped").is_some(),
            &format!("bdm stopped with wait status {status}: {}", bdm.tail()))?;
    }
    Ok(())
}

/// `foreign-window-hidden`: during `ud`'s session another account's window is
/// neither composed nor focused, while root's window and `ud`'s are composed.
pub fn foreign_window_hidden() -> CaseResult {
    let (_fixture, mut session, bterm) = Session::start()?;
    let foreign = Client::start_as(23, UA, UA)?;
    let root = Client::start(11)?;
    let shown = until(4000, "root's window composed beside ud's", || {
        session.bdm.drain();
        Ok(Screen::read().is_ok_and(|s| s.contains(root.id, root.commit) && s.contains(bterm.id, bterm.commit_id)))
    });
    shown.map_err(|e| format!("{e}; output: {}", session.tail()))?;
    // bwm saw the foreign window before root's, which it has now composed.
    let s = Screen::read()?;
    let info = foreign.info()?;
    check(info.owner_uid == UA && info.commit_id != 0,
        &format!("the foreign window is uid {} commit {}", info.owner_uid, info.commit_id))?;
    check(!s.contains(foreign.id, 0), "ud's desktop composed another account's window")?;
    check(info.flags & win_flags::FOCUSED == 0, "ud's desktop focused another account's window")?;
    let tree = tree_reader()?.read()?;
    check(!tree.children.iter().any(|n| n.key == format!("window-{}", foreign.id)),
        "ud's desktop tree lists another account's window")?;
    check(tree.children.iter().any(|n| n.key == format!("window-{}", root.id)),
        "ud's desktop tree lacks root's window")?;
    Ok(())
}

// ---- The login screen (M4): bdm with no switch shows bgreet on a greeter-run bwm ----

const TAB: u16 = 15;
const DOWN: u16 = 108;
const ESCAPE: u16 = 1;
const AUTH_LOG: &str = "/var/log/auth.log";
/// A box account a case makes at uid 1000, the layout's home row, which the first-boot
/// form is for. The test image's fixture accounts start at uid 2001.
const BOX: &str = "uf";
const BOX_UID: u32 = 1000;
const BOX_HOME: &str = "/etc/breenix/test-users/uf";
/// The password a case gives `ud` before logging in with it.
const UD_PASSWORD: &str = "ud login password";

/// Run `argv` (each word NUL-terminated) with `input` on its standard input and wait
/// for it to exit 0.
fn command(argv: &[&[u8]], input: &[u8]) -> CaseResult {
    let name = String::from_utf8_lossy(argv[0].strip_suffix(b"\0").unwrap_or(argv[0])).into_owned();
    let (r, w) = io::pipe2(0).map_err(|e| e.to_string())?;
    let (out_r, out_w) = io::pipe2(io::status_flags::O_NONBLOCK).map_err(|e| e.to_string())?;
    let pid = spawn(&[(r, Fd::STDIN), (out_w, Fd::STDOUT), (out_w, Fd::STDERR)], Run::Exec(argv[0], &argv[1..]));
    let _ = (io::close(r), io::close(out_w));
    let written = io::write(w, input);
    let _ = io::close(w);
    // SAFETY: the read end has one owner, this File.
    let mut output = unsafe { File::from_raw_fd(out_r.raw() as i32) };
    let mut child: Child = pid.map_err(|e| format!("spawn {name}: {e}"))?.into();
    written.map_err(|e| format!("{name} input: {e}"))?;
    let mut status = None;
    let mut text = Vec::new();
    until(10_000, &format!("{name} to exit"), || {
        let _ = output.read_to_end(&mut text);
        status = child.status()?;
        Ok(status.is_some())
    })?;
    let _ = output.read_to_end(&mut text);
    check(status == Some(0), &format!("{name} exited with wait status {status:?}: {}", String::from_utf8_lossy(&text)))
}

/// Give `name` the password `password` through chpasswd, as root.
fn set_password(name: &str, password: &str) -> CaseResult {
    command(&[b"/usr/sbin/chpasswd\0", b"chpasswd\0"], format!("{name}:{password}\n").as_bytes())
}

/// The shadow password field of `name`.
fn shadow_field(name: &str) -> Result<Vec<u8>, String> {
    let shadow = fs::read("/etc/shadow").map_err(|e| format!("/etc/shadow: {e}"))?;
    shadow.split(|&b| b == b'\n')
        .find_map(|row| row.strip_prefix(format!("{name}:").as_bytes()))
        .map(|rest| rest.split(|&b| b == b':').next().unwrap_or_default().to_vec())
        .ok_or_else(|| format!("/etc/shadow has no line for {name}"))
}

/// The account files as a case found them. Dropping it writes them back and removes
/// the box account's home, so a case's accounts and passwords end with it.
struct AccountFiles(Vec<(&'static str, Option<Vec<u8>>)>);

impl AccountFiles {
    fn save() -> Self {
        let files = ["/etc/passwd", "/etc/group", "/etc/shadow", "/etc/gshadow"];
        AccountFiles(files.into_iter().map(|path| (path, fs::read(path).ok())).collect())
    }
}

impl Drop for AccountFiles {
    fn drop(&mut self) {
        for (path, saved) in &self.0 {
            let _ = match saved {
                Some(bytes) => fs::write(path, bytes),
                None => fs::remove_file(path),
            };
        }
        let _ = fs::remove_dir_all(BOX_HOME);
        let _ = chown(SEAT, Some(0), Some(0));
    }
}

/// The box account `uf` at uid 1000, made by useradd, with an empty autostart list,
/// so its session is its bwm alone.
fn make_box_account() -> CaseResult {
    command(&[b"/usr/sbin/useradd\0", b"useradd\0", b"-u\0", b"1000\0", b"-U\0", b"-m\0", b"-d\0",
        b"/etc/breenix/test-users/uf\0", b"-s\0", b"/bin/bsh\0", b"-c\0", b"First Boot\0", b"uf\0"], b"")?;
    let config = format!("{BOX_HOME}/.config");
    for dir in [config.clone(), format!("{config}/breenix")] {
        fs::create_dir_all(&dir).map_err(|e| format!("{dir}: {e}"))?;
        chown(&dir, Some(BOX_UID), Some(BOX_UID)).map_err(|e| format!("chown {dir}: {e}"))?;
    }
    let list = format!("{config}/breenix/autostart");
    fs::write(&list, "# The first-boot case starts nothing beside bwm.\n").map_err(|e| format!("{list}: {e}"))?;
    chown(&list, Some(BOX_UID), Some(BOX_UID)).map_err(|e| format!("chown {list}: {e}"))?;
    Ok(())
}

/// A reader of window `id`'s UI tree: while it is mapped, the window writes its tree
/// with each commit, as it does for the desktop's other tree readers.
struct TreeReader(abi::MapTree);

impl TreeReader {
    fn map(id: u64) -> Result<TreeReader, String> {
        let mut mapping = abi::MapTree { id, ..Default::default() };
        libbreenix::window::call(abi::op::MAP_TREE, &mut mapping).map_err(|e| format!("map the login screen's tree: {e}"))?;
        Ok(TreeReader(mapping))
    }
}

impl Drop for TreeReader {
    fn drop(&mut self) {
        let _ = libbreenix::memory::munmap(self.0.addr as *mut u8, self.0.len as usize);
    }
}

/// How many times window `id` has written its tree.
fn serializations(id: u64) -> Result<u64, String> {
    Ok(libbreenix::window::read_meta(id).map_err(|e| format!("window {id} meta: {e}"))?.1.tree_serializations)
}

/// The login screen's window, read as a tree reader.
struct Greeter {
    bdm: Bdm,
    window: abi::WinInfo,
    _reader: TreeReader,
}

impl Greeter {
    /// bdm with no switch, once bgreet's window, owned by greeter, is composed and focused
    /// and has written its UI tree for this case's reader.
    fn start() -> Result<Greeter, String> {
        graphics::take_over_display().map_err(|e| format!("case display: {e}"))?;
        let _ = fs::remove_file(SWITCH);
        let mut bdm = Bdm::start()?;
        bdm.wait_line("[bdm] greeter started", 4000)?;
        let mut found = None;
        let window_ms = case_ms_left().saturating_sub(AFTER_START_MS);
        let shown = until(window_ms, "the login screen composed and focused", || {
            bdm.drain();
            if let Some(status) = bdm.exit {
                return Err(format!("bdm exited with wait status {status}"));
            }
            let Some(w) = listed()?.into_iter().find(|w| w.owner_uid == GREETER && w.commit_id != 0) else {
                return Ok(false);
            };
            found = Some(w);
            Ok(Screen::read().is_ok_and(|s| s.contains(w.id, w.commit_id)) && w.flags & win_flags::FOCUSED != 0)
        });
        shown.map_err(|e| format!("{e}; window {:?}; bdm: {}",
            found.map(|w| (w.id, w.owner_uid, w.commit_id, w.flags)), bdm.tail()))?;
        let window = found.ok_or("no login window")?;
        // bgreet drew before this reader existed, so have it draw once more: Escape only
        // clears the secret fields, which are empty, or goes back to the account list.
        let reader = TreeReader::map(window.id)?;
        let baseline = serializations(window.id)?;
        let mut keyboard = login_keyboard()?;
        keyboard.batch(&[(1, ESCAPE, 1)], now())?;
        keyboard.batch(&[(1, ESCAPE, 0)], now())?;
        until(2000, "the login screen's tree", || Ok(serializations(window.id)? > baseline && capture(window.id).is_ok()))
            .map_err(|e| format!("{e}; bdm: {}", bdm.tail()))?;
        Ok(Greeter { bdm, window, _reader: reader })
    }

    /// The window's UI tree as bgreet last published it, and the raw bytes it came in.
    fn capture(&self) -> Result<(libuitest::tree::Tree, Vec<u8>), String> {
        capture(self.window.id)
    }

    /// The tree once `ready` holds of it, within `ms`.
    fn wait(&mut self, what: &str, ms: u64, ready: impl Fn(&libuitest::tree::Tree) -> bool) -> Result<libuitest::tree::Tree, String> {
        let mut last = None;
        let waited = until(ms, what, || {
            self.bdm.drain();
            let (tree, _) = self.capture()?;
            let done = ready(&tree);
            last = Some(tree);
            Ok(done)
        });
        if let Err(e) = waited {
            return Err(format!("{e}; login screen {}; bdm: {}",
                last.map(|t| t.root.value.to_string()).unwrap_or_default(), self.bdm.tail()));
        }
        last.ok_or_else(|| "no tree".into())
    }
}

/// Window `id`'s published UI tree and the raw bytes it came in.
fn capture(id: u64) -> Result<(libuitest::tree::Tree, Vec<u8>), String> {
    let mut bytes = vec![0; abi::limits::MAX_TREE_KIB as usize * 1024];
    libbreenix::window::capture_tree(id, &mut bytes).map_err(|e| format!("capture the login screen's tree: {e}"))?;
    Ok((libuitest::tree::Tree::parse(&bytes)?, bytes))
}

fn root(tree: &libuitest::tree::Tree) -> &libjson::Value {
    &tree.root.value
}

/// A secret field's reported length, if the tree has that field.
fn field_length(tree: &libuitest::tree::Tree, key: &str) -> Option<u64> {
    tree.children.iter().find(|n| n.key == key).and_then(|n| n.value["length"].as_u64())
}

/// A keyboard for the login screen: Enter, Tab, Down, Escape, and whole text.
fn login_keyboard() -> Result<Virtual, String> {
    Virtual::keyboard(&[ENTER, TAB, DOWN, ESCAPE])
}

fn tap(keyboard: &mut Virtual, key: u16) -> CaseResult {
    keyboard.batch(&[(1, key, 1)], now())?;
    keyboard.batch(&[(1, key, 0)], now())?;
    Ok(())
}

/// Choose `name` in the login screen's account list with Down, from the first row.
fn choose(greeter: &mut Greeter, keyboard: &mut Virtual, name: &str) -> CaseResult {
    let tree = greeter.wait("the account list", 2000, |t| root(t)["accounts"].is_array())?;
    let index = root(&tree)["accounts"].as_array().into_iter().flatten()
        .position(|a| a["login"] == name).ok_or_else(|| format!("the login screen does not list {name}: {}", root(&tree)))?;
    for _ in 0..index {
        tap(keyboard, DOWN)?;
    }
    greeter.wait(&format!("{name} chosen"), 2000, |t| root(t)["selected"] == name)?;
    Ok(())
}

/// The descendants of bdm that run as `uid`.
fn running_as(bdm: &Bdm, uid: u32) -> Vec<String> {
    let table = processes();
    descendants(&table, bdm.pid()).into_iter().filter(|p| p.uid.contains(&uid)).map(describe).collect()
}

/// `login`: on the login screen, choosing `ud` and typing its password starts `ud`'s
/// session: the greeter ends, the seat is `ud`'s, and the session's processes and
/// window are `ud`'s.
pub fn login() -> CaseResult {
    let _accounts = AccountFiles::save();
    let _home = HomeGuard::new()?;
    set_password("ud", UD_PASSWORD)?;
    let mut greeter = Greeter::start()?;
    let mut keyboard = login_keyboard()?;
    choose(&mut greeter, &mut keyboard, "ud")?;
    keyboard.text(UD_PASSWORD.as_bytes(), now())?;
    greeter.wait("the typed password", 2000, |t| field_length(t, "password") == Some(UD_PASSWORD.chars().count() as u64))?;
    tap(&mut keyboard, ENTER)?;
    let leader = greeter.bdm.wait_line("[bdm] session ud leader ", 6000)?;
    let leader = leader.trim().parse::<i32>().map_err(|_| format!("bdm reported leader '{leader}'"))?;
    let mut shown = None;
    until(case_ms_left().saturating_sub(1000), "ud's bterm composed and focused", || {
        greeter.bdm.drain();
        let Some(w) = listed()?.into_iter().find(|w| w.owner_uid == UD && w.commit_id != 0) else { return Ok(false) };
        shown = Some(w.id);
        Ok(Screen::read().is_ok_and(|s| s.contains(w.id, w.commit_id)) && w.flags & win_flags::FOCUSED != 0)
    }).map_err(|e| format!("{e}; bdm: {}", greeter.bdm.tail()))?;
    let (uid, gid, mode) = seat()?;
    check((uid, gid, mode) == (UD, UD, 0o600), &format!("during ud's session the seat is {uid}:{gid} mode {mode:o}"))?;
    let greeters = running_as(&greeter.bdm, GREETER);
    check(greeters.is_empty(), &format!("the login screen outlived the login: {greeters:?}"))?;
    let table = processes();
    let members = descendants(&table, greeter.bdm.pid());
    check(members.iter().any(|p| p.pid == leader && p.name == "bsession"), &format!("leader {leader} is not bsession"))?;
    for p in &members {
        check(p.uid.iter().all(|&id| id == UD), &format!("a session process is not ud's: {}", describe(p)))?;
    }
    let log = fs::read_to_string(AUTH_LOG).map_err(|e| format!("{AUTH_LOG}: {e}"))?;
    check(log.lines().any(|l| l.contains("bdm[") && l.contains("user=ud") && l.contains("tty=seat0") && l.contains("result=ok")),
        "the authentication log has no accepted login of ud on seat0")?;
    let stopped = greeter.bdm.stop(8000)?;
    check(stopped == 0, &format!("bdm exited with wait status {stopped}"))
}

/// `wrong-password`: a wrong password is refused only after `FAIL_DELAY` (2 s), with
/// the refusal message ("Incorrect password") and an empty password field; the authentication
/// log and btmp record it, and no session starts.
pub fn wrong_password() -> CaseResult {
    let _accounts = AccountFiles::save();
    set_password("ud", UD_PASSWORD)?;
    let btmp_before = fs::read(bu_utmp::FAILED).map(|b| b.len()).unwrap_or(0);
    let mut greeter = Greeter::start()?;
    let mut keyboard = login_keyboard()?;
    choose(&mut greeter, &mut keyboard, "ud")?;
    keyboard.text(b"not ud's password", now())?;
    greeter.wait("the typed password", 2000, |t| field_length(t, "password") == Some(17))?;
    let pressed = now();
    tap(&mut keyboard, ENTER)?;
    let tree = greeter.wait("the refusal", 6000, |t| root(t)["message"] == "Incorrect password" && root(t)["pending"] == false)?;
    let waited_ms = (now() - pressed) / 1_000_000;
    check(waited_ms >= 2000, &format!("the refusal came {waited_ms} ms after Enter, before FAIL_DELAY's 2 s"))?;
    check(field_length(&tree, "password") == Some(0), &format!("the password field is not empty: {}", root(&tree)))?;
    check(root(&tree)["focus"] == "password", &format!("the focus is not on the password: {}", root(&tree)))?;
    check(greeter.bdm.line("[bdm] session").is_none(), &format!("a wrong password started a session: {}", greeter.bdm.tail()))?;
    let sessions = running_as(&greeter.bdm, UD);
    check(sessions.is_empty(), &format!("a process of ud runs after a refusal: {sessions:?}"))?;
    let (uid, _, _) = seat()?;
    check(uid == GREETER, &format!("after a refusal the seat is {uid}'s, not greeter's"))?;
    let log = fs::read_to_string(AUTH_LOG).map_err(|e| format!("{AUTH_LOG}: {e}"))?;
    check(log.lines().any(|l| l.contains("bdm[") && l.contains("user=ud") && l.contains("tty=seat0") && !l.contains("result=ok")),
        "the authentication log has no refused login of ud on seat0")?;
    let btmp = fs::read(bu_utmp::FAILED).map_err(|e| format!("{}: {e}", bu_utmp::FAILED))?;
    let added = bu_utmp::read(&btmp[btmp_before.min(btmp.len())..]).map_err(|e| format!("{}: {e}", bu_utmp::FAILED))?;
    check(added.iter().any(|r| r.user == b"ud" && r.line == b"seat0"),
        &format!("btmp gained no record of ud on seat0 ({} records added)", added.len()))?;
    let stopped = greeter.bdm.stop(5000)?;
    check(stopped == 0, &format!("bdm exited with wait status {stopped}"))
}

/// What the login screen says is wrong under a field, if it refuses that field.
fn field_refusal<'a>(tree: &'a libuitest::tree::Tree, key: &str) -> Option<&'a str> {
    let field = tree.children.iter().find(|n| n.key == key).filter(|n| n.value["refused"] == true)?;
    field.value["hint"].as_str()
}

/// The keyboard on the first-boot form.
struct FirstBoot(Virtual);

impl FirstBoot {
    /// Type both entries, from the first field, and press Return.
    fn fill(&mut self, first: &str, second: &str) -> CaseResult {
        self.0.text(first.as_bytes(), now())?;
        tap(&mut self.0, TAB)?;
        self.0.text(second.as_bytes(), now())?;
        tap(&mut self.0, ENTER)
    }

    /// Empty both fields and go back to the first.
    fn clear(&mut self) -> CaseResult {
        tap(&mut self.0, ESCAPE)
    }
}

/// `first-boot`: a box account at uid 1000 whose password is the install lock `!` gets
/// the first-boot form before anything else. A mismatch and a 7-character password are
/// refused beside their fields; then the shadow line holds a 500,000-round SHA-512-crypt hash of the
/// password typed, the authentication log records it, and the account's session starts.
pub fn first_boot() -> CaseResult {
    let _accounts = AccountFiles::save();
    make_box_account()?;
    let field = shadow_field(BOX)?;
    check(field == b"!", &format!("useradd left uf's password field {:?}, not the install lock", String::from_utf8_lossy(&field)))?;
    let mut greeter = Greeter::start()?;
    let tree = greeter.wait("the first-boot form", 2000, |t| root(t)["screen"] == "setup")?;
    check(root(&tree)["focus"] == "new" && root(&tree)["box"] == BOX,
        &format!("the first-boot form is not for {BOX} with its new password focused: {}", root(&tree)))?;
    let mut attempt = FirstBoot(login_keyboard()?);
    attempt.fill("password one", "password two")?;
    // `tried` says that Return was handled and refused; typing leaves it false.
    let refused = |t: &libuitest::tree::Tree, length: u64| root(t)["tried"] == true && root(t)["pending"] == false
        && field_length(t, "new") == Some(length) && field_length(t, "confirm") == Some(length);
    greeter.wait("the mismatch refusal", 2000, |t| refused(t, 12)
        && field_refusal(t, "confirm") == Some("The passwords do not match") && field_refusal(t, "new").is_none())?;
    attempt.clear()?;
    greeter.wait("the cleared fields", 2000, |t| field_length(t, "new") == Some(0) && root(t)["focus"] == "new")?;
    attempt.fill("seven c", "seven c")?;
    // Return puts the keyboard back in the field that is too short.
    greeter.wait("the length refusal", 2000, |t| refused(t, 7) && root(t)["focus"] == "new"
        && field_refusal(t, "new") == Some("At least 8 characters") && field_refusal(t, "confirm").is_none())?;
    check(shadow_field(BOX)? == b"!", "a refused first password changed the shadow line")?;
    let chosen = "first boot password";
    attempt.clear()?;
    attempt.fill(chosen, chosen)?;
    greeter.bdm.wait_line(&format!("[bdm] session {BOX} leader "), 8000)?;
    let field = shadow_field(BOX)?;
    let hash = String::from_utf8_lossy(&field).into_owned();
    check(hash.starts_with("$6$rounds=500000$"), &format!("uf's new password field is {hash:?}"))?;
    let setting = &hash[..hash.rfind('$').unwrap_or(0)];
    check(bu_crypt::crypt(chosen.as_bytes(), setting).is_ok_and(|made| made == hash),
        "uf's new hash is not of the password typed")?;
    let log = fs::read_to_string(AUTH_LOG).map_err(|e| format!("{AUTH_LOG}: {e}"))?;
    check(log.lines().any(|l| l.contains("bdm[") && l.contains("user=uf") && l.contains("result=ok") && l.contains("cmd=first-boot-password")),
        "the authentication log has no first-boot password line for uf")?;
    let (uid, _, _) = seat()?;
    check(uid == BOX_UID, &format!("during uf's session the seat is {uid}'s"))?;
    let stopped = greeter.bdm.stop(8000)?;
    check(stopped == 0, &format!("bdm exited with wait status {stopped}"))
}

/// `admin-lock-kept`: a box account an administrator locked (`!` in front of a hash)
/// shows the locked notice and no first-boot form, and its shadow line is untouched.
pub fn admin_lock_kept() -> CaseResult {
    let _accounts = AccountFiles::save();
    make_box_account()?;
    set_password(BOX, "box account password")?;
    command(&[b"/usr/bin/passwd\0", b"passwd\0", b"-l\0", b"uf\0"], b"")?;
    let locked = shadow_field(BOX)?;
    check(locked.starts_with(b"!$6$"), &format!("passwd -l left {:?}", String::from_utf8_lossy(&locked)))?;
    let mut greeter = Greeter::start()?;
    let tree = greeter.wait("the login screen", 2000, |t| root(t)["screen"].is_string())?;
    check(root(&tree)["screen"] == "login", &format!("a locked box account brought {}", root(&tree)))?;
    check(root(&tree)["notice"] == "The account uf is locked", &format!("no locked notice: {}", root(&tree)))?;
    check(field_length(&tree, "new").is_none() && field_length(&tree, "confirm").is_none(),
        &format!("the login screen offers a new password for a locked account: {}", root(&tree)))?;
    check(shadow_field(BOX)? == locked, "the login screen changed a locked account's password field")?;
    let stopped = greeter.bdm.stop(5000)?;
    check(stopped == 0, &format!("bdm exited with wait status {stopped}"))
}

/// `secret-not-in-tree`: typed password text is absent from the login screen's UI tree,
/// which reports the field's length only, and from bwm's desktop tree.
pub fn secret_not_in_tree() -> CaseResult {
    let mut greeter = Greeter::start()?;
    let mut keyboard = login_keyboard()?;
    let secret = "Zq9-tree-secret";
    keyboard.text(secret.as_bytes(), now())?;
    let tree = greeter.wait("the typed text's length", 2000, |t| field_length(t, "password") == Some(secret.len() as u64))?;
    let (_, bytes) = greeter.capture()?;
    check(!bytes.windows(secret.len()).any(|w| w == secret.as_bytes()), "the login screen's tree bytes hold the typed text")?;
    check(!format!("{tree:?}").contains(secret), "the login screen's tree holds the typed text")?;
    let desktop = format!("{:?}", tree_reader()?.read()?);
    check(!desktop.contains(secret), "bwm's desktop tree holds the typed text")?;
    tap(&mut keyboard, ESCAPE)?;
    greeter.wait("the cleared field", 2000, |t| field_length(t, "password") == Some(0))?;
    let stopped = greeter.bdm.stop(5000)?;
    check(stopped == 0, &format!("bdm exited with wait status {stopped}"))
}

/// `init-desktop`: production `/sbin/init desktop`, run as a child, starts bdm, whose
/// login screen's bwm and bgreet run as greeter; bwm holds the compositor claim and
/// composes bgreet's window; no terminal starts; and as a child init skips the PID-1
/// test-control check and says so.
pub fn init_desktop() -> CaseResult {
    let _ = fs::remove_file(SWITCH);
    let mut d = super::desktop::Desktop::launch(true)?;
    let table = processes();
    let bdm: Vec<&Proc> = table.iter().filter(|p| p.ppid == d.wm.pid && p.name == "bdm").collect();
    check(bdm.len() == 1 && bdm[0].uid.iter().all(|&id| id == 0), &format!("init desktop's bdm: {:?}",
        bdm.iter().map(|p| describe(p)).collect::<Vec<_>>()))?;
    let bdm = bdm[0].pid;
    let below: Vec<&Proc> = descendants(&table, bdm);
    for name in ["bwm", "bgreet"] {
        let found = below.iter().find(|p| p.ppid == bdm && p.name == name);
        // greeter's identity includes its own group among the supplementary groups.
        check(found.is_some_and(|p| p.uid.iter().all(|&id| id == GREETER) && p.gid.iter().all(|&id| id == GREETER)
            && p.groups == [GREETER]),
            &format!("bdm's {name} is not greeter's alone: {:?}", found.map(|p| describe(p))))?;
    }
    check(!table.iter().any(|p| p.name == "bterm"), "init desktop started a terminal before anyone logged in")?;
    let mut status = abi::CompositorStatus::default();
    libbreenix::window::call(abi::op::COMPOSITOR_STATUS, &mut status).map_err(|e| e.to_string())?;
    let compositor = below.iter().find(|p| p.pid == status.owner as i32);
    check(compositor.is_some_and(|p| p.name == "bwm"), &format!("the compositor is pid {}, not bdm's bwm", status.owner))?;
    let login = listed()?.into_iter().find(|w| w.owner_uid == GREETER && w.commit_id != 0)
        .ok_or("no login window from greeter")?;
    check(Screen::read()?.contains(login.id, login.commit_id), "the login window is not composed")?;
    let (uid, _, _) = seat()?;
    check(uid == GREETER, &format!("the seat is {uid}'s, not greeter's"))?;
    let output = d.output();
    check(output.contains("[init] not PID 1: test-control check skipped"),
        &format!("a child init made a test-control claim: {output}"))?;
    check(output.contains("[init] desktop services started"), &format!("init did not report the desktop: {output}"))
}

/// `ud`'s home for a login case, emptied again when the case ends.
struct HomeGuard;

impl HomeGuard {
    fn new() -> Result<Self, String> {
        empty_home()?;
        ud_home()?;
        Ok(HomeGuard)
    }
}

impl Drop for HomeGuard {
    fn drop(&mut self) {
        let _ = empty_home();
    }
}
