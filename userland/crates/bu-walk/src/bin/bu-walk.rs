//! Recursive ls probe and a deterministic two-device topology.
#![forbid(unsafe_code)]
use bu_walk::{walk, Disk, Event, FileSystem, Follow, Node, Options};
use std::{
    io,
    path::{Path, PathBuf},
};
struct Tree;
impl FileSystem for Tree {
    fn stat(&self, p: &Path, _follow: bool) -> io::Result<Node> {
        let (dev, ino) = match p.to_str().unwrap() {
            "/" | "protected" | "r/root" => (1, 1),
            "r" | "r/a/up" | "r/b/up" => (1, 2),
            "r/a" | "r/b" => (1, 3),
            "r/mount" => (2, 2),
            _ => panic!("{p:?}"),
        };
        Ok(Node {
            dev,
            ino,
            directory: true,
            symlink: false,
        })
    }
    fn children(&self, p: &Path) -> io::Result<Vec<PathBuf>> {
        let names: &[&str] = match p.to_str().unwrap() {
            "r" => &["root", "mount", "b", "a"],
            "r/a" | "r/b" => &["up"],
            _ => panic!("entered {p:?}"),
        };
        Ok(names.iter().map(|n| p.join(n)).collect())
    }
}
fn main() {
    let arg = std::env::args_os().nth(1).unwrap();
    if arg == "guards" {
        assert!(bu_walk::matches(r"*.[a-z]?\*", "file.rs*"));
        assert!(!bu_walk::matches("[!a-z]*", "file"));
        assert!(bu_walk::matches("*a*b", "αabxab"));
        assert!(bu_walk::matches("[[:digit:]]*", "1report"));
        assert!(!bu_walk::matches("[![:digit:]]*", "2report"));
        assert!(bu_walk::matches("[a[:upper:]][[:space:][:digit:]]", "B "));
        let opts = Options {
            follow: Follow::Logical,
            one_file_system: true,
            preserve_root: true,
        };
        let mut seen = vec![];
        for start in ["protected", "r"] {
            walk(&Tree, Path::new(start), opts, |path, event| {
                seen.push((path.to_str().unwrap().to_owned(), event.unwrap()));
            });
        }
        use Event::*;
        assert_eq!(
            seen,
            [
                ("protected", Protected),
                ("r", Enter),
                ("r/a", Enter),
                ("r/a/up", Cycle),
                ("r/a", Leave),
                ("r/b", Enter),
                ("r/b/up", Cycle),
                ("r/b", Leave),
                ("r/mount", Boundary),
                ("r/root", Protected),
                ("r", Leave)
            ]
            .map(|(p, e)| (p.to_owned(), e))
        );
        println!("ok");
        return;
    }
    let follow = match arg.to_str().unwrap_or_default() {
        "-1RH" => Follow::Arguments,
        "-1RL" => Follow::Logical,
        "-1RF" => Follow::Physical,
        _ => unreachable!(),
    };
    let root = std::env::args_os().nth(2).unwrap();
    walk(
        &Disk,
        Path::new(&root),
        Options {
            follow,
            ..Options::default()
        },
        |path, event| {
            use std::io::Write;
            let mut out = io::stdout().lock();
            let name = path.file_name().unwrap().as_encoded_bytes();
            match event.unwrap() {
                Event::Enter => {
                    if path != Path::new(&root) {
                        out.write_all(name).unwrap();
                        writeln!(out, "\n").unwrap();
                    }
                    out.write_all(path.as_os_str().as_encoded_bytes()).unwrap();
                    writeln!(out, ":").unwrap();
                }
                Event::Leaf(node) => {
                    out.write_all(name).unwrap();
                    writeln!(
                        out,
                        "{}",
                        if node.symlink && arg == "-1RF" {
                            "@"
                        } else {
                            ""
                        }
                    )
                    .unwrap();
                }
                Event::Leave => (),
                other => panic!("{other:?}"),
            }
        },
    );
}
