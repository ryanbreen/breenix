//! What the suite cannot hold: Wonderland's own words, and the places where it
//! follows the manual and the reference does not (suite/README.md).
use std::{
    fs,
    path::PathBuf,
    process::{Command, Output, Stdio},
};

fn text(bytes: &[u8]) -> &str {
    std::str::from_utf8(bytes).unwrap()
}

const TEA: &str =
    "This is tea.info.\n\n\x1f\nFile: tea.info,  Node: Top,  Next: Water,  Up: (dir)\n\n\
    Tea\n\n* Menu:\n\n* Water::\n* Index::\n\n\
    \x1f\nFile: tea.info,  Node: Water,  Next: Index,  Prev: Top,  Up: Top\n\nBoil it.\n\n\
    \x1f\nFile: tea.info,  Node: Index,  Prev: Water,  Up: Top\n\n\0\x08[index\0\x08]\n* Menu:\n\n\
    * kettle:      Water.   (line 3)\n\n";
const DIR: &str = "Kitchen manuals.\n\n\x1f\nFile: dir,\tNode: Top\n\n* Menu:\n\nKitchen\n\
    * Tea: (tea).     How to make tea.\n";

struct Dir(PathBuf);
impl Dir {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("info-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(path.join("info")).unwrap();
        fs::write(path.join("info/tea.info"), TEA).unwrap();
        Self(path)
    }
    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_info"))
            .args(args)
            .current_dir(&self.0)
            .env("INFOPATH", "info")
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }
}
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn help_and_version() {
    let dir = Dir::new("help");
    let help = dir.run(&["--help"]);
    assert_eq!(help.status.code(), Some(0));
    assert!(text(&help.stdout).starts_with("Usage: info [OPTION]... [WORD]...\n"));
    assert_eq!(help.stdout, dir.run(&["-h"]).stdout);
    let version = dir.run(&["--version"]);
    let first = format!("info (Wonderland) {}", env!("CARGO_PKG_VERSION"));
    assert_eq!(text(&version.stdout).lines().next(), Some(first.as_str()));
}

#[test]
fn a_wrong_option_is_an_error() {
    let dir = Dir::new("option");
    for args in [&["--nosuch"][..], &["-f"], &["--where=x"]] {
        let run = dir.run(args);
        assert_eq!((run.status.code(), text(&run.stdout)), (Some(1), ""));
        assert!(text(&run.stderr).starts_with("info: "), "{args:?}");
    }
}

#[test]
fn no_directory_file_is_an_error() {
    // The reference prints nothing, with status 0.
    let dir = Dir::new("directory");
    let run = dir.run(&[]);
    assert_eq!((run.status.code(), text(&run.stdout)), (Some(1), ""));
    assert_eq!(
        text(&run.stderr),
        "info: No 'dir' file with a menu of manuals was found\n"
    );
    // A manual is found by the name of its file all the same.
    assert_eq!(dir.run(&["tea"]).status.code(), Some(0));
}

#[test]
fn index_search_prints_the_node() {
    // The reference prints the top node, and all below it.
    let dir = Dir::new("index");
    let run = dir.run(&["--index-search=KETT", "tea"]);
    assert_eq!((run.status.code(), text(&run.stderr)), (Some(0), ""));
    assert!(text(&run.stdout).starts_with("File: tea.info,  Node: Water,"));
    assert!(!text(&run.stdout).contains("Node: Top"));
    let run = dir.run(&["--index-search=pan", "tea"]);
    assert_eq!(run.status.code(), Some(1));
    assert_eq!(
        text(&run.stderr),
        "info: No index entries containing 'pan'\n"
    );
}

#[test]
fn all_where_names_each_file_once() {
    let dir = Dir::new("where");
    fs::write(dir.0.join("info/dir"), DIR).unwrap();
    fs::create_dir(dir.0.join("more")).unwrap();
    fs::write(dir.0.join("more/tea.info"), TEA).unwrap();
    let run = dir.run(&["-a", "-w", "-d", "more", "tea"]);
    assert_eq!(text(&run.stdout), "./more/tea.info\n./info/tea.info\n");
}

#[test]
fn a_damaged_manual_is_an_error() {
    let dir = Dir::new("damaged");
    for (name, start) in [
        ("a.info.gz", &b"\x1f\x8b\x08\0\0\0\0\0\0\x03\xff\xff"[..]),
        ("b.info.bz2", b"BZh9damaged"),
        ("c.info.xz", b"\xfd7zXZ\0damaged"),
        ("d.info", b"no nodes here\n"),
    ] {
        fs::write(dir.0.join("info").join(name), start).unwrap();
        let run = dir.run(&["-f", &name[..1]]);
        assert_eq!(
            (run.status.code(), text(&run.stdout)),
            (Some(1), ""),
            "{name}"
        );
        assert!(text(&run.stderr).starts_with("info: "), "{name}");
    }
}

#[test]
fn all_goes_on_in_each_manual() {
    // The reference prints the top of the first manual, whatever the words.
    let dir = Dir::new("all");
    for (name, body) in [("more", "Steep it."), ("last", "Pour it.")] {
        fs::create_dir(dir.0.join(name)).unwrap();
        let mut tea = TEA.replace("Boil it.", body);
        if name == "last" {
            tea = tea.replace("Water", "Milk");
        }
        fs::write(dir.0.join(name).join("tea.info"), tea).unwrap();
    }
    let all = ["-a", "-d", "more", "-d", "last", "-o", "-", "tea"];
    let run = |rest: &[&str]| {
        let run = dir.run(&[&all[..], rest].concat());
        let (out, err) = (text(&run.stdout), text(&run.stderr));
        (run.status.code(), out.to_string(), err.to_string())
    };
    let node = |name: &str, body: &str| {
        format!("File: tea.info,  Node: {name},  Next: Index,  Prev: Top,  Up: Top\n\n{body}\n\n")
    };
    let both = node("Water", "Steep it.") + &node("Water", "Boil it.");
    // The manuals without the entry are left out.
    assert_eq!(run(&["Water"]), (Some(0), both.clone(), String::new()));
    let milk = node("Milk", "Pour it.");
    assert_eq!(run(&["milk"]), (Some(0), milk.clone(), String::new()));
    let (status, out, err) = run(&["sugar"]);
    assert_eq!(status, Some(1));
    assert!(out.starts_with("File: tea.info,  Node: Top,"));
    assert_eq!(err, "info: No menu item 'sugar' in node '(tea.info)Top'\n");
    // The other ways to a node are the same.
    assert_eq!(
        run(&["-n", "Water"]),
        (Some(0), both.clone(), String::new())
    );
    let kettle = run(&["--index-search=kettle"]);
    assert_eq!(
        kettle,
        (
            Some(0),
            node("Water", "Steep it.") + &milk + &node("Water", "Boil it."),
            String::new()
        )
    );
}

#[test]
fn all_leaves_out_a_manual_without_the_invocation() {
    let dir = Dir::new("usage");
    fs::create_dir(dir.0.join("more")).unwrap();
    let invoked = TEA.replace("Water", "Invoking tea");
    let run = |more: &str, rest: &[&str]| {
        fs::write(dir.0.join("more/tea.info"), more).unwrap();
        let all = ["-a", "-O", "-d", "info", "-d", "more", "-o", "-", "tea"];
        let run = dir.run(&[&all[..], rest].concat());
        assert_eq!((run.status.code(), text(&run.stderr)), (Some(0), ""));
        text(&run.stdout).to_string()
    };
    let one = |name: &str| dir.run(&["-d", "more", "-o", "-", "tea", name]).stdout;
    let out = run(&invoked, &[]);
    assert!(out.starts_with("File: tea.info,  Node: Invoking tea,"));
    assert_eq!(out.as_bytes(), one("Invoking tea"));
    // The words go on from that node, so a manual without it has no such place.
    let below = "\n* Menu:\n\n* Index::\n";
    let menu = invoked.replace("Boil it.\n", &format!("Boil it.\n{below}"));
    let listed = TEA.replace("* kettle", "* kettles");
    fs::write(dir.0.join("info/tea.info"), listed).unwrap();
    let out = run(&menu, &["Index"]);
    assert_eq!(out.as_bytes(), one("Index"));
    // That is so when the words lead nowhere from there, too.
    fs::write(dir.0.join("more/tea.info"), &invoked).unwrap();
    let missing = dir.run(&["-a", "-O", "-d", "more", "-o", "-", "tea", "Index"]);
    assert_eq!(missing.status.code(), Some(1));
    assert_eq!(missing.stdout, one("Invoking tea"));
    assert_eq!(
        text(&missing.stderr),
        "info: No menu item 'Index' in node '(tea.info)Invoking tea'\n"
    );
    // --node chooses another node, which both have.
    let out = run(&menu, &["-n", "Index"]);
    assert_eq!(out.matches("Node: Index").count(), 2);
    // When no manual has one, each is shown from its top, as one alone is.
    let out = run(TEA, &[]);
    assert_eq!(out.matches("Node: Top").count(), 2);
}
