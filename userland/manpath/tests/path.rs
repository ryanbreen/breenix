#[path = "../../crates/bu-man/tests/host/mod.rs"]
mod host;
use host::Host;

const BIN: &str = env!("CARGO_BIN_EXE_manpath");

/// The reference's answers here depend on its image's configuration and
/// directories, so these name only this test's own.
struct Paths(Host);

impl Paths {
    fn new(test: &str) -> Self {
        Self(Host::new(test))
    }
    /// The elements in the test's directory, without its name.
    fn show(&self, args: &[&str], variables: &[(&str, &str)]) -> Vec<String> {
        let (status, out, _) = self.0.with(BIN, args, variables, b"");
        assert_eq!(status, 0);
        let root = format!("{}/", self.0.path("").trim_end_matches('/'));
        out.trim_end()
            .split(':')
            .filter_map(|path| Some(path.strip_prefix(&root)?.to_owned()))
            .collect()
    }
}

#[test]
fn conventions() {
    let host = Host::new("manpath");
    host.conventions(BIN, "manpath");
    assert_eq!(host.run(BIN, &["extra"]).0, 1);
}

#[test]
fn path_and_configuration() {
    let paths = Paths::new("manpath-config");
    let host = &paths.0;
    for directory in [
        "a/man",
        "a/share/man",
        "a/bin/man",
        "b/share/man",
        "mapped",
        "always",
    ] {
        host.directory(directory);
    }
    let at = |name: &str| host.path(name);
    host.file(
        ".manpath",
        format!(
            "MANDATORY_MANPATH {}\nMANDATORY_MANPATH {}\nMANPATH_MAP {} {}\nMANDB_MAP {} {}\n",
            at("always"),
            at("gone"),
            at("b/bin"),
            at("mapped"),
            at("mapped"),
            at("cache"),
        ),
    );
    let path = format!("{}:{}", at("a/bin"), at("b/bin"));
    let found = ["a/man", "a/bin/man", "a/share/man", "mapped", "always"];
    assert_eq!(paths.show(&[], &[("PATH", &path)]), found);
    let caches = ["a/man", "a/bin/man", "a/share/man", "cache", "always"];
    assert_eq!(paths.show(&["-c"], &[("PATH", &path)]), caches);
    assert_eq!(paths.show(&["-g"], &[("PATH", &path)]), ["mapped"]);
    // An empty element of MANPATH stands for the configured path.
    let b = at("b/bin");
    let (x, y) = (at("x"), at("y"));
    for (manpath, wanted) in [
        (format!("{x}:"), vec!["x", "mapped", "always"]),
        (format!(":{x}"), vec!["mapped", "always", "x"]),
        (format!("{x}::{y}"), vec!["x", "mapped", "always", "y"]),
        (x.clone(), vec!["x"]),
    ] {
        let variables = [("PATH", b.as_str()), ("MANPATH", &manpath)];
        assert_eq!(paths.show(&["-q"], &variables), wanted, "{manpath}");
    }
}

#[test]
fn other_systems() {
    let paths = Paths::new("manpath-systems");
    paths.0.directory("a/man/foo");
    let path = paths.0.path("a/bin");
    let variables = [("PATH", path.as_str()), ("SYSTEM", "foo:man")];
    assert_eq!(paths.show(&[], &variables), ["a/man/foo", "a/man"]);
}
