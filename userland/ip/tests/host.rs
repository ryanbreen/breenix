//! What no captured case can show: our own version text, a kernel without
//! netlink(7), and a write to a file of sysctl(8). One test also tries more
//! refused numbers than are worth a case each.
use std::path::{Path, PathBuf};
use std::process::Command;
use std::{env, fs};

/// A fixture root of its own for each test.
struct Root(PathBuf);
impl Root {
    fn new(name: &str, files: &[(&str, &str)]) -> Self {
        let root = env::temp_dir().join(format!("ip-{name}-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        for (path, text) in files {
            let path = root.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        Self(root)
    }
}
impl Drop for Root {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn ip(root: &Path, args: &[&str]) -> (String, String, Option<i32>) {
    let out = Command::new(env!("CARGO_BIN_EXE_ip"))
        .args(args)
        .env("BU_NETCFG_ROOT", root)
        .output()
        .unwrap();
    let text = |b| String::from_utf8(b).unwrap();
    (text(out.stdout), text(out.stderr), out.status.code())
}

#[test]
fn the_version_is_our_own() {
    let line = concat!("ip (Wonderland) ", env!("CARGO_PKG_VERSION"), "\n");
    for option in ["-V", "-Version"] {
        let got = ip(Path::new("/"), &[option]);
        assert_eq!(got, (line.into(), String::new(), Some(0)), "{option}");
    }
}

#[test]
fn the_arp_table_answers_for_ipv4_neighbours_alone() {
    let root = Root::new(
        "arp",
        &[
            (
                "proc/net/arp",
                "IP address HW type Flags HW address Mask Device\n\
                 127.0.0.1 0x1 0x6 02:00:00:00:00:03 * test0\n",
            ),
            (
                "proc/net/dev",
                "Inter-|\n face |\n test0: 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0\n",
            ),
            (
                "ioctl",
                "test0 3 43 1 1400 02:00:00:00:00:03 7f000001 ff000000 0\n",
            ),
        ],
    );
    let shown = |args: &[&str]| {
        let (out, err, status) = ip(&root.0, args);
        assert_eq!((err.as_str(), status), ("", Some(0)), "{args:?}");
        out
    };
    for args in [&["-j", "neigh", "show"][..], &["-4", "-j", "neigh", "show"]] {
        assert!(shown(args).contains("\"dst\":\"127.0.0.1\""), "{args:?}");
    }
    for args in [
        &["-6", "-j", "neigh", "show"][..],
        &["-j", "neigh", "show", "proxy"],
        &["-j", "neigh", "show", "master", "test0"],
    ] {
        assert_eq!(shown(args), "[]\n", "{args:?}");
    }
}

#[test]
fn flushing_the_route_cache_deletes_no_route() {
    const FLUSH: &str = "proc/sys/net/ipv4/route/flush";
    // The empty transcript refuses every request to the kernel.
    let root = Root::new("cache", &[("kernel", ""), (FLUSH, "")]);
    let said = "*** IPv4 routing cache is flushed.\n";
    let got = ip(&root.0, &["-s", "route", "flush", "cache"]);
    assert_eq!(got, (said.into(), String::new(), Some(0)));
    assert_eq!(fs::read_to_string(root.0.join(FLUSH)).unwrap(), "1\n");
    fs::remove_file(root.0.join(FLUSH)).unwrap();
    let refused = format!("Cannot open \"/{FLUSH}\": No such file or directory\n");
    let got = ip(&root.0, &["route", "flush", "table", "cache"]);
    assert_eq!(got, (String::new(), refused, Some(1)));
}

#[test]
fn a_number_too_great_for_its_field_is_refused() {
    // The empty transcript refuses every request to the kernel. The messages
    // are those of iproute2 6.15.0 for the same arguments.
    let root = Root::new("numbers", &[("kernel", "")]);
    for (command, word, why) in [
        (
            "route flush table 101 proto",
            "260",
            "invalid \"protocol\"\n",
        ),
        ("route flush table 101 scope", "256", "invalid \"scope\"\n"),
        (
            "route flush table 101 type",
            "257",
            "node type value is invalid\n",
        ),
        (
            "route flush table 101 tos",
            "0x100",
            "TOS value is invalid\n",
        ),
        (
            "route flush table 101 realms",
            "1/65541",
            "invalid realms\n",
        ),
        ("route flush table 101 realms", "65537/", "invalid realms\n"),
        ("route flush table 101 realms", "1//", "invalid realms\n"),
        (
            "route del 127.9.0.0/16 proto",
            "256",
            "\"protocol\" value is invalid\n",
        ),
        (
            "route del 127.9.0.0/16 scope",
            "509",
            "invalid \"scope\" value\n",
        ),
        (
            "route del 127.9.0.0/16 tos",
            "0x110",
            "\"tos\" value is invalid\n",
        ),
        (
            "route add 127.9.0.0/16 realms",
            "65536/5",
            "\"realm\" value is invalid\n",
        ),
        ("route get 127.9.0.1 tos", "0x110", "TOS value is invalid\n"),
        ("rule flush dsfield", "0x110", "TOS value is invalid\n"),
        (
            "rule del protocol",
            "256",
            "\"protocol\" value is invalid\n",
        ),
        ("rule add realms", "1/65537", "invalid realms\n"),
        ("addr flush scope", "510", "invalid \"scope\"\n"),
        ("addr flush proto", "256", "\"proto\" value is invalid\n"),
        ("addr add 127.9.0.1/8 scope", "256", "invalid scope value."),
        (
            "addr add 127.9.0.1/8 proto",
            "257",
            "\"proto\" value is invalid\n",
        ),
        ("neigh flush nud", "384", "nud state is bad"),
        ("neigh flush protocol", "260", "invalid \"protocol\"\n"),
        (
            "neigh add 127.9.0.1 protocol",
            "260",
            "\"protocol\" value is invalid\n",
        ),
        ("link add name test5 type vlan id", "65543", "id is invalid"),
    ] {
        let args: Vec<_> = command.split(' ').chain([word]).collect();
        let want = format!("Error: argument \"{word}\" is wrong: {why}\n");
        let got = ip(&root.0, &args);
        assert_eq!(got, (String::new(), want, Some(255)), "{args:?}");
    }
}
