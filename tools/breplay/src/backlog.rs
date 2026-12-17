use super::*;

fn suite(program: &str) -> (PathBuf, Suite) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../userland")
        .join(program)
        .join("suite");
    let suite = Suite::parse(&fs::read_to_string(path.join("manifest.json")).unwrap()).unwrap();
    (path, suite)
}

#[test]
fn launch_paths_are_scoped() {
    for (program, id, path) in [
        ("xargs", "abort", "/bin/sh"),
        ("env", "chdir", "/bin/sh"),
        ("flock", "conflict", "/proc/self/exe"),
    ] {
        let (_, suite) = suite(program);
        let mut case = suite.cases.into_iter().find(|c| c.id == id).unwrap();
        assert_eq!(unsupported(program, &case), None);
        assert_eq!(unsupported("cat", &case), Some(Reason::MissingFacility));
        case.argv.push(format!("{path}/other").into());
        assert_eq!(unsupported(program, &case), Some(Reason::MissingFacility));
    }
}

#[test]
fn process_fixture_requires_a_private_target() {
    let (_, suite) = suite("kill");
    let mut case = suite.cases.into_iter().find(|c| c.id == "send").unwrap();
    assert_eq!(unsupported("kill", &case), None);
    assert_eq!(unsupported("pkill", &case), Some(Reason::MissingFacility));
    case.argv.push("-1".into());
    assert!(unsupported("kill", &case).is_some());
}

#[test]
fn priority_from_the_launcher() {
    // Exercise both ceilings at the required launch priority even when
    // the test harness itself inherits a different priority.
    let (path, suite) = suite("nice");
    let mut variants = variants::load(&path, &suite).unwrap();
    for (id, linux, macos) in [
        ("relative", "17\n", "17\n"),
        ("adjust", "19\n", "19\n"),
        ("default", "19\n", "20\n"),
    ] {
        let case = suite.cases.iter().find(|c| c.id == id).unwrap();
        let variant = variants.remove(id).unwrap();
        let at = |priority| {
            variant
                .goldens_with_priority(&path, case, priority)
                .unwrap()
                .out
        };
        assert_eq!(at(|| Ok((15, 19))), linux.as_bytes());
        assert_eq!(at(|| Ok((15, 20))), macos.as_bytes());
        let expected = if cfg!(target_os = "macos") {
            macos
        } else {
            linux
        };
        assert_eq!(at(|| Ok((15, host::priority()?.1))), expected.as_bytes());
    }
}

#[test]
fn output_name_is_probed_before_sandboxing() {
    let (path, suite) = suite("time");
    let mut variants = variants::load(&path, &suite).unwrap();
    let dir = env::temp_dir().join(format!("breplay-name-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let case = suite.cases.iter().find(|c| c.id == "filename").unwrap();
    let result = variants
        .remove("filename")
        .unwrap_or_default()
        .names_supported(&dir);
    let path = dir.join(&case.argv[1]);
    let supported = match File::create_new(&path) {
        Ok(_) => {
            fs::remove_file(path).unwrap();
            true
        }
        Err(e) if host::invalid_name(&e) => false,
        Err(e) => panic!("{e}"),
    };
    fs::remove_dir(dir).unwrap();
    assert_eq!(result.unwrap(), supported);
}

#[cfg(target_os = "linux")]
#[test]
fn mount_read_is_local_to_df() {
    if let Ok(program) = env::var("MOUNT_CHECK") {
        assert!(File::open("/proc/self/status").is_err());
        assert!(File::open("/proc/self/mountinfo").is_err());
        assert_eq!(fs::read("/proc/mounts").is_ok(), program == "df");
        return;
    }
    let (_, suite) = suite("df");
    let dir = env::temp_dir().join(format!("breplay-mounts-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let exe = dir.join("probe");
    stage("probe", &env::current_exe().unwrap(), &exe).unwrap();
    let work = dir.join("case");
    fs::create_dir(&work).unwrap();
    for program in ["df", "cat"] {
        let status = host::command(&exe, &work, &suite.cases[0], program)
            .unwrap()
            .env("MOUNT_CHECK", program)
            .args([
                "--exact",
                "backlog::mount_read_is_local_to_df",
                "--test-threads",
                "1",
            ])
            .status()
            .unwrap();
        assert!(status.success(), "{program}");
    }
    fs::remove_dir(work).unwrap();
    fs::remove_file(exe).unwrap();
    fs::remove_dir(dir).unwrap();
}
