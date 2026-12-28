use breenix_suite::suite::CaseResult;
use libuitest::App;

pub fn command_output() -> CaseResult {
    let mut t = App::launch(&[b"/usr/bin/bterm"], "Terminal")?;
    t.type_line("echo hello")?;
    t.expect_text("hello")?;
    Ok(t.finish()?)
}

pub fn prompt() -> CaseResult {
    let mut t = App::launch(&[b"/usr/bin/bterm"], "Terminal")?;
    t.expect_text("bsh />")?;
    Ok(t.finish()?)
}

pub fn exit_status() -> CaseResult {
    let mut t = App::launch(&[b"/usr/bin/bterm"], "Terminal")?;
    t.type_line("exec('false').exitCode")?;
    t.expect_text("1")?;
    t.type_line("exec('true').exitCode")?;
    t.expect_text("0")?;
    Ok(t.finish()?)
}

pub fn ctrl_c() -> CaseResult {
    use libuitest::input::Modifier;
    let mut t = App::launch(&[b"/usr/bin/bterm"], "Terminal")?;
    t.expect_text("bsh />")?;
    t.type_line("cat")?;
    t.type_line("interrupt-ready")?;
    // Wait for both the line discipline's echo and cat's copy before interrupting.
    let start = libbreenix::time::now_monotonic().map_err(|e| e.to_string())?.as_nanos();
    loop {
        if t.expect_node("grid", |v| v["lines"].as_array().is_some_and(|lines|
            lines.iter().filter(|line| line.as_str() == Some("interrupt-ready")).count() >= 2)).is_ok() { break; }
        if libbreenix::time::now_monotonic().map_err(|e| e.to_string())?.as_nanos().saturating_sub(start) >= 10_000_000_000 {
            return Err("cat did not echo its input".into());
        }
        libbreenix::time::sleep_ms(10).map_err(|e| e.to_string())?;
    }
    t.key(46, &[Modifier::Ctrl])?;
    t.type_line("echo interrupt-done")?;
    t.expect_text("interrupt-done")?;
    Ok(t.finish()?)
}

pub fn exec_tab() -> CaseResult {
    let mut t = App::launch(&[b"/usr/bin/bterm", b"-e", b"/bin/echo", b"exec-output"], "Terminal")?;
    t.expect_text("exec-output")?;
    t.expect_text("[exited 0]")?;
    Ok(t.finish()?)
}


fn until(label: &str, mut ready: impl FnMut() -> Result<bool, String>) -> Result<(), String> {
    use breenix_suite::suite::control::{Wait, Watchdog};
    let watchdog = Watchdog::new(Wait::AppOutput)?;
    loop {
        if libbreenix::time::now_monotonic().map_err(|e| e.to_string())?.as_nanos() >= i128::from(watchdog.deadline_ns()) {
            return Err(format!("{label}: hang watchdog"));
        }
        if ready()? { return Ok(()); }
        libbreenix::time::sleep_ms(10).map_err(|e| e.to_string())?;
    }
}

fn grid(t: &mut App) -> Result<libjson::Value, String> {
    Ok(t.tree()?.root.value)
}

fn expect_tab(t: &mut App, active: u64, count: u64) -> Result<(), String> {
    until("terminal tab state", || {
        let v = grid(t)?;
        Ok(v["active_tab"] == active && v["tab_count"] == count)
    })
}

fn has_line(v: &libjson::Value, text: &str) -> bool {
    v["lines"].as_array().is_some_and(|lines| lines.iter().any(|line| line == text))
}

/// The session that `vt-script_test` printed in the tab in front.
fn shown_session(t: &mut App) -> Result<i32, String> {
    let mut session = None;
    until("session id", || {
        let v = grid(t)?;
        session = v["lines"].as_array().and_then(|lines| lines.iter().filter_map(|v| v.as_str())
            .find_map(|line| line.strip_prefix("SESSION ").and_then(|pid| pid.parse::<i32>().ok())));
        Ok(session.is_some())
    })?;
    let session = session.ok_or("missing session")?;
    if session <= 1 { return Err("invalid tab session id".into()); }
    libbreenix::signal::kill(-session, 0).map_err(|e| e.to_string())?;
    Ok(session)
}

fn session_ends(session: i32) -> Result<(), String> {
    until("closed tab group gone and its program reaped", || {
        Ok(matches!(libbreenix::signal::kill(-session, 0),
            Err(libbreenix::error::Error::Os(libbreenix::errno::Errno::ESRCH)))
            && !std::path::Path::new(&format!("/proc/{session}/stat")).exists())
    })
}

pub fn tabs() -> CaseResult {
    use libuitest::input::Modifier;
    // The window goes on while a program that ignores the hangup outlives its tab.
    let mut t = App::launch(&[b"/usr/bin/bterm", b"-e", b"/usr/libexec/breenix/vt-script_test", b"--deaf"], "Terminal")?;
    let deaf = shown_session(&mut t)?;
    t.key(20, &[Modifier::Super])?;
    expect_tab(&mut t, 1, 2)?;
    t.expect_text("bsh />")?;
    t.key(15, &[Modifier::Ctrl])?;
    expect_tab(&mut t, 0, 2)?;
    t.key(17, &[Modifier::Super])?;
    expect_tab(&mut t, 0, 1)?;
    t.type_line("echo one")?;
    t.expect_text("one")?;
    libbreenix::signal::kill(-deaf, libbreenix::signal::SIGKILL)
        .map_err(|e| format!("the program did not outlive its tab: {e}"))?;
    session_ends(deaf)?;
    t.key(20, &[Modifier::Super])?;
    expect_tab(&mut t, 1, 2)?;
    t.expect_text("bsh />")?;
    t.type_line("echo two")?;
    t.expect_text("two")?;
    t.expect_node("grid", |v| !has_line(v, "one"))?;
    t.type_line("/usr/libexec/breenix/vt-script_test --session")?;
    let session = shown_session(&mut t)?;
    t.key(17, &[Modifier::Super])?;
    expect_tab(&mut t, 0, 1)?;
    t.expect_text("one")?;
    t.expect_node("grid", |v| !has_line(v, "two"))?;
    session_ends(session)?;
    // A shell that exits closes its tab the way Command W does.
    t.key(20, &[Modifier::Super])?;
    expect_tab(&mut t, 1, 2)?;
    t.expect_text("bsh />")?;
    t.type_line("exit")?;
    expect_tab(&mut t, 0, 1)?;
    t.expect_text("one")?;
    Ok(t.finish()?)
}

pub fn resize() -> CaseResult {
    use libuitest::input::Modifier;
    let mut t = App::launch(&[b"/usr/bin/bterm"], "Terminal")?;
    t.type_line("echo first-survives")?;
    t.expect_text("first-survives")?;
    let before = grid(&mut t)?;
    t.key(20, &[Modifier::Super])?;
    expect_tab(&mut t, 1, 2)?;
    t.expect_text("bsh />")?;
    t.type_line("echo second-survives")?;
    t.expect_text("second-survives")?;
    // App::resize drags the right and bottom edges with relative mouse motion.
    let mut windows = vec![libbreenix::window::abi::WinInfo::default(); 256];
    let count = libbreenix::window::list(&mut windows).map_err(|e| e.to_string())?;
    let window = windows.get(..count).ok_or("window list overflow")?.iter()
        .find(|w| w.id == t.window()).ok_or("terminal window missing")?;
    let scale = libbreenix::gpu::current_mode().map_err(|e| e.to_string())?.scale;
    t.resize(window.width + 80 * scale, window.height + 60 * scale)?;
    until("resized terminal grid", || {
        let v = grid(&mut t)?;
        Ok(v["cols"].as_u64() > before["cols"].as_u64() && v["rows"].as_u64() > before["rows"].as_u64())
    })?;
    let after = grid(&mut t)?;
    let size = format!("{} {}", after["rows"], after["cols"]);
    t.type_line("/usr/libexec/breenix/vt-script_test --size")?;
    t.expect_text(&size)?;
    t.expect_text("second-survives")?;
    t.key(17, &[Modifier::Super])?;
    expect_tab(&mut t, 0, 1)?;
    t.expect_node("grid", |v| v["cols"] == after["cols"] && v["rows"] == after["rows"])?;
    t.type_line("/usr/libexec/breenix/vt-script_test --size")?;
    t.expect_text(&size)?;
    t.expect_text("first-survives")?;
    Ok(t.finish()?)
}

pub fn scrollback() -> CaseResult {
    use libuitest::input::Modifier;
    let mut t = App::launch(&[b"/usr/bin/bterm"], "Terminal")?;
    t.expect_text("bsh />")?;
    let rows = grid(&mut t)?["rows"].as_u64().ok_or("missing rows")?;
    if !(2..=200).contains(&rows) { return Err("unexpected terminal height for scrollback".into()); }
    // Include the final prompt row so page-sized steps can put line 1 exactly at the top.
    let padding = (rows - 201 % rows) % rows;
    t.type_line(&format!("for(let i=1;i<=200;i++)print(i);for(let i=0;i<{padding};i++)print('');undefined"))?;
    until("numbered output complete", || {
        let v = grid(&mut t)?;
        Ok(v["scrollback"].as_u64().is_some_and(|n| n >= 201 - rows)
            && has_line(&v, "bsh />"))
    })?;
    for _ in 0..(1000 / rows + 2) {
        let v = grid(&mut t)?;
        if v["lines"][0] == "1" { return Ok(t.finish()?); }
        t.key(104, &[Modifier::Shift])?;
    }
    Err("scrollback did not show line 1 at the top".into())
}

pub fn paste() -> CaseResult {
    use libuitest::input::Modifier;
    let mut t = App::launch(&[b"/usr/bin/bterm"], "Terminal")?;
    t.expect_text("bsh />")?;
    t.type_line("/usr/libexec/breenix/clip-set_test 'echo pasted'")?;
    t.expect_text("CLIPBOARD SET")?;
    t.key(47, &[Modifier::Super])?;
    t.key(28, &[])?;
    t.expect_text("pasted")?;
    Ok(t.finish()?)
}
