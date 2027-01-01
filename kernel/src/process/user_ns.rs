//! User namespaces (user_namespaces(7)), and the rule that keeps their
//! capabilities inside them (`docs/users/namespaces.md`).
//!
//! THE RULE. A right is asked for as (capability, the user namespace that owns
//! the object), never as a capability alone: each check of the kernel names an
//! `Over`, and `holds_over` alone answers. What belongs to the whole machine is
//! the first user namespace's (`Over::First`), and no capability of another one
//! counts there. And an ID that crosses from one user namespace into another is
//! always translated by one function, `Map::other`, behind `UserNs::user`, `group`,
//! `uid`, and `gid`: an ID inside is a `u32`, and one of the kernel is a `Kuid` or
//! a `Kgid` (`fs::ids`), so the compiler finds a place that forgets it.
//!
//! A process of the first namespace holds no `Made`, and its IDs are the
//! kernel's, so for it both halves of the rule cost a comparison with none.
//!
//! Sources: user_namespaces(7) for the maps, who may write them, capabilities, and
//! the limit of nesting; credentials(7), namespaces(7), and proc_pid_uid_map(5),
//! proc_pid_setgroups(5), and proc_pid_projid_map(5). What they leave open is
//! what Linux 7.0 answered to `userspace/programs/src/user_ns_cases.rs`.

use super::capability::holds;
use crate::fs::attrs::{Kgid, Kuid};
use crate::syscall::errno::{EINVAL, ENOMEM, EPERM};
use alloc::boxed::Box;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, Ordering};

/// "The overflow user ID", and the group's: what a process reads for an ID that
/// its namespace has no number for (proc_sys_kernel(5), overflowuid).
pub const OVERFLOW: u32 = 65534;
/// How deep user namespaces nest below the first one.
pub const MAX_LEVEL: u32 = 33;
/// The most lines a map has.
const MAX_LINES: usize = 340;
/// A map's text is shorter than a page of 4096 bytes.
const MAX_TEXT: usize = 4096;
/// What a map shows for an ID that the reader's namespace has none for, and
/// the one number that is no ID.
const NO_ID: u32 = u32::MAX;
/// How many kinds of namespace have a limit of their own.
pub const KINDS: usize = super::namespace::Kind::ALL.len();
/// A new namespace's limits (namespaces(7), "/proc/sys/user").
pub const NO_LIMIT: u32 = i32::MAX as u32;

/// One line of a map: `count` IDs from `inside` are the kernel's from `kernel`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Extent {
    inside: u32,
    kernel: u32,
    count: u32,
}

/// A map, its lines in the order they were written.
#[derive(Debug)]
pub struct Map(Vec<Extent>);

#[derive(Clone, Copy)]
enum Way {
    In,
    Out,
}

impl Map {
    /// The one translation: `id` and the `count - 1` after it, as numbers of
    /// the other side. None unless one line has all of them.
    fn other(&self, id: u32, count: u32, way: Way) -> Option<u32> {
        self.0.iter().find_map(|line| {
            let (from, to) = match way {
                Way::In => (line.kernel, line.inside),
                Way::Out => (line.inside, line.kernel),
            };
            let at = id.checked_sub(from)?;
            (at < line.count && count <= line.count - at).then(|| to + at)
        })
    }
}

/// A map, read by anyone at any time and written once.
struct Written(AtomicPtr<Map>);

impl Written {
    const fn new() -> Self {
        Self(AtomicPtr::new(core::ptr::null_mut()))
    }

    fn get(&self) -> Option<&Map> {
        // SAFETY: a pointer that is not null came from `Box::into_raw` in `set`, is
        // never replaced, and is freed by `drop` alone, which has the only
        // reference to `self`. Acquire pairs with the release in `set`.
        unsafe { self.0.load(Ordering::Acquire).as_ref() }
    }

    fn set(&self, map: Box<Map>) -> Result<(), i32> {
        let map = Box::into_raw(map);
        let null = core::ptr::null_mut();
        self.0.compare_exchange(null, map, Ordering::AcqRel, Ordering::Acquire).map(drop).map_err(|_| {
            // SAFETY: the exchange failed, so nothing else has seen `map`.
            drop(unsafe { Box::from_raw(map) });
            EPERM
        })
    }
}

impl Drop for Written {
    fn drop(&mut self) {
        let map = *self.0.get_mut();
        if !map.is_null() {
            // SAFETY: from `Box::into_raw`, and no reference outlives `self`.
            drop(unsafe { Box::from_raw(map) });
        }
    }
}

/// The three maps of a namespace, as `/proc/<pid>` names them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MapOf {
    Users,
    Groups,
    Projects,
}

/// A user namespace: the first one, or one that a process made. It is held for
/// as long as something is in it or belongs to it.
#[derive(Clone, Default)]
pub struct UserNs(Option<Arc<Made>>);

pub struct Made {
    parent: UserNs,
    level: u32,
    /// The effective user and group of the process that made it.
    owner: (Kuid, Kgid),
    /// That process had CAP_SETFCAP in the parent.
    maker_set_file_capabilities: bool,
    inode: u64,
    maps: [Written; 3],
    setgroups_denied: AtomicBool,
    limits: [AtomicU32; KINDS],
    /// How many processes its maker could have (RLIMIT_NPROC), which holds for all that is
    /// made here and below, whatever limit a process here gives itself.
    processes: u64,
    /// What it counts for in the limits of those above.
    _charge: Option<Box<dyn Send + Sync>>,
}

static FIRST_LIMITS: [AtomicU32; KINDS] = [const { AtomicU32::new(FIRST_LIMIT) }; KINDS];
/// How many namespaces of one kind a user may make in the first namespace.
const FIRST_LIMIT: u32 = 8192;

impl PartialEq for UserNs {
    fn eq(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (None, None) => true,
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }
}

impl Eq for UserNs {}

impl core::fmt::Debug for UserNs {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "user:[{}]", self.inode())
    }
}

/// Who asks, as far as the rule is concerned.
#[derive(Clone, Copy)]
pub struct Holder<'a> {
    pub ns: &'a UserNs,
    /// Its effective user.
    pub euid: Kuid,
    /// Its effective capability set.
    pub effective: u64,
}

/// What a capability is asked for over: the user namespace that owns the object.
#[derive(Clone, Copy)]
pub enum Over<'a> {
    /// What the whole machine shares: clocks, disks, devices, the network, kernel
    /// settings, the limits of users, and whatever else no namespace divides.
    First,
    /// The caller's own user namespace: its own IDs, its own filter, and a
    /// namespace that it makes.
    Own,
    /// What this namespace owns: another kind of namespace, or a process in it.
    Owner(&'a UserNs),
    /// A file or another object of this user and group. "A capability in the
    /// caller's user namespace counts only if both have an ID there."
    File(Kuid, Kgid),
    /// What its owner may do to a file of this user (CAP_FOWNER): the user alone needs
    /// an ID there.
    FileOwner(Kuid),
}

/// THE RULE: whether `who` holds `capability` over `object`.
///
/// "A process has a capability inside a user namespace if it is a member of it
/// and has the capability in its effective set", "if a process has a capability
/// in a user namespace, then it has that capability in all child (and further
/// removed descendant) namespaces as well", and "a process that resides in the
/// parent of the user namespace and whose effective user ID matches the owner of
/// the namespace has all capabilities in the namespace".
#[inline]
pub fn holds_over(who: Holder<'_>, capability: u32, object: Over<'_>) -> bool {
    let held = holds(who.effective, capability);
    // The first namespace has an ID for everyone, and all others are below it.
    if who.ns.is_first() && (held || !matches!(object, Over::Owner(_))) {
        return held;
    }
    holds_inside(who, held, object)
}

/// The rule where namespaces are to be told apart.
fn holds_inside(who: Holder<'_>, held: bool, object: Over<'_>) -> bool {
    match object {
        Over::First => held && who.ns.is_first(),
        Over::Own => held,
        Over::File(user, group) => held && who.ns.has_user(user) && who.ns.has_group(group),
        Over::FileOwner(user) => held && who.ns.has_user(user),
        Over::Owner(mut at) => loop {
            if at == who.ns {
                break held;
            }
            let Some(made) = &at.0 else { break false };
            if made.level <= who.ns.level() {
                break false;
            }
            if made.parent == *who.ns && made.owner.0 == who.euid {
                break true;
            }
            at = &made.parent;
        },
    }
}

impl UserNs {
    pub const FIRST: Self = Self(None);

    /// A new one in `parent`, made by a process with these effective IDs and this limit
    /// of processes.
    pub fn new(
        parent: &Self, owner: (Kuid, Kgid), maker_set_file_capabilities: bool, processes: u64, inode: u64,
        charge: Option<Box<dyn Send + Sync>>,
    ) -> Result<Self, i32> {
        let made = Made {
            parent: parent.clone(),
            level: parent.level() + 1,
            owner,
            maker_set_file_capabilities,
            inode,
            maps: [const { Written::new() }; 3],
            setgroups_denied: AtomicBool::new(parent.setgroups_denied()),
            limits: [const { AtomicU32::new(NO_LIMIT) }; KINDS],
            processes,
            _charge: charge,
        };
        Arc::try_new(made).map(|made| Self(Some(made))).map_err(|_| ENOMEM)
    }

    #[inline]
    pub fn is_first(&self) -> bool {
        self.0.is_none()
    }

    pub fn level(&self) -> u32 {
        self.0.as_ref().map_or(0, |made| made.level)
    }

    pub fn inode(&self) -> u64 {
        self.0.as_ref().map_or(super::namespace::Kind::User.inode(), |made| made.inode)
    }

    pub fn parent(&self) -> Option<&Self> {
        self.0.as_ref().map(|made| &made.parent)
    }

    /// The effective user and group of the process that made it.
    pub fn owner(&self) -> (Kuid, Kgid) {
        self.0.as_ref().map_or((Kuid::ROOT, Kgid::ROOT), |made| made.owner)
    }

    /// Whether this is `above`, or in it at any depth.
    pub fn is_within(&self, above: &Self) -> bool {
        let mut at = Some(self);
        while let Some(ns) = at.filter(|ns| ns.level() >= above.level()) {
            if ns == above {
                return true;
            }
            at = ns.parent();
        }
        false
    }

    fn map(&self, of: MapOf) -> Option<&Map> {
        self.0.as_ref().and_then(|made| made.maps[of as usize].get())
    }

    fn other(&self, of: MapOf, id: u32, way: Way) -> Option<u32> {
        if self.is_first() {
            return (id != NO_ID).then_some(id);
        }
        self.map(of)?.other(id, 1, way)
    }

    /// The user that a process in this namespace means by `inside`; none for a
    /// number with no user, as -1 always is.
    #[inline]
    pub fn user(&self, inside: u32) -> Option<Kuid> {
        self.other(MapOf::Users, inside, Way::Out).map(Kuid::stored)
    }

    /// The group that a process in this namespace means by `inside`.
    #[inline]
    pub fn group(&self, inside: u32) -> Option<Kgid> {
        self.other(MapOf::Groups, inside, Way::Out).map(Kgid::stored)
    }

    /// `user`, for a call that takes -1 for no change, and EINVAL where there is no such
    /// user.
    pub fn change_user(&self, inside: u32) -> Result<Option<Kuid>, i32> {
        if inside == NO_ID { Ok(None) } else { self.user(inside).map(Some).ok_or(EINVAL) }
    }

    /// `group`, by the same rule.
    pub fn change_group(&self, inside: u32) -> Result<Option<Kgid>, i32> {
        if inside == NO_ID { Ok(None) } else { self.group(inside).map(Some).ok_or(EINVAL) }
    }

    fn uid_of(&self, user: Kuid) -> Option<u32> {
        self.other(MapOf::Users, user.number(), Way::In)
    }

    fn gid_of(&self, group: Kgid) -> Option<u32> {
        self.other(MapOf::Groups, group.number(), Way::In)
    }

    /// The number of `user` that a process in this namespace reads.
    #[inline]
    pub fn uid(&self, user: Kuid) -> u32 {
        if self.is_first() { user.number() } else { self.uid_of(user).unwrap_or(OVERFLOW) }
    }

    /// The number of `group` that a process in this namespace reads.
    #[inline]
    pub fn gid(&self, group: Kgid) -> u32 {
        if self.is_first() { group.number() } else { self.gid_of(group).unwrap_or(OVERFLOW) }
    }

    pub fn has_user(&self, user: Kuid) -> bool {
        self.is_first() || self.uid_of(user).is_some()
    }

    pub fn has_group(&self, group: Kgid) -> bool {
        self.is_first() || self.gid_of(group).is_some()
    }

    /// Whether `user` is this namespace's user 0.
    pub fn is_root(&self, user: Kuid) -> bool {
        if self.is_first() { user == Kuid::ROOT } else { self.uid_of(user) == Some(0) }
    }

    /// Whether `user` is user 0 of this namespace or of one above it.
    pub fn is_root_from_above(&self, user: Kuid) -> bool {
        core::iter::successors(Some(self), |ns| ns.parent()).any(|ns| ns.is_root(user)) || user == Kuid::ROOT
    }

    /// Its user and group 0, or the first namespace's where it has none.
    pub fn root(&self) -> (Kuid, Kgid) {
        (self.user(0).unwrap_or(Kuid::ROOT), self.group(0).unwrap_or(Kgid::ROOT))
    }

    fn setgroups_denied(&self) -> bool {
        self.0.as_ref().is_some_and(|made| made.setgroups_denied.load(Ordering::Acquire))
    }

    /// Whether setgroups(2) can be called here: its groups are mapped, and it was
    /// not given up (proc_pid_setgroups(5)).
    pub fn may_setgroups(&self) -> bool {
        self.is_first() || self.map(MapOf::Groups).is_some() && !self.setgroups_denied()
    }

    /// How many namespaces of the kind in slot `kind` one user may make here.
    pub fn limit(&self, kind: usize) -> &AtomicU32 {
        &self.0.as_ref().map_or(&FIRST_LIMITS, |made| &made.limits)[kind]
    }

    /// How many processes the maker of this one may have in the one above.
    pub fn makers_processes(&self) -> u64 {
        self.0.as_ref().map_or(u64::MAX, |made| made.processes)
    }

    /// `/proc/<pid>/uid_map` and its companions of a process in this
    /// namespace, for a reader in `reader`: "If the process that is opening the
    /// file is in the same user namespace, then ID-outside-ns is defined with respect
    /// to the parent", else with respect to the reader's.
    pub fn map_text(&self, of: MapOf, reader: &Self, out: &mut dyn core::fmt::Write) -> core::fmt::Result {
        if self.is_first() {
            return writeln!(out, "{:>10} {:>10} {:>10}", 0, 0, NO_ID);
        }
        let to = if reader == self { self.parent().unwrap_or(&Self::FIRST) } else { reader };
        for line in self.map(of).map_or(&[][..], |map| &map.0) {
            let outside = to.other(of, line.kernel, Way::In).unwrap_or(NO_ID);
            writeln!(out, "{:>10} {:>10} {:>10}", line.inside, outside, line.count)?;
        }
        Ok(())
    }

    /// `/proc/<pid>/setgroups`.
    pub fn setgroups_text(&self) -> &'static str {
        if self.setgroups_denied() { "deny\n" } else { "allow\n" }
    }

    /// A write of `text` to a map of a process in this namespace, by `writer`
    /// through a descriptor that `opener` opened: a capability counts only when both
    /// have it, and an ID alone only when it is the opener's (user_namespaces(7),
    /// "Defining user and group ID mappings: writing to uid_map and gid_map").
    /// The caller lets one write in at a time.
    pub fn write_map(&self, of: MapOf, text: &[u8], writer: &Writer<'_>, opener: &Writer<'_>) -> Result<(), i32> {
        if text.len() >= MAX_TEXT {
            return Err(EINVAL);
        }
        let mut lines = parse(text)?;
        let Some(made) = &self.0 else { return Err(EPERM) };
        if made.maps[of as usize].get().is_some() {
            return Err(EPERM);
        }
        let parent = &made.parent;
        let both = |capability: u32, over: &Self| {
            [writer, opener].iter().all(|who| holds_over(who.who, capability, Over::Owner(over)))
        };
        // "The writing process must be in the user namespace of the process, or in
        // the parent user namespace", with a capability there.
        if ![writer, opener].iter().all(|who| who.who.ns == self || who.who.ns == parent)
            || !both(super::capability::SYS_ADMIN, self)
        {
            return Err(EPERM);
        }
        let own = match (of, &lines[..]) {
            (MapOf::Users, [line]) => {
                line.count == 1 && parent.user(line.kernel) == Some(opener.who.euid) && opener.who.euid == made.owner.0
            }
            // "In the case of gid_map, use of setgroups must first be denied."
            (MapOf::Groups, [line]) => {
                line.count == 1
                    && parent.group(line.kernel) == Some(opener.egid)
                    && opener.who.euid == made.owner.0
                    && self.setgroups_denied()
            }
            (MapOf::Projects, _) => true,
            _ => false,
        };
        let capability = if of == MapOf::Users { super::capability::SETUID } else { super::capability::SETGID };
        if !own && !both(capability, parent) {
            return Err(EPERM);
        }
        // Mapping the parent's user 0 lets files have capabilities there.
        if of == MapOf::Users && lines.iter().any(|line| line.kernel == 0) {
            let may = if opener.who.ns == self {
                made.maker_set_file_capabilities
            } else {
                both(super::capability::SETFCAP, parent)
            };
            if !may {
                return Err(EPERM);
            }
        }
        // "The mapped user IDs must in turn have a mapping in the parent."
        for line in &mut lines {
            line.kernel = parent.outer_range(of, line.kernel, line.count).ok_or(EPERM)?;
        }
        made.maps[of as usize].set(Box::try_new(Map(lines)).map_err(|_| ENOMEM)?)
    }

    fn outer_range(&self, of: MapOf, first: u32, count: u32) -> Option<u32> {
        if self.is_first() { Some(first) } else { self.map(of)?.other(first, count, Way::Out) }
    }

    /// A write to `/proc/<pid>/setgroups` by a process with CAP_SYS_ADMIN here
    /// (proc_pid_setgroups(5)). The caller lets one write in at a time.
    pub fn write_setgroups(&self, text: &[u8]) -> Result<(), i32> {
        let end = text.iter().rposition(|byte| !byte.is_ascii_whitespace()).map_or(0, |at| at + 1);
        let deny = match &text[..end] {
            b"deny" => true,
            b"allow" => false,
            _ => return Err(EINVAL),
        };
        let Some(made) = &self.0 else { return if deny { Err(EPERM) } else { Ok(()) } };
        if deny && self.map(MapOf::Groups).is_some() || !deny && self.setgroups_denied() {
            return Err(EPERM);
        }
        made.setgroups_denied.store(deny, Ordering::Release);
        Ok(())
    }
}

/// One of the two processes that a write of a map goes by.
#[derive(Clone, Copy)]
pub struct Writer<'a> {
    pub who: Holder<'a>,
    /// Its effective group.
    pub egid: Kgid,
}

/// The lines of a map, `kernel` being still the parent's number: three numbers each,
/// 340 lines at the most, no count of 0, and no ID in two lines.
fn parse(text: &[u8]) -> Result<Vec<Extent>, i32> {
    let text = core::str::from_utf8(text).map_err(|_| EINVAL)?;
    let text = text.strip_suffix('\n').unwrap_or(text);
    let mut lines: Vec<Extent> = Vec::new();
    for line in text.split('\n') {
        let mut words = line.split_ascii_whitespace().map(number);
        let mut next = || words.next().ok_or(EINVAL)?;
        let line = Extent { inside: next()?, kernel: next()?, count: next()? };
        // Neither range may be empty, or reach the number that is no ID.
        let ends = |first: u32| first.checked_add(line.count).is_some();
        if words.next().is_some() || line.count == 0 || !ends(line.inside) || !ends(line.kernel) {
            return Err(EINVAL);
        }
        let meet = |a: u32, b: u32, other: &Extent| a < b + other.count && b < a + line.count;
        if lines.len() == MAX_LINES
            || lines.iter().any(|old| meet(line.inside, old.inside, old) || meet(line.kernel, old.kernel, old))
        {
            return Err(EINVAL);
        }
        lines.try_reserve(1).map_err(|_| ENOMEM)?;
        lines.push(line);
    }
    Ok(lines)
}

/// A number of a map's text: decimal, with a 0 before it too.
fn number(word: &str) -> Result<u32, i32> {
    if !word.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(EINVAL);
    }
    word.parse().map_err(|_| EINVAL)
}

#[cfg(test)]
#[path = "user_ns_tests.rs"]
mod tests;
