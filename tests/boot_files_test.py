#!/usr/bin/env python3
"""Run etc-reconcile and init's network step against a tree, with mounts and accounts that the check plays."""

import os
from pathlib import Path
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
PROGRAMS = ROOT / "userspace/programs/src"

HARNESS = r'''
#![cfg(test)]
mod played {
    pub mod breenix_suite {
        pub mod layout { pub const TABLE: &str = "dir dev 0755 0 0\ndir proc 0555 0 0\ndir sys 0555 0 0\ndir var 0755 0 0\n"; }
    }
    pub mod libbreenix {
        /// A mount is a link to its source, and somebody always looks into it.
        pub mod fs {
            pub const MS_BIND: u64 = 0x1000;
            pub const MNT_DETACH: u32 = 2;
            pub unsafe fn mount(source: &str, target: &str, _: &str, _: u64, _: *const core::ffi::c_void) -> Result<(), String> {
                std::fs::remove_dir(target).unwrap();
                std::os::unix::fs::symlink(source, target).map_err(|e| e.to_string())
            }
            pub fn umount2(target: &str, flags: u32) -> Result<(), String> {
                if !std::fs::symlink_metadata(target).is_ok_and(|there| there.is_symlink()) {
                    return Err("not a mount".into());
                }
                if flags & MNT_DETACH == 0 {
                    return Err("busy".into());
                }
                std::fs::remove_file(target).unwrap();
                std::fs::create_dir(target).map_err(|e| e.to_string())
            }
        }
        pub mod etc_reconcile {
            pub struct Report { pub staged: bool, pub corrected: Vec<String> }
            impl Report {
                pub fn lines(&self) -> Vec<String> { Vec::new() }
                pub fn restored_line(&self) -> Option<String> { None }
            }
            pub fn reconcile_selected(_: &std::path::Path) -> Result<Report, String> { Ok(Report { staged: false, corrected: Vec::new() }) }
            /// The accounts refuse in a tree that has a file `refuse`.
            pub fn complete(root: &std::path::Path, _: &str) -> Result<Vec<String>, String> {
                if root.join("refuse").exists() { Err("the accounts refused".into()) } else { Ok(Vec::new()) }
            }
        }
        pub mod accounts { pub mod policy { pub fn unusable(_: &std::path::Path) -> Option<String> { None } } }
        pub mod syscall {
            pub mod nr { pub const GETRANDOM: u64 = 0; }
            pub mod raw { pub unsafe fn syscall3(_: u64, _: u64, length: u64, _: u64) -> u64 { length } }
        }
    }
    /// No port is there.
    pub mod fixed_address {
        pub fn end_dhcp(_: &str) -> Result<(), String> { Ok(()) }
        pub fn or_dhcp(_: &str) -> Result<bool, String> { Ok(false) }
    }
    /// std::fs, which tells what init does after the key's file is written.
    pub mod files {
        pub use std::fs::*;
        use std::{cell::RefCell, io, path::Path};
        thread_local! { pub static DONE: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) }; }
        fn done(what: &str, path: &Path) {
            DONE.with_borrow_mut(|all| all.push(format!("{what} {}", path.file_name().map_or("".into(), |name| name.to_string_lossy()))));
        }
        pub fn rename(from: &Path, to: &Path) -> io::Result<()> { done("rename", to); std::fs::rename(from, to) }
        pub fn write(path: &str, _: String) -> io::Result<()> { done("kernel", Path::new(path)); Ok(()) }
        pub struct File<'a>(&'a Path);
        impl<'a> File<'a> {
            pub fn open(path: &'a Path) -> io::Result<Self> { std::fs::File::open(path).map(|_| Self(path)) }
            pub fn sync_all(&self) -> io::Result<()> { done("sync", self.0); Ok(()) }
        }
    }
}
#[allow(dead_code)]
mod etc_reconcile {
    use crate::played::{breenix_suite, libbreenix};
    include!("etc_reconcile.rs");
    pub fn ran(root: &Path) -> Result<(), String> { run(root, &[]) }
}
#[allow(dead_code)]
mod init_network {
    use crate::played::libbreenix;
    include!("init_network.rs");
    pub fn keep(file: &Path) { keep_ipv6_secret(file).unwrap() }
    pub fn fixed(interfaces: &[(&str, &str)], dhcp: &str) -> Vec<String> {
        let interfaces: Vec<_> = interfaces.iter().map(|(name, printed)| (name.to_string(), printed.to_string())).collect();
        fixed_ports(&interfaces, dhcp).into_iter().map(String::from).collect()
    }
    /// The interfaces, by what ifquery(8) prints, says is wrong, and ends with for each question.
    pub fn read(ask: impl Fn(&[&str]) -> (&'static str, &'static str, i32)) -> io::Result<Vec<(String, String)>> {
        use std::os::unix::process::ExitStatusExt;
        interfaces(|args| {
            let (printed, wrong, status) = ask(args);
            let status = std::process::ExitStatus::from_raw(status << 8);
            answer(&Output { status, stdout: printed.into(), stderr: wrong.into() })
        })
    }
    pub fn bond_of(printed: &str) -> Option<String> {
        bond(printed).map(|bond| format!("{}: {}; {:?}", bond.ports.join(" "), bond.options.join(" "), bond.primary))
    }
}

use std::{fs, os::unix::fs::{symlink, PermissionsExt}, path::{Path, PathBuf}};

fn tree(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("boot-files-{}-{name}", std::process::id()));
    fs::create_dir_all(root.join("run")).unwrap();
    root
}
fn assert_folders(root: &Path) {
    for (name, mode) in [("dev", 0o755), ("proc", 0o555), ("sys", 0o555)] {
        assert_eq!(fs::metadata(root.join(name)).unwrap().permissions().mode() & 0o7777, mode, "{name}");
    }
    assert!(fs::read_dir(root.join("run")).unwrap().next().is_none(), "the second mount of the root, or its folder, is left");
}

#[test]
fn the_second_mount_of_the_root_goes_while_somebody_looks_into_it() {
    let root = tree("mount");
    etc_reconcile::ran(&root).unwrap();
    assert_folders(&root);
    // What an earlier run left goes too, though no folder is missing now.
    symlink(&root, root.join("run/etc-reconcile.root")).unwrap();
    etc_reconcile::ran(&root).unwrap();
    assert_folders(&root);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn accounts_that_refuse_do_not_keep_the_folders_from_being_made() {
    let root = tree("accounts");
    fs::write(root.join("refuse"), "").unwrap();
    assert_eq!(etc_reconcile::ran(&root), Err("the accounts refused".into()));
    assert_folders(&root);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn the_name_of_the_key_is_on_the_disk_before_the_kernel_has_the_key() {
    let root = tree("key");
    init_network::keep(&root.join("ipv6/stable_secret"));
    let done = played::files::DONE.with_borrow(|all| all.clone());
    assert_eq!(done, ["rename stable_secret", "sync ipv6", "kernel "]);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_port_with_a_saved_address_has_its_dhcp_client_ended() {
    let port = |name, client, state| format!("interface: {name}\nclient: {client}\nstate: {state}\npending_request: none\n");
    let dhcp = [port("eth0", "yes", "BOUND"), port("eth1", "yes", "INIT"), port("eth2", "yes", "INIT")].join("\n");
    // As ifquery(8) prints them. eth2 is not marked `auto`, so nobody asks for it.
    let asked = [
        ("eth0", "address: 192.0.2.7\nnetmask: 255.255.255.0\nbroadcast: 192.0.2.255\n"),
        ("eth1", "hwaddress: random\naddress: 2001:db8::7\nnetmask: 64\n"),
    ];
    assert_eq!(init_network::fixed(&asked, &dhcp), ["eth0"]);
    // The boot gave this one its address, or its client has ended.
    for (client, state) in [("no", "static"), ("yes", "static")] {
        assert!(init_network::fixed(&asked, &port("eth0", client, state)).is_empty());
    }
}

#[test]
fn a_name_that_nothing_describes_takes_no_other_along() {
    let read = init_network::read(|args| match args {
        ["--list"] => ("lo\neth1\nbond0\n", "ifquery: unknown interface nosuch\n", 1),
        ["bond0"] => ("bond-slaves: eth0 eth1\n", "", 0),
        _ => ("", "ifquery: unknown interface eth1\n", 1),
    });
    assert_eq!(read.unwrap(), [("bond0".to_string(), "bond-slaves: eth0 eth1\n".to_string())]);
    assert!(init_network::read(|_| ("", "ifquery: cannot read it\n", 1)).is_err());
}

#[test]
fn a_bond_in_the_file_is_what_ip_is_asked_for() {
    let asked = |printed| init_network::bond_of(printed);
    assert_eq!(asked("bond-slaves: eth0 eth1\n").unwrap(), "eth0 eth1: mode 802.3ad; None");
    assert_eq!(asked("bond-mode: 4\nbond-slaves: eth0 eth1\nbond-lacp-rate: fast\nbond_xmit_hash_policy: layer3+4\n").unwrap(),
               "eth0 eth1: mode 802.3ad lacp_rate fast xmit_hash_policy layer3+4; None");
    assert_eq!(asked("bond-slaves: eth1 eth0\nbond-mode: active-backup\nbond-primary: eth0\naddress: 192.0.2.7\n").unwrap(),
               "eth1 eth0: mode active-backup; Some(\"eth0\")");
    assert_eq!(asked("bond-slaves: none\nbond-mode: 1\n"), None);
    assert_eq!(asked("address: 192.0.2.7\n"), None);
}
'''


def replaced(source, old, new):
    assert source.count(old) == 1, old
    return source.replace(old, new)


def init_network():
    source = "".join(line for line in (PROGRAMS / "init_network.rs").read_text().splitlines(True)
                     if not line.startswith("//!"))
    source = replaced(source, "use std::fs::{self, ", "use crate::played::files::{self as fs, ")
    source = replaced(source, '#[path = "fixed_address.rs"]\nmod fixed_address;\n', "use crate::played::fixed_address;\n")
    # It is there, and nobody can read it, like the kernel's file before it has a key.
    return replaced(source, '"/proc/sys/net/ipv6/conf/default/stable_secret"', '"/"')


if __name__ == "__main__":
    (ROOT / "target").mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory(dir=ROOT / "target", prefix="breenix-boot-files-") as directory:
        crate = Path(directory)
        (crate / "src").mkdir()
        (crate / "src/lib.rs").write_text(HARNESS)
        (crate / "src/etc_reconcile.rs").write_text((PROGRAMS / "etc_reconcile.rs").read_text())
        (crate / "src/init_network.rs").write_text(init_network())
        (crate / "Cargo.toml").write_text(
            '[package]\nname = "boot-files-check"\nversion = "0.1.0"\nedition = "2021"\n[workspace]\n')
        raise SystemExit(subprocess.call([sys.executable, str(ROOT / "scripts/host_safety.py"),
                                         "test", "--manifest-path", str(crate / "Cargo.toml")], env=os.environ))
