#[path = "../userspace/programs/src/bsh_words.rs"]
mod bsh_words;
#[path = "../userspace/programs/src/bsh_completion.rs"]
mod completion;

use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

struct Directory(PathBuf);

impl Directory {
    fn new(label: &str) -> Self {
        let path = std::env::temp_dir().join(format!("bsh-{label}-{}", std::process::id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn file(&self, name: &[u8], mode: u32) {
        let file = self.0.join(OsStr::from_bytes(name));
        fs::write(&file, []).unwrap();
        fs::set_permissions(file, fs::Permissions::from_mode(mode)).unwrap();
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn tab(line: &[u8], path: &OsStr) -> (Vec<u8>, Vec<Vec<u8>>) {
    let mut line = line.to_vec();
    let mut cursor = line.len();
    let list = completion::complete(&mut line, &mut cursor, &["myAlias".into()], path, || {
        ["HOME".into(), "SHELL".into()]
    });
    assert_eq!(cursor, line.len());
    (line, list)
}

#[test]
fn commands_include_shell_syntax_aliases_and_only_executables() {
    let dir = Directory::new("commands");
    dir.file(b"cmd-run", 0o755);
    dir.file(b"cmd-data", 0o644);
    fs::create_dir(dir.0.join("cmd-dir")).unwrap();
    let path = dir.0.as_os_str();
    assert_eq!(tab(b"  myA", path).0, b"  myAlias ");
    assert_eq!(tab(b"sou", path).0, b"source ");
    assert_eq!(tab(b"cmd-", path).0, b"cmd-run ");
}

#[test]
fn files_escape_special_bytes_and_resume_after_escaped_spaces() {
    let dir = Directory::new("paths");
    let prefix = format!("cat {}/", dir.0.display());
    fs::create_dir(dir.0.join("two words")).unwrap();
    dir.file(b"two words/a$'\\;", 0o644);
    let complete = |suffix: &[u8]| tab(&[prefix.as_bytes(), suffix].concat(), OsStr::new("")).0;
    assert_eq!(complete(b"tw"), format!("{prefix}two\\ words/").as_bytes());
    assert_eq!(
        complete(b"two\\ words/a"),
        [prefix.as_bytes(), b"two\\ words/a\\$\\'\\\\\\; "].concat()
    );
    let line = complete(b"'two words/a");
    assert_eq!(
        bsh_words::byte_words(&line).unwrap()[1],
        dir.0.join("two words/a$'\\;").as_os_str().as_bytes()
    );
}

#[test]
fn quoted_javascript_paths_keep_the_call_and_string_delimiter() {
    let dir = Directory::new("js");
    fs::create_dir(dir.0.join("two words")).unwrap();
    for call in [r#"readFile(""#, r#"exec("ls", ""#, "readFile('"] {
        let prefix = format!("{call}{}/", dir.0.display());
        let (line, _) = tab(format!("{prefix}tw").as_bytes(), OsStr::new(""));
        assert_eq!(line, format!("{prefix}two words/").as_bytes());
    }
}

#[test]
fn quoted_path_before_closing_quote_stays_balanced() {
    let dir = Directory::new("quoted");
    dir.file(b"two words", 0o644);
    let mut line = format!("cat \"{}/two wo\"", dir.0.display()).into_bytes();
    let mut cursor = line.len() - 1;
    completion::complete(&mut line, &mut cursor, &[], OsStr::new(""), Vec::new);
    assert_eq!(line[cursor], b'"');
    assert_eq!(
        bsh_words::byte_words(&line).unwrap()[1],
        dir.0.join("two words").as_os_str().as_bytes()
    );
}

#[test]
fn tilde_and_environment_names() {
    let complete = |line| tab(line, OsStr::new("")).0;
    let home = std::env::var_os("HOME").unwrap();
    assert_eq!(
        complete(b"cd ~"),
        [b"cd ".as_slice(), home.as_bytes(), b"/"].concat()
    );
    let accounts = fs::read("/etc/passwd").unwrap();
    let root = accounts
        .split(|&b| b == b'\n')
        .find(|row| row.starts_with(b"root:"))
        .unwrap();
    let path = root.split(|&b| b == b':').nth(5).unwrap();
    assert_eq!(
        complete(b"cd ~root"),
        [b"cd ".as_slice(), path, b"/"].concat()
    );
    assert_eq!(complete(b"echo $HOM"), b"echo $HOME ");
}

#[test]
fn common_prefix_is_quiet_and_listing_fits_the_terminal() {
    let dir = Directory::new("list");
    for name in [b"pick-a", b"pick-b", b"pick-c"] {
        dir.file(name, 0o755);
    }
    let (line, list) = tab(b"pi", dir.0.as_os_str());
    assert_eq!(line, b"pick-");
    assert_eq!(
        completion::columns(&list, 14),
        b"pick-a  pick-b\r\npick-c\r\n"
    );
    assert_eq!(
        completion::columns(&list, 8),
        b"pick-a\r\npick-b\r\npick-c\r\n"
    );
}

#[test]
fn large_lists_require_confirmation() {
    let dir = Directory::new("many");
    for i in 0..101 {
        dir.file(format!("choice{i}").as_bytes(), 0o755);
    }
    let (_, list) = tab(b"cho", dir.0.as_os_str());
    assert_eq!(list.len(), 101);
    assert!(completion::needs_confirmation(&list));
}

#[test]
fn prefix_never_splits_a_character_or_conflates_stray_bytes() {
    assert_eq!(
        completion::common_prefix(b"raw\xfea", b"raw\xfeb"),
        b"raw\xfe"
    );
    assert_eq!(completion::common_prefix(b"raw\xfe", b"raw\xff"), b"raw");
    assert_eq!(
        bsh_words::byte_words(b"echo raw\\ \xff").unwrap()[1],
        b"raw \xff"
    );
    assert_eq!(
        completion::common_prefix("unié".as_bytes(), "uniê".as_bytes()),
        b"uni"
    );
}
