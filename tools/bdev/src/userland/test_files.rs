//! What an older image had only for our tests (`scripts/cloud/left_out.py`). A whole sync retires those files that a
//! sync recorded, as it does any other that no build has now. It takes nothing else: the rest came with the image, no
//! record knows it, and an account or a key can be a person's by now. So the sync only says what is there.

use super::{checked, lines, quote, Live, Node};
use bsync::Result;
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::process::Command;

/// Where the suites are, and where their links are.
const SUITES: [&str; 2] = ["/sbin", "/usr/sbin"];
const ROOT_KEYS: &str = "/root/.ssh/authorized_keys";

/// The lines of `left_out.py --ours`, and the names of this build's suites.
#[derive(Default)]
pub(crate) struct Ours {
    /// The SHA-256 of a file, and its path.
    pub files: Vec<(String, String)>,
    pub folders: Vec<String>,
    /// Lines of /etc/passwd.
    pub accounts: Vec<String>,
    pub suites: BTreeSet<String>,
}

impl Ours {
    pub fn of(repo: &Path, programs: &Path) -> Result<Self> {
        let script = repo.join("scripts/cloud/left_out.py");
        let said = Command::new("python3").arg(script).arg("--ours").output()?;
        let mut ours = Self::read(&String::from_utf8(checked(said, "scripts/cloud/left_out.py --ours")?)?)?;
        for file in fs::read_dir(programs)? {
            let name = file?.file_name();
            let name = name.to_str().and_then(|name| name.strip_suffix(".elf"));
            ours.suites.extend(name.filter(|name| name.starts_with("suite-")).map(str::to_owned));
        }
        Ok(ours)
    }

    pub fn read(said: &str) -> Result<Self> {
        let mut ours = Self::default();
        for line in said.lines() {
            match line.split('\t').collect::<Vec<_>>()[..] {
                ["file", sha256, path] => ours.files.push((sha256.to_owned(), path.to_owned())),
                ["folder", path] => ours.folders.push(path.to_owned()),
                ["account", record] => ours.accounts.push(record.to_owned()),
                _ => return Err(format!("unexpected line {line:?} of left_out.py").into()),
            }
        }
        Ok(ours)
    }
}

impl Live<'_> {
    /// One line that names what is left of the tests, with the command that removes it. It changes nothing.
    pub fn tests_left(&self, ours: &Ours) -> Result<Option<String>> {
        let keys = ROOT_KEYS.to_owned();
        let paths = ours.files.iter().map(|(_, path)| path).chain(&ours.folders).chain([&keys]);
        let there = self.inventory(paths)?;
        let same = |(sha256, path): &&(String, String)| {
            matches!(there.get(path).map(|entry| &entry.node), Some(Node::File { sha256: has, .. }) if has == sha256)
        };
        let folder = |path: &&String| matches!(there.get(*path).map(|entry| &entry.node), Some(Node::Dir { .. }));
        let mut files: Vec<_> = ours.files.iter().filter(same).map(|(_, path)| path.clone()).collect();
        // Those of /etc are for the accounts. A person looks into them before they go.
        let (etc, usr): (Vec<_>, Vec<_>) = ours.folders.iter().filter(folder).partition(|path| path.starts_with("/etc/"));
        files.extend(usr.into_iter().cloned());

        let said = self.script(&format!(
            "set +f\nfor suite in{}; do\nif [ -L \"$suite\" ] || [ -f \"$suite\" ]; then printf 'suite\\t%s\\n' \"$suite\"; fi\n\
             done\nif [ -f {passwd} ]; then sed 's/^/account\t/' {passwd}; fi\n",
            SUITES.map(|folder| format!(" {}/suite-*", quote(&self.at(folder)))).concat(),
            passwd = quote(&self.at("/etc/passwd"))
        ))?;
        let said: Vec<_> = lines(&said).collect();
        let suites = said.iter().filter_map(|line| line.strip_prefix("suite\t")?.strip_prefix(self.root));
        for place in SUITES {
            let here: Vec<_> = suites.clone().filter(|path| path.rsplit_once('/').is_some_and(|(above, _)| above == place)).collect();
            let known = |path: &&str| path.rsplit_once('/').is_some_and(|(_, name)| ours.suites.contains(name));
            // The short form is right only where each suite is ours.
            if !here.is_empty() && here.iter().all(known) {
                files.push(format!("{place}/suite-*"));
            } else {
                files.extend(here.into_iter().filter(known).map(str::to_owned));
            }
        }
        let records: BTreeSet<_> = said.iter().filter_map(|line| line.strip_prefix("account\t")).collect();
        let accounts = ours.accounts.iter().filter(|record| records.contains(record.as_str()));
        let accounts: Vec<_> = accounts.filter_map(|record| record.split(':').next()).collect();

        let mut parts = Vec::new();
        if !files.is_empty() {
            parts.push(format!("this removes the files: sudo rm -r {}", files.join(" ")));
        }
        if !accounts.is_empty() {
            let commands: Vec<_> = accounts.iter().map(|name| format!("sudo userdel {name}")).collect();
            parts.push(format!("this removes the accounts, if nobody uses them: {}", commands.join("; ")));
        }
        if !etc.is_empty() {
            let etc: Vec<_> = etc.into_iter().cloned().collect();
            let listed = if there.contains_key(ROOT_KEYS) { format!(", and whether {ROOT_KEYS} lists its key") } else { String::new() };
            parts.push(format!("their homes and the test key are in {}: look into them{listed}", etc.join(" and ")));
        }
        Ok((!parts.is_empty()).then(|| format!("an older image left what only its tests need, and no sync takes it. {}", parts.join(". "))))
    }
}
