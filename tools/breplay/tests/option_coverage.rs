use std::{env, fs, process::Command};

#[test]
fn numeric_forms_exclude_modern_counts() {
    let head = option_map("head");
    assert!(head.contains(r#""first":["@-NUM"]"#), "{head}");
    assert!(head.contains(r#""minus":["-n"]"#), "{head}");
    let tail = option_map("tail");
    assert!(tail.contains(r#""numeric-start":["@+NUM"]"#), "{tail}");
    assert!(tail.contains(r#""start":["-n"]"#), "{tail}");
}

#[test]
fn name_defaults_need_a_witness_without_an_override() {
    assert!(option_map("egrep").contains(r#""mode":["-n","@default-E"]"#));
    assert!(option_map("bracket").contains(r#""true":["=","@closing-bracket"]"#));
    let vdir = option_map("vdir");
    assert!(vdir.contains(r#""defaults":["@default-lb"]"#), "{vdir}");
    assert!(vdir.contains(r#""empty":[]"#), "{vdir}");
    assert!(vdir.contains(r#""long":["-G","-g"]"#), "{vdir}");
}

#[test]
fn a_failure_credits_only_its_reviewed_option() {
    for (program, evidence) in [
        ("getopt", r#""name":["-n"]"#),
        ("getopt", r#""quiet":[]"#),
        ("install", r#""group-denied":["-g"]"#),
        ("install", r#""owner":[]"#),
        ("install", r#""owner-denied":["-o"]"#),
        ("readlink", r#""missing":[]"#),
        ("realpath", r#""existing":["-e"]"#),
        ("readlink", r#""silent":["-s"]"#),
    ] {
        let map = option_map(program);
        assert!(map.contains(evidence), "{program} {map}");
    }
}

#[test]
fn a_shell_setting_without_an_effect_earns_no_credit() {
    let map = option_map("psh");
    assert!(map.contains(r#""accepted-settings":["-c"]"#), "{map}");
    assert!(map.contains(r#""ignoreeof":["-i","@ignoreeof"]"#), "{map}");
    for evidence in [
        r#""terminal-notify":["-b","-i"]"#,
        r#""vi-history":["-i","@nolog","@vi"]"#,
        r#""trap-usage":["-c"]"#,
        r#""trap-option":["-c","@trap"]"#,
        r#""jobs-errors":["-c"]"#,
        r#""jobs-option":["-c","-m","@job-control"]"#,
        r#""conditional":[]"#,
        r#""conditional-option":["-c","@conditional"]"#,
        r#""hash-option":["-c","-h"]"#,
    ] {
        assert!(map.contains(evidence), "{evidence} {map}");
    }
    for name in ["-h", "@conditional"] {
        assert_eq!(
            map.matches(&format!("\"{name}\"")).count(),
            1,
            "{name} {map}"
        );
    }
}

#[test]
fn usage_forms_require_actions() {
    let editor = option_map("vi");
    assert!(editor.contains(r#""edit":["@editing","@file","@substitution","@write-quit"]"#));
    assert!(editor.contains("@visual"));
    let arch = option_map("arch");
    assert!(arch.contains(r#""default":["@no-args"]"#) && arch.contains(r#""extra":[]"#));
    let nohup = option_map("nohup");
    assert!(nohup.contains(r#""append":["@command","@nohup.out"]"#));
    assert!(nohup.contains(r#""terminal":["@command"]"#));
    assert!(option_map("yes").contains(r#""multiple-strings":["@strings"]"#));
    assert!(!option_map("yes").contains(r#""default-y":["@strings"]"#));
    assert!(option_map("sed").contains("@addresses"));
    assert!(option_map("sed").contains("@script-commands"));
}

#[test]
fn option_map_respects_clusters_values_aliases_and_raw_bytes() {
    let dir = env::temp_dir().join(format!("option-map-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    fs::create_dir(dir.join("golden")).unwrap();
    for case in ["group", "value", "alias"] {
        fs::write(dir.join(format!("golden/{case}.status")), "0\n").unwrap();
    }
    fs::write(
        dir.join("manifest.json"),
        r#"{
        "format":1,"program":"head","binary":"head","cases":[
        {"id":"group","source":"manual","argv":["-qn2","--lines=4","--","-v"]},
        {"id":"value","source":"manual","argv":["--bytes","-v",{"hex":"2d6eff"}]},
        {"id":"alias","source":"manual","argv":["--quiet","-q","-n","--","-v"]}]}"#,
    )
    .unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_breplay"))
        .arg("--option-map")
        .arg(&dir)
        .output()
        .unwrap();
    fs::remove_dir_all(dir).unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8(result.stderr).unwrap()
    );
    assert_eq!(
        String::from_utf8(result.stdout).unwrap().trim(),
        r#"{"alias":["-n","-q","-v"],"group":["-n","-q"],"value":["-c","-n"]}"#
    );
}

#[test]
fn option_map_takes_a_host_repositorys_rows_on_stdin() {
    // A repository that builds commands of its own (Breenix's init, setconsole, and
    // setlogcons) keeps their rows itself and hands them over with --extra-rows. The
    // operand forms follow the row that declares them, not a list of program names.
    use std::io::Write;
    let dir = env::temp_dir().join(format!("option-map-rows-{}", std::process::id()));
    fs::create_dir_all(dir.join("golden")).unwrap();
    for case in ["level", "select", "bad"] {
        let status = if case == "bad" { "1\n" } else { "0\n" };
        fs::write(dir.join(format!("golden/{case}.status")), status).unwrap();
    }
    fs::write(
        dir.join("manifest.json"),
        r#"{
        "format":1,"program":"fixture-console","binary":"fixture-console","cases":[
        {"id":"level","source":"manual","argv":["q"]},
        {"id":"select","source":"manual","argv":["-C","{other}","7"]},
        {"id":"bad","source":"manual","argv":["-r","x"]}]}"#,
    )
    .unwrap();
    let rows = "#witness\tfixture-console\t-r\tbad\t-r\tx\n\
                fixture-console\t@vt\t-C:,--console: -r,--reset @level @vt @device\n";
    let run = |extra: bool| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_breplay"));
        command.arg("--option-map");
        if extra {
            command.arg("--extra-rows");
        }
        let mut child = command
            .arg(&dir)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(rows.as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    };
    let without = run(false);
    let with = run(true);
    fs::remove_dir_all(dir).unwrap();
    assert!(!without.status.success());
    assert!(String::from_utf8_lossy(&without.stderr).contains("no option inventory"));
    assert!(
        with.status.success(),
        "{}",
        String::from_utf8_lossy(&with.stderr)
    );
    assert_eq!(
        String::from_utf8(with.stdout).unwrap().trim(),
        r#"{"bad":["-r"],"level":["@device","@level"],"select":["-C","@device","@vt"]}"#
    );
}

#[test]
fn echo_operands_do_not_count_as_switches() {
    let result = Command::new(env!("CARGO_BIN_EXE_breplay"))
        .args(["--option-map", "../../userland/echo/suite"])
        .output()
        .unwrap();
    assert!(result.status.success());
    let map = String::from_utf8(result.stdout).unwrap();
    for id in ["literal", "invalid", "posix", "raw-bytes"] {
        assert!(map.contains(&format!("\"{id}\":[]")), "{map}");
    }
    assert!(map.contains(r#""group":["-E","-e","-n"]"#));
}

#[test]
fn documented_stops_are_evidence() {
    let timeout = option_map("timeout");
    assert!(timeout.contains(r#""foreground":["-f"]"#), "{timeout}");
    assert!(timeout.contains(r#""kill-after":["-f","-k"]"#), "{timeout}");
    // The wrapped false exits 1, which does not show an option's effect.
    assert!(timeout.contains(r#""status":[]"#), "{timeout}");
    assert!(option_map("watch").contains(r#""error":["-b","-e","-t"]"#));
}

#[test]
fn only_the_query_that_answered_counts() {
    for host in [&[][..], &["linux"], &["macos"], &["freebsd"]] {
        let map = host_map("hostname", host);
        // -Is prints the short name, and -V returns before any lookup.
        assert!(map.contains(r#""addresses-short":["-s"]"#), "{map}");
        assert!(map.contains(r#""names-version":[]"#), "{map}");
    }
}

#[test]
fn interface_queries_count_on_guest_and_hosts() {
    let guest = option_map("hostname");
    assert!(guest.contains(r#""addresses":["-I"]"#), "{guest}");
    assert_eq!(host_map("hostname", &["breenix"]), guest);
    for host in ["linux", "macos", "freebsd"] {
        let map = host_map("hostname", &[host]);
        assert!(map.contains(r#""addresses":["-I"]"#), "{map}");
        // The last query wins, so -A had no effect here.
        assert!(map.contains(r#""names-addresses":["-I"]"#), "{map}");
    }
}

fn option_map(program: &str) -> String {
    host_map(program, &[])
}

fn host_map(program: &str, host: &[&str]) -> String {
    let result = Command::new(env!("CARGO_BIN_EXE_breplay"))
        .arg("--option-map")
        .arg(format!("../../userland/{program}/suite"))
        .args(host)
        .output()
        .unwrap();
    assert!(result.status.success());
    String::from_utf8(result.stdout).unwrap()
}

#[test]
fn a_lone_h_of_sudo_is_help() {
    let map = option_map("sudo");
    assert!(map.contains(r#""help-short":["--help"]"#), "{map}");
    assert!(map.contains(r#""host-lists":[]"#), "{map}");
}

#[test]
fn usage_errors_do_not_exercise_options_but_differences_do() {
    for (program, case) in [
        ("mktemp", "short"),
        ("tput", "unknown"),
        ("df", "conflict"),
        ("bracket", "missing"),
    ] {
        let map = option_map(program);
        assert!(map.contains(&format!("\"{case}\":[]")), "{map}");
    }
    assert!(option_map("cmp").contains(r#""quiet":["-s"]"#));
}

#[test]
fn reviewed_refusals_prove_their_option() {
    let comm = option_map("comm");
    assert!(comm.contains(r#""strict":["--check-order"]"#), "{comm}");
    assert!(comm.contains(r#""unsorted":[]"#), "{comm}");
    let patch = option_map("patch");
    assert!(patch.contains(r#""forward":["-N","-p"]"#), "{patch}");
    assert!(patch.contains(r#""reject":[]"#), "{patch}");
}

#[test]
fn effective_identity_requires_the_bare_invocation() {
    let map = option_map("whoami");
    assert!(map.contains(r#""effective":["@no-args"]"#), "{map}");
    assert!(map.contains(r#""extra":[]"#), "{map}");
}

#[test]
fn compression_levels_are_distinct() {
    let map = option_map("bunzip2");
    assert!(map.contains(r#""keep":["-9","-d","-k"]"#), "{map}");
    assert!(!map.contains(r#""-1""#));
}

#[test]
fn daily_operands_follow_options_and_their_values() {
    for (program, evidence) in [
        ("date", r#""epoch":["-d","-u","@format"]"#),
        ("flock", r#""descriptor":["-u","@fd"]"#),
        ("chmod", r#""classes":["-v","@symbolic"]"#),
        ("chmod", r#""numeric":["-v","@octal"]"#),
        ("chown", r#""filter":["--from","@user:group"]"#),
        ("sed", r#""range":["-n","-s","@addresses","@script"]"#),
    ] {
        let map = option_map(program);
        assert!(map.contains(evidence), "{program} {map}");
    }
    assert!(option_map("date").contains(r#""iso":["-I","-d"]"#));
    assert!(option_map("sed").contains(r#""scripts":["-e","-f","-n"]"#));
}

#[test]
fn console_operands_follow_options_and_their_values() {
    for (program, evidence) in [
        ("chvt", r#""switch":["@vt"]"#),
        ("deallocvt", r#""release":["-C","@vt"]"#),
        ("setfont", r#""save-load":["-C","-O","@font"]"#),
        ("setkeycodes", r#""extended":["@scancode-keycode"]"#),
        ("fbset", r#""database":["-db","-x","@mode"]"#),
        ("fbset", r#""mode":["@mode"]"#),
        ("loadkeys", r#""overlay":["@map"]"#),
        // The probe's status 23 needs the keys sent to the terminal -s showed.
        ("openvt", r#""switch-wait":["-c","-s","-w"]"#),
    ] {
        let map = option_map(program);
        assert!(map.contains(evidence), "{program} {map}");
    }
}

#[test]
fn diagnostics_do_not_prove_no_argument_defaults() {
    for (name, refused, shown) in [
        ("logname", "detached", "login"),
        ("reset", "no-terminal", "bare"),
    ] {
        let map = option_map(name);
        assert!(map.contains(&format!("\"{refused}\":[]")), "{map}");
        assert!(
            map.contains(&format!("\"{shown}\":[\"@no-args\"]")),
            "{map}"
        );
    }
}

#[test]
fn automatic_detection_also_decodes_tlz() {
    let unlzma = option_map("unlzma");
    assert!(unlzma.contains(r#""replace":[]"#), "{unlzma}");
    assert!(unlzma.contains(r#""defaults":["-c","-f","@default-d-lzma"]"#));
    assert!(option_map("lzcat").contains(r#""defaults":["-f","@default-dc-lzma"]"#));
}
