//! A whole sync takes away what only our tests need, because no image has that now
//! (`scripts/cloud/left_out.py`): the files of / and the test folders with the bytes that our images gave them, the
//! suites that our builds made, and the accounts of the users suite that nobody uses. What a person changed stays,
//! and the sync names it.

use super::{checked, lines, quote, Entry, Live, Node, Tree};
use bsync::Result;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::process::Command;

/// Where the suites are, and where their links are.
const SUITES: [&str; 2] = ["/sbin", "/usr/sbin"];

/// The lines of `left_out.py --ours`.
pub(crate) struct Ours {
    /// The SHA-256 of a file, and its path.
    pub files: Vec<(String, String)>,
    /// Lines of /etc/passwd.
    pub accounts: Vec<String>,
}

impl Ours {
    pub fn of(repo: &Path) -> Result<Self> {
        let script = repo.join("scripts/cloud/left_out.py");
        let said = Command::new("python3").arg(script).arg("--ours").output()?;
        Self::read(&String::from_utf8(checked(said, "scripts/cloud/left_out.py --ours")?)?)
    }

    pub fn read(said: &str) -> Result<Self> {
        let mut ours = Self { files: Vec::new(), accounts: Vec::new() };
        for line in said.lines() {
            match line.split('\t').collect::<Vec<_>>()[..] {
                ["file", sha256, path] => ours.files.push((sha256.to_owned(), path.to_owned())),
                ["account", record] => ours.accounts.push(record.to_owned()),
                _ => return Err(format!("unexpected line {line:?} of left_out.py").into()),
            }
        }
        Ok(ours)
    }

    /// The folders that hold only such files, each after those in it. Those of / are not among them.
    fn folders(&self) -> Vec<String> {
        let above = |path: &String| {
            let folders = Path::new(path).ancestors().skip(1);
            let folders = folders.filter_map(|folder| folder.to_str().map(str::to_owned));
            folders.take_while(|folder| folder.starts_with("/usr/libexec/breenix/")).collect::<Vec<_>>()
        };
        let folders: BTreeSet<_> = self.files.iter().flat_map(|(_, path)| above(path)).collect();
        folders.into_iter().rev().collect()
    }
}

/// `took` and `stays` say what the box did. An account goes by the box's own userdel, which keeps /etc/passwd,
/// /etc/group, and /etc/shadow together and leaves the home alone.
const FUNCTIONS: &str = r#"
took() { printf 'took\t%s\n' "$1"; }
file() {
    [ -f "$2" ] && [ ! -L "$2" ] || return 0
    sum=$(sha256sum < "$2")
    if [ "${sum%% *}" = "$1" ]; then rm -f "$2"; took "$2"; else stays "$2" 'which is not as our images had it'; fi
}
folder() {
    [ -d "$1" ] && [ ! -L "$1" ] || return 0
    if rmdir "$1" 2> /dev/null; then took "$1"; else stays "$1" 'which is not empty'; fi
}
# Whether the file $1 lists the key of a test image and nothing else.
key() {
    [ -f "$1" ] && [ ! -L "$1" ] && [ "$(wc -l < "$1" | tr -d ' ')" = 1 ] || return 1
    case $(cat "$1") in 'ssh-ed25519 '*' breenix-test-image') ;; *) return 1 ;; esac
}
# Why the account $2, with the record $1, the number $3, and the home $4, stays. Nothing, if it can go.
use() {
    grep -qxF -e "$1" "$etc/passwd" || { echo 'whose record is not as our images had it'; return; }
    grep -q "^$2:!:" "$etc/shadow" || { echo 'which has a password'; return; }
    if [ -d "$4" ] && [ -n "$(ls -A "$4")" ]; then
        [ "$(ls -A "$4")" = .ssh ] && [ "$(ls -A "$4/.ssh")" = authorized_keys ] && key "$4/.ssh/authorized_keys" ||
            { echo 'whose home is not empty'; return; }
    fi
    for process in "$root"/proc/[0-9]*; do
        if [ "$(stat -c %u "$process" 2> /dev/null)" = "$3" ]; then echo 'which runs a process'; return; fi
    done
    for file in "$root/var/spool/cron/crontabs/$2" "$root/var/mail/$2" "$root/home/$2"; do
        if [ -e "$file" ]; then echo "which has ${file#"$root"}"; return; fi
    done
}
account() {
    grep -q "^$2:" "$etc/passwd" || return 0
    why=$(use "$1" "$2" "$3" "$root$4")
    if [ -n "$why" ]; then stays "the account $2" "$why"; return; fi
    said=$(userdel "$2" 2>&1) || { stays "the account $2" "$(echo $said)"; return; }
    took "the account $2"
    if [ -d "$root$4/.ssh" ]; then rm -f "$root$4/.ssh/authorized_keys"; rmdir "$root$4/.ssh"; fi
    if [ -d "$root$4" ]; then rmdir "$root$4"; fi
}
"#;

impl Live<'_> {
    /// Take the files and the accounts of `ours` off the box. The result says each thing that went, and each that stays
    /// with the reason.
    pub fn without_tests(&self, ours: &Ours) -> Result<Vec<String>> {
        let mut steps = String::new();
        for (sha256, path) in &ours.files {
            steps += &format!("file {sha256} {}\n", quote(&self.at(path)));
        }
        for folder in ours.folders() {
            steps += &format!("folder {}\n", quote(&self.at(&folder)));
        }
        let mut names = Vec::new();
        for record in &ours.accounts {
            let fields: Vec<_> = record.split(':').collect();
            let [name, _, uid, _, _, home, _] = fields[..] else {
                return Err(format!("{record:?} is not a line of /etc/passwd").into());
            };
            steps += &format!("account {} {name} {uid} {}\n", quote(record), quote(home));
            names.push(name);
        }
        // What stands beside the accounts goes with the last of them: ua's group ug, the list of the records, the test key,
        // and the folders of the homes. Root's list of keys has the test key alone, or it stays.
        let said = self.script(&format!(
            "{FUNCTIONS}\nroot={root}\netc=$root/etc\nset +f\n{steps}\
             if key \"$root/root/.ssh/authorized_keys\"; then\n\
             rm -f \"$root/root/.ssh/authorized_keys\"\nrmdir \"$root/root/.ssh\" 2> /dev/null || :\n\
             took 'the test key that root listed'\nfi\n\
             if ! grep -qE '^({names}):' \"$etc/passwd\" 2> /dev/null; then\n\
             if grep -qx 'ug:x:2100:' \"$etc/group\" 2> /dev/null; then groupdel ug; took 'the group ug'; fi\n\
             rm -f \"$etc/breenix/test-ssh/id_ed25519\" \"$etc/breenix/test-ssh/id_ed25519.pub\" \"$etc/breenix/test-fixtures\"\n\
             for name in test-ssh test-users; do folder \"$etc/breenix/$name\"; done\nfi\n",
            root = quote(self.root),
            names = names.join("|"),
        ))?;
        let folders = ours.folders();
        // The files of a folder that went whole need no lines of their own.
        let gone: Vec<_> = lines(&said).filter_map(|line| Some(line.strip_prefix("took\t")?.to_owned())).collect();
        let gone: Vec<_> = gone.iter().map(|what| what.strip_prefix(self.root).unwrap_or(what)).collect();
        let whole = |path: &str| {
            let mut above = folders.iter().filter(|folder| gone.contains(&folder.as_str()));
            above.any(|folder| path.strip_prefix(folder.as_str()).is_some_and(|rest| rest.starts_with('/')))
        };
        let mut found: Vec<_> = gone.iter().filter(|path| !whole(path)).map(|what| format!("TAKE {what}, only for our tests")).collect();
        for line in lines(&said).filter_map(|line| Some(line.strip_prefix("stays\t")?.to_owned())) {
            let (what, why) = line.split_once('\t').ok_or("a line without a reason")?;
            found.push(format!("KEEP {}, {why}", what.strip_prefix(self.root).unwrap_or(what)));
        }
        Ok(found)
    }

    /// Add the suites on the box to `found`, and those to retire to `left`: what `left` has already, a suite with the
    /// bytes that this build made in `programs`, and the link to a suite that goes.
    pub fn suites(&self, programs: &Path, found: &mut Tree, left: &mut BTreeSet<String>) -> Result<()> {
        let mut built = BTreeSet::new();
        for file in fs::read_dir(programs)? {
            let file = file?;
            if file.file_name().to_str().is_some_and(|name| name.starts_with("suite-")) {
                built.insert(format!("{:x}", Sha256::digest(fs::read(file.path())?)));
            }
        }
        let names: String = SUITES.iter().map(|folder| format!(" {}/suite-*", quote(&self.at(folder)))).collect();
        let listing = self.script(&format!(
            "set +f\nfor suite in{names}; do\nif [ -L \"$suite\" ] || [ -f \"$suite\" ]; then printf '%s\\n' \"$suite\"; fi\ndone\n"
        ))?;
        let paths: Vec<_> = lines(&listing).filter_map(|path| Some(path.strip_prefix(self.root)?.to_owned())).collect();
        let suites = self.inventory(&paths)?;
        for (path, Entry { node, .. }) in &suites {
            if matches!(node, Node::File { sha256, .. } if built.contains(sha256)) {
                left.insert(path.clone());
            }
        }
        let other = |path: &str| {
            let (folder, name) = path.rsplit_once('/')?;
            let other = SUITES.iter().find(|other| **other != folder)?;
            Some((format!("../..{other}/{name}"), format!("..{other}/{name}"), format!("{other}/{name}")))
        };
        for (path, Entry { node, .. }) in &suites {
            let (Node::Link { target }, Some((far, near, file))) = (node, other(path)) else {
                continue;
            };
            if (*target == far || *target == near) && (left.contains(&file) || !suites.contains_key(&file)) {
                left.insert(path.clone());
            }
        }
        found.extend(suites);
        Ok(())
    }
}
