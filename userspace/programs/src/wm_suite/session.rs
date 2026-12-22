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

/// The test switch and `ud`'s home for one case; dropping it removes both and
/// gives the seat back to root.
struct Fixture;

impl Fixture {
    /// The switch file holding `contents`, owned by `owner` at `mode`. With `home`,
    /// `ud`'s autostart list names only bterm, and `~/bin` holds `sessionprobe`.
    fn new(contents: &[u8], owner: (u32, u32), mode: u32, home: bool) -> Result<Self, String> {
        let fixture = Fixture;
        empty_home()?;
        if home {
            own_dir(&format!("{HOME}/.config"), 0o700)?;
            own_dir(&format!("{HOME}/.config/breenix"), 0o700)?;
            let list = format!("{HOME}/.config/breenix/autostart");
            fs::write(&list, "/usr/bin/bterm\n").map_err(|e| format!("{list}: {e}"))?;
            chown(&list, Some(UD), Some(UD)).map_err(|e| format!("chown {list}: {e}"))?;
            own_dir(&format!("{HOME}/bin"), 0o755)?;
            symlink(PROBE, format!("{HOME}/bin/sessionprobe")).map_err(|e| format!("sessionprobe: {e}"))?;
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
        let fixture = Fixture::new(b"ud\n", (0, 0), 0o600, true)?;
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
        bdm.wait_line("[bdm] no login screen in this build", 2000)?;
        check(bdm.line("[bdm] test login").is_none() && bdm.line("[bdm] session").is_none(),
            &format!("a refused switch started a session: {}", bdm.tail()))?;
        let children = descendants(&processes(), bdm.pid()).len();
        check(children == 0, &format!("bdm runs {children} processes with no session"))?;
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
