//! The capture's kernel lists no NUMA nodes, so the suite holds the refusal
//! and the argument errors. These drive the display over sysfs trees laid
//! out as the probes bound over the reference's /sys, with the lines the
//! reference (procps-ng 4.0.7) printed for them, and the usage, help, and
//! version output.
use super::*;
use std::path::PathBuf;

struct Tree(PathBuf);

impl Drop for Tree {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn tree(name: &str) -> Tree {
    let root = std::env::temp_dir().join(format!("hugetop-{name}-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    Tree(root)
}

fn pool(root: &Path, node: u32, size: &str, total: u64, free: u64) {
    let dir = root.join(format!("sys/devices/system/node/node{node}/hugepages/hugepages-{size}"));
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("nr_hugepages"), format!("{total}\n")).unwrap();
    fs::write(dir.join("free_hugepages"), format!("{free}\n")).unwrap();
}

fn lines(root: &Path, numa: bool, human: bool) -> Vec<String> {
    let o = Options { numa, human, once: true, delay: 3 };
    display(&root.join("sys"), &root.join("proc"), &o, "hugetop - Tue Dec 22 21:20:32 2026", WIDTH)
        .into_iter()
        .map(|l| String::from_utf8(l).unwrap())
        .collect()
}

fn header() -> String {
    format!("{HEADER:<78}")
}

#[test]
fn one_node_with_one_pool() {
    let t = tree("one");
    pool(&t.0, 0, "2048kB", 4, 3);
    let title = "hugetop - Tue Dec 22 21:20:32 2026".to_owned();
    assert_eq!(lines(&t.0, false, false), [title.clone(), "node(s): 2.0Mi - 3/4".into(), header()]);
    assert_eq!(lines(&t.0, true, true), [title, "node0: 2.0Mi - 3/4".into(), header()]);
}

#[test]
fn the_summary_adds_the_nodes_by_size() {
    let t = tree("two");
    pool(&t.0, 0, "2048kB", 1024, 700);
    pool(&t.0, 1, "2048kB", 512, 300);
    pool(&t.0, 0, "1048576kB", 2, 1);
    pool(&t.0, 1, "1048576kB", 0, 0);
    assert_eq!(lines(&t.0, false, false)[1], "node(s): 2.0Mi - 1000/1536, 1.0Gi - 1/2");
    // -n follows the directory's order, which differs between hosts.
    let mut per_node = lines(&t.0, true, false)[1..3].to_vec();
    per_node.sort();
    assert_eq!(per_node, ["node0: 2.0Mi - 700/1024, 1.0Gi - 1/2", "node1: 2.0Mi - 300/512, 1.0Gi - 0/0"]);
}

#[test]
fn sizes_and_the_width() {
    let t = tree("sizes");
    for size in ["64kB", "512kB", "1024kB", "3000kB", "32768kB", "1048576kB", "16777216kB", "2048kB"] {
        pool(&t.0, 0, size, 8, 5);
    }
    // Every line stops at 79 columns, and the header is filled to 78.
    assert_eq!(lines(&t.0, false, false)[1], "node(s): 64Ki - 5/8, 512Ki - 5/8, 1.0Mi - 5/8, 2.0Mi - 5/8, 2.9Mi - 5/8, 32Mi -");
    let t = tree("large");
    for size in ["3000kB", "1048576kB", "16777216kB", "4194304000kB"] {
        pool(&t.0, 0, size, 2, 1);
    }
    assert_eq!(lines(&t.0, false, false)[1], "node(s): 2.9Mi - 1/2, 1.0Gi - 1/2, 16Gi - 1/2, 3.9Ti - 1/2");
}

#[test]
fn nodes_need_their_pools() {
    let t = tree("missing");
    assert_eq!(nodes(&t.0.join("sys")), None);
    // A readable node directory that lists no node.
    fs::create_dir_all(t.0.join("sys/devices/system/node/power")).unwrap();
    fs::write(t.0.join("sys/devices/system/node/possible"), "0\n").unwrap();
    assert_eq!(nodes(&t.0.join("sys")), None);
    fs::create_dir_all(t.0.join("sys/devices/system/node/node0")).unwrap();
    assert_eq!(nodes(&t.0.join("sys")), None);
    // Breenix's layout: the system pool directory and no nodes.
    let b = tree("breenix");
    fs::create_dir_all(b.0.join("sys/kernel/mm/hugepages/hugepages-2048kB")).unwrap();
    assert_eq!(nodes(&b.0.join("sys")), None);
}

#[test]
fn processes_that_hold_huge_pages() {
    // No process in the capture holds a huge page, so the rows follow the
    // header's columns: counts of default-size pages, or sizes with -H.
    let t = tree("proc");
    pool(&t.0, 0, "2048kB", 4, 3);
    let proc = t.0.join("proc");
    for (pid, comm, shared, private) in [(42, "database", 0, 2097152), (7, "plain", 0, 0), (1, "init", 4096, 8192)] {
        let dir = proc.join(pid.to_string());
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("comm"), format!("{comm}\n")).unwrap();
        fs::write(dir.join("smaps_rollup"), format!("Rss: 4 kB\nShared_Hugetlb: {shared} kB\nPrivate_Hugetlb: {private} kB\n")).unwrap();
    }
    fs::write(proc.join("meminfo"), "MemTotal: 1000 kB\nHugepagesize:       2048 kB\n").unwrap();
    assert_eq!(lines(&t.0, false, false)[3..], ["       1          2          4 init", "      42          0       1024 database"]);
    assert_eq!(lines(&t.0, false, true)[3..], ["       1      4.0Mi      8.0Mi init", "      42      0.0Ki      2.0Gi database"]);
}

fn call(args: &[&str]) -> (Option<u8>, String, String) {
    let args: Vec<OsString> = args.iter().map(OsString::from).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let status = options(&args, &mut out, &mut err).err();
    (status, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())
}

#[test]
fn usage_errors() {
    // bcapture leaves usage text to be written by hand; these are as the
    // reference wrote them.
    assert_eq!(call(&["-x"]), (Some(1), String::new(), format!("hugetop: invalid option -- 'x'\n{USAGE}")));
    assert_eq!(call(&["--bogus"]), (Some(1), String::new(), format!("hugetop: unrecognized option '--bogus'\n{USAGE}")));
    assert_eq!(call(&["-d"]), (Some(1), String::new(), format!("hugetop: option requires an argument -- 'd'\n{USAGE}")));
    assert_eq!(call(&["-o", "extra"]).0, None);
}

#[test]
fn help_and_version() {
    assert_eq!(call(&["--help"]), (Some(0), USAGE.to_owned(), String::new()));
    let (status, out, _) = call(&["-V"]);
    assert_eq!(status, Some(0));
    assert!(out.starts_with("hugetop (Wonderland) "));
}
