//! What xzless gives less, seen by a stand-in for less. The values are the
//! ones that xzless 5.8.1 gives to less 451 and later.
use std::{fs, os::unix::fs::PermissionsExt, process::Command};

#[test]
fn less_gets_the_preprocessor_and_every_argument() {
    let dir = std::env::temp_dir().join(format!("xzless-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let stub = dir.join("less");
    fs::write(
        &stub,
        "#!/bin/sh\nprintf '%s\\n' \"$LESSOPEN\" \"$LESSMETACHARS\" \"$@\"\n",
    )
    .unwrap();
    fs::set_permissions(&stub, fs::Permissions::from_mode(0o755)).unwrap();
    let run = |own: Option<&str>| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_xzless"));
        cmd.env("PATH", format!("{}:/usr/bin:/bin", dir.display()))
            .env("LESSOPEN", "|mine %s")
            .env_remove("LESSMETACHARS")
            .args(["-N", "--", "a;b.xz"]);
        if let Some(own) = own {
            cmd.env("LESSMETACHARS", own);
        }
        String::from_utf8(cmd.output().unwrap().stdout).unwrap()
    };
    let (default, own) = (run(None), run(Some("x")));
    fs::remove_dir_all(&dir).unwrap();
    assert_eq!(
        default,
        "||-xz --format=auto -cdfqQ -- %s\n \t\n';*?\"()<>[|&^`#\\$%=~]\n-N\n--\na;b.xz\n"
    );
    assert_eq!(own, "||-xz --format=auto -cdfqQ -- %s\nx\n-N\n--\na;b.xz\n");
}
