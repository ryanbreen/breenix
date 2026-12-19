//! A named list of exact case IDs for a single selected boot.
/// Like the named case allowances, this only selects from the suite's
/// declared table. The runner keeps the original order, deadlines and verdicts.
pub(crate) fn named(suite: &str, only: Option<&str>) -> Option<&'static [&'static str]> {
    if suite == "filesystem" && only == Some("breenfs-console") {
        return Some(&[
            "test-root/keep-size", "test-root/punch-hole", "test-root/zero-range", "test-root/rmdir-loop", "test-root/vt-lock",
        ]);
    }
    if suite == "users" && only == Some("proc-devices") {
        return Some(&[
            "proc-dev/locks", "proc-dev/slabinfo", "proc-dev/tpgid", "proc-dev/fd-links",
            "proc-dev/random", "proc-dev/watchdog", "ssh/vi-hangup",
        ]);
    }
    if suite == "users" && only == Some("device-offsets") {
        return Some(&["proc-dev/offsets", "proc-dev/interrupt-echo", "proc-dev/record-vectors", "proc-dev/prompt-line"]);
    }
    if suite == "users" && only == Some("net-config") {
        return Some(&[
            "proc-dev/net-interfaces", "proc-dev/net-alias", "proc-dev/net-proc",
            "proc-dev/net-arp", "proc-dev/net-dhcp", "proc-dev/spawn-arguments",
        ]);
    }
    if suite == "users" && only == Some("net-raw") {
        return Some(&[
            "proc-dev/icmp-raw", "proc-dev/icmp-datagram", "proc-dev/icmp-errors",
            "proc-dev/socket-options", "proc-dev/tcp-urgent",
        ]);
    }
    if suite == "users" && only == Some("net-raw-errors") {
        return Some(&["proc-dev/icmp-errors", "proc-dev/tcp-urgent"]);
    }
    if suite == "users" && only == Some("mounts") {
        return Some(&[
            "proc-dev/mount-flags", "proc-dev/mount-remount", "proc-dev/mount-bind",
            "proc-dev/mount-info", "proc-dev/mount-tmpfs",
        ]);
    }
    if suite == "users" && only == Some("disks") {
        return Some(&["proc-dev/disk-nodes", "proc-dev/disk-stats", "proc-dev/disk-busy"]);
    }
    if suite == "filesystem" && only == Some("archive-metadata") {
        return Some(&[
            "test-root/seek-holes", "test-root/xattr-root", "test-root/xattr-user", "test-root/noatime",
        ]);
    }
    if suite != "console" { return None; }
    if only == Some("font-acceptance") {
        return Some(&[
            "text/font-resize", "text/unicode-map", "text/font-reset", "text/text-mode",
            "text/font-permission", "text/ls-proc-fd", "text/stty-pty", "text/redirect-root",
            "getty/prompt-each-vt", "getty/login-on-vt",
        ]);
    }
    if only == Some("keyboard-acceptance") {
        return Some(&[
            "text/loaded-key", "text/keyboard-mode", "text/function-string", "text/dead-accent",
            "text/redirect-root", "getty/prompt-each-vt", "getty/login-on-vt",
        ]);
    }
    if only == Some("text-recovery") {
        return Some(&[
            "text/raw-min", "text/vtime", "text/paste", "text/redirect-root",
            "text/spares", "text/spare-revoke", "vt-switch/openqry", "vt-switch/getstate",
            "getty/prompt-each-vt", "getty/login-on-vt", "keys/foreground-owns-input",
            "keys/alt-left-right-wrap", "keys/alt-f7-ignored", "vt-devices/tty0-is-foreground",
        ]);
    }
    if only != Some("text-acceptance") { return None; }
    Some(&[
        "vt-devices/eight-terminals", "vt-devices/tty1-is-console",
        "vt-devices/tty0-is-foreground", "emulation/cursor-report",
        "text/raw-min", "text/vtime", "text/paste", "text/redirect-root",
        "text/redirect-user", "text/log-console", "text/spares",
        "vt-switch/openqry", "vt-switch/activate-enxio",
        "getty/prompt-each-vt", "getty/login-on-vt", "getty/root-login-on-vt",
        "getty/held-screen-only-prompt", "keys/foreground-owns-input",
        "keys/report-joins-typed-line",
    ])
}

pub(crate) fn validate(names: &[String], list: &[&str]) -> Result<(), String> {
    if list.is_empty() { return Err("empty selection".into()); }
    for (index, name) in list.iter().enumerate() {
        if list[..index].contains(name) || !names.iter().any(|s| s == name) {
            return Err(format!("duplicate or unknown case {name}"));
        }
    }
    Ok(())
}

pub(crate) fn includes(name: &str, only: Option<&str>, list: Option<&[&str]>) -> bool {
    match list {
        Some(list) => list.contains(&name),
        None => only.is_none_or(|id| id == name || name.split_once('/').is_some_and(|(cat, _)| cat == id)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_selection_is_exact_and_rejects_stale_names() {
        assert!(named("console", None).is_none());
        assert!(named("other", Some("text-acceptance")).is_none());
        assert!(named("console", Some("text-acceptance")).is_some());
        let names = ["a/x".to_string(), "a/y".to_string(), "b/x".to_string()];
        let selected = ["a/y", "b/x"];
        assert!(validate(&names, &selected).is_ok());
        assert!(validate(&names, &["a"]).is_err());
        assert!(validate(&names, &["a/y", "a/y"]).is_err());
        assert!(validate(&names, &["a/z"]).is_err());
        assert!(validate(&names, &[]).is_err());
        assert!(!includes("a/x", Some("focus"), Some(&selected)));
        assert!(includes("a/y", Some("focus"), Some(&selected)));
        assert!(includes("a/x", Some("a"), None));
        assert!(includes("a/x", Some("a/x"), None));
        assert!(!includes("a/x", Some("a/y"), None));
        assert!(includes("a/x", None, None));
    }
}
