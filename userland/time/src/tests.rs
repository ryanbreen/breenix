use super::*;
#[test]
fn resource_fields() {
    let usage = Usage {
        user: [1, 500000],
        system: [0, 250000],
        maxrss: 912,
        minflt: 7,
        majflt: 1,
        nvcsw: 5,
        nivcsw: 2,
        ..Default::default()
    };
    let args = [OsString::from_vec(b"p\xff".to_vec()), "arg".into()];
    let r = Report {
        args: &args,
        usage,
        elapsed: Duration::from_secs(2),
        code: 9,
    };
    assert_eq!(
        r.format(b"%C %x %e %U %S %P %M %R %F %w %c \\t\xfe"),
        b"p\xff arg 9 2.00 1.50 0.25 87% 912 7 1 5 2 \t\xfe\n"
    );
}

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "freebsd"))]
#[test]
fn page_size_matches_getconf() {
    let report = Report {
        args: &[],
        usage: Usage::default(),
        elapsed: Duration::ZERO,
        code: 0,
    };
    let host = Command::new("getconf").arg("PAGESIZE").output().unwrap();
    assert!(host.status.success());
    assert_eq!(report.format(b"%Z"), host.stdout);
}
