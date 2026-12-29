//! Who runs a case of a privileged suite, and which account files it reads.
//!
//! `BTEST_UNPRIVILEGED=1` runs the command as the btest account, so a
//! privileged suite keeps the refusals its command gives other callers.
//! `BTEST_ACCOUNTS=1` runs the command as root inside its own directory,
//! made its root directory, with the case fixture's `etc/passwd`,
//! `etc/group`, and `etc/shadow` as the account files. The box's own account
//! files stay as they are.
//! `BTEST_INSTALLED=1` has the btest account start the installed program itself, with the
//! rights that its set-ID bits give.
use bu_case::Case;
use std::{
    fs, io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

/// The account files a `BTEST_ACCOUNTS` fixture supplies.
pub const FILES: [&str; 3] = ["etc/passwd", "etc/group", "etc/shadow"];

/// The key of a case that runs the installed program, and no copy.
pub const INSTALLED: &str = "BTEST_INSTALLED";

#[derive(Debug, PartialEq, Eq)]
pub enum Caller {
    Root,
    /// The btest account, by its user and group IDs.
    Unprivileged(u32, u32),
    /// Root, inside the case directory.
    Accounts,
}

/// The caller a case asks for, or why its keys do not fit its suite.
pub fn caller(case: &Case, privileged: bool, btest: (u32, u32)) -> Result<Caller, String> {
    let mut chosen = Caller::Root;
    for (key, choice) in [
        ("BTEST_UNPRIVILEGED", Caller::Unprivileged(btest.0, btest.1)),
        ("BTEST_ACCOUNTS", Caller::Accounts),
    ] {
        let Some(value) = case.env.get(key) else {
            continue;
        };
        if value != "1" {
            return Err(format!("{key} must be 1"));
        }
        if !privileged {
            return Err(format!("{key} needs a privileged suite"));
        }
        if chosen != Caller::Root {
            return Err("BTEST_UNPRIVILEGED and BTEST_ACCOUNTS do not combine".into());
        }
        chosen = choice;
    }
    if let Some(value) = case.env.get(INSTALLED) {
        if value != "1" {
            return Err(format!("{INSTALLED} must be 1"));
        }
        if privileged && !matches!(chosen, Caller::Unprivileged(..)) {
            return Err(format!("{INSTALLED} needs BTEST_UNPRIVILEGED in a privileged suite"));
        }
    }
    if chosen == Caller::Accounts && case.fixture.is_none() {
        return Err("BTEST_ACCOUNTS needs a fixture with the account files".into());
    }
    Ok(chosen)
}

/// Copy the program and `shell` into `dir` once, for each `BTEST_ACCOUNTS` case
/// of a suite to link, and return the space they take.
pub fn copy_programs(dir: &Path, program: &Path, shell: &Path) -> io::Result<u64> {
    fs::create_dir(dir)?;
    let mut size = 0;
    for (from, name) in [(program, "program"), (shell, "shell")] {
        let to = dir.join(name);
        crate::copy_bytes(from, &to, 0o755)?;
        size += fs::metadata(&to)?.blocks() * 512;
    }
    Ok(size)
}

/// Fill the case directory for `BTEST_ACCOUNTS`: check that the fixture made
/// the three account files, and link in the program, at its own path, and the
/// shell, as `/bin/sh`, from the directory `copy_programs` filled.
pub fn prepare_root(dir: &Path, program: &Path, programs: &Path) -> io::Result<()> {
    for name in FILES {
        if !fs::symlink_metadata(dir.join(name))?.is_file() {
            return Err(io::Error::other(format!("{name}: not a regular file")));
        }
    }
    link(&programs.join("program"), &inside(dir, program)?)?;
    link(&programs.join("shell"), &dir.join("bin/sh"))
}

/// Where `path`, an absolute path, lies inside `dir`.
fn inside(dir: &Path, path: &Path) -> io::Result<PathBuf> {
    let relative = path
        .strip_prefix("/")
        .map_err(|_| io::Error::other(format!("{}: not absolute", path.display())))?;
    Ok(dir.join(relative))
}

fn link(from: &Path, to: &Path) -> io::Result<()> {
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::hard_link(from, to)
}

#[cfg(test)]
mod tests {
    use super::*;
    use bu_case::Suite;
    use std::os::unix::fs::PermissionsExt;
    const ID: (u32, u32) = (7, 8);

    fn case(env: &str, fixture: bool) -> Case {
        let fixture = if fixture { r#","fixture":"f""# } else { "" };
        let text = format!(
            r#"{{"format":1,"program":"p","binary":"p","cases":[{{"id":"c","argv":[],"source":"manual","env":{{{env}}}{fixture}}}]}}"#
        );
        Suite::parse(&text).unwrap().cases.remove(0)
    }

    #[test]
    fn keys_choose_the_caller_in_a_privileged_suite_only() {
        let root = r#""BTEST_ROOT":"1""#;
        assert_eq!(caller(&case(root, false), true, ID), Ok(Caller::Root));
        let unprivileged = r#""BTEST_ROOT":"1","BTEST_UNPRIVILEGED":"1""#;
        assert_eq!(
            caller(&case(unprivileged, false), true, ID),
            Ok(Caller::Unprivileged(7, 8))
        );
        let accounts = r#""BTEST_ROOT":"1","BTEST_ACCOUNTS":"1""#;
        assert_eq!(
            caller(&case(accounts, true), true, ID),
            Ok(Caller::Accounts)
        );
        // An ordinary suite already runs as the btest account, and cannot
        // change its root directory.
        assert!(caller(&case(r#""BTEST_UNPRIVILEGED":"1""#, false), false, ID).is_err());
        assert!(caller(&case(r#""BTEST_ACCOUNTS":"1""#, true), false, ID).is_err());
        // The account files come from the fixture; the two keys do not mix;
        // the value is 1.
        assert!(caller(&case(accounts, false), true, ID).is_err());
        let both = r#""BTEST_ROOT":"1","BTEST_UNPRIVILEGED":"1","BTEST_ACCOUNTS":"1""#;
        assert!(caller(&case(both, true), true, ID).is_err());
        let zero = r#""BTEST_ROOT":"1","BTEST_UNPRIVILEGED":"0""#;
        assert!(caller(&case(zero, false), true, ID).is_err());
        // Only an ordinary account shows what the bits of a set-ID program give.
        let installed = r#""BTEST_INSTALLED":"1""#;
        assert_eq!(caller(&case(installed, false), false, ID), Ok(Caller::Root));
        assert!(caller(&case(&format!("{root},{installed}"), false), true, ID).is_err());
        assert_eq!(
            caller(&case(&format!("{unprivileged},{installed}"), false), true, ID),
            Ok(Caller::Unprivileged(7, 8))
        );
    }

    #[test]
    fn the_root_holds_the_program_and_shell_beside_the_fixture() {
        let dir = std::env::temp_dir().join(format!("btest-accounts-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.join("root");
        fs::create_dir_all(root.join("etc")).unwrap();
        let program = dir.join("stage/bin/prog");
        fs::create_dir_all(program.parent().unwrap()).unwrap();
        fs::write(&program, b"program").unwrap();
        let shell = dir.join("shell");
        fs::write(&shell, b"shell").unwrap();
        let programs = dir.join("programs");
        let size = copy_programs(&programs, &program, &shell).unwrap();
        // A fixture with two of the three account files is refused.
        for name in &FILES[..2] {
            fs::write(root.join(name), b"").unwrap();
        }
        assert!(prepare_root(&root, &program, &programs).is_err());
        fs::write(root.join(FILES[2]), b"").unwrap();
        prepare_root(&root, &program, &programs).unwrap();
        let copied = inside(&root, &program).unwrap();
        assert_eq!(fs::read(&copied).unwrap(), b"program");
        assert_eq!(fs::read(root.join("bin/sh")).unwrap(), b"shell");
        let mode = fs::metadata(&copied).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o755);
        // The case's directory takes no more than what the copies did.
        let mut left = size;
        bu_harness::scratch::charge_scratch(&root, &mut left).unwrap();
        assert_eq!(left, 0);
        fs::remove_dir_all(&dir).unwrap();
    }
}
