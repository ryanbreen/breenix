use breenix_suite::suite::CaseResult;
use libuitest::App;
use libjson::json;

fn run<const N: usize>(name: &str, lines: [&str; N], red: bool, cursor: [usize; 2]) -> CaseResult {
    let mut t = App::launch(&[b"/usr/bin/bterm"], "Terminal")?;
    t.type_line(&format!("/usr/libexec/breenix/vt-script_test {name}"))?;
    // One wait, from the command to the whole screen, so a mismatch reports the grid it saw.
    let start = libbreenix::time::now_monotonic().map_err(|e| e.to_string())?.as_nanos();
    let mut seen = libjson::Value::Null;
    loop {
    let result = t.expect_node("grid", |v| {
        seen = v.clone();
        let expected_runs = if red { json!([{"start":6,"end":9,"fg":[224,91,91],"bg":[30,30,40],"bold":false,"underline":false,"inverse":false}]) } else { json!([]) };
        v["cursor"] == json!(cursor) && v["alt"] == false && v["scrollback"] == 0 && v["offset"] == 0
            && (0..N).all(|y| v["lines"][y] == lines[y] && v["runs"][y] == if y == 0 { expected_runs.clone() } else { json!([]) })
            && v["lines"].as_array().is_some_and(|rows| rows.iter().skip(N).all(|row| row == ""))
            && v["runs"].as_array().is_some_and(|rows| rows.iter().skip(N).all(|row| row == &json!([])))
    });
    if result.is_ok() { break; }
    // Below the runner's 10 s case limit, so a mismatch is reported with the grid it saw. The
    // runner keeps 160 bytes of a message: the deciding fields come first.
    if libbreenix::time::now_monotonic().map_err(|e| e.to_string())?.as_nanos().saturating_sub(start) >= 7_000_000_000 {
        if seen.is_null() { return Err(result.unwrap_err().into()); }
        let rows: Vec<_> = seen["lines"].as_array().into_iter().flatten().take(N + 1).filter_map(|row| row.as_str()).collect();
        return Err(format!("grid cursor={} scrollback={} offset={} alt={} rows={rows:?} runs0={}",
            seen["cursor"], seen["scrollback"], seen["offset"], seen["alt"], seen["runs"][0]).into());
    }
    libbreenix::time::sleep_ms(10).map_err(|e| e.to_string())?;
    }
    Ok(t.finish()?)
}
pub fn vt_screen() -> CaseResult { run("vt-screen", ["Hello red!", "moved", "", ""], true, [5, 1]) }
pub fn scroll_region() -> CaseResult { run("scroll-region", ["top", "inserted", "two", "", "bottom"], false, [0, 0]) }
pub fn alt_screen() -> CaseResult { run("alt-screen", ["main restored", "", "", ""], false, [13, 0]) }
// bterm's terminal is wide-cell: 界 takes two columns (libvt's vt_scripts host test).
pub fn utf8() -> CaseResult { run("utf8", ["Aé界�B", "", "", ""], false, [6, 0]) }

pub fn keys() -> CaseResult {
    use libuitest::input::Modifier;
    let mut t = App::launch(&[b"/usr/bin/bterm"], "Terminal")?;
    t.type_line("/usr/libexec/breenix/vt-script_test --keys")?;
    t.expect_text("KEYS READY")?;
    for (key, expected) in [
        (103, "1b5b41"), (108, "1b5b42"), (106, "1b5b43"), (105, "1b5b44"),
        (102, "1b5b48"), (107, "1b5b46"), (111, "1b5b337e"), (104, "1b5b357e"),
        (109, "1b5b367e"), (59, "1b4f50"), (60, "1b4f51"), (61, "1b4f52"),
        (62, "1b4f53"), (14, "7f"),
    ] {
        t.key(key, &[])?;
        t.expect_text(expected)?;
    }
    t.key(30, &[Modifier::Ctrl])?;
    t.expect_text("01")?;
    t.expect_text("APPLICATION READY")?;
    for (key, expected) in [(103, "1b4f41"), (108, "1b4f42"), (106, "1b4f43"),
        (105, "1b4f44"), (102, "1b4f48"), (107, "1b4f46")] {
        t.key(key, &[])?;
        t.expect_text(expected)?;
    }
    // The number pad: 8 with Num Lock, and 5 and Enter without it.
    t.key(72, &[])?;
    t.expect_text("38")?;
    t.key(69, &[])?;
    for (key, expected) in [(76, "1b4f45"), (96, "1b4f4d")] {
        t.key(key, &[])?;
        t.expect_text(expected)?;
    }
    t.key(69, &[])?;
    // Insert, F12, Control with an arrow, and Shift with Tab.
    for (key, held, expected) in [(110, None, "1b5b327e"), (88, None, "1b5b32347e"),
        (106, Some(Modifier::Ctrl), "1b5b313b3543"), (15, Some(Modifier::Shift), "1b5b5a")] {
        t.key(key, held.as_slice())?;
        t.expect_text(expected)?;
    }
    // A program that asks for the mouse gets a press and a release in the third column of the second row.
    t.expect_text("MOUSE READY")?;
    let cell = t.tree()?.root.value["cell"].clone();
    let [x, y, w, h] = ["x", "y", "w", "h"].map(|key| cell[key].as_i64().unwrap_or(0) as i32);
    t.drag("grid", (x + 2 * w + w / 2, y + h + h / 2), &[(1, 0)])?;
    t.expect_text("1b5b3c303b333b324d")?;
    t.expect_text("1b5b3c303b333b326d")?;
    Ok(t.finish()?)
}
