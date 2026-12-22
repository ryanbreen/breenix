//! The boot step that brings back the network settings Preferences saves
//! (docs/users/design.md, "Preferences"). It runs after /etc is reconciled
//! and before the services start, in each of PID 1's four boot paths
//! (tests/init_desktop_boot_test.py and its neighbours): the host name from
//! /etc/hostname (`hostname -F`), then the interfaces /etc/network/interfaces
//! marks `auto` (`ifup -a`). A file that is not there is a setting nobody
//! made, and its step is skipped. The kernel configured the network at boot
//! (its own DHCP or fixed address); this step replaces that only where the
//! file says so.
//!
//! `init network-settings` runs the same step as a child, so a case can
//! check what a boot would do without rebooting the machine.
use std::process::Command;

const HOSTNAME_FILE: &str = "/etc/hostname";
const INTERFACES_FILE: &str = "/etc/network/interfaces";
const HOSTNAME: &str = "/bin/hostname";
const IFUP: &str = "/usr/sbin/ifup";

/// One command the step runs, when its file exists.
pub struct Step {
    pub file: &'static str,
    pub program: &'static str,
    pub args: &'static [&'static str],
}

/// The steps, in order. `--no-loopback` keeps ifup to the stanzas the file
/// marks `auto`: the kernel brings up loopback itself.
pub const STEPS: [Step; 2] = [
    Step { file: HOSTNAME_FILE, program: HOSTNAME, args: &["-F", HOSTNAME_FILE] },
    Step { file: INTERFACES_FILE, program: IFUP, args: &["-a", "--no-loopback"] },
];

/// Run each step whose file exists and report it on init's output. Returns
/// false when a step that ran failed.
pub fn apply_saved_settings() -> bool {
    let mut ok = true;
    for step in &STEPS {
        if !std::path::Path::new(step.file).exists() {
            continue;
        }
        let shown = format!("{} {}", step.program, step.args.join(" "));
        match Command::new(step.program).args(step.args).status() {
            Ok(status) if status.success() => println!("[init] network settings: {shown}: ok"),
            Ok(status) => {
                ok = false;
                println!("[init] network settings: {shown}: {status}");
            }
            Err(e) => {
                ok = false;
                println!("[init] network settings: {shown}: {e}");
            }
        }
    }
    ok
}
