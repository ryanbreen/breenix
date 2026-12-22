#[path = "../libs/libbsh/src/bsh_alias.rs"]
mod bsh_alias;
#[path = "../libs/libbsh/src/bsh_rc.rs"]
mod bsh_rc;
#[path = "../libs/libbsh/src/bsh_words.rs"]
mod bsh_words;

use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::PathBuf;

struct Directory(PathBuf);

impl Directory {
    fn new(label: &str) -> Self {
        let path = std::env::temp_dir().join(format!("bsh-{label}-{}", std::process::id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

/// Load the two files with an evaluator that fails on a line saying `fail`.
fn load(dir: &Directory, personal: bool) -> (Vec<String>, Vec<String>) {
    let (mut ran, mut warnings) = (Vec::new(), Vec::new());
    let user = dir.0.join(".bshrc");
    bsh_rc::load(
        &dir.0.join("bshrc"),
        personal.then_some(user.as_path()),
        { let uid = fs::metadata(&dir.0).unwrap().uid(); (uid, uid) },
        |text| {
            ran.push(text.lines().next().unwrap_or("").to_string());
            match text.lines().position(|l| l == "fail") {
                Some(n) => Err((n as u32 + 1, "ReferenceError: fail is not defined".into())),
                None => Ok(()),
            }
        },
        |w| warnings.push(w),
    );
    (ran, warnings)
}

#[test]
fn system_file_then_personal_file_errors_name_the_line_and_unsafe_files_are_skipped() {
    let dir = Directory::new("rc");
    let user = dir.0.join(".bshrc");
    fs::write(dir.0.join("bshrc"), "// system\n").unwrap();
    assert_eq!(load(&dir, true), (vec!["// system".into()], vec![]));

    fs::write(&user, "// personal\nalias(1)\nfail\n").unwrap();
    fs::set_permissions(&user, fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(load(&dir, false).0, ["// system"]);
    let (ran, warnings) = load(&dir, true);
    assert_eq!(ran, ["// system", "// personal"]);
    assert_eq!(warnings, [format!("bsh: {}:3: ReferenceError: fail is not defined", user.display())]);

    for mode in [0o664, 0o646] {
        fs::set_permissions(&user, fs::Permissions::from_mode(mode)).unwrap();
        let (ran, warnings) = load(&dir, true);
        assert_eq!(ran, ["// system"]);
        assert_eq!(warnings, [format!("bsh: not loading {}: writable by group or others", user.display())]);
    }

    // A shell running with another user's privileges skips the file.
    fs::set_permissions(&user, fs::Permissions::from_mode(0o644)).unwrap();
    let uid = fs::metadata(&user).unwrap().uid();
    let mut warnings = Vec::new();
    bsh_rc::load(&dir.0.join("none"), Some(&user), (uid, uid + 1), |_| Ok(()), |w| warnings.push(w));
    assert_eq!(warnings, [format!("bsh: not loading {}: real and effective user IDs differ", user.display())]);

    let passwd = b"root:x:0:0:root:/root:/bin/bsh\nwrb:x:1000:1000::/home/wrb:/bin/bsh\nodd:x:1001:1001::rel:/bin/sh\n";
    assert_eq!(bsh_rc::account_home(passwd, 1000), Some(PathBuf::from("/home/wrb")));
    assert_eq!(bsh_rc::account_home(passwd, 1001), None);
    assert_eq!(bsh_rc::account_home(passwd, 7), None);
}

fn expand(aliases: &bsh_alias::Aliases, line: &str) -> Option<String> {
    aliases.expand(line.as_bytes()).map(|l| String::from_utf8(l).unwrap())
}

#[test]
fn aliases_take_the_arguments_once_and_never_expand_themselves() {
    bsh_alias::with(|aliases| aliases_on(aliases));
}

fn aliases_on(aliases: &mut bsh_alias::Aliases) {
    aliases.define("ls", "ls -Fh --color=auto").unwrap();
    aliases.define("ll", "ls -l").unwrap();
    aliases.define("a", "b x").unwrap();
    aliases.define("b", "a y").unwrap();
    assert!(aliases.define("x/y", "true").is_err() && aliases.define("e", " ").is_err());
    // Tab completion offers these names.
    assert_eq!(aliases.names().collect::<Vec<_>>(), ["a", "b", "ll", "ls"]);

    assert_eq!(expand(aliases, "ls").as_deref(), Some("ls -Fh --color=auto"));
    assert_eq!(expand(aliases, "  ls 'a b' /tmp").as_deref(), Some("  ls -Fh --color=auto 'a b' /tmp"));
    assert_eq!(expand(aliases, "ll /tmp").as_deref(), Some("ls -Fh --color=auto -l /tmp"));
    assert_eq!(expand(aliases, "a 1").as_deref(), Some("a y x 1"));
    for not_alias in ["/bin/ls", "\\ls", "'ls'", "lsx", "echo ls"] {
        assert_eq!(expand(aliases, not_alias), None, "{not_alias}");
    }

    // A typed line's pipe() stages are command lines too, quoted as typed;
    // a script's stages keep their commands and their blank splitting.
    let stage = "ls 'a b' /bin";
    let typed = bsh_alias::typed_line(true, || aliases.command_words(stage));
    assert_eq!(typed.unwrap(), ["ls", "-Fh", "--color=auto", "a b", "/bin"]);
    assert_eq!(bsh_alias::typed_line(true, || aliases.command_words("ls 'a")).unwrap_err(), "pipe: unterminated quote");
    assert_eq!(bsh_alias::typed_line(true, || aliases.command_words("wc -l")).unwrap(), ["wc", "-l"]);
    assert_eq!(aliases.command_words(stage).unwrap(), ["ls", "'a", "b'", "/bin"]);

    // The shell forms of the builtins become calls, quoted byte for byte.
    assert_eq!(bsh_alias::builtin_js("alias", "").as_deref(), Some("alias()"));
    assert_eq!(
        bsh_alias::builtin_js("alias", "ls='ls -F' ll").as_deref(),
        Some(r#"alias("ls", "ls -F"); alias("ll")"#)
    );
    assert_eq!(bsh_alias::builtin_js("unalias", "ls").as_deref(), Some(r#"unalias("ls")"#));
    assert_eq!(bsh_alias::builtin_js("ls", "-l"), None);
    assert_eq!(aliases.describe("ls").as_deref(), Some("alias ls='ls -Fh --color=auto'"));
    assert!(aliases.remove("ls") && expand(aliases, "ls").is_none());
}
