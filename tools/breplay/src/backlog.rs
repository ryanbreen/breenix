use super::*;

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn selector_targets_are_private() {
    for program in ["pidwait", "pkill", "killall", "fuser", "skill", "snice"] {
        let (_, suite) = suite(program);
        for mut case in suite
            .cases
            .into_iter()
            .filter(|c| c.env.contains_key("BTEST_PROCESS"))
        {
            assert_eq!(
                unsupported(program, &case, &Default::default()),
                None,
                "{program}/{}",
                case.id
            );
            if program != "pidwait" {
                case.argv.push("unrelated".into());
                assert_eq!(
                    unsupported(program, &case, &Default::default()),
                    Some(Reason::MissingFacility)
                );
            }
        }
    }
}

fn suite(program: &str) -> (PathBuf, Suite) {
    // Cross-built tests run from the package directory on the guest.
    let path = env::current_dir()
        .unwrap()
        .join("../../userland")
        .join(program)
        .join("suite");
    let suite = Suite::parse(&fs::read_to_string(path.join("manifest.json")).unwrap()).unwrap();
    (path, suite)
}

#[test]
fn text_helpers() {
    for (program, id, names, sh) in [
        ("zcmp", "limit", &["cmp"][..], false),
        ("zdiff", "both", &["diff"], false),
        ("zgrep", "labels", &["grep"], false),
        ("zless", "quoted", &["less", "gzip"], true),
        ("zmore", "pager", &["grep"], false),
        ("zmore", "named", &["more"], false),
        ("split", "filter", &["cat"], true),
        ("split", "filter-exit", &[], true),
        ("split", "hex", &[], false),
    ] {
        let (_, suite) = suite(program);
        let case = suite.cases.iter().find(|c| c.id == id).unwrap();
        assert_eq!(helpers(program, case), names, "{program}/{id}");
        assert_eq!(shell(program, case), sh, "{program}/{id}");
    }
}

#[test]
fn lookup_paths_are_metadata_only() {
    let (_, suite) = suite("which");
    for case in &suite.cases {
        assert_eq!(
            unsupported("which", case, &Default::default()),
            None,
            "{}",
            case.id
        );
        assert!(!shell("which", case));
    }
    let mut other = suite.cases.into_iter().next().unwrap();
    other.argv.push("/bin/other".into());
    assert_eq!(
        unsupported("which", &other, &Default::default()),
        Some(Reason::MissingFacility)
    );
}

#[test]
fn decoded_output_name() {
    use std::os::unix::ffi::OsStrExt;
    let (path, suite) = suite("uudecode");
    let variants = variants::load(&path, &suite).unwrap();
    let case = suite.cases.iter().find(|c| c.id == "encoded-name").unwrap();
    let dir = env::temp_dir().join(format!("breplay-output-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let supported = variants[case.id.as_str()].names_supported(&dir).unwrap();
    let name = dir.join(std::ffi::OsStr::from_bytes(b"a\xffb"));
    let actual = match File::create_new(&name) {
        Ok(_) => {
            fs::remove_file(name).unwrap();
            true
        }
        Err(e) if host::invalid_name(&e) => false,
        Err(e) => panic!("{e}"),
    };
    fs::remove_dir(dir).unwrap();
    assert_eq!(supported, actual);
}

#[test]
fn launch_paths_are_scoped() {
    for (program, id, path) in [
        ("xargs", "abort", "/bin/sh"),
        ("env", "chdir", "/bin/sh"),
        ("flock", "conflict", "/proc/self/exe"),
        ("start-stop-daemon", "missing", "/bin/sh"),
    ] {
        let (_, suite) = suite(program);
        let mut case = suite.cases.into_iter().find(|c| c.id == id).unwrap();
        assert_eq!(unsupported(program, &case, &Default::default()), None);
        assert_eq!(
            unsupported("cat", &case, &Default::default()),
            Some(Reason::MissingFacility)
        );
        case.argv.push(format!("{path}/other").into());
        assert_eq!(
            unsupported(program, &case, &Default::default()),
            Some(Reason::MissingFacility)
        );
    }
}

#[test]
fn available_host_fixtures() {
    for (program, id) in [
        ("mktemp", "absolute"),
        ("logname", "detached"),
        ("renice", "change"),
        ("renice", "relative"),
        #[cfg(target_os = "linux")]
        ("ls", "proc-self-fd"),
        #[cfg(target_os = "linux")]
        ("find", "proc-status"),
        #[cfg(target_os = "linux")]
        ("stat", "procfs"),
    ] {
        let (_, suite) = suite(program);
        let case = suite.cases.iter().find(|c| c.id == id).unwrap();
        assert_eq!(
            unsupported(program, case, &Default::default()),
            None,
            "{program}/{id}"
        );
    }
}

#[test]
fn core_suites_declare_their_reasons() {
    let core = fs::read_to_string("../../userland/core.tsv").unwrap();
    let mut missing = Vec::new();
    // Nested members are support packages without suites.
    for program in core
        .lines()
        .filter(|l| !l.is_empty() && !l.starts_with('#') && !l.contains('/'))
    {
        let (path, suite) = suite(program);
        let mut variants = variants::load(&path, &suite).unwrap();
        for case in &suite.cases {
            let variant = variants.remove(case.id.as_str()).unwrap_or_default();
            if let Some(reason) = unsupported(program, case, &variant) {
                if variant.unsupported.is_none() {
                    missing.push(format!("{program} {}: {}", case.id, reason.as_str()));
                }
            }
        }
    }
    assert!(missing.is_empty(), "undeclared:\n{}", missing.join("\n"));
}

#[test]
fn privileged_suites_mark_every_case() {
    // btest refuses a suite in which BTEST_ROOT=1 covers only some cases,
    // so a host case added to a privileged suite must carry it too.
    let mut mixed = Vec::new();
    for entry in fs::read_dir("../../userland").unwrap() {
        let name = entry.unwrap().file_name().into_string().unwrap();
        if !Path::new("../../userland")
            .join(&name)
            .join("suite/manifest.json")
            .is_file()
        {
            continue;
        }
        let (_, suite) = suite(&name);
        let root = |c: &&Case| c.env.get("BTEST_ROOT").is_some_and(|v| v == "1");
        let count = suite.cases.iter().filter(root).count();
        if count != 0 && count != suite.cases.len() {
            mixed.extend(
                suite
                    .cases
                    .iter()
                    .filter(|c| !root(c))
                    .map(|c| format!("{name} {}", c.id)),
            );
        }
    }
    mixed.sort();
    assert!(
        mixed.is_empty(),
        "unprivileged cases in privileged suites:\n{}",
        mixed.join("\n")
    );
}

#[test]
fn root_suite_case_keeps_the_host_name() {
    // The query stands in for uname(2), so this test renames no host.
    let name = std::cell::RefCell::new(OsString::from("before"));
    let query = || Ok(name.borrow().clone());
    assert_eq!(variants::keep_name(query, || Ok(7)).unwrap(), 7);
    let renamed = variants::keep_name(query, || {
        *name.borrow_mut() = "after".into();
        Ok(7)
    });
    assert!(renamed.unwrap_err().to_string().contains("host name"));
}

#[test]
fn process_fixture_requires_a_private_target() {
    let (_, suite) = suite("kill");
    let mut case = suite.cases.into_iter().find(|c| c.id == "send").unwrap();
    assert_eq!(unsupported("kill", &case, &Default::default()), None);
    assert_eq!(
        unsupported("pkill", &case, &Default::default()),
        Some(Reason::MissingFacility)
    );
    case.argv.push("-1".into());
    assert!(unsupported("kill", &case, &Default::default()).is_some());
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
        // FreeBSD's getpriority(2) range also ends at 20.
        let expected = if cfg!(any(target_os = "macos", target_os = "freebsd")) {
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
        let status = host::command(&exe, &work, &suite.cases[0], program, None)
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

#[test]
fn random_names_must_replace_the_template() {
    use std::os::unix::process::ExitStatusExt;
    let (path, suite) = suite("mktemp");
    let mut case = suite
        .cases
        .into_iter()
        .find(|c| c.id == "directory")
        .unwrap();
    case.tree.clear();
    let check = |out: &[u8]| {
        compare::check(
            &case,
            Path::new("mktemp"),
            &path,
            bu_case::Goldens::for_case(&path, &case).unwrap(),
            std::process::ExitStatus::from_raw(0),
            out,
            b"",
        )
    };
    assert_eq!(check(b"d/abcq7RsT9.log\n"), Ok(None));
    assert!(check(b"d/abcXXXXXX.log\n").is_err());
    assert!(check(b"d/abcq7/sT9.log\n").is_err());
    assert!(check(b"d/abcq7RsT9\n").unwrap().is_some());
    assert!(check(b"e/abcq7RsT9.log\n").unwrap().is_some());
}

#[test]
fn shared_accounts_keep_their_priority() {
    let (_, suite) = suite("renice");
    for case in &suite.cases {
        let shared = |private| shared_account("renice", case, || Ok(private)).unwrap();
        assert_eq!(shared(false), case.id == "user");
        assert!(!shared(true));
    }
}
