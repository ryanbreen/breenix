#[path = "../../crates/bu-man/tests/host/mod.rs"]
mod host;
use host::{page, Host};

const BIN: &str = env!("CARGO_BIN_EXE_mandb");

/// The names in an index, with each one's kind and summary.
fn names(host: &Host, file: &str) -> Vec<String> {
    let text = String::from_utf8(host.read(file)).unwrap();
    text.lines()
        .filter(|line| line.starts_with("E\t"))
        .map(|line| {
            let fields: Vec<_> = line.split('\t').collect();
            [fields[1], fields[6], fields[10]].join("|")
        })
        .collect()
}

fn sample(test: &str) -> Host {
    let host = Host::new(test);
    host.file("m/man1/a.1", page("a, b", "one"))
        .file("m/man1/z.1", ".so man1/a.1\n")
        .touch("m/man1/a.1", 1_700_000_000)
        .touch("m/man1/z.1", 1_700_000_001)
        .touch("m/man1", 1_700_000_002);
    host
}

#[test]
fn conventions() {
    let host = Host::new("mandb");
    host.conventions(BIN, "mandb");
    assert_eq!(host.run(BIN, &["a", "b"]).0, 1);
}

/// The format mandb(8) documents.
#[test]
fn documented_format() {
    let host = sample("mandb-format");
    let quiet = (0, String::new(), String::new());
    assert_eq!(host.run(BIN, &["-uq", "m"]), quiet);
    assert_eq!(
        String::from_utf8(host.read("m/index.db")).unwrap(),
        "wonderland-man-index 1\n\
         D\tman1\t1700000002\t0\n\
         E\ta\t1\t1\t1700000000\t0\tA\t\t\t\tone\n\
         E\tb\t1\t1\t1700000000\t0\tC\ta\t\t\t\n\
         E\tz\t1\t1\t1700000001\t0\tB\t\t\t\tone\n"
    );
}

/// A file name need not be UTF-8. macOS has no such names.
#[cfg(not(target_os = "macos"))]
#[test]
fn bytes_in_names() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
    let host = sample("mandb-bytes");
    let name = OsStr::from_bytes(b"m/man1/q\xff.1");
    std::fs::write(host.0.join(name), page("q", "odd")).unwrap();
    host.run(BIN, &["-uq", "m"]);
    let text = String::from_utf8(host.read("m/index.db")).unwrap();
    assert!(text.contains("\nE\tq\\xff\t1\t1\t"), "{text}");
}

/// An edit in place leaves the directory's time as it was, and the reference
/// does not see it.
#[test]
fn updates_follow_the_pages() {
    let host = sample("mandb-update");
    host.run(BIN, &["-uq", "m"]);
    // A changed page loses the names it no longer has, even with -p.
    host.file("m/man1/a.1", page("a, c", "two"));
    host.run(BIN, &["-uqp", "m"]);
    assert_eq!(names(&host, "m/index.db"), ["a|A|two", "c|C|", "z|B|two"]);
    // A page that is gone stays only with -p.
    std::fs::remove_file(host.path("m/man1/z.1")).unwrap();
    host.run(BIN, &["-uqp", "m"]);
    assert_eq!(names(&host, "m/index.db").len(), 3);
    let (_, out, _) = host.run(BIN, &["-u", "m"]);
    assert!(out.ends_with("1 old database entry was purged.\n"), "{out}");
    assert_eq!(names(&host, "m/index.db"), ["a|A|two", "c|C|"]);
}

#[test]
fn one_file() {
    let host = sample("mandb-file");
    host.run(BIN, &["-uq", "m"]);
    host.file("m/man1/a.1", page("a", "two"))
        .file("m/man1/n.1", page("n", "new"));
    let (status, _, _) = host.run(BIN, &["-uq", "-f", "m/man1/n.1", "m"]);
    assert_eq!(status, 0);
    let found = names(&host, "m/index.db");
    assert_eq!(found, ["a|A|one", "b|C|", "n|A|new", "z|B|one"]);
}

#[test]
fn stray_formatted_pages() {
    let host = sample("mandb-stray");
    let formatted = "S(1)\n\nNAME\n       s, t - stray\n\nSYNOPSIS\n";
    host.file("m/cat1/s.1", formatted);
    let (_, out, _) = host.run(BIN, &["-u", "m"]);
    assert!(out.contains("\n1 stray cat was added.\n"), "{out}");
    assert_eq!(names(&host, "m/index.db")[2..4], ["s|D|stray", "t|E|"]);
}

/// The order the reference reads directories in is the file system's.
#[test]
fn sections_and_languages() {
    let host = sample("mandb-sections");
    host.file("m/man3/q.3pm", page("q", "a module"))
        .file("m/de/man1/a.1", page("a", "eins"));
    let (status, out, _) = host.run(BIN, &["-u", "m"]);
    assert_eq!(status, 0);
    assert!(
        out.contains(
            "\n3 man subdirectories contained newer manual pages.\n4 manual pages were added.\n"
        ),
        "{out}"
    );
    assert_eq!(names(&host, "m/index.db").len(), 4);
    assert_eq!(names(&host, "m/de/index.db"), ["a|A|eins"]);
}

#[test]
fn a_test_writes_nothing() {
    let host = sample("mandb-test");
    host.file("m/man1/bad.1", "no name\n");
    let (status, out, err) = host.run(BIN, &["-ut", "m"]);
    assert_eq!((status, out.as_str()), (0, ""));
    assert!(err.ends_with("whatis parse for bad(1) failed\n"), "{err}");
    assert!(!host.exists("m/index.db"));
}

/// A page that had no usable NAME has no entry to compare with.
#[test]
fn a_repaired_page_is_found() {
    let host = sample("mandb-repaired");
    host.file("m/man1/n.1", "no name\n")
        .touch("m/man1/n.1", 1_700_000_000);
    host.run(BIN, &["-uq", "m"]);
    host.touch("m/index.db", 1_700_000_010)
        .file("m/man1/n.1", page("n", "new"));
    host.run(BIN, &["-uq", "m"]);
    assert_eq!(names(&host, "m/index.db")[2], "n|A|new");
    // Nothing changed since, so nothing is read.
    let (_, out, err) = host.run(BIN, &["-u", "m"]);
    assert!(
        out.contains("\n0 manual pages were added.\n") && err.is_empty(),
        "{out}{err}"
    );
}

#[test]
fn an_alias_follows_a_page_in_another_section() {
    let host = sample("mandb-alias");
    host.file("m/man3/y.3", ".so man1/a.1\n");
    host.run(BIN, &["-uq", "m"]);
    host.file("m/man1/a.1", page("a", "two"));
    let (_, out, _) = host.run(BIN, &["-u", "m"]);
    assert_eq!(
        names(&host, "m/index.db"),
        ["a|A|two", "y|B|two", "z|B|two"]
    );
    assert!(out.contains("\n2 manual pages were added.\n"), "{out}");
}

#[test]
fn a_test_of_one_file_writes_nothing() {
    let host = sample("mandb-test-file");
    host.file("m/man1/bad.1", "no name\n");
    let (status, out, err) = host.run(BIN, &["-ut", "-f", "m/man1/bad.1", "m"]);
    assert_eq!((status, out.as_str()), (0, ""));
    assert!(err.ends_with("whatis parse for bad(1) failed\n"), "{err}");
    assert_eq!(host.run(BIN, &["-ut", "-f", "m/man1/a.1", "m"]).0, 0);
    assert!(!host.exists("m/index.db"));
}

/// The reference reports it and ends with 0.
#[test]
fn an_index_that_cannot_be_written() {
    let host = sample("mandb-unwritable");
    host.directory("m/index.db");
    for options in ["-u", "-uc", "-uq"] {
        let (status, _, err) = host.run(BIN, &[options, "m"]);
        assert_eq!(status, 1, "{options}");
        assert!(
            err.contains("mandb: can't create index cache "),
            "{options}: {err}"
        );
    }
    assert_eq!(host.run(BIN, &["-u", "-f", "m/man1/a.1", "m"]).0, 1);
}

/// Update the index, and check that it is the one that a new start gives.
fn updated(host: &Host) -> Vec<String> {
    host.run(BIN, &["-uq", "m"]);
    let index = host.read("m/index.db");
    host.run(BIN, &["-uqc", "m"]);
    let [index, new] = [index, host.read("m/index.db")].map(|i| String::from_utf8(i).unwrap());
    assert_eq!(index, new);
    names(host, "m/index.db")
}

/// An update of one page tells nothing about the others.
#[test]
fn a_repaired_page_is_found_after_an_update_of_another() {
    let host = sample("mandb-repaired-other");
    host.file("m/man3/n.3", "no name\n")
        .touch("m/man3/n.3", 1_700_000_000);
    host.run(BIN, &["-uq", "m"]);
    host.file("m/man3/n.3", page("n", "new"))
        .touch("m/man3/n.3", 1_700_000_001);
    host.run(BIN, &["-uq", "-f", "m/man1/a.1", "m"]);
    assert_eq!(updated(&host)[2], "n|A|new");
}

#[test]
fn an_alias_goes_and_returns_with_its_page() {
    let host = sample("mandb-alias-returns");
    // The page q gives the name y too, which the alias y comes before.
    host.file("m/man3/y.3", ".so man1/a.1\n")
        .file("m/man3/q.3", page("q, y", "three"));
    let all = ["a|A|one", "b|C|", "q|A|three", "y|B|one", "z|B|one"];
    assert_eq!(updated(&host), all);
    std::fs::rename(host.path("m/man1/a.1"), host.path("a.1")).unwrap();
    assert_eq!(updated(&host), ["q|A|three", "y|C|"]);
    std::fs::rename(host.path("a.1"), host.path("m/man1/a.1")).unwrap();
    assert_eq!(updated(&host), all);
    // The whole section can go as well.
    std::fs::rename(host.path("m/man1"), host.path("man1")).unwrap();
    assert_eq!(updated(&host), ["q|A|three", "y|C|"]);
    std::fs::rename(host.path("man1"), host.path("m/man1")).unwrap();
    assert_eq!(updated(&host), all);
}

/// The page q gives the name y too, which the alias y came before.
#[test]
fn a_name_returns_when_its_alias_goes() {
    // -p keeps the alias until an update without it.
    let host = sample("mandb-name-kept");
    host.file("m/man3/y.3", ".so man1/a.1\n")
        .file("m/man3/q.3", page("q, y", "three"));
    host.run(BIN, &["-uq", "m"]);
    std::fs::remove_file(host.path("m/man3/y.3")).unwrap();
    host.run(BIN, &["-uqp", "m"]);
    assert_eq!(names(&host, "m/index.db")[3], "y|B|one");
    assert_eq!(updated(&host)[2..4], ["q|A|three", "y|C|"]);
    // The alias, its page, and q are in three directories.
    let host = Host::new("mandb-name-sections");
    host.file("m/man1/a.1", page("a", "one"))
        .file("m/man3pm/y.3pm", ".so man1/a.1\n")
        .file("m/man3/q.3pm", page("q, y", "three"));
    host.run(BIN, &["-uq", "m"]);
    assert_eq!(names(&host, "m/index.db")[2], "y|B|one");
    std::fs::rename(host.path("m/man1"), host.path("man1")).unwrap();
    assert_eq!(updated(&host), ["q|A|three", "y|C|"]);
}

/// -f leaves the aliases of its page to the next update.
#[test]
fn an_alias_follows_a_page_updated_alone() {
    let host = sample("mandb-alias-file");
    host.file("m/man3/y.3", ".so man1/a.1\n");
    host.run(BIN, &["-uq", "m"]);
    host.file("m/man1/a.1", page("a", "two"));
    host.run(BIN, &["-uq", "-f", "m/man1/a.1", "m"]);
    assert_eq!(updated(&host), ["a|A|two", "y|B|two", "z|B|two"]);
}
