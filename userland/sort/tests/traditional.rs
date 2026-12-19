use std::process::Command;

#[test]
fn plus_count_follows_host_and_override() {
    let host = bu_sys::configuration::system(46).unwrap().unwrap();
    for version in [None, Some(200112), Some(202405)] {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_sort"));
        cmd.env_remove("_POSIX2_VERSION").arg("+1");
        if let Some(v) = version {
            cmd.env("_POSIX2_VERSION", v.to_string());
        }
        let out = cmd
            .stdin(std::fs::File::open("suite/inputs/numeric-position.in").unwrap())
            .output()
            .unwrap();
        if version.unwrap_or(host) == 200112 {
            assert_eq!(out.status.code(), Some(2));
            assert!(String::from_utf8_lossy(&out.stderr).contains("+1"));
        } else {
            assert!(out.status.success(), "{out:?}");
            assert_eq!(
                out.stdout,
                include_bytes!("../suite/golden/numeric-position.out")
            );
        }
    }
}
