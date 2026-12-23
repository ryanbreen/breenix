#[path = "../../crates/bu-man/tests/host/mod.rs"]
mod host;
use host::Host;

const BIN: &str = env!("CARGO_BIN_EXE_nroff");

/// bcapture does not record usage text, and nroff's is not like the other
/// commands'.
#[test]
fn conventions() {
    let host = Host::new("nroff");
    let (status, help, _) = host.run(BIN, &["--help"]);
    assert!(status == 0 && help.starts_with("usage: nroff "));
    for option in ["-v", "--version"] {
        let (status, version, _) = host.run(BIN, &[option]);
        assert!(status == 0 && version.starts_with("nroff (Wonderland) "));
    }
    for (args, message) in [
        (["-Z"], "invalid option '-Z'"),
        (["-T"], "option '-T' requires an argument"),
        (["-ox"], "invalid page list 'x'"),
    ] {
        let (status, out, err) = host.run(BIN, &args);
        assert_eq!((status, out.as_str()), (2, ""));
        assert!(
            err.starts_with(&format!("nroff: usage error: {message}\n")),
            "{err}"
        );
    }
}

/// The reference puts its own PATH before the command it shows.
#[test]
fn equivalent_command() {
    let host = Host::new("nroff-equivalent");
    let args = ["-V", "-man", "-c", "-h", "-rLL=60n", "-d", "x=y", "a", "b"];
    let line = "groff -Tutf8 -mtty-char -man -c -P-c -P-h -rLL=60n -d x=y a b\n";
    assert_eq!(host.run(BIN, &args), (0, line.to_owned(), String::new()));
}

#[test]
fn preprocessors_run_only_when_needed() {
    let host = Host::new("nroff-tbl");
    host.file("plain", "text\n")
        .file("table", ".TS\nl.\nx\n.TE\n");
    let variables = [("PATH", "/nonexistent")];
    let (status, out, err) = host.with(BIN, &["-t", "plain"], &variables, b"");
    assert!(status == 0 && out.starts_with("text\n") && err.is_empty());
    let (status, _, err) = host.with(BIN, &["-t", "table"], &variables, b"");
    let message = "nroff: cannot run tbl: No such file or directory\n";
    assert_eq!((status, err.as_str()), (1, message));
}

/// What the reference does otherwise, or its driver does not tell.
#[test]
fn refusals() {
    let host = Host::new("nroff-refusals");
    let (_, out, err) = host.with(
        BIN,
        &[],
        &[],
        b"before\n.sy touch made\n.open s made\nafter\n",
    );
    assert!(out.starts_with("before after\n"), "{out}");
    assert_eq!(
        err.matches("is not allowed in safer mode").count(),
        2,
        "{err}"
    );
    assert!(!host.exists("made"));
    let (_, _, err) = host.with(BIN, &["-man"], &[], b".Dd today\n.Dt X 1\n.Os\n");
    assert!(err.contains("mdoc(7) pages are not supported"), "{err}");
}

/// bcapture: a declaration on the second line counts after a comment.
#[test]
fn a_declared_character_set() {
    let host = Host::new("nroff-declared");
    let declared = b".\\\" -*- coding: ISO-8859-2 -*-\n\xa1\n";
    for (first, letter) in [
        ("", "\u{104}"),
        (".\\\" note\n", "\u{104}"),
        ("text\n", "text \u{a1}"),
        (".\\\" a\n.\\\" b\n", "\u{a1}"),
    ] {
        let page = [first.as_bytes(), declared].concat();
        let (_, out, _) = host.with(BIN, &["-k", "-Tutf8"], &[], &page);
        assert_eq!(out.lines().next(), Some(letter), "{first}");
    }
}
