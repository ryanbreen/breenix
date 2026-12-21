//! Preferences (bprefs) and its set-user-ID helper: the About pane's live
//! values, the Users pane's accounts, and the five account changes through
//! the window, with the refusals the helper must make on its own.
use breenix_suite::suite::CaseResult;
use libbreenix::accounts as ac;
use libuitest::tree::Tree;
use libuitest::App;
use serde_json::Value;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

const PREFS: &[u8] = b"/usr/bin/bprefs";
const HELPER: &str = "/usr/libexec/breenix/bprefs-helper";
const AUTH_LOG: &str = "/var/log/auth.log";
const TITLE: &str = "Preferences";
const TAB: u16 = 15;
const ENTER: u16 = 28;
const SPACE: u16 = 57;
const DOWN: u16 = 108;
/// The users suite's wheel fixture, the image's only administrator.
const UW: &str = "uw";
/// The uid the UI harness runs a user's app as (root's 0 aside): the
/// desktop session's account. Each case that drives the window as a user
/// makes that user at this uid.
const SESSION_UID: &str = "1000";

fn node<'a>(tree: &'a Tree, key: &str) -> Option<&'a Value> {
    if tree.root.key == key {
        return Some(&tree.root.value);
    }
    tree.children.iter().find(|n| n.key == key).map(|n| &n.value)
}

fn launch(pane: &str, uid: u32) -> Result<App, String> {
    let mut t = App::launch_as(&[PREFS, b"--pane", pane.as_bytes()], TITLE, uid)?;
    t.wait_tree(|tree| node(tree, "prefs").is_some_and(|v| v["pane"] == pane))?;
    Ok(t)
}

/// Move the focus with Tab until the window reports `key` as focused.
fn tab_to(t: &mut App, key: &str) -> Result<(), String> {
    let mut focus = t.wait_tree(|_| true)?.root.value["focus"].clone();
    for _ in 0..16 {
        if focus == key {
            return Ok(());
        }
        t.key(TAB, &[])?;
        let before = focus.clone();
        focus = t.wait_tree(|tree| tree.root.value["focus"] != before)?.root.value["focus"].clone();
    }
    Err(format!("Tab never reached {key}; focus is {focus}"))
}

/// Select the account `login` in the users list.
fn select(t: &mut App, login: &str) -> Result<(), String> {
    tab_to(t, "users")?;
    let tree = t.wait_tree(|tree| node(tree, "users").is_some())?;
    let users = node(&tree, "users").ok_or("users pane missing")?;
    let rows = users["rows"].as_array().ok_or("users rows missing")?;
    let index = rows.iter().position(|r| r["login"] == login).ok_or_else(|| format!("{login} is not listed"))?;
    let at = users["selected"].as_u64().ok_or("no selection")? as usize;
    if index < at {
        return Err(format!("{login} is above the selection"));
    }
    for _ in at..index {
        t.key(DOWN, &[])?;
    }
    t.wait_tree(|tree| node(tree, "users").is_some_and(|v| v["selected"].as_u64() == Some(index as u64)))?;
    Ok(())
}

/// Type `entries` into the open sheet's fields in order, optionally tick
/// Administrator, then apply the sheet and wait for the helper's answer: the
/// sheet shows the change running, then closes or shows why it failed.
fn apply(t: &mut App, entries: &[&str], tick: bool) -> Result<Tree, String> {
    let tree = t.wait_tree(|tree| node(tree, "sheet").is_some_and(|v| v["pending"] == false))?;
    let first = node(&tree, "sheet").and_then(|v| v["fields"][0]["key"].as_str()).map(str::to_string);
    if let Some(first) = first {
        tab_to(t, &first)?;
    }
    for (i, entry) in entries.iter().enumerate() {
        if i != 0 {
            t.key(TAB, &[])?;
        }
        // An empty field is one left untyped; the harness types no empty text.
        if !entry.is_empty() {
            t.type_text(entry)?;
        }
    }
    if tick {
        tab_to(t, "check")?;
        t.key(SPACE, &[])?;
        t.wait_tree(|tree| node(tree, "sheet").is_some_and(|v| v["admin"] == true))?;
    }
    tab_to(t, "ok")?;
    t.key(ENTER, &[])?;
    t.wait_tree(|tree| node(tree, "sheet").is_none_or(|v| v["pending"] == true))?;
    t.wait_tree(|tree| node(tree, "sheet").is_none_or(|v| v["pending"] == false))
}

/// Apply the sheet and require the change to succeed with `status`.
fn change(t: &mut App, entries: &[&str], tick: bool, status: &str) -> Result<Tree, String> {
    let tree = apply(t, entries, tick)?;
    if let Some(sheet) = node(&tree, "sheet") {
        return Err(format!("wanted \"{status}\"; the sheet says {}", sheet["error"]));
    }
    if tree.root.value["status"] != status {
        return Err(format!("wanted \"{status}\"; the status is {}", tree.root.value["status"]));
    }
    Ok(tree)
}

/// Press the users pane's button `key` and wait for its sheet.
fn open(t: &mut App, key: &str) -> Result<(), String> {
    tab_to(t, key)?;
    t.key(ENTER, &[])?;
    t.wait_tree(|tree| node(tree, "sheet").is_some()).map(drop)
}

fn button(tree: &Tree, key: &str) -> Value {
    node(tree, key).cloned().unwrap_or(Value::Null)
}

fn tool(program: &str, args: &[&str]) -> Result<(), String> {
    let out = Command::new(program).args(args).stdin(Stdio::null()).output().map_err(|e| format!("{program}: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    Err(format!("{program} {args:?}: {} {}", out.status, String::from_utf8_lossy(&out.stderr).trim()))
}

fn database() -> Result<ac::Database, String> {
    ac::Database::read(Path::new("/"))
}

fn hash_of(login: &str) -> Result<String, String> {
    let db = database()?;
    let shadow = db.shadow(login).ok_or_else(|| format!("{login} has no shadow line"))?;
    String::from_utf8(shadow.fields[1].to_vec()).map_err(|e| e.to_string())
}

fn wheel_members() -> Result<Vec<String>, String> {
    let db = database()?;
    let line = db.group.lines().find(|l| l.starts_with("wheel:")).ok_or("no wheel group")?;
    Ok(line.rsplit(':').next().unwrap_or("").split(',').filter(|m| !m.is_empty()).map(str::to_string).collect())
}

fn account_files() -> Result<Vec<Vec<u8>>, String> {
    ["/etc/passwd", "/etc/group", "/etc/shadow"].iter().map(|p| std::fs::read(p).map_err(|e| format!("{p}: {e}"))).collect()
}

fn auth_log_len() -> u64 {
    std::fs::metadata(AUTH_LOG).map_or(0, |m| m.len())
}

/// The helper's authentication-log lines written since `offset`.
fn helper_lines(offset: u64) -> Result<Vec<String>, String> {
    let text = std::fs::read(AUTH_LOG).map_err(|e| format!("{AUTH_LOG}: {e}"))?;
    let tail = text.get(offset as usize..).unwrap_or(&[]);
    Ok(String::from_utf8_lossy(tail).lines().filter(|l| l.contains(" bprefs-helper[")).map(str::to_string).collect())
}

/// Whether a line records `user` asking `op` of `target` with a result that
/// starts with `result` (`ok`, or `refused:` and its reason).
fn logged(lines: &[String], user: &str, target: &str, result: &str, op: &str) -> Result<(), String> {
    let fields = [format!(" user={user} "), format!(" target={target} "), format!(" result={result}")];
    let tail = format!(" cmd={op}");
    if lines.iter().any(|l| l.ends_with(&tail) && fields.iter().all(|f| l.contains(f.as_str()))) {
        return Ok(());
    }
    Err(format!("no auth-log line user={user} target={target} result={result} cmd={op} in {lines:?}"))
}

/// A test account with a known password, removed with its home afterwards.
struct Account {
    name: &'static str,
}

impl Account {
    /// The session's account for one case: `name` at `SESSION_UID`.
    fn add(name: &'static str, password: &str, admin: bool) -> Result<Account, String> {
        let _ = tool("/usr/sbin/userdel", &["-r", name]);
        tool("/usr/sbin/useradd", &["-m", "-s", "/bin/bsh", "-u", SESSION_UID, name])?;
        let account = Account { name };
        ac::change_password(Path::new("/"), name, b"", password.as_bytes())?;
        if admin {
            tool("/usr/sbin/usermod", &["-aG", "wheel", name])?;
        }
        Ok(account)
    }
    /// An account the case will add through the window, absent beforehand.
    fn absent(name: &'static str) -> Account {
        let _ = tool("/usr/sbin/userdel", &["-r", name]);
        Account { name }
    }
    fn uid(&self) -> Result<u32, String> {
        Ok(database()?.account(self.name).ok_or_else(|| format!("{} vanished", self.name))?.uid)
    }
}

impl Drop for Account {
    fn drop(&mut self) {
        let _ = tool("/usr/sbin/userdel", &["-r", self.name]);
    }
}

/// Puts a fixture account back in wheel when the case ends.
struct Readmit(&'static str);

impl Drop for Readmit {
    fn drop(&mut self) {
        let _ = tool("/usr/sbin/usermod", &["-aG", "wheel", self.0]);
    }
}

/// Run the helper as `user` (root without one) with `fields` on its standard
/// input; returns its exit code and last line of standard error.
fn helper(user: Option<&str>, op: &str, fields: &[&[u8]]) -> Result<(i32, String), String> {
    let mut command = match user {
        Some(user) => {
            let mut c = Command::new("/sbin/runuser");
            c.args(["-u", user, "--", HELPER, op]);
            c
        }
        None => {
            let mut c = Command::new(HELPER);
            c.arg(op);
            c
        }
    };
    let mut child = command.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().map_err(|e| format!("{HELPER}: {e}"))?;
    let mut input = Vec::new();
    for field in fields {
        input.extend_from_slice(&(field.len() as u32).to_le_bytes());
        input.extend_from_slice(field);
    }
    child.stdin.take().ok_or("no helper stdin")?.write_all(&input).map_err(|e| e.to_string())?;
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    let stderr = String::from_utf8_lossy(&out.stderr);
    let last = stderr.lines().map(str::trim).rfind(|l| !l.is_empty()).unwrap_or("").to_string();
    Ok((out.status.code().unwrap_or(-1), last))
}

pub fn about() -> CaseResult {
    let version = std::fs::read_to_string("/proc/version").map_err(|e| e.to_string())?;
    let kernel = version.lines().next().unwrap_or("").to_string();
    let meminfo = std::fs::read_to_string("/proc/meminfo").map_err(|e| e.to_string())?;
    let total: u64 = meminfo
        .lines()
        .find_map(|l| l.strip_prefix("MemTotal:"))
        .and_then(|v| v.split_whitespace().next()?.parse().ok())
        .ok_or("/proc/meminfo has no MemTotal")?;
    let mut t = launch("about", 0)?;
    let tree = t.wait_tree(|tree| node(tree, "about").is_some_and(|v| v["kernel"] == kernel.as_str() && v["memory_kb"].as_u64() == Some(total)))?;
    let about = node(&tree, "about").ok_or("about pane missing")?;
    if about["machine"] != std::env::consts::ARCH || !about["error"].is_null() {
        return Err(format!("unexpected About values: {about}").into());
    }
    Ok(t.finish()?)
}

pub fn users_list() -> CaseResult {
    let db = database()?;
    let wheel = wheel_members()?;
    let expected: Vec<(String, bool)> = db
        .passwd
        .lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split(':').collect();
            let uid: u32 = f.get(2)?.parse().ok()?;
            let gid: u32 = f.get(3)?.parse().ok()?;
            ((1000..65534).contains(&uid) && f.len() == 7).then(|| (f[0].to_string(), gid == 10 || wheel.iter().any(|m| m == f[0])))
        })
        .collect();
    if !expected.iter().any(|(name, admin)| name == UW && *admin) {
        return Err("the image has no uw administrator".into());
    }
    // Open on About and choose Users from the pane list by keyboard.
    let mut t = launch("about", 0)?;
    tab_to(&mut t, "panes")?;
    t.key(DOWN, &[])?;
    let tree = t.wait_tree(|tree| {
        node(tree, "users").is_some_and(|v| {
            v["rows"].as_array().is_some_and(|rows| {
                rows.len() == expected.len() && rows.iter().zip(&expected).all(|(r, (name, admin))| r["login"] == name.as_str() && r["admin"] == *admin)
            })
        })
    })?;
    let users = node(&tree, "users").ok_or("users pane missing")?;
    if users["admin"] != true || tree.root.value["pane"] != "users" {
        return Err(format!("root is not shown as an administrator: {users}").into());
    }
    Ok(t.finish()?)
}

pub fn change_password() -> CaseResult {
    let account = Account::add("pfcp", "first-pass1", false)?;
    let before = hash_of(account.name)?;
    let offset = auth_log_len();
    let mut t = launch("users", account.uid()?)?;
    let tree = t.wait_tree(|tree| button(tree, "change-password")["enabled"] == true)?;
    if button(&tree, "add-user")["disabled"] != "not-admin" {
        return Err("a standard user was offered Add User".into());
    }
    open(&mut t, "change-password")?;
    let tree = apply(&mut t, &["wrong-pass1", "second-pass2", "second-pass2"], false)?;
    let sheet = node(&tree, "sheet").ok_or("a wrong old password was accepted")?;
    if sheet["error"] != "Authentication failure" || hash_of(account.name)? != before {
        return Err(format!("a wrong old password: {sheet}").into());
    }
    change(&mut t, &["first-pass1", "second-pass2", "second-pass2"], false, "Password changed")?;
    t.finish()?;
    let after = hash_of(account.name)?;
    if after == before
        || !libbreenix::crypto::sha512_crypt::verify(b"second-pass2", &after)
        || libbreenix::crypto::sha512_crypt::verify(b"first-pass1", &after)
    {
        return Err("the new password does not authenticate exclusively".into());
    }
    let lines = helper_lines(offset)?;
    logged(&lines, "pfcp", "pfcp", "refused:", "password")?;
    logged(&lines, "pfcp", "pfcp", "ok", "password")?;
    Ok(())
}

pub fn add_admin_remove() -> CaseResult {
    let admin = Account::add("pfadm", "admin-pass1", true)?;
    let added = Account::absent("pfnew");
    let ticked = Account::absent("pfnew2");
    let offset = auth_log_len();
    let mut t = launch("users", admin.uid()?)?;
    t.wait_tree(|tree| button(tree, "add-user")["enabled"] == true)?;

    open(&mut t, "add-user")?;
    let tree = change(&mut t, &["Pref New", added.name, "added-pass1", "added-pass1", "admin-pass1"], false, "Added pfnew")?;
    let row = node(&tree, "users").and_then(|v| v["rows"].as_array()?.iter().find(|r| r["login"] == added.name).cloned()).ok_or("pfnew is not listed")?;
    if row["admin"] != false || row["name"] != "Pref New" {
        return Err(format!("added row: {row}").into());
    }
    let home = database()?.account(added.name).ok_or("pfnew was not added")?.home;
    let shell = database()?.account(added.name).ok_or("pfnew was not added")?.shell;
    if shell != "/bin/bsh" || !Path::new(&home).is_dir() || !libbreenix::crypto::sha512_crypt::verify(b"added-pass1", &hash_of(added.name)?) {
        return Err("pfnew does not have the shell, home, and password asked for".into());
    }

    // Add an administrator with the sheet's box ticked.
    open(&mut t, "add-user")?;
    change(&mut t, &["", ticked.name, "added-pass2", "added-pass2", "admin-pass1"], true, "Added pfnew2")?;
    if !wheel_members()?.iter().any(|m| m == ticked.name) {
        return Err("Administrator did not add pfnew2 to wheel".into());
    }

    // Administrator on and off for an existing account.
    select(&mut t, added.name)?;
    open(&mut t, "admin")?;
    change(&mut t, &["admin-pass1"], false, "pfnew is an administrator")?;
    if !wheel_members()?.iter().any(|m| m == added.name) {
        return Err("pfnew is not in wheel".into());
    }
    open(&mut t, "admin")?;
    change(&mut t, &["admin-pass1"], false, "pfnew is a standard user")?;
    if wheel_members()?.iter().any(|m| m == added.name) {
        return Err("pfnew is still in wheel".into());
    }

    open(&mut t, "remove-user")?;
    let tree = change(&mut t, &["admin-pass1"], false, "Removed pfnew")?;
    t.finish()?;
    if database()?.account(added.name).is_some() || Path::new(&home).exists() {
        return Err("pfnew or its home remains".into());
    }
    if node(&tree, "users").and_then(|v| v["rows"].as_array().cloned()).is_some_and(|rows| rows.iter().any(|r| r["login"] == added.name)) {
        return Err("pfnew is still listed".into());
    }
    let lines = helper_lines(offset)?;
    for op in ["add-user", "set-admin", "remove-user"] {
        logged(&lines, "pfadm", added.name, "ok", op)?;
    }
    logged(&lines, "pfadm", ticked.name, "ok", "add-user")?;
    Ok(())
}

pub fn non_admin_refused() -> CaseResult {
    // The window offers a standard account only its own password.
    let standard = Account::add("pfstd", "standard-pass1", false)?;
    let mut t = launch("users", standard.uid()?)?;
    let tree = t.wait_tree(|tree| node(tree, "users").is_some())?;
    for key in ["add-user", "set-password", "admin", "remove-user"] {
        let b = button(&tree, key);
        if b["enabled"] != false || b["disabled"] != "not-admin" {
            return Err(format!("{key} offered to a standard user: {b}").into());
        }
    }
    if button(&tree, "change-password")["enabled"] != true {
        return Err("Change Password is not offered".into());
    }
    t.finish()?;
    // The helper itself refuses before any password check or command: a
    // wrong password still gets the authority refusal, and the account files
    // keep their bytes.
    let files = account_files()?;
    let offset = auth_log_len();
    let (code, line) = helper(Some("ua"), "remove-user", &[b"not the password", UW.as_bytes()])?;
    if code != 1 || line != "bprefs-helper: only administrators can change other accounts" {
        return Err(format!("remove-user as ua: exit {code}: {line}").into());
    }
    let (code, line) = helper(Some("ua"), "add-user", &[b"x", b"pfbad", b"", b"some-pass1", b"1"])?;
    if code != 1 || !line.ends_with("only administrators can change other accounts") {
        return Err(format!("add-user as ua: exit {code}: {line}").into());
    }
    if account_files()? != files {
        return Err("a refused request changed the account files".into());
    }
    let lines = helper_lines(offset)?;
    logged(&lines, "ua", UW, "refused:not-admin", "remove-user")?;
    logged(&lines, "ua", "pfbad", "refused:not-admin", "add-user")?;
    if lines.iter().any(|l| l.contains("Authentication")) {
        return Err(format!("a refused request asked for a password: {lines:?}").into());
    }
    Ok(())
}

pub fn last_admin_kept() -> CaseResult {
    if wheel_members()? != [UW] {
        return Err(format!("wheel is not the uw fixture alone: {:?}", wheel_members()?).into());
    }
    // The window runs as the session's account, so for this case that
    // account replaces uw as wheel's only member; uw goes back afterwards.
    tool("/usr/bin/gpasswd", &["-d", UW, "wheel"])?;
    let _uw_back = Readmit(UW);
    let last = Account::add("pflast", "last-pass1", true)?;
    if wheel_members()? != [last.name] {
        return Err(format!("wheel is not pflast alone: {:?}", wheel_members()?).into());
    }
    let mut t = launch("users", last.uid()?)?;
    t.wait_tree(|tree| node(tree, "users").is_some_and(|v| v["admin"] == true))?;
    select(&mut t, last.name)?;
    let tree = t.wait_tree(|tree| button(tree, "admin")["disabled"] == "last-admin")?;
    if button(&tree, "remove-user")["disabled"] != "yourself" {
        return Err(format!("remove-user for yourself: {}", button(&tree, "remove-user")).into());
    }
    t.finish()?;
    let files = account_files()?;
    let offset = auth_log_len();
    let login = last.name.as_bytes();
    for (op, fields) in [("remove-user", &[&b""[..], login][..]), ("set-admin", &[&b""[..], login, b"0"][..])] {
        let (code, line) = helper(None, op, fields)?;
        if code != 1 || line != "bprefs-helper: the last administrator cannot be removed or demoted" {
            return Err(format!("{op} {} as root: exit {code}: {line}", last.name).into());
        }
    }
    if account_files()? != files || wheel_members()? != [last.name] {
        return Err("a refused request changed the account files".into());
    }
    let lines = helper_lines(offset)?;
    logged(&lines, "root", last.name, "refused:last-admin", "remove-user")?;
    logged(&lines, "root", last.name, "refused:last-admin", "set-admin")?;
    Ok(())
}

pub fn helper_set_id() -> CaseResult {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::metadata(HELPER).map_err(|e| format!("{HELPER}: {e}"))?;
    if (meta.mode() & 0o7777, meta.uid(), meta.gid()) != (0o4755, 0, 0) {
        return Err(format!("{HELPER} is mode {:o} {}:{}", meta.mode() & 0o7777, meta.uid(), meta.gid()).into());
    }
    libbreenix::layout::check_setid(Path::new("/"), true)?;
    // Usage and a malformed request are refused before anything is read.
    let (code, line) = helper(Some("ua"), "shell", &[])?;
    if code != 2 || !line.starts_with("bprefs-helper: usage:") {
        return Err(format!("unknown operation: exit {code}: {line}").into());
    }
    let (code, line) = helper(Some("ua"), "password", &[b"only one field"])?;
    if code != 2 || line != "bprefs-helper: malformed request: too few fields" {
        return Err(format!("malformed request: exit {code}: {line}").into());
    }
    Ok(())
}
