//! Preferences (bprefs) and its set-user-ID helper: the About pane's live
//! values, the Users pane's accounts, the five account changes through the
//! window, the Network pane and its three network changes, with the refusals
//! the helper must make on its own.
use breenix_suite::suite::CaseResult;
use libbreenix::accounts as ac;
use libuitest::input::Modifier;
use libuitest::tree::Tree;
use libuitest::App;
use libjson::Value;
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
const HOME: u16 = 102;
const END: u16 = 107;
const UP: u16 = 103;
const ESCAPE: u16 = 1;
const A: u16 = 30;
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

/// Type `entries` into the open sheet's fields in order, each in place of
/// what the field opened with, optionally tick Administrator, then apply the sheet and wait for the helper's answer: the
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
            t.key(A, &[Modifier::Super])?;
            t.type_text(entry)?;
        }
    }
    if tick {
        tab_to(t, "check")?;
        t.key(SPACE, &[])?;
        t.wait_tree(|tree| node(tree, "sheet").is_some_and(|v| v["admin"] == true))?;
    }
    // Space presses the focused button; Return would press Cancel on a removal.
    tab_to(t, "ok")?;
    t.key(SPACE, &[])?;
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
    // libbreenix's reader knows no yescrypt.
    let db = bu_accounts::Database::read(Path::new("/"))?;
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
    // The minimum age of the password, set today, holds it.
    tool("/usr/bin/chage", &["-m", "5", account.name])?;
    let tree = apply(&mut t, &["first-pass1", "second-pass2", "second-pass2"], false)?;
    let sheet = node(&tree, "sheet").ok_or("a password younger than its minimum age was changed")?;
    if sheet["error"] != "you must wait longer to change your password" || hash_of(account.name)? != before {
        return Err(format!("a password younger than its minimum age: {sheet}").into());
    }
    tool("/usr/bin/chage", &["-m", "0", account.name])?;
    change(&mut t, &["first-pass1", "second-pass2", "second-pass2"], false, "Password changed")?;
    t.finish()?;
    let after = hash_of(account.name)?;
    if after == before
        || !bu_crypt::check(after.as_bytes(), b"second-pass2").matches
        || bu_crypt::check(after.as_bytes(), b"first-pass1").matches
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
    if shell != "/bin/bsh" || !Path::new(&home).is_dir() || !bu_crypt::check(hash_of(added.name)?.as_bytes(), b"added-pass1").matches {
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
    breenix_suite::layout::check_setid(Path::new("/"), true)?;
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

// The Network pane (milestone M6). Each case reads eth0's configuration as the
// boot left it (on ARM64 QEMU, the kernel's fixed address; on a DHCP boot, its
// lease) and puts it back when it ends.

const ETH0: &str = "eth0";
const NET_HOST: &str = "prefs-net-check";
const NET_DNS: [&str; 2] = ["192.0.2.53", "192.0.2.54"];
const INTERFACES: &str = "/etc/network/interfaces";
const RESOLV_CONF: &str = "/etc/resolv.conf";
const HOSTNAME_FILE: &str = "/etc/hostname";
const IFUP: &str = "/usr/sbin/ifup";
const IFDOWN: &str = "/usr/sbin/ifdown";
/// The admin account's password in the network cases.
const NET_PASS: &str = "net-pass1";

fn network(tree: &Tree) -> Option<&Value> {
    node(tree, "network").filter(|v| v["error"].is_null())
}

fn eth0(tree: &Tree) -> Option<&Value> {
    network(tree)?["interfaces"].as_array()?.iter().find(|i| i["name"] == ETH0)
}

fn has_address(tree: &Tree, cidr: &str) -> bool {
    eth0(tree).and_then(|i| i["addresses"].as_array()).is_some_and(|a| a.iter().any(|x| x == cidr))
}

/// /proc/breenix/dhcp's `name: value` lines, those of eth0, which are the first.
fn dhcp_client() -> Result<std::collections::BTreeMap<String, String>, String> {
    let text = std::fs::read_to_string("/proc/breenix/dhcp").map_err(|e| format!("/proc/breenix/dhcp: {e}"))?;
    Ok(text.lines().take_while(|l| !l.is_empty()).filter_map(|l| l.split_once(": ")).map(|(k, v)| (k.to_string(), v.trim().to_string())).collect())
}

/// /proc/net/pnp, which says whether the boot configured the network by DHCP.
fn pnp() -> Result<String, String> {
    std::fs::read_to_string("/proc/net/pnp").map_err(|e| format!("/proc/net/pnp: {e}"))
}

fn ip_json(args: &[&str]) -> Result<Value, String> {
    let out = Command::new("/usr/bin/ip").args(args).stdin(Stdio::null()).output().map_err(|e| format!("ip: {e}"))?;
    if !out.status.success() {
        return Err(format!("ip {args:?}: {}", out.status));
    }
    libjson::from_slice(&out.stdout).map_err(|e| format!("ip {args:?}: {e}"))
}

/// eth0's configuration as the case found it: its IPv4 address, the default
/// route's gateway, and whether the boot leased them by DHCP.
struct Boot {
    address: std::net::Ipv4Addr,
    prefix: u8,
    gateway: std::net::Ipv4Addr,
    dhcp: bool,
}

impl Boot {
    fn read() -> Result<Boot, String> {
        let addr = ip_json(&["-j", "-4", "addr"])?;
        let info = addr
            .as_array()
            .into_iter()
            .flatten()
            .find(|r| r["ifname"] == ETH0)
            .and_then(|r| r["addr_info"].as_array()?.iter().find(|a| a["family"] == "inet"))
            .ok_or_else(|| format!("eth0 has no IPv4 address: {addr}"))?;
        let address = info["local"].as_str().and_then(|s| s.parse().ok()).ok_or_else(|| format!("eth0's address: {info}"))?;
        let prefix = info["prefixlen"].as_u64().and_then(|p| u8::try_from(p).ok()).ok_or_else(|| format!("eth0's prefix: {info}"))?;
        let route = ip_json(&["-j", "-4", "route"])?;
        let gateway = route
            .as_array()
            .into_iter()
            .flatten()
            .find(|r| r["dst"] == "default" && r["dev"] == ETH0)
            .and_then(|r| r["gateway"].as_str()?.parse().ok())
            .ok_or_else(|| format!("eth0 has no default route: {route}"))?;
        let leased = pnp()?.lines().next() == Some("#PROTO: DHCP");
        let bound = dhcp_client().is_ok_and(|c| c.get("state").map(String::as_str) == Some("BOUND"));
        Ok(Boot { address, prefix, gateway, dhcp: leased && bound })
    }
    fn cidr(&self) -> String {
        format!("{}/{}", self.address, self.prefix)
    }
    /// An address on eth0's network that is neither its own nor the gateway's.
    fn other(&self) -> std::net::Ipv4Addr {
        let net = u32::from(self.address) & u32::MAX.checked_shl(32 - u32::from(self.prefix)).unwrap_or(0);
        (20..).map(|host| std::net::Ipv4Addr::from(net | host)).find(|a| *a != self.address && *a != self.gateway).unwrap_or(self.address)
    }
    /// The interface request that configures eth0 as the boot did.
    fn request(&self) -> [String; 6] {
        let (method, address, prefix, gateway) = if self.dhcp {
            ("dhcp", String::new(), String::new(), String::new())
        } else {
            ("static", self.address.to_string(), self.prefix.to_string(), self.gateway.to_string())
        };
        [String::new(), ETH0.to_string(), method.to_string(), address, prefix, gateway]
    }
    /// The interfaces(5) stanza that configures eth0 as the boot did.
    fn stanza(&self) -> String {
        if self.dhcp {
            format!("iface {ETH0} inet dhcp\n")
        } else {
            format!("iface {ETH0} inet static\n    address {}\n    netmask {}\n    gateway {}\n", self.address, self.prefix, self.gateway)
        }
    }
}

fn current_hostname() -> Result<String, String> {
    let out = Command::new("/bin/hostname").stdin(Stdio::null()).output().map_err(|e| format!("hostname: {e}"))?;
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn read_optional(path: &str) -> Result<Option<Vec<u8>>, String> {
    match std::fs::read(path) {
        Ok(data) => Ok(Some(data)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{path}: {e}")),
    }
}

fn restore(path: &str, data: &Option<Vec<u8>>) {
    let _ = match data {
        Some(data) => std::fs::write(path, data),
        None => std::fs::remove_file(path),
    };
}

/// The network settings as the case found them, put back when it ends: a
/// case that changed eth0 first configures it as the boot did, through the
/// helper as root.
struct NetworkBack {
    boot: Boot,
    interfaces: Option<Vec<u8>>,
    resolv: Found,
    hostname_file: Option<Vec<u8>>,
    hostname: String,
    changed: bool,
}

impl NetworkBack {
    fn save() -> Result<NetworkBack, String> {
        Ok(NetworkBack {
            boot: Boot::read()?,
            interfaces: read_optional(INTERFACES)?,
            resolv: Found::read(RESOLV_CONF)?,
            hostname_file: read_optional(HOSTNAME_FILE)?,
            hostname: current_hostname()?,
            changed: false,
        })
    }
    /// Configure eth0 as the boot did, through the helper.
    fn reconfigure(&self) -> Result<(), String> {
        let fields = self.boot.request();
        let fields: Vec<&[u8]> = fields.iter().map(|f| f.as_bytes()).collect();
        let (code, line) = helper(None, "interface", &fields)?;
        if code != 0 {
            return Err(format!("restoring eth0: exit {code}: {line}"));
        }
        Ok(())
    }
}

impl Drop for NetworkBack {
    fn drop(&mut self) {
        if self.changed {
            let _ = self.reconfigure();
        }
        restore(INTERFACES, &self.interfaces);
        self.resolv.put_back(RESOLV_CONF);
        restore(HOSTNAME_FILE, &self.hostname_file);
        let _ = tool("/bin/hostname", &[&self.hostname]);
    }
}

/// Select eth0 in the interface list.
fn select_eth0(t: &mut App) -> Result<(), String> {
    tab_to(t, "interfaces")?;
    let tree = t.wait_tree(|tree| network(tree).is_some())?;
    let n = network(&tree).ok_or("network pane missing")?;
    let rows = n["interfaces"].as_array().ok_or("no interface list")?;
    let index = rows.iter().position(|r| r["name"] == ETH0).ok_or("eth0 is not listed")?;
    let at = n["selected"].as_u64().ok_or("no interface selection")? as usize;
    if index < at {
        return Err("eth0 is above the selection".into());
    }
    for _ in at..index {
        t.key(DOWN, &[])?;
    }
    t.wait_tree(|tree| network(tree).is_some_and(|v| v["selected"].as_u64() == Some(index as u64))).map(drop)
}

/// eth0 as a reboot leaves it: configured as the boot did, made with an
/// interfaces file and ifupdown state of the case's own, so the system's
/// file is untouched.
fn as_booted(boot: &Boot) -> Result<(), String> {
    let dir = "/tmp/prefs-net-boot";
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(dir).map_err(|e| format!("{dir}: {e}"))?;
    let file = format!("{dir}/interfaces");
    std::fs::write(&file, boot.stanza()).map_err(|e| format!("{file}: {e}"))?;
    let state = format!("--state-dir={dir}/state");
    tool(IFDOWN, &["--force", "-i", &file, &state, ETH0])?;
    tool(IFUP, &["-i", &file, &state, ETH0])?;
    let _ = std::fs::remove_dir_all(dir);
    Ok(())
}

/// The pane's `pnp.proto` for /proc/net/pnp's first line.
fn proto_of(pnp: &str) -> &'static str {
    if pnp.lines().next() == Some("#PROTO: DHCP") {
        "dhcp"
    } else {
        "manual"
    }
}

pub fn network_pane() -> CaseResult {
    let boot = Boot::read()?;
    let pnp = pnp()?;
    let client = dhcp_client()?;
    let state = client.get("state").cloned().ok_or("/proc/breenix/dhcp has no state")?;
    let mut t = launch("network", 0)?;
    let tree = t.wait_tree(|tree| has_address(tree, &boot.cidr()) && network(tree).is_some_and(|v| v["dhcp"]["state"] == state.as_str()))?;
    let n = network(&tree).ok_or("network pane missing")?;
    if n["dhcp"]["address"] != libjson::json!(client.get("address")) {
        return Err(format!("the pane's DHCP client {} is not /proc/breenix/dhcp's {client:?}", n["dhcp"]).into());
    }
    let pnp_servers: Vec<&str> = pnp.lines().filter_map(|l| l.strip_prefix("nameserver ")).collect();
    if n["pnp"]["proto"] != proto_of(&pnp) || n["pnp"]["nameservers"] != libjson::json!(pnp_servers) {
        return Err(format!("the pane's /proc/net/pnp state {} is not {pnp:?}", n["pnp"]).into());
    }
    if n["gateway"]["address"] != boot.gateway.to_string().as_str() || n["gateway"]["dev"] != ETH0 || n["hostname"] != current_hostname()?.as_str() {
        return Err(format!("gateway or host name: {n}").into());
    }
    let resolv = String::from_utf8_lossy(&read_optional(RESOLV_CONF)?.unwrap_or_default()).into_owned();
    let listed: Vec<&str> = resolv.lines().filter_map(|l| l.trim().strip_prefix("nameserver")).map(str::trim).collect();
    if n["nameservers"] != libjson::json!(listed) {
        return Err(format!("the pane's name servers {} are not resolv.conf's {listed:?}", n["nameservers"]).into());
    }
    for key in ["use-dhcp", "set-static", "set-dns", "set-hostname"] {
        if button(&tree, key)["enabled"] != true {
            return Err(format!("{key} is not offered to root: {}", button(&tree, key)).into());
        }
    }
    Ok(t.finish()?)
}

pub fn network_settings() -> CaseResult {
    let mut back = NetworkBack::save()?;
    let admin = Account::add("pfnet", NET_PASS, true)?;
    let offset = auth_log_len();
    let boot = Boot::read()?;
    let fixed = boot.other();
    let fixed_cidr = format!("{fixed}/{}", boot.prefix);
    let gateway = boot.gateway.to_string();
    let mut t = launch("network", admin.uid()?)?;
    t.wait_tree(|tree| has_address(tree, &boot.cidr()) && button(tree, "set-static")["enabled"] == true)?;

    // A static address applies and reads back.
    select_eth0(&mut t)?;
    open(&mut t, "set-static")?;
    back.changed = true;
    change(&mut t, &[&fixed.to_string(), &boot.prefix.to_string(), &gateway, NET_PASS], false, "eth0 uses a static address")?;
    let tree = t.wait_tree(|tree| {
        has_address(tree, &fixed_cidr) && network(tree).is_some_and(|v| v["pnp"]["proto"] == "manual" && v["dhcp"]["state"] == "static" && v["gateway"]["address"] == gateway.as_str())
    })?;
    let configured = eth0(&tree).map(|i| i["configured"].clone()).unwrap_or(Value::Null);
    if configured["method"] != "static" || configured["address"] != fixed.to_string().as_str() || configured["gateway"] != gateway.as_str() || configured["auto"] != true {
        return Err(format!("/etc/network/interfaces after the change: {configured}").into());
    }

    // The host name changes live.
    open(&mut t, "set-hostname")?;
    change(&mut t, &[NET_HOST, NET_PASS], false, &format!("Host name set to {NET_HOST}"))?;
    t.wait_tree(|tree| network(tree).is_some_and(|v| v["hostname"] == NET_HOST))?;
    if current_hostname()? != NET_HOST || read_optional(HOSTNAME_FILE)? != Some(format!("{NET_HOST}\n").into_bytes()) {
        return Err("the host name is not live and saved".into());
    }

    // The name servers.
    open(&mut t, "set-dns")?;
    change(&mut t, &[&NET_DNS.join(" "), NET_PASS], false, "Name servers set")?;
    t.wait_tree(|tree| network(tree).is_some_and(|v| v["nameservers"] == libjson::json!(NET_DNS)))?;

    // A reboot: the host name and eth0 are as the boot made them, and /run
    // is empty. The boot step then brings the saved settings back. A case
    // runs one app, so the window stays open and the system is read directly.
    tool("/bin/hostname", &[&back.hostname])?;
    as_booted(&boot)?;
    let _ = std::fs::remove_dir_all("/run/network");
    let rebooted = Boot::read()?;
    if rebooted.cidr() != boot.cidr() || rebooted.gateway != boot.gateway || current_hostname()? != back.hostname {
        return Err(format!("the reboot step left eth0 at {} via {} as {}", rebooted.cidr(), rebooted.gateway, current_hostname()?).into());
    }
    let out = Command::new("/sbin/init").arg("network-settings").stdin(Stdio::null()).output().map_err(|e| format!("init: {e}"))?;
    let said = String::from_utf8_lossy(&out.stdout).into_owned();
    for line in ["[init] network settings: /bin/hostname -b -F /etc/hostname: ok", "[init] network settings: /usr/sbin/ifup -a --no-loopback: ok"] {
        if !out.status.success() || !said.lines().any(|l| l == line) {
            return Err(format!("init network-settings: {} {said:?} {}", out.status, String::from_utf8_lossy(&out.stderr)).into());
        }
    }
    let restored = Boot::read()?;
    if restored.cidr() != fixed_cidr || restored.gateway != boot.gateway || current_hostname()? != NET_HOST {
        return Err(format!("after the boot step eth0 is {} via {} as {}", restored.cidr(), restored.gateway, current_hostname()?).into());
    }

    // Use DHCP: ifup asks the kernel's client to renew. Where the boot leased
    // eth0, the client leases it again and the pane follows it to BOUND.
    // Where the boot gave eth0 a fixed address, as on ARM64 QEMU, the kernel
    // has no client for it and refuses: the sheet shows why, and eth0 and
    // /etc/network/interfaces keep the static address.
    select_eth0(&mut t)?;
    open(&mut t, "use-dhcp")?;
    if boot.dhcp {
        change(&mut t, &[NET_PASS], false, "eth0 uses DHCP")?;
        let tree = t.wait_tree(|tree| has_address(tree, &boot.cidr()) && network(tree).is_some_and(|v| v["dhcp"]["state"] == "BOUND" && v["pnp"]["proto"] == "dhcp"))?;
        let n = network(&tree).ok_or("network pane missing")?;
        let method = eth0(&tree).map(|i| i["configured"]["method"].clone());
        if method != Some(Value::from("dhcp")) || !matches!(n["dhcp"]["last_result"].as_str(), Some("acquired" | "renewed")) {
            return Err(format!("after the renewal: {n}").into());
        }
    } else {
        let saved = read_optional(INTERFACES)?;
        let tree = apply(&mut t, &[NET_PASS], false)?;
        let error = node(&tree, "sheet").map(|s| s["error"].clone()).unwrap_or(Value::Null);
        if error.as_str().is_none_or(str::is_empty) {
            return Err(format!("Use DHCP on a fixed-address boot was not refused: {}", tree.root.value["status"]).into());
        }
        t.key(ESCAPE, &[])?;
        let tree = t.wait_tree(|tree| node(tree, "sheet").is_none() && has_address(tree, &fixed_cidr))?;
        let method = eth0(&tree).map(|i| i["configured"]["method"].clone());
        if method != Some(Value::from("static")) || read_optional(INTERFACES)? != saved || Boot::read()?.cidr() != fixed_cidr {
            return Err(format!("the refused Use DHCP ({error}) changed eth0: {:?}", network(&tree)).into());
        }
    }
    t.finish()?;
    back.reconfigure()?;
    back.changed = false;
    if Boot::read()?.cidr() != boot.cidr() {
        return Err("eth0 is not back to the boot's configuration".into());
    }

    let lines = helper_lines(offset)?;
    logged(&lines, "pfnet", ETH0, "ok", "interface")?;
    logged(&lines, "pfnet", NET_HOST, "ok", "hostname")?;
    logged(&lines, "pfnet", RESOLV_CONF, "ok", "dns")?;
    Ok(())
}

pub fn network_refused() -> CaseResult {
    // The window disables the four network buttons for a standard account.
    let standard = Account::add("pfnetstd", "standard-pass1", false)?;
    let mut t = launch("network", standard.uid()?)?;
    let tree = t.wait_tree(|tree| network(tree).is_some())?;
    for key in ["use-dhcp", "set-static", "set-dns", "set-hostname"] {
        let b = button(&tree, key);
        if b["enabled"] != false || b["disabled"] != "not-admin" {
            return Err(format!("{key} offered to a standard user: {b}").into());
        }
    }
    t.finish()?;
    // The helper refuses on its own before it checks a password or changes a
    // file, and refuses values outside its rules before anything else.
    let files = [read_optional(INTERFACES)?, read_optional(RESOLV_CONF)?, read_optional(HOSTNAME_FILE)?];
    let name = current_hostname()?;
    let offset = auth_log_len();
    let refused = "bprefs-helper: only administrators can change the network settings";
    for (op, fields) in [
        ("interface", &[&b"x"[..], ETH0.as_bytes(), b"dhcp", b"", b"", b""][..]),
        ("dns", &[&b"x"[..], b"192.0.2.53"][..]),
        ("hostname", &[&b"x"[..], NET_HOST.as_bytes()][..]),
    ] {
        let (code, line) = helper(Some("ua"), op, fields)?;
        if code != 1 || line != refused {
            return Err(format!("{op} as ua: exit {code}: {line}").into());
        }
    }
    for (fields, why) in [
        (&[&b""[..], b"lo", b"dhcp", b"", b"", b""][..], "the loopback interface cannot be changed"),
        (&[&b""[..], ETH0.as_bytes(), b"static", b"192.0.2.17", b"24", b"198.51.100.1"][..], "the gateway must be on the address's network"),
        (&[&b""[..], ETH0.as_bytes(), b"static", b"192.0.2.17\naddress", b"24", b""][..], "the address must be a unicast IPv4 address"),
    ] {
        let (code, line) = helper(None, "interface", fields)?;
        if code != 2 || line != format!("bprefs-helper: malformed request: {why}") {
            return Err(format!("interface {fields:?} as root: exit {code}: {line}").into());
        }
    }
    let after = [read_optional(INTERFACES)?, read_optional(RESOLV_CONF)?, read_optional(HOSTNAME_FILE)?];
    if after != files || current_hostname()? != name {
        return Err("a refused request changed the network settings".into());
    }
    let lines = helper_lines(offset)?;
    logged(&lines, "ua", ETH0, "refused:not-admin", "interface")?;
    logged(&lines, "ua", RESOLV_CONF, "refused:not-admin", "dns")?;
    logged(&lines, "ua", NET_HOST, "refused:not-admin", "hostname")?;
    Ok(())
}

const LOCALTIME: &str = "/etc/localtime";
const DESKTOP_ZONE: &str = "/etc/desktop-zone";
const DESKTOP_SETTINGS: &str = "/etc/bwm.conf";
const ZONEINFO: &str = "/usr/share/zoneinfo";
const SNTP_SERVERS: &str = "/etc/breenix/sntp-servers";
const SERVICES: &str = "/run/breenix/services";
const NTP_STATE: &str = "/run/breenix/ntp-state";
const NTP_CLIENT: &str = "/usr/sbin/ntp_client";
const ZIC: &str = "/usr/sbin/zic";
const TIME_PASS: &str = "time-pass1";
/// The fixture zone the zone case compiles: a fixed offset no real zone uses.
const TEST_ZONE: &str = "Test/Prefs";
const MANUAL_TIME: &str = "2031-05-06 07:08:09";
const TIME_BUTTONS: [&str; 3] = ["set-zone", "network-time", "set-time"];

fn datetime(tree: &Tree) -> Option<&Value> {
    node(tree, "datetime").filter(|v| v["error"].is_null())
}

/// The listed time servers, as the pane lists them.
fn time_servers() -> Result<Vec<String>, String> {
    let text = read_optional(SNTP_SERVERS)?.unwrap_or_default();
    Ok(String::from_utf8_lossy(&text)
        .lines()
        .filter(|l| !l.trim().is_empty() && !l.trim_start().starts_with('#'))
        .flat_map(str::split_whitespace)
        .map(str::to_string)
        .collect())
}

/// The time client's row in init's published state: its state, pid, and starts.
fn ntp_service() -> Result<Option<(String, u64, u64)>, String> {
    let text = std::fs::read_to_string(SERVICES).map_err(|e| format!("{SERVICES}: {e}"))?;
    let Some(line) = text.lines().find(|l| l.starts_with("service ntp ")) else { return Ok(None) };
    let field = |key: &str| line.split(' ').find_map(|w| w.strip_prefix(key)).unwrap_or("").to_string();
    Ok(Some((field("state="), field("pid=").parse().unwrap_or(0), field("starts=").parse().unwrap_or(0))))
}

/// The zone name /etc/localtime gives: without the file, the desktop's zone.
fn system_zone() -> Result<Option<String>, String> {
    match std::fs::read_link(LOCALTIME) {
        Ok(target) => Ok(target.to_string_lossy().strip_prefix(&format!("{ZONEINFO}/")).map(str::to_string)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(match breengel::local_time::session_zone().as_deref() {
            None => Some("UTC".into()),
            Some("EST5EDT,M3.2.0,M11.1.0") => Some("America/New_York".into()),
            Some(_) => None,
        }),
        Err(e) => Err(format!("{LOCALTIME}: {e}")),
    }
}

/// `date` with `args` as the zone the desktop shows reads it.
fn date(args: &[&str]) -> Result<String, String> {
    let out = Command::new("/bin/date").args(args).env_remove("TZ").envs(breengel::local_time::session_zone().map(|zone| ("TZ", zone))).stdin(Stdio::null()).output().map_err(|e| format!("date: {e}"))?;
    if !out.status.success() {
        return Err(format!("date {args:?}: {} {}", out.status, String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn epoch_of(args: &[&str]) -> Result<i64, String> {
    let text = date(args)?;
    text.parse().map_err(|_| format!("date {args:?} printed {text:?}"))
}

/// Ask the helper as root for `op` and require it to succeed.
fn as_root(op: &str, fields: &[&[u8]]) -> Result<(), String> {
    let (code, line) = helper(None, op, fields)?;
    if code != 0 {
        return Err(format!("{op} as root: exit {code}: {line}"));
    }
    Ok(())
}

/// A file that can be a symbolic link, such as /etc/localtime, as a case found it.
enum Found {
    Absent,
    Link(std::path::PathBuf),
    File(Vec<u8>),
}

impl Found {
    fn read(path: &str) -> Result<Found, String> {
        match std::fs::symlink_metadata(path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Found::Absent),
            Err(e) => Err(format!("{path}: {e}")),
            Ok(m) if m.file_type().is_symlink() => std::fs::read_link(path).map(Found::Link).map_err(|e| format!("{path}: {e}")),
            Ok(_) => std::fs::read(path).map(Found::File).map_err(|e| format!("{path}: {e}")),
        }
    }
    fn same(&self, other: &Found) -> bool {
        match (self, other) {
            (Found::Absent, Found::Absent) => true,
            (Found::Link(a), Found::Link(b)) => a == b,
            (Found::File(a), Found::File(b)) => a == b,
            _ => false,
        }
    }
    fn put_back(&self, path: &str) {
        let _ = std::fs::remove_file(path);
        let _ = match self {
            Found::Absent => Ok(()),
            Found::Link(target) => std::os::unix::fs::symlink(target, path),
            Found::File(data) => std::fs::write(path, data),
        };
    }
}

/// The date and time settings as the case found them, put back when it
/// ends: network time on again with the listed servers, the clock moved on
/// from the realtime read at the start by the monotonic time since, the
/// zone, and the fixture zone files removed.
struct TimeBack {
    localtime: Found,
    desktop_zone: Option<Vec<u8>>,
    desktop_settings: Option<Vec<u8>>,
    flag: Option<Vec<u8>>,
    servers_file: Option<Vec<u8>>,
    servers: Vec<String>,
    wall: std::time::SystemTime,
    mono: std::time::Instant,
    network_changed: bool,
    clock_changed: bool,
    zone_files: Vec<&'static str>,
}

impl TimeBack {
    fn save() -> Result<TimeBack, String> {
        Ok(TimeBack {
            localtime: Found::read(LOCALTIME)?,
            desktop_zone: read_optional(DESKTOP_ZONE)?,
            desktop_settings: read_optional(DESKTOP_SETTINGS)?,
            flag: read_optional(crate::network_time::FLAG)?,
            servers_file: read_optional(SNTP_SERVERS)?,
            servers: time_servers()?,
            wall: std::time::SystemTime::now(),
            mono: std::time::Instant::now(),
            network_changed: false,
            clock_changed: false,
            zone_files: Vec::new(),
        })
    }
    /// The realtime now, had the clock not been set.
    fn now(&self) -> Result<std::time::Duration, String> {
        let start = self.wall.duration_since(std::time::UNIX_EPOCH).map_err(|e| e.to_string())?;
        Ok(start + self.mono.elapsed())
    }
    /// Set the clock to the realtime it would read, to the nanosecond: the
    /// suite runner checks that a case leaves CLOCK_REALTIME where it was.
    fn put_clock_back(&mut self) -> Result<(), String> {
        let now = self.now()?;
        tool("/bin/date", &["-s", &format!("@{}.{:09}", now.as_secs(), now.subsec_nanos())])?;
        self.clock_changed = false;
        Ok(())
    }
    /// Network time on again with the servers listed at the start, then
    /// the files as they were.
    fn put_network_back(&mut self) -> Result<(), String> {
        let servers = self.servers.join(" ");
        as_root("network-time", &[b"", b"on", servers.as_bytes()])?;
        restore(crate::network_time::FLAG, &self.flag);
        restore(SNTP_SERVERS, &self.servers_file);
        self.network_changed = false;
        Ok(())
    }
}

impl Drop for TimeBack {
    fn drop(&mut self) {
        if self.clock_changed {
            let _ = self.put_clock_back();
        }
        if self.network_changed {
            let _ = self.put_network_back();
        }
        self.localtime.put_back(LOCALTIME);
        restore(DESKTOP_ZONE, &self.desktop_zone);
        restore(DESKTOP_SETTINGS, &self.desktop_settings);
        for path in self.zone_files.iter().rev() {
            let _ = std::fs::remove_dir_all(path).or_else(|_| std::fs::remove_file(path));
        }
    }
}

pub fn datetime_pane() -> CaseResult {
    let zone = system_zone()?;
    let on = crate::network_time::is_on();
    let servers = time_servers()?;
    let (state, pid, starts) = ntp_service()?.ok_or("init publishes no ntp service")?;
    let day = date(&["+%Y-%m-%d"])?;
    let mut t = launch("datetime", 0)?;
    let tree = t.wait_tree(|tree| {
        datetime(tree).is_some_and(|v| {
            v["zone"]["name"] == libjson::json!(zone) && v["network_time"] == on && v["servers"] == libjson::json!(servers) && v["service"]["state"] == state.as_str()
        })
    })?;
    let d = datetime(&tree).ok_or("date and time pane missing")?;
    if d["service"]["pid"].as_u64() != Some(pid) || d["service"]["starts"].as_u64() != Some(starts) {
        return Err(format!("the pane's time client {} is not init's {state} pid={pid} starts={starts}", d["service"]).into());
    }
    let clock = d["clock"].as_str().unwrap_or("");
    let day_after = date(&["+%Y-%m-%d"])?;
    if !clock.starts_with(&day) && !clock.starts_with(&day_after) {
        return Err(format!("the pane's clock {clock:?} is not today, {day}").into());
    }
    // The time client's synchronizations, as its state file gives them.
    let state_file = read_optional(NTP_STATE)?.map(|s| String::from_utf8_lossy(&s).into_owned());
    match (state_file.as_deref().and_then(|s| s.split_whitespace().nth(3)), d["sync"]["source"].as_str()) {
        (Some(source), Some(shown)) if source == shown && d["sync"]["syncs"].as_u64().is_some_and(|n| n > 0) => {}
        (None, None) => {}
        _ => return Err(format!("the pane's synchronization {} is not {NTP_STATE}'s {state_file:?}", d["sync"]).into()),
    }
    for key in ["set-zone", "network-time"] {
        if button(&tree, key)["enabled"] != true {
            return Err(format!("{key} is not offered to root: {}", button(&tree, key)).into());
        }
    }
    let set_time = button(&tree, "set-time");
    let expected = if on { Value::from("network-time-on") } else { Value::Null };
    if set_time["enabled"] != !on || set_time["disabled"] != expected {
        return Err(format!("set-time with network time {on}: {set_time}").into());
    }
    Ok(t.finish()?)
}

/// Pick `zone` from the open sheet's list of zones.
fn pick_zone(t: &mut App, zone: &str) -> Result<(), String> {
    tab_to(t, "zone")?;
    let tree = t.wait_tree(|tree| node(tree, "sheet").is_some_and(|v| v["pending"] == false))?;
    let field = node(&tree, "sheet").map(|v| v["fields"][0].clone()).unwrap_or(Value::Null);
    let options = field["options"].as_array().ok_or_else(|| format!("the zone is not a list: {field}"))?;
    let place = |name: &Value| options.iter().position(|o| o == name).ok_or_else(|| format!("{name} is not listed: {field}"));
    let (from, to) = (place(&field["text"])?, place(&Value::from(zone))?);
    t.key(SPACE, &[])?;
    // A system lists some 600 zones: start from the end that is nearest.
    let last = options.len() - 1;
    let mut from = from;
    if to.min(last - to) < from.abs_diff(to) {
        let (key, place) = if to < last - to { (HOME, 0) } else { (END, last) };
        t.key(key, &[])?;
        from = place;
    }
    for _ in 0..from.abs_diff(to) {
        t.key(if to > from { DOWN } else { UP }, &[])?;
    }
    t.key(ENTER, &[])?;
    t.wait_tree(|tree| node(tree, "sheet").is_some_and(|v| v["fields"][0]["text"] == zone)).map(drop)
}

/// An administrator turns the 24-hour clock on with one press and no password.
pub fn datetime_hours() -> CaseResult {
    let _back = TimeBack::save()?;
    let admin = Account::add("pfhours", TIME_PASS, true)?;
    let offset = auth_log_len();
    let mut t = launch("datetime", admin.uid()?)?;
    // The window reads the session's settings, and the helper writes the system's: make them one file.
    let session = format!("{}/etc/bwm.conf", t.config_root());
    std::fs::remove_file(&session).and_then(|()| std::os::unix::fs::symlink(DESKTOP_SETTINGS, &session)).map_err(|e| format!("{session}: {e}"))?;
    let shows = |tree: &Tree, on: bool| datetime(tree).is_some_and(|v| {
        v["hours_24"] == on && v["shown"].as_str().is_some_and(|s| s.ends_with('M') != on)
    });
    t.wait_tree(|tree| shows(tree, false))?;
    tab_to(&mut t, "clock-24-hour")?;
    t.key(SPACE, &[])?;
    // The status is the helper's answer; the time shown is what the window then read back.
    t.wait_tree(|tree| tree.root.value["status"] == "24-hour clock is on" && shows(tree, true))?;
    t.finish()?;
    let settings = String::from_utf8_lossy(&read_optional(DESKTOP_SETTINGS)?.unwrap_or_default()).into_owned();
    if !settings.lines().any(|line| line == "clock.24-hour=true") {
        return Err(format!("the 24-hour clock is not in {DESKTOP_SETTINGS}: {settings:?}").into());
    }
    Ok(logged(&helper_lines(offset)?, "pfhours", "24", "ok", "hours")?)
}

/// An open window follows the desktop's appearance, and an administrator changes that with one press and no
/// password.
pub fn appearance() -> CaseResult {
    let _back = TimeBack::save()?;
    let admin = Account::add("pflight", TIME_PASS, true)?;
    let offset = auth_log_len();
    let mut t = launch("appearance", admin.uid()?)?;
    let session = format!("{}/etc/bwm.conf", t.config_root());
    std::fs::remove_file(&session).and_then(|()| std::os::unix::fs::symlink(DESKTOP_SETTINGS, &session)).map_err(|e| format!("{session}: {e}"))?;
    let shows = |tree: &Tree, light: bool| node(tree, "appearance").is_some_and(|v| v["light"] == light);
    t.wait_tree(|tree| shows(tree, false))?;
    // Somebody else's change reaches the window as an event.
    std::fs::write(DESKTOP_SETTINGS, "appearance=light\n").map_err(|e| format!("{DESKTOP_SETTINGS}: {e}"))?;
    t.wait_tree(|tree| shows(tree, true))?;
    tab_to(&mut t, "light-appearance")?;
    t.key(SPACE, &[])?;
    t.wait_tree(|tree| tree.root.value["status"] == "The desktop is dark" && shows(tree, false))?;
    t.finish()?;
    let settings = String::from_utf8_lossy(&read_optional(DESKTOP_SETTINGS)?.unwrap_or_default()).into_owned();
    if settings != "appearance=dark\n" {
        return Err(format!("the dark desktop is not in {DESKTOP_SETTINGS}: {settings:?}").into());
    }
    Ok(logged(&helper_lines(offset)?, "pflight", "dark", "ok", "appearance")?)
}

pub fn datetime_zone() -> CaseResult {
    let mut back = TimeBack::save()?;
    // The case compiles a zone that no image has with zic.
    let test_dir = format!("{ZONEINFO}/Test");
    if Path::new(&test_dir).exists() {
        return Err(format!("{test_dir} already exists").into());
    }
    if !Path::new(ZONEINFO).exists() {
        back.zone_files.push(ZONEINFO);
    }
    back.zone_files.push("/usr/share/zoneinfo/Test");
    std::fs::create_dir_all(&test_dir).map_err(|e| format!("{test_dir}: {e}"))?;
    let source = "/tmp/prefs-zone.zi";
    std::fs::write(source, format!("Zone {TEST_ZONE} 5:30 - PRF\n")).map_err(|e| format!("{source}: {e}"))?;
    let compiled = tool(ZIC, &["-d", ZONEINFO, source]);
    let _ = std::fs::remove_file(source);
    compiled?;

    let admin = Account::add("pfzone", TIME_PASS, true)?;
    let offset = auth_log_len();
    let mut t = launch("datetime", admin.uid()?)?;
    t.wait_tree(|tree| datetime(tree).is_some() && button(tree, "set-zone")["enabled"] == true)?;
    open(&mut t, "set-zone")?;
    pick_zone(&mut t, TEST_ZONE)?;
    change(&mut t, &["", TIME_PASS], false, &format!("Time zone set to {TEST_ZONE}"))?;
    t.wait_tree(|tree| datetime(tree).is_some_and(|v| v["zone"]["name"] == TEST_ZONE && v["clock"].as_str().is_some_and(|c| c.ends_with(" PRF +0530"))))?;
    let link = std::fs::read_link(LOCALTIME).map_err(|e| format!("{LOCALTIME}: {e}"))?;
    if link != Path::new(ZONEINFO).join(TEST_ZONE) {
        return Err(format!("{LOCALTIME} links to {}", link.display()).into());
    }
    let shown = date(&["+%Z%z"])?;
    if shown != "PRF+0530" {
        return Err(format!("date prints {shown:?} in {TEST_ZONE}").into());
    }

    open(&mut t, "set-zone")?;
    pick_zone(&mut t, "UTC")?;
    change(&mut t, &["", TIME_PASS], false, "Time zone set to UTC")?;
    t.wait_tree(|tree| datetime(tree).is_some_and(|v| v["zone"]["name"] == "UTC"))?;
    if Path::new(LOCALTIME).symlink_metadata().is_ok() || date(&["+%Z%z"])? != "UTC+0000" {
        return Err(format!("UTC left {LOCALTIME} or date in another zone").into());
    }
    if read_optional(DESKTOP_ZONE)?.as_deref() != Some(b"UTC\n") {
        return Err(format!("UTC left the desktop's zone in {DESKTOP_ZONE}").into());
    }
    t.finish()?;

    // A zone that is not there, leaves the zone directory, or is not
    // compiled is refused, and /etc/localtime stays as it was.
    let outside = format!("{test_dir}/Outside");
    std::os::unix::fs::symlink("/etc/shadow", &outside).map_err(|e| format!("{outside}: {e}"))?;
    let text = format!("{test_dir}/Text");
    std::fs::write(&text, "not a zone\n").map_err(|e| format!("{text}: {e}"))?;
    let before = Found::read(LOCALTIME)?;
    for (name, why) in [
        ("Test/Missing", "no such time zone: Test/Missing"),
        ("Test/Outside", "no such time zone: Test/Outside"),
        ("Test/Text", "Test/Text is not a compiled time zone"),
    ] {
        let (code, line) = helper(None, "zone", &[b"", name.as_bytes()])?;
        if code != 1 || line != format!("bprefs-helper: {why}") {
            return Err(format!("zone {name} as root: exit {code}: {line}").into());
        }
    }
    if !Found::read(LOCALTIME)?.same(&before) {
        return Err(format!("a refused zone changed {LOCALTIME}").into());
    }
    let lines = helper_lines(offset)?;
    logged(&lines, "pfzone", TEST_ZONE, "ok", "zone")?;
    logged(&lines, "pfzone", "UTC", "ok", "zone")?;
    Ok(())
}

pub fn network_time() -> CaseResult {
    let mut back = TimeBack::save()?;
    if !crate::network_time::is_on() {
        return Err(format!("network time is off at the start: {:?}", back.flag).into());
    }
    let (_, _, starts) = ntp_service()?.ok_or("init publishes no ntp service")?;
    let admin = Account::add("pftime", TIME_PASS, true)?;
    let offset = auth_log_len();
    let mut t = launch("datetime", admin.uid()?)?;
    t.wait_tree(|tree| datetime(tree).is_some_and(|v| v["network_time"] == true) && button(tree, "network-time")["enabled"] == true)?;

    // Off: the flag says so, init stops the client, and the client run by
    // hand declines to synchronize.
    open(&mut t, "network-time")?;
    back.network_changed = true;
    change(&mut t, &[TIME_PASS], false, "Network time is off")?;
    t.wait_tree(|tree| datetime(tree).is_some_and(|v| v["network_time"] == false && v["service"]["state"] == "stopped"))?;
    if read_optional(crate::network_time::FLAG)? != Some(b"off\n".to_vec()) {
        return Err("the network time flag does not say off".into());
    }
    let state = read_optional(NTP_STATE)?;
    let out = Command::new(NTP_CLIENT).arg("--once").stdin(Stdio::null()).output().map_err(|e| format!("{NTP_CLIENT}: {e}"))?;
    let said = String::from_utf8_lossy(&out.stdout).into_owned();
    let declined = format!("[ntp] network time is off in {}; not synchronizing", crate::network_time::FLAG);
    if !out.status.success() || !said.lines().any(|l| l == declined) || read_optional(NTP_STATE)? != state {
        return Err(format!("ntp_client --once with network time off: {} {said:?}", out.status).into());
    }

    // On, with one more server: the servers file lists them, and init
    // starts the client again.
    let extra = "192.0.2.123";
    let mut wanted = back.servers.clone();
    wanted.push(extra.into());
    open(&mut t, "network-time")?;
    let tree = t.wait_tree(|tree| node(tree, "sheet").is_some())?;
    let prefilled = node(&tree, "sheet").map(|s| s["fields"][0]["text"].clone()).unwrap_or(Value::Null);
    if prefilled != back.servers.join(" ").as_str() {
        return Err(format!("the servers field holds {prefilled}, not {:?}", back.servers).into());
    }
    change(&mut t, &[&wanted.join(" "), TIME_PASS], false, "Network time is on")?;
    let tree = t.wait_tree(|tree| {
        datetime(tree).is_some_and(|v| v["network_time"] == true && v["servers"] == libjson::json!(wanted) && v["service"]["starts"].as_u64().is_some_and(|n| n > starts))
    })?;
    let service = datetime(&tree).map(|v| v["service"].clone()).unwrap_or(Value::Null);
    if !matches!(service["state"].as_str(), Some("running" | "waiting" | "backoff")) {
        return Err(format!("the client after Turn On: {service}").into());
    }
    if read_optional(crate::network_time::FLAG)? != Some(b"on\n".to_vec()) || time_servers()? != wanted {
        return Err(format!("after Turn On the flag is {:?} and the servers {:?}", read_optional(crate::network_time::FLAG)?, time_servers()?).into());
    }
    t.finish()?;
    back.put_network_back()?;

    let lines = helper_lines(offset)?;
    logged(&lines, "pftime", "off", "ok", "network-time")?;
    logged(&lines, "pftime", "on", "ok", "network-time")?;
    Ok(())
}

pub fn manual_time() -> CaseResult {
    let mut back = TimeBack::save()?;
    let admin = Account::add("pfclock", TIME_PASS, true)?;
    let offset = auth_log_len();
    let target = MANUAL_TIME.replace(' ', "T");
    let mut t = launch("datetime", admin.uid()?)?;
    // While network time is on, the window does not offer a manual time
    // and the helper refuses one, even to root.
    let tree = t.wait_tree(|tree| datetime(tree).is_some_and(|v| v["network_time"] == true) && button(tree, "network-time")["enabled"] == true)?;
    let set_time = button(&tree, "set-time");
    if set_time["enabled"] != false || set_time["disabled"] != "network-time-on" {
        return Err(format!("set-time offered while network time is on: {set_time}").into());
    }
    let (code, line) = helper(None, "time", &[b"", MANUAL_TIME.as_bytes()])?;
    if code != 1 || line != "bprefs-helper: turn network time off before setting the time" {
        return Err(format!("time as root with network time on: exit {code}: {line}").into());
    }

    open(&mut t, "network-time")?;
    back.network_changed = true;
    change(&mut t, &[TIME_PASS], false, "Network time is off")?;
    t.wait_tree(|tree| button(tree, "set-time")["enabled"] == true)?;
    let expected = epoch_of(&["-d", MANUAL_TIME, "+%s"])?;
    open(&mut t, "set-time")?;
    back.clock_changed = true;
    change(&mut t, &[MANUAL_TIME, TIME_PASS], false, "Date and time set")?;
    let now = epoch_of(&["+%s"])?;
    if !(expected..=expected + 30).contains(&now) {
        return Err(format!("the clock reads {now}, not {MANUAL_TIME} ({expected})").into());
    }
    t.wait_tree(|tree| datetime(tree).is_some_and(|v| v["clock"].as_str().is_some_and(|c| c.starts_with("2031-05-06 "))))?;
    t.finish()?;
    back.put_clock_back()?;
    back.put_network_back()?;
    let real = back.now()?.as_secs() as i64;
    let now = epoch_of(&["+%s"])?;
    if (now - real).abs() > 5 {
        return Err(format!("the clock came back to {now}, not {real}").into());
    }

    let lines = helper_lines(offset)?;
    logged(&lines, "root", &target, "refused:network-time-on", "time")?;
    logged(&lines, "pfclock", &target, "ok", "time")?;
    Ok(())
}

pub fn datetime_refused() -> CaseResult {
    // The window disables the three buttons for a standard account.
    let standard = Account::add("pftimestd", "standard-pass1", false)?;
    let mut t = launch("datetime", standard.uid()?)?;
    let tree = t.wait_tree(|tree| datetime(tree).is_some())?;
    for key in TIME_BUTTONS {
        let b = button(&tree, key);
        if b["enabled"] != false || b["disabled"] != "not-admin" || b["why"] != "only administrators can change the date and time" {
            return Err(format!("{key} offered to a standard user: {b}").into());
        }
    }
    t.finish()?;
    // The helper refuses on its own before it checks a password or changes
    // anything, and refuses values outside its rules before anything else.
    let files = (Found::read(LOCALTIME)?, read_optional(crate::network_time::FLAG)?, read_optional(SNTP_SERVERS)?);
    let service = ntp_service()?.map(|(state, pid, _)| (state, pid));
    let offset = auth_log_len();
    let refused = "bprefs-helper: only administrators can change the date and time";
    for (op, fields) in [
        ("zone", &[&b"x"[..], b"UTC"][..]),
        ("network-time", &[&b"x"[..], b"off", b""][..]),
        ("time", &[&b"x"[..], MANUAL_TIME.as_bytes()][..]),
    ] {
        let (code, line) = helper(Some("ua"), op, fields)?;
        if code != 1 || line != refused {
            return Err(format!("{op} as ua: exit {code}: {line}").into());
        }
    }
    for (op, fields, why) in [
        ("zone", &[&b""[..], b"../etc/shadow"][..], "a time zone is a name under /usr/share/zoneinfo, such as Europe/Paris, or UTC"),
        ("network-time", &[&b""[..], b"off", b"time.example"][..], "turning network time off takes no servers"),
        ("network-time", &[&b""[..], b"on", b"time_server.example"][..], "a time server is a host name or an IPv4 address"),
        ("time", &[&b""[..], b"2031-02-29 07:08:09"][..], "enter the date and time as YYYY-MM-DD HH:MM:SS, in the years 2000 to 2099"),
    ] {
        let (code, line) = helper(None, op, fields)?;
        if code != 2 || line != format!("bprefs-helper: malformed request: {why}") {
            return Err(format!("{op} {fields:?} as root: exit {code}: {line}").into());
        }
    }
    let after = (Found::read(LOCALTIME)?, read_optional(crate::network_time::FLAG)?, read_optional(SNTP_SERVERS)?);
    if !after.0.same(&files.0) || after.1 != files.1 || after.2 != files.2 || ntp_service()?.map(|(state, pid, _)| (state, pid)) != service {
        return Err("a refused request changed the date and time settings".into());
    }
    let lines = helper_lines(offset)?;
    logged(&lines, "ua", "UTC", "refused:not-admin", "zone")?;
    logged(&lines, "ua", "off", "refused:not-admin", "network-time")?;
    logged(&lines, "ua", &MANUAL_TIME.replace(' ', "T"), "refused:not-admin", "time")?;
    Ok(())
}
