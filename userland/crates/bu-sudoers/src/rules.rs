//! What the rules mean: whom a rule covers, which commands it names, and
//! which of several rules decides.
use super::{Defaults, File};
use std::{
    ffi::{OsStr, OsString},
    fs,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    rc::Rc,
};

/// A list member, which `!` turns into an exclusion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item<T> {
    pub negated: bool,
    pub value: T,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Who {
    All,
    Name(Vec<u8>),
    Id(u32),
    Group(Vec<u8>),
    GroupId(u32),
}

/// `(USERS:GROUPS)`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Runas {
    pub users: Vec<Item<Who>>,
    pub groups: Vec<Item<Who>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Args {
    /// The rule names no arguments, so it allows any.
    Any,
    /// `""`.
    None,
    /// A pattern for the arguments, joined by single spaces.
    Like(Vec<u8>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum What {
    All,
    /// A path pattern. One that ends in a slash names each file directly in
    /// that directory.
    Path(Vec<u8>, Args),
}

/// One command of a rule, with the runas list and the tags it inherits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Command {
    pub runas: Option<Rc<Runas>>,
    pub passwd: Option<bool>,
    pub setenv: Option<bool>,
    pub negated: bool,
    pub what: What,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Spec {
    pub users: Vec<Item<Who>>,
    pub commands: Vec<Command>,
    pub file: PathBuf,
    pub line: usize,
}

#[derive(Debug, Clone, Default)]
pub struct Policy {
    pub defaults: Defaults,
    pub specs: Vec<Spec>,
    /// The files read, in order.
    pub files: Vec<File>,
}

/// An account, as rules see it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Person {
    pub name: Vec<u8>,
    pub uid: u32,
    /// The supplementary groups and the primary one.
    pub gids: Vec<u32>,
    pub groups: Vec<Vec<u8>>,
}

/// Whom the caller asks to run the command as.
#[derive(Debug, Clone, Copy)]
pub struct Wish<'a> {
    pub caller: &'a Person,
    /// The account the command gets: -u's, else the caller with -g alone, or
    /// root.
    pub target: &'a Person,
    /// Whether -u named the target.
    pub named: bool,
    /// The group of -g.
    pub group: Option<(&'a [u8], u32)>,
}

/// The rule that allows a call.
#[derive(Debug, Clone, Copy)]
pub struct Grant<'a> {
    pub spec: &'a Spec,
    pub command: &'a Command,
}

impl Grant<'_> {
    pub fn needs_password(&self) -> bool {
        self.command.passwd != Some(false)
    }
    /// Whether the caller may choose environment variables. An
    /// unrestricted command allows it unless a tag says otherwise.
    pub fn setenv(&self, defaults: &Defaults) -> bool {
        self.command
            .setenv
            .unwrap_or(defaults.setenv || self.command.what == What::All)
    }
}

/// What the last matching member says, if one matches.
fn last<T>(items: &[Item<T>], matches: impl Fn(&T) -> bool) -> Option<bool> {
    items
        .iter()
        .rev()
        .find(|item| matches(&item.value))
        .map(|item| !item.negated)
}

impl Who {
    pub fn covers(&self, person: &Person) -> bool {
        match self {
            Self::All => true,
            Self::Name(name) => *name == person.name,
            Self::Id(uid) => *uid == person.uid,
            Self::Group(name) => person.groups.contains(name),
            Self::GroupId(gid) => person.gids.contains(gid),
        }
    }
    /// In a runas group list a plain name or ID is a group.
    fn is_group(&self, (name, gid): (&[u8], u32)) -> bool {
        match self {
            Self::All => true,
            Self::Name(own) | Self::Group(own) => own == name,
            Self::Id(own) | Self::GroupId(own) => *own == gid,
        }
    }
}

impl Command {
    fn allows_target(&self, wish: &Wish) -> bool {
        // A group the target is in anyway needs no mention in the list.
        let own = |person: &Person| wish.group.is_none_or(|(_, gid)| person.gids.contains(&gid));
        let Some(runas) = &self.runas else {
            return wish.target.uid == 0 && own(wish.target);
        };
        let user = if runas.users.is_empty() {
            wish.target.uid == wish.caller.uid
        } else {
            last(&runas.users, |who| who.covers(wish.target)) == Some(true)
        };
        let listed = wish
            .group
            .and_then(|group| last(&runas.groups, |who| who.is_group(group)));
        match (listed, wish.named) {
            // An exclusion holds even for a group of the target's.
            (Some(false), _) => false,
            // -g alone changes the group of the caller's own identity, so the
            // group list decides.
            (Some(true), false) => true,
            (Some(true), true) => user,
            (None, _) => user && own(wish.target),
        }
    }
}

impl What {
    pub fn covers(&self, path: &Path, args: &[OsString]) -> bool {
        let Self::Path(pattern, wanted) = self else {
            return true;
        };
        let joined = || {
            let words: Vec<_> = args.iter().map(|arg| arg.as_bytes()).collect();
            words.join(&b' ')
        };
        path_like(pattern, path.as_os_str().as_bytes())
            && match wanted {
                Args::Any => true,
                Args::None => args.is_empty(),
                Args::Like(pattern) => bu_walk::matches_bytes(pattern, &joined(), false),
            }
    }
}

/// Match a path whose directory has no symbolic links left in it. Wildcards
/// do not cross a slash, and a leading dot has to be in the pattern. The
/// pattern's leading directories are resolved too, so a rule for one name of
/// a directory covers its other names.
fn path_like(pattern: &[u8], path: &[u8]) -> bool {
    let mut parts: Vec<&[u8]> = pattern.split(|&b| b == b'/').collect();
    let Some(base) = parts.pop() else {
        return false;
    };
    let wild = |part: &[u8]| part.iter().any(|b| b"*?[\\".contains(b));
    let fixed = parts
        .iter()
        .position(|part| wild(part))
        .unwrap_or(parts.len());
    let written = [&parts[..fixed].join(&b'/')[..], b"/"].concat();
    let real = fs::canonicalize(OsStr::from_bytes(&written));
    let mut prefix = real.map_or(written, |dir| dir.into_os_string().into_encoded_bytes());
    if !prefix.ends_with(b"/") {
        prefix.push(b'/');
    }
    let Some(rest) = path.strip_prefix(&prefix[..]) else {
        return false;
    };
    let rest: Vec<&[u8]> = rest.split(|&b| b == b'/').collect();
    parts.drain(..fixed);
    parts.push(base);
    parts.len() == rest.len()
        && parts
            .iter()
            .zip(&rest)
            .enumerate()
            .all(|(i, (want, have))| {
                if want.is_empty() {
                    // Only the part behind the last slash can be empty.
                    return i + 1 == parts.len() && !have.is_empty();
                }
                let dotted = want.starts_with(b".") || want.starts_with(b"\\.");
                (dotted || !have.starts_with(b".")) && bu_walk::matches_bytes(want, have, false)
            })
}

impl Policy {
    /// The rules for this caller, in order.
    pub fn entries<'a>(&'a self, caller: &'a Person) -> impl Iterator<Item = &'a Spec> {
        self.specs
            .iter()
            .filter(|spec| last(&spec.users, |who| who.covers(caller)) == Some(true))
    }

    /// Whether the last unrestricted rule for this target allows its commands.
    pub fn allows_everything(&self, wish: &Wish) -> bool {
        self.entries(wish.caller)
            .flat_map(|spec| &spec.commands)
            .filter(|command| command.what == What::All && command.allows_target(wish))
            .last()
            .is_some_and(|command| !command.negated)
    }

    /// Of the rules that match, the last one decides.
    pub fn decide<'a>(
        &'a self,
        wish: &Wish<'a>,
        path: &Path,
        args: &[OsString],
    ) -> Option<Grant<'a>> {
        let mut found = None;
        for spec in self.entries(wish.caller) {
            for command in &spec.commands {
                if command.allows_target(wish) && command.what.covers(path, args) {
                    found = Some(Grant { spec, command }).filter(|_| !command.negated);
                }
            }
        }
        found
    }
}
