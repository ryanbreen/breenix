use std::{env, fs, process::Command};

#[test]
fn option_map_respects_clusters_values_aliases_and_raw_bytes() {
    let dir = env::temp_dir().join(format!("option-map-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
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
