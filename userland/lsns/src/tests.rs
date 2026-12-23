//! What a capture cannot show: namespace numbers differ from run to run, and
//! the pinned container may not create a namespace. These tests lay out a proc
//! filesystem like the one of a privileged container with nested and
//! persistent namespaces. The expected tables are util-linux 2.41.5's lsns's
//! there, observed as a black box.
use super::*;
use std::{fs, os::unix::fs::symlink};

const USER: u64 = 4026531837;
const MNT: u64 = 4026532620;
const UTS: u64 = 4026532635;
const PID: u64 = 4026532646;
const NET: u64 = 4026532651;
const HELD_NET: u64 = 4026532822;
const HELD_UTS: u64 = 4026532950;
const INNER_USER: u64 = 4026532951;
const INNER_MNT: u64 = 4026532952;
const INNER_PID: u64 = 4026532953;

/// No process or mount has it, but in a system with a middle INNER_USER is its
/// child.
const MIDDLE_USER: u64 = 4026532900;

struct Fake {
    root: PathBuf,
    middle: bool,
}

impl Kernel for Fake {
    fn chain(&mut self, path: &Path, kind: &'static str) -> Vec<Known> {
        let id = match path.strip_prefix(self.root.join("proc")) {
            Ok(_) => identity(fs::read_link(path).unwrap().as_os_str().as_bytes()).unwrap().1,
            Err(_) if path == Path::new("/run/n1") => HELD_NET,
            Err(_) => HELD_UTS,
        };
        assert!(id == HELD_NET || id == HELD_UTS || path.to_str().unwrap().ends_with(kind));
        let above = if self.middle { MIDDLE_USER } else { USER };
        let mut chain: Vec<Known> = Vec::new();
        let mut next = vec![(id, kind)];
        while let Some((id, kind)) = next.pop() {
            let parent = match id {
                INNER_USER => above,
                MIDDLE_USER => USER,
                INNER_PID => PID,
                _ => 0,
            };
            let owner = match id {
                USER => 0,
                INNER_USER => above,
                INNER_MNT | INNER_PID => INNER_USER,
                _ => USER,
            };
            chain.push((id, kind, Relations { parent, owner, uid: Some(0) }));
            next.extend([(owner, "user"), (parent, kind)].into_iter().filter(|(id, _)| *id != 0));
        }
        chain
    }
    fn network_id(&mut self, _: &Path) -> String {
        "unassigned".into()
    }
}

struct System {
    root: PathBuf,
    middle: bool,
}

impl System {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!("lsns-{name}-{}", std::process::id()));
        fs::create_dir_all(root.join("etc")).unwrap();
        fs::write(root.join("etc/passwd"), "root:x:0:0:root:/root:/bin/sh\n").unwrap();
        let outer = [("user", USER), ("mnt", MNT), ("uts", UTS), ("pid", PID), ("net", NET)];
        let inner = [("user", INNER_USER), ("mnt", INNER_MNT), ("uts", UTS), ("pid", PID), ("net", NET)];
        let deepest = [("user", INNER_USER), ("mnt", INNER_MNT), ("uts", UTS), ("pid", INNER_PID), ("net", NET)];
        for (pid, parent, uid, command, spaces) in [
            (1, 0, 0, "init", outer),
            (7, 1, 0, "sh run", outer),
            (103, 7, 0, "unshare -U", inner),
            (105, 103, 1000, "sh -c x", deepest),
            (106, 105, 1000, "", deepest),
        ] {
            let dir = root.join(format!("proc/{pid}"));
            fs::create_dir_all(dir.join("ns")).unwrap();
            fs::write(dir.join("stat"), format!("{pid} (comm {pid}) S {parent} 0 0 0 0 0 0\n")).unwrap();
            fs::write(dir.join("status"), format!("Name:\tx\nPid:\t{pid}\nUid:\t9\t{uid}\t9\t9\n")).unwrap();
            fs::write(dir.join("cmdline"), command.replace(' ', "\0")).unwrap();
            for (kind, id) in spaces {
                symlink(format!("{kind}:[{id}]"), dir.join("ns").join(kind)).unwrap();
            }
        }
        // A process that ends while lsns reads leaves nothing behind.
        fs::create_dir_all(root.join("proc/300")).unwrap();
        symlink("1", root.join("proc/self")).unwrap();
        let mounts = format!(
            "20 1 0:5 / / rw - overlay overlay rw\n30 20 0:4 net:[{HELD_NET}] /run/n1 rw - nsfs nsfs rw
31 20 0:4 net:[{HELD_NET}] /run/n2 rw - nsfs nsfs rw\n32 20 0:4 uts:[{HELD_UTS}] /run/u1 rw - nsfs nsfs rw\n"
        );
        fs::write(root.join("proc/1/mountinfo"), mounts).unwrap();
        Self { root, middle: false }
    }
    fn call(&self, args: &[&str]) -> (u8, String, String) {
        let args: Vec<OsString> = args.iter().map(OsString::from).collect();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let status = run(&args, &self.root, &mut Fake { root: self.root.clone(), middle: self.middle }, &mut out, &mut err);
        // Whether the tree is ASCII depends on the locale of the test run.
        let out = String::from_utf8(out).unwrap().replace("├─", "|-").replace("└─", "`-").replace("│ ", "| ");
        (status, out, String::from_utf8(err).unwrap())
    }
    /// The output with the spaces the reference puts at the ends of lines
    /// shown as `$`.
    fn table(&self, line: &str) -> String {
        let (status, out, err) = self.call(&line.split(' ').filter(|word| !word.is_empty()).collect::<Vec<_>>());
        assert_eq!((status, err.as_str()), (0, ""), "{line}");
        out.lines().map(|line| if line.ends_with(' ') { format!("{line}$\n") } else { format!("{line}\n") }).collect()
    }
}
impl Drop for System {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn every_namespace_shows_its_first_process() {
    let system = System::new("list");
    assert_eq!(
        system.table(""),
        "        NS TYPE  NPROCS   PID USER COMMAND
4026531837 user       2     1 root init
4026532620 mnt        2     1 root init
4026532635 uts        5     1 root init
4026532646 pid        3     1 root init
4026532651 net        5     1 root init
4026532822 net        0       root $
4026532950 uts        0       root $
4026532951 user       3   103 root unshare -U
4026532952 mnt        3   103 root unshare -U
4026532953 pid        2   105 1000 `-sh -c x
"
    );
    assert_eq!(system.table("-l -t pid"), system.table("-t pid").replace("`-", ""));
    assert_eq!(
        system.table("-t net"),
        "        NS TYPE NPROCS PID USER    NETNSID NSFS    COMMAND
4026532651 net       5   1 root unassigned         init
4026532822 net       0     root            /run/n1 $
                                           /run/n2 $
"
    );
    assert_eq!(system.table("-p 105 -n -o NS,PID"), "4026532635     1
4026532651     1
4026532951   103
4026532952   103
4026532953   105
");
    assert_eq!(system.table("-p 99999999"), "");
}

#[test]
fn a_persistent_namespace_has_no_process() {
    let system = System::new("held");
    assert_eq!(
        system.table("-P --output-all"),
        "        NS TYPE PATH NPROCS PID PPID COMMAND UID USER NETNSID NSFS    PNS        ONS
4026532822 net            0                    0 root         /run/n1   0 4026531837
                                                              /run/n2     $
4026532950 uts            0                    0 root         /run/u1   0 4026531837
"
    );
    assert_eq!(system.table("-P -r"), "NS TYPE NPROCS PID USER COMMAND
4026532822 net 0  root $
4026532950 uts 0  root $
");
    assert_eq!(
        system.table("-P -T"),
        "NS           TYPE  NPROCS PID USER COMMAND
4026531837   user       2   1 root init
|-4026532822 net        0     root $
`-4026532950 uts        0     root $
"
    );
    assert_eq!(system.table("-P -W -t net -n -o NSFS"), "/run/n1,/run/n2\n");
    assert!(system.table("-P -J -o NSFS,PID").contains("\"nsfs\": \"/run/n1,/run/n2\",\n         \"pid\": null\n"));
}

/// Its number shows as a parent, so it has a row of its own.
#[test]
fn a_namespace_that_only_a_child_keeps_has_a_row() {
    let mut system = System::new("child");
    system.middle = true;
    assert_eq!(system.table("-P -t user -o NS,TYPE,NPROCS,PID,USER,PNS,ONS"), "        NS TYPE  NPROCS PID USER        PNS        ONS
4026532900 user       0     root 4026531837 4026531837
");
    assert_eq!(system.table("-n -t user -o NS"), "4026531837\n4026532900\n4026532951\n");
    assert_eq!(system.table("4026532900"), "");
    assert_eq!(system.table("--tree=parent -t user -n -o NS"), "4026531837\n`-4026532900\n  `-4026532951\n");
    // A process belongs to its own namespace, not to those above it.
    assert_eq!(system.table("-p 103 -t user -n -o NS"), "4026532951\n");
}

#[test]
fn trees_follow_the_owner_or_the_parent() {
    let system = System::new("tree");
    assert_eq!(
        system.table("-T"),
        "NS             TYPE  NPROCS   PID USER COMMAND
4026531837     user       2     1 root init
|-4026532620   mnt        2     1 root init
|-4026532635   uts        5     1 root init
|-4026532646   pid        3     1 root init
|-4026532651   net        5     1 root init
|-4026532822   net        0       root $
|-4026532950   uts        0       root $
`-4026532951   user       3   103 root unshare -U
  |-4026532952 mnt        3   103 root unshare -U
  `-4026532953 pid        2   105 1000 sh -c x
"
    );
    assert_eq!(
        system.table("--tree=parent -p 103 -n -o NS,TYPE"),
        "4026531837   user
`-4026532951 user
4026532635   uts
4026532646   pid
4026532651   net
4026532952   mnt
"
    );
    assert_eq!(
        system.table("--tree=parent -t pid -o TYPE,NS,PNS,ONS"),
        "TYPE NS                  PNS        ONS
pid  4026532646            0 4026531837
pid  `-4026532953 4026532646 4026532951
"
    );
}

#[test]
fn an_operand_lists_the_processes_inside() {
    let system = System::new("inside");
    assert_eq!(
        system.table("4026532651"),
        "  PID PPID USER COMMAND
    1    0 root init
    7    1 root `-sh run
  103    7 root   `-unshare -U
  105  103 1000     `-sh -c x
  106  105 1000       `-comm 106
"
    );
    assert_eq!(system.table("-T -n 4026532953"), "  105   103 1000 sh -c x\n  106   105 1000 comm 106\n");
    assert_eq!(system.table("4026532822"), "");
    assert_eq!(system.table("-n -o PATH 4026532952").lines().count(), 3);
    assert_eq!(system.call(&["5"]), (1, String::new(), "lsns: not found namespace: 5\n".into()));
    assert_eq!(system.call(&["-t", "ipc", "4026532651"]).0, 1);
}

#[test]
fn a_filter_picks_rows() {
    let system = System::new("filter");
    let ids = |expression: &str| system.call(&["-n", "-o", "TYPE,PID", "-Q", expression]).1;
    assert_eq!(ids("NPROCS >= 2 and USER != 'root'"), "pid     105\n");
    assert_eq!(ids("ONS == 4026532951"), "mnt     103\npid     105\n");
    assert_eq!(ids("NSFS =~ 'n2'"), "net   \n");
    assert_eq!(
        system.call(&["-Q", "FOO == 1"]),
        (1, String::new(), "lsns: unknown column: FOO\nlsns: failed to initialize filter\n".into())
    );
    let (status, _, err) = system.call(&["-Q", "bad =="]);
    assert_eq!(status, 1);
    assert!(err.starts_with("lsns: unknown column: bad\n"), "{err}");
    assert!(system.call(&["-Q", "(TYPE == 'uts'"]).2.starts_with("lsns: failed to parse \"(TYPE == 'uts'\": "));
}

/// Breenix has /proc without namespaces until its kernel work lands, and
/// macOS and FreeBSD have none.
#[test]
fn a_system_without_namespaces_is_an_error() {
    let system = System::new("none");
    fs::remove_file(system.root.join("proc/self")).unwrap();
    let (status, out, err) = system.call(&[]);
    assert_eq!((status, out.as_str()), (1, ""));
    assert!(err.ends_with("/proc/self/ns: No such file or directory\n"), "{err}");
}
