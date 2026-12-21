//! The sudo policy Breenix used before sudoers(5), `/etc/sudo.policy`, and its
//! one migration to `/etc/sudoers`. The grammar is Breenix's own:
//!
//! ```text
//! permit (USER | %GROUP) [as TARGET] [cmd /ABSOLUTE/PATH] [nopass]
//! ```
//!
//! Blank lines and `#` comments are ignored; each other line must parse, or
//! the whole policy is refused. Without `as` a rule permits root only; without
//! `cmd`, any command. The first rule that matches the caller, the target and
//! the command decides, and `nopass` lets it run without the caller's password.
use crate::parse;
use std::fs::{self, File};
use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

const MAX_POLICY_BYTES: u64 = 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Who {
    User(String),
    Group(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rule {
    pub who: Who,
    pub target: String,
    pub command: Option<String>,
    pub nopass: bool,
}

fn trusted_policy(uid: u32, gid: u32, mode: u32, links: u64) -> bool {
    uid == 0 && gid == 0 && mode == 0o100440 && links == 1
}

/// Check the path and the opened inode, then parse the bytes from that inode.
pub fn read_policy(path: &Path) -> Result<Vec<Rule>, String> {
    fn read(path: &Path) -> Result<Vec<Rule>, String> {
        let trusted = |meta: &fs::Metadata| {
            trusted_policy(meta.uid(), meta.gid(), meta.mode(), meta.nlink())
        };
        let before = fs::symlink_metadata(path).map_err(|e| e.to_string())?;
        if !trusted(&before) {
            return Err("expected a regular root:root file at mode 0440 with one link".into());
        }
        let file = File::open(path).map_err(|e| e.to_string())?;
        let opened = file.metadata().map_err(|e| e.to_string())?;
        if !trusted(&opened) || (before.dev(), before.ino()) != (opened.dev(), opened.ino()) {
            return Err("policy changed during open".into());
        }
        let mut text = String::new();
        file.take(MAX_POLICY_BYTES + 1)
            .read_to_string(&mut text)
            .map_err(|e| e.to_string())?;
        if text.len() as u64 > MAX_POLICY_BYTES {
            return Err("policy is too large".into());
        }
        parse_policy(&text)
    }
    read(path).map_err(|e| format!("{}: {e}", path.display()))
}

/// Parse a whole policy; the error names the first line that does not parse.
pub fn parse_policy(text: &str) -> Result<Vec<Rule>, String> {
    let mut rules = Vec::new();
    for (number, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        rules.push(parse_rule(line).ok_or_else(|| format!("line {} does not parse", number + 1))?);
    }
    Ok(rules)
}

fn parse_rule(line: &str) -> Option<Rule> {
    let mut words = line.split_whitespace().peekable();
    if words.next()? != "permit" {
        return None;
    }
    let who = words.next()?;
    let who = match who.strip_prefix('%') {
        Some(group) if parse::valid_name(group.as_bytes()) => Who::Group(group.into()),
        None if parse::valid_name(who.as_bytes()) => Who::User(who.into()),
        _ => return None,
    };
    let mut rule = Rule { who, target: "root".into(), command: None, nopass: false };
    if words.peek() == Some(&"as") {
        words.next();
        let target = words.next()?;
        if !parse::valid_name(target.as_bytes()) {
            return None;
        }
        rule.target = target.into();
    }
    if words.peek() == Some(&"cmd") {
        words.next();
        let command = words.next()?;
        if !parse::absolute(command.as_bytes()) {
            return None;
        }
        rule.command = Some(command.into());
    }
    if words.peek() == Some(&"nopass") {
        words.next();
        rule.nopass = true;
    }
    words.next().is_none().then_some(rule)
}

/// Remains in `/etc` after the migration. Without it, removing `/etc/sudoers`
/// would bring the old rules back.
const MIGRATED: &str = ".sudo-policy-migrated";

/// The sudoers(5) text that grants what `rules` grant. In sudoers the last
/// matching rule decides, so the order is reversed. Root needed no rule
/// before, so it gets one here.
pub fn translate(rules: &[Rule]) -> String {
    let mut text = String::from(
        "# The sudo policy, sudoers(5). Edit it with visudo(8), which checks it first.\n\
         Defaults env_reset\n\
         Defaults secure_path=\"/usr/sbin:/usr/bin:/sbin:/bin\"\n\
         Defaults timestamp_timeout=5\n\
         \n\
         # Of several rules that match, the last one decides.\n\
         root ALL=(ALL:ALL) ALL\n",
    );
    for rule in rules.iter().rev() {
        // This named no program. In sudoers it would be the files in `/`.
        if rule.command.as_deref() == Some("/") {
            continue;
        }
        let who = match &rule.who {
            Who::User(name) => name.clone(),
            Who::Group(name) => format!("%{name}"),
        };
        let mut command = String::new();
        for c in rule.command.as_deref().unwrap_or("ALL").chars() {
            // The first backslash is for sudoers, the second for its patterns.
            command.push_str(match c {
                '\\' => "\\\\\\",
                ',' | ':' | '=' | '#' | '*' | '?' | '[' | ']' => "\\",
                _ => "",
            });
            command.push(c);
        }
        let tag = if rule.nopass { "NOPASSWD: " } else { "" };
        text.push_str(&format!("{who} ALL=({}) {tag}{command}\n", rule.target));
    }
    text.push_str("\n@includedir /etc/sudoers.d\n");
    text
}

fn exists(path: &Path) -> bool {
    !matches!(fs::symlink_metadata(path), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
}

/// The old policy, while it waits for its migration.
fn waiting(root: &Path) -> Option<Result<Vec<Rule>, String>> {
    let etc = root.join("etc");
    let old = etc.join("sudo.policy");
    if exists(&etc.join("sudoers")) || exists(&etc.join(MIGRATED)) || !exists(&old) {
        return None;
    }
    Some(read_policy(&old))
}

/// The sudoers text for an old policy that still waits for its migration. An
/// old policy that sudo refused, because it is unsafe or does not parse, still
/// gives no grants.
pub fn unmigrated(root: &Path) -> Option<String> {
    waiting(root).map(|rules| translate(&rules.unwrap_or_default()))
}

/// Why the old policy cannot be migrated. It waits, so that its repair brings
/// its grants back.
pub fn unusable(root: &Path) -> Option<String> {
    waiting(root)?.err()
}

/// Write `/etc/sudoers` from the old policy, once. The old file stays for the
/// generations that read it. An unusable one is an error, and it is left as it was.
pub fn migrate(root: &Path) -> Result<(), String> {
    let etc = root.join("etc");
    let done = etc.join(MIGRATED);
    if exists(&done) || !exists(&etc.join("sudo.policy")) {
        return Ok(());
    }
    let _lock = crate::Lock::acquire(root)?;
    if let Some(rules) = waiting(root) {
        let text = translate(&rules?);
        crate::replace(root, "sudoers", text.as_bytes(), 0o440, &mut || Ok(()))?;
    }
    let io = |e: std::io::Error| format!("{}: {e}", done.display());
    File::create(&done).and_then(|f| f.sync_all()).map_err(io)?;
    File::open(&etc).and_then(|f| f.sync_all()).map_err(io)
}

/// Named primary and supplementary memberships from the account database.
pub fn group_names(group_file: &str, caller: &str, primary_gid: u32) -> Vec<String> {
    group_file
        .lines()
        .filter_map(|line| parse::Group::parse(line.as_bytes()))
        .filter(|group| {
            group.gid == primary_gid
                || group.fields[3].split(|b| *b == b',').any(|member| member == caller.as_bytes())
        })
        .filter_map(|group| std::str::from_utf8(group.fields[0]).ok().map(str::to_owned))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sudo_policy_ignores_untrusted_metadata() {
        assert!(trusted_policy(0, 0, 0o100440, 1));
        for (uid, gid, mode, links) in [
            (1000, 0, 0o100440, 1),
            (0, 10, 0o100440, 1),
            (0, 0, 0o100460, 1),
            (0, 0, 0o100442, 1),
            (0, 0, 0o120440, 1),
            (0, 0, 0o100440, 2),
        ] {
            assert!(!trusted_policy(uid, gid, mode, links), "{uid}:{gid} {mode:o} {links}");
        }
    }

    #[test]
    fn rules_parse_strictly() {
        let rules = parse_policy("# defaults\npermit %wheel as root\n\npermit ua as ub cmd /usr/bin/id nopass\n").unwrap();
        assert_eq!(rules.len(), 2);
        assert_eq!(rules[0], Rule { who: Who::Group("wheel".into()), target: "root".into(), command: None, nopass: false });
        assert_eq!(rules[1], Rule { who: Who::User("ua".into()), target: "ub".into(), command: Some("/usr/bin/id".into()), nopass: true });
        for bad in ["permit", "allow ua", "permit ua as", "permit ua cmd id", "permit ua nopass extra",
                    "permit Ua", "permit %", "permit ua nopass as root"] {
            assert!(parse_policy(bad).is_err(), "{bad}");
        }
    }
}
