//! The calls that change the tree of mounts, in random orders from a seed, and what must hold
//! after each. What is asked of the table afterwards is the list of its mounts alone: who sees
//! what, and which mount is where, is found out here again, by simple code of its own.
use crate::{
    attrs::{Kgid, Kuid, MountFlags},
    errno::Errno,
    mount_table::{Entry, InodeKey, Kind, MountPin, MountTable, Places, PutOld, Spot, Taken, INITIAL},
    process::user_ns::UserNs,
    syscall_errno::{EAGAIN, EBUSY, EINVAL, ENOENT, ENOSPC, EPERM},
};
use std::{cell::Cell, collections::{BTreeMap, HashMap}, sync::Arc};

/// Each filesystem has the directories 1 to 6, with 1 as its root. By number, the one above.
const ABOVE: [u64; 7] = [0, 1, 1, 1, 2, 2, 4];
/// The most mounts of a namespace.
const MOST: usize = 24;
const SPACES: usize = 6;
const USERS: usize = 10;

thread_local! {
    /// The thread that ends idle mounts was woken.
    static WOKEN: Cell<bool> = const { Cell::new(false) };
}

fn wake() {
    WOKEN.set(true);
}

/// The name of `dir` from `root`, empty for that one, or none where it is not below it.
fn name_from(root: u64, mut dir: u64) -> Option<Vec<u8>> {
    let mut name = Vec::new();
    while dir != root {
        if dir == 1 {
            return None;
        }
        name = [format!("/{dir}").as_bytes(), &name].concat();
        dir = ABOVE[dir as usize];
    }
    Some(name)
}

/// Of each filesystem the directories that somebody sees, as bits.
type Seen = BTreeMap<usize, u8>;

fn see(seen: &mut Seen, filesystem: usize, dir: u64) {
    *seen.entry(filesystem).or_default() |= 1 << dir;
}

fn add(all: &mut Seen, more: &Seen) {
    for (filesystem, dirs) in more {
        *all.entry(*filesystem).or_default() |= dirs;
    }
}

struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut word = self.0;
        word = (word ^ word >> 30).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        word = (word ^ word >> 27).wrapping_mul(0x94d0_49bb_1331_11eb);
        word ^ word >> 31
    }

    fn below(&mut self, end: usize) -> usize {
        (self.next() % end as u64) as usize
    }

    fn one_in(&mut self, n: usize) -> bool {
        self.below(n) == 0
    }

    fn of<T: Copy>(&mut self, list: &[T]) -> Option<T> {
        if list.is_empty() { None } else { Some(list[self.below(list.len())]) }
    }
}

/// A mount as the table lists it.
#[derive(Clone, PartialEq)]
struct Row {
    id: usize,
    space: usize,
    cover: Option<InodeKey>,
    parent: Option<InodeKey>,
    root: u64,
    filesystem: usize,
    disk: bool,
    tied: bool,
    loose: bool,
    detached: bool,
    ending: bool,
    peers: u32,
    master: u32,
    unbindable: bool,
    /// Its owner, by `World::realms`.
    realm: Option<usize>,
    kept: bool,
    path: Vec<u8>,
    custody: bool,
}

/// The list, by what is asked of it.
struct Rows {
    all: Vec<Row>,
    at: HashMap<usize, usize>,
    on: HashMap<InodeKey, usize>,
}

impl Rows {
    fn of(table: &MountTable<()>, realms: &[UserNs]) -> Self {
        let row = |m: &Entry<()>| Row {
            id: m.id,
            space: m.space,
            cover: m.cover,
            parent: m.parent,
            root: m.root,
            filesystem: m.filesystem(),
            disk: m.kind == "disk",
            tied: m.tied,
            loose: m.loose,
            detached: m.is_detached(),
            ending: m.is_ending(),
            peers: m.propagation.peers,
            master: m.propagation.master,
            unbindable: m.propagation.unbindable,
            realm: realms.iter().position(|realm| realm == m.realm()),
            kept: m.kept.is_some(),
            path: m.path.clone(),
            custody: m.custody.is_some(),
        };
        let all: Vec<Row> = table.iter().map(row).collect();
        let at = all.iter().enumerate().map(|(at, row)| (row.id, at)).collect();
        let on = all.iter().filter_map(|row| Some((row.cover?, row.id))).collect();
        Rows { all, at, on }
    }

    fn get(&self, id: usize) -> Option<&Row> {
        self.at.get(&id).map(|at| &self.all[*at])
    }

    /// Where a walk is that comes to `key`.
    fn top(&self, mut key: InodeKey) -> InodeKey {
        for _ in 0..=self.all.len() {
            let Some(next) = self.on.get(&key).and_then(|id| self.get(*id)) else { return key };
            key = (next.id, next.root);
        }
        panic!("mounts on each other in a circle");
    }

    /// Where `..` leads.
    fn up(&self, mut key: InodeKey) -> Option<InodeKey> {
        for _ in 0..=self.all.len() {
            let mount = self.get(key.0)?;
            if key.1 != mount.root {
                return Some(self.top((key.0, ABOVE[key.1 as usize])));
            }
            key = mount.cover?;
        }
        panic!("mounts on each other in a circle");
    }

    /// What mount `id` hides, if one of the user namespace `who` may unmount that.
    fn hidden_by(&self, id: usize, who: usize) -> Option<InodeKey> {
        let mount = self.get(id)?;
        let mut at = mount;
        for _ in 0..self.all.len() {
            if at.tied || at.realm < Some(who) {
                return None;
            }
            // What is on top of it goes first.
            let Some(next) = self.on.get(&(at.id, at.root)) else { break };
            at = self.get(*next)?;
        }
        mount.cover
    }

    /// Each place that somebody who is at `from` can go to, and one of the user namespace `who`
    /// with the unmounts that they have the right to.
    fn walk(&self, from: InodeKey, who: Option<usize>) -> Vec<InodeKey> {
        let mut found = vec![from];
        let mut next = 0;
        while let Some(&key) = found.get(next) {
            next += 1;
            let below = (2..7).filter(|dir| ABOVE[*dir as usize] == key.1).map(|dir| self.top((key.0, dir)));
            let bare = who.filter(|_| self.get(key.0).is_some_and(|m| m.root == key.1)).and_then(|who| self.hidden_by(key.0, who));
            for to in below.chain(self.up(key)).chain(bare) {
                if !found.contains(&to) {
                    found.push(to);
                }
            }
        }
        found
    }

    fn sees(&self, from: InodeKey, who: Option<usize>, seen: &mut Seen) {
        for (mount, dir) in self.walk(from, who) {
            if let Some(mount) = self.get(mount) {
                see(seen, mount.filesystem, dir);
            }
        }
    }

    fn root(&self, space: usize) -> Option<&Row> {
        self.all.iter().find(|row| row.space == space && row.cover.is_none())
    }

    fn places(&self, space: usize) -> Vec<InodeKey> {
        self.root(space).map_or(Vec::new(), |root| self.walk(self.top((root.id, root.root)), None))
    }

    /// The mounts that get what is mounted on `on`.
    fn receivers(&self, on: usize) -> Vec<usize> {
        let mut groups = vec![self.get(on).map_or(0, |row| row.peers)];
        if groups == [0] {
            return Vec::new();
        }
        let loose = |row: &&Row| self.get(row.space).is_some_and(|first| first.loose);
        let mut next = 0;
        while let Some(&group) = groups.get(next) {
            next += 1;
            for row in self.all.iter().filter(|row| !loose(row)) {
                if row.master == group && row.peers != 0 && !groups.contains(&row.peers) {
                    groups.push(row.peers);
                }
            }
        }
        let gets = |row: &&Row| row.id != on && (groups.contains(&row.peers) || row.peers == 0 && groups.contains(&row.master));
        self.all.iter().filter(gets).filter(|row| row.peers != 0 || row.master != 0).filter(|row| !loose(row)).map(|row| row.id).collect()
    }
}

/// A descriptor of a directory, of somebody in the user namespace `who`.
struct User {
    who: usize,
    at: InodeKey,
    _pin: MountPin,
}

struct World {
    table: MountTable<()>,
    random: Random,
    /// Each below the one before it, and the first one at first.
    realms: Vec<UserNs>,
    /// The mount namespaces, each with its owner.
    spaces: Vec<(usize, usize)>,
    users: Vec<User>,
    /// The kernel's uses, each with its filesystem.
    uses: Vec<(usize, MountPin)>,
    /// The mounts whose filesystem ends now, each with the user namespace of who unmounted it, or
    /// 3 for the thread.
    ending: Vec<(usize, usize)>,
    /// What those of a user namespace may see.
    may_see: Vec<Seen>,
    /// The disks that have not ended.
    disks: Vec<usize>,
    now: u64,
    /// The hold of each place has one.
    holds: Arc<()>,
    /// How many calls there were.
    calls: u32,
    log: Vec<String>,
}

type Answer = Result<(), Errno>;

fn errno<T>(error: i32) -> Result<T, Errno> {
    Err(Errno(error))
}

fn ends(entry: &Entry<()>) -> Result<bool, Errno> {
    Ok(entry.kind == "disk")
}

impl World {
    fn new() -> Self {
        let below = |above: &UserNs, inode| {
            UserNs::new(above, (Kuid::ROOT, Kgid::ROOT), false, u64::MAX, inode, None).unwrap()
        };
        let lesser = below(&UserNs::FIRST, 9);
        let least = below(&lesser, 10);
        WOKEN.set(false);
        let mut table = MountTable::telling(wake, wake);
        table.most = MOST;
        let id = table.allocate_id().unwrap();
        table.insert(Entry::new(id, b"/".to_vec(), "tmpfs", MountFlags::default(), (), 1, None, None).unwrap()).unwrap();
        World {
            table,
            random: Random(0),
            realms: vec![UserNs::FIRST, lesser, least],
            spaces: vec![(INITIAL, 0)],
            users: Vec::new(),
            uses: Vec::new(),
            ending: Vec::new(),
            may_see: vec![Seen::new(); 3],
            disks: Vec::new(),
            now: 1,
            holds: Arc::new(()),
            calls: 0,
            log: Vec::new(),
        }
    }

    fn rows(&self) -> Rows {
        Rows::of(&self.table, &self.realms)
    }

    fn owner(&self, space: usize) -> Option<usize> {
        self.spaces.iter().find(|(number, _)| *number == space).map(|(_, owner)| *owner)
    }

    /// What those of the user namespace `who` see: in their mount namespaces, and by what they
    /// have open.
    fn sees(&self, rows: &Rows, who: usize) -> Seen {
        let mut seen = Seen::new();
        for (space, _) in self.spaces.iter().filter(|(_, owner)| *owner == who) {
            if let Some(root) = rows.root(*space) {
                rows.sees(rows.top((root.id, root.root)), Some(who), &mut seen);
            }
        }
        for user in self.users.iter().filter(|user| user.who == who) {
            rows.sees(user.at, Some(who), &mut seen);
        }
        seen
    }

    /// Where a mount on `key` goes, for a caller in `space`.
    fn place(&self, key: InodeKey, space: usize) -> Result<PutOld, Errno> {
        let root = |id| self.table.get(id).map(|m: &Entry<()>| m.root).ok_or(Errno(ENOENT));
        let (cover, parent) = if root(key.0)? == key.1 {
            let top = self.table.topmost(key);
            ((top, root(top)?), (top, root(top)?))
        } else if self.table.enter(key).is_some() {
            return errno(EBUSY);
        } else {
            (key, (key.0, ABOVE[key.1 as usize]))
        };
        let on = self.table.get(cover.0).ok_or(Errno(ENOENT))?;
        if on.space != space {
            return errno(EINVAL);
        }
        if !on.takes_mounts() {
            return errno(ENOENT);
        }
        let name = if cover == parent { Vec::new() } else { format!("/{}", cover.1).into_bytes() };
        let path = if on.path == b"/" { name } else { [on.path.clone(), name].concat() };
        let path = if path.is_empty() { b"/".to_vec() } else { path };
        Ok(PutOld { path, cover, parent, custody: Some(self.holds.clone()) })
    }

    fn places(&self, cover: InodeKey) -> Places {
        let mut places = Places::default();
        while let Some(root) = self.table.unknown(cover.0, &places).unwrap() {
            let spot = name_from(root, cover.1).map(|name| Spot {
                parent: if name.is_empty() { root } else { ABOVE[cover.1 as usize] },
                name,
            });
            places.add(root, spot).unwrap();
        }
        places
    }

    /// The mount that `key` is the root of, in the namespace `space`.
    fn mounted_at(&self, key: InodeKey, space: usize) -> Result<usize, Errno> {
        match self.table.get(key.0) {
            Some(mount) if mount.root == key.1 && mount.space == space => Ok(mount.id),
            _ => errno(EINVAL),
        }
    }

    fn is_loose(&self, space: usize) -> bool {
        space != INITIAL && self.table.get(space).is_some_and(|first| first.loose)
    }

    /// What a bind of `key` shows, for a caller of the user namespace `who` in `space`, as a mount
    /// without a place, and the mounts that are on it.
    fn copied(&mut self, key: InodeKey, below: bool, who: usize, space: usize) -> Result<(Entry<()>, Vec<(usize, Vec<u8>)>), Errno> {
        let from = self.table.get(key.0).ok_or(Errno(ENOENT))?;
        let in_reach = from.space == space || self.is_loose(from.space);
        if !in_reach || !from.realm().is_within(&self.realms[who]) || from.propagation.unbindable || from.is_ending() {
            return errno(EINVAL);
        }
        let mut chosen = Vec::new();
        for on in self.table.iter().filter(|m| m.cover.is_some_and(|cover| cover.0 == key.0) && (below || m.tied)) {
            if let Some(name) = on.cover.and_then(|(_, dir)| name_from(key.1, dir)) {
                if !below {
                    return errno(EINVAL);
                }
                chosen.push((on.id, name));
            }
        }
        let (kind, flags, storage) = (from.kind, from.flags(), from.storage());
        let (kept, realm, propagation) = (from.kept, from.realm().clone(), from.propagation);
        let id = self.table.allocate_id()?;
        let mut entry = Entry::new(id, b"/".to_vec(), kind, flags, (), key.1, None, None)?;
        (entry.space, entry.kept, entry.realm, entry.propagation) = (id, kept, Some(realm), propagation);
        (entry.bind, entry.subtree) = (Some((storage, key.1)), true);
        Ok((entry, chosen))
    }

    fn put(entry: &mut Entry<()>, to: PutOld, space: usize) {
        (entry.path, entry.cover, entry.parent, entry.custody) = (to.path, Some(to.cover), Some(to.parent), to.custody);
        entry.space = space;
    }

    fn new_filesystem(&mut self, who: usize) -> Result<Entry<()>, Errno> {
        let id = self.table.allocate_id()?;
        let kind = if self.random.one_in(3) { "disk" } else { "tmpfs" };
        let mut entry = Entry::new(id, b"/".to_vec(), kind, MountFlags::default(), (), 1, None, None)?;
        entry.space = id;
        entry.owned_by(self.realms[who].clone());
        Ok(entry)
    }

    /// The filesystem that `who` made is there.
    fn made(&mut self, who: usize, id: usize, disk: bool) {
        self.may_see[who].insert(id, 0x7e);
        if disk {
            self.disks.push(id);
        }
    }

    fn let_loose(&mut self, who: usize, entry: (usize, u64)) -> Answer {
        let maker = self.realms[who].clone();
        let pin = self.table.let_loose(entry.0, &maker)?;
        self.users.push(User { who, at: entry, _pin: pin });
        self.release();
        Ok(())
    }

    /// What the registry does after each call that takes names away.
    fn release(&mut self) {
        while let Some(held) = self.table.let_go() {
            drop(held);
        }
    }

    fn unmount(&mut self, id: usize, who: usize) -> Answer {
        let (taken, copies) = self.table.take(id, ends)?;
        if matches!(taken, Taken::Ending) {
            self.ending.push((id, who));
        }
        drop((taken, copies));
        self.release();
        Ok(())
    }

    /// The filesystem of mount `id` has ended, or goes on.
    fn end(&mut self, id: usize, refuses: bool) {
        if refuses {
            if self.table.put_back(id, self.now).is_some() {
                wake();
            }
            return;
        }
        let filesystem = self.table.get(id).expect("what ends stays in the table").filesystem();
        while self.table.finish(id).expect("something is on a mount that ends").is_some() {}
        self.disks.retain(|disk| *disk != filesystem);
    }

    /// The thread that ends idle mounts, until it has nothing to do.
    fn end_idle(&mut self) -> Result<(), String> {
        let most = self.table.iter().count() + 3;
        for _ in 0..most {
            if !WOKEN.replace(false) && self.table.next_idle().is_none_or(|at| at > self.now) {
                return Ok(());
            }
            let mut after = 0;
            loop {
                if self.table.dissolve() {
                    self.release();
                }
                let Some(id) = self.table.idle(after, self.now) else { break };
                after = id;
                match self.unmount(id, 3) {
                    Ok(()) | Err(Errno(EAGAIN)) => {}
                    Err(_) => self.table.put_off(id, self.now),
                }
            }
        }
        Err("the thread for idle mounts always has something to do".into())
    }

    /// One call, of somebody in the user namespace `who`, and what it answers.
    fn call(&mut self, who: usize) -> Answer {
        let spaces: Vec<usize> = self.spaces.iter().filter(|(_, owner)| *owner >= who).map(|(space, _)| *space).collect();
        let Some(space) = self.random.of(&spaces) else { return Ok(()) };
        let rows = self.rows();
        let there = rows.places(space);
        let own: Vec<InodeKey> = self.users.iter().filter(|user| user.who == who).map(|user| user.at).collect();
        let roots: Vec<InodeKey> = there.iter().copied().filter(|(id, dir)| rows.get(*id).is_some_and(|m| m.root == *dir)).collect();
        let any = |random: &mut Random| match random.below(10) {
            0 | 1 if !own.is_empty() => random.of(&own),
            2..5 => random.of(&roots),
            _ => random.of(&there),
        }.ok_or(Errno(ENOENT));
        let mount = |random: &mut Random| if !own.is_empty() && random.one_in(6) { random.of(&own) } else { random.of(&roots) }.ok_or(Errno(ENOENT));
        let call = self.random.below(100);
        let say = |log: &mut Vec<String>, what: String| log.push(format!("user namespace {who} in {space}: {what}"));
        match call {
            0..14 => {
                let at = any(&mut self.random)?;
                let mut entry = self.new_filesystem(who)?;
                let (id, disk) = (entry.id, entry.kind == "disk");
                say(&mut self.log, format!("mount {} {id} on {at:?}", entry.kind));
                let to = self.place(at, space)?;
                let cover = to.cover;
                Self::put(&mut entry, to, space);
                let places = self.places(cover);
                let full = rows.all.iter().filter(|row| row.space == space).count() == MOST;
                let answer = self.table.insert_spreading(entry, &places, |_| Some(()));
                if rows.receivers(cover.0).is_empty() {
                    assert!(if full { answer.is_err() } else { answer != errno(ENOSPC) }, "the limit of a namespace");
                }
                answer?;
                self.made(who, id, disk);
                self.is_everywhere(&rows, cover);
                Ok(())
            }
            14..28 => {
                let (from, at, below) = (any(&mut self.random)?, any(&mut self.random)?, !self.random.one_in(3));
                let (mut entry, chosen) = self.copied(from, below, who, space)?;
                say(&mut self.log, format!("bind {from:?} on {at:?} as {}, below {below}", entry.id));
                let to = self.place(at, space)?;
                let cover = to.cover;
                Self::put(&mut entry, to, space);
                let places = self.places(cover);
                self.table.insert_tree(entry, from.0, &chosen, &places, |_| Some(()))?;
                self.is_everywhere(&rows, cover);
                Ok(())
            }
            28..34 if self.users.len() < USERS => {
                let (from, below) = (any(&mut self.random)?, !self.random.one_in(4));
                let (entry, chosen) = self.copied(from, below, who, space)?;
                let id = entry.id;
                say(&mut self.log, format!("open_tree {from:?} as {id}, below {below}"));
                self.table.insert_tree(entry, from.0, &chosen, &Places::default(), |_| Some(()))?;
                self.let_loose(who, (id, from.1))
            }
            34..36 if self.users.len() < USERS => {
                let entry = self.new_filesystem(who)?;
                let (id, disk) = (entry.id, entry.kind == "disk");
                say(&mut self.log, format!("fsmount {id}"));
                self.table.insert_spreading(entry, &Places::default(), |_| Some(()))?;
                self.made(who, id, disk);
                self.let_loose(who, (id, 1))
            }
            36..46 => {
                let (from, at) = (mount(&mut self.random)?, any(&mut self.random)?);
                say(&mut self.log, format!("move {from:?} to {at:?}"));
                let loose = self.is_loose(from.0);
                let id = if loose { from.0 } else { self.mounted_at(from, space)? };
                let to = self.place(at, space)?;
                let places = self.places(to.cover);
                if loose {
                    self.table.attach(id, to, &places, |_| Some(()))?;
                } else {
                    self.table.relocate(id, to.path, to.cover, to.parent, to.custody, &places, |_| Some(())).map(drop)?;
                }
                Ok(())
            }
            46..58 => {
                let (at, below) = (mount(&mut self.random)?, self.random.one_in(2));
                let to = self.random.of(&[Kind::Shared, Kind::Shared, Kind::Private, Kind::Slave, Kind::Unbindable]).unwrap();
                say(&mut self.log, format!("make {at:?} {to:?}, below {below}"));
                let id = self.mounted_at(at, space)?;
                self.table.set_propagation(id, below, to)
            }
            58..74 => {
                let (at, lazy) = (mount(&mut self.random)?, self.random.one_in(2));
                say(&mut self.log, format!("umount {at:?}, lazy {lazy}"));
                let id = self.table.topmost((self.mounted_at(at, space)?, at.1));
                let entry = self.table.get(id).ok_or(Errno(EINVAL))?;
                if entry.tied || entry.is_space_root() {
                    return errno(EINVAL);
                }
                if lazy {
                    self.table.detach(id)?;
                    self.release();
                    return Ok(());
                }
                self.unmount(id, who)
            }
            74..80 => {
                let (new, old) = (mount(&mut self.random)?, any(&mut self.random)?);
                say(&mut self.log, format!("pivot_root {new:?} {old:?}"));
                let id = self.mounted_at(new, space)?;
                let on = self.table.get(old.0).ok_or(Errno(EINVAL))?;
                if space == INITIAL || on.space != space {
                    return errno(EINVAL);
                }
                let to = if on.root == old.1 {
                    if old.0 != id {
                        return errno(EBUSY);
                    }
                    PutOld { path: b"/".to_vec(), cover: old, parent: old, custody: Some(self.holds.clone()) }
                } else {
                    self.place(old, space)?
                };
                self.table.pivot(id, to).map(drop)
            }
            80..85 if self.spaces.len() < SPACES => {
                let owner = (who + self.random.below(2)).max(self.owner(space).unwrap()).min(2);
                say(&mut self.log, format!("unshare, for {owner}"));
                let realm = self.realms[owner].clone();
                let mut seen = Seen::new();
                let root = rows.root(space).unwrap();
                rows.sees(rows.top((root.id, root.root)), None, &mut seen);
                let (new, _) = self.table.copy_space(space, &realm, |_| Some(()))?;
                self.spaces.push((new, owner));
                add(&mut self.may_see[owner], &seen);
                Ok(())
            }
            85..88 => {
                let at = self.spaces.iter().position(|(number, _)| *number == space).unwrap();
                if space == INITIAL || self.random.one_in(2) {
                    return Ok(());
                }
                say(&mut self.log, "its namespace ends".into());
                self.spaces.remove(at);
                self.table.detach_space(space);
                self.release();
                Ok(())
            }
            88..94 if self.users.len() < USERS => {
                let at = any(&mut self.random)?;
                say(&mut self.log, format!("open {at:?}"));
                let pin = self.table.pin(at.0)?;
                self.users.push(User { who, at, _pin: pin });
                Ok(())
            }
            94..96 if !self.users.is_empty() => {
                let at = self.random.below(self.users.len());
                let to = self.random.below(3);
                let user = &self.users[at];
                let (key, pin) = (user.at, self.table.pin(user.at.0)?);
                say(&mut self.log, format!("give {key:?} of {} to {to}", user.who));
                let mut seen = Seen::new();
                rows.sees(key, Some(to), &mut seen);
                add(&mut self.may_see[to], &seen);
                self.users.push(User { who: to, at: key, _pin: pin });
                Ok(())
            }
            _ => {
                let id = self.random.of(&there).ok_or(Errno(ENOENT))?.0;
                let entry = self.table.get(id).ok_or(Errno(ENOENT))?;
                let filesystem = entry.filesystem();
                let pin = entry.pin_filesystem()?;
                say(&mut self.log, format!("the kernel uses {filesystem}"));
                self.uses.push((filesystem, pin));
                Ok(())
            }
        }
    }

    /// What was mounted on `cover` is on each mount that gets it, by the rows from before.
    fn is_everywhere(&self, before: &Rows, cover: InodeKey) {
        for id in before.receivers(cover.0) {
            if before.get(id).is_some_and(|row| name_from(row.root, cover.1).is_some()) {
                assert!(self.table.enter((id, cover.1)).is_some(), "nothing came to {id}");
            }
        }
    }

    /// Something that is nobody's call to the table.
    fn meanwhile(&mut self) -> Result<(), String> {
        match self.random.below(5) {
            0 if !self.users.is_empty() => {
                let at = self.random.below(self.users.len());
                let user = self.users.swap_remove(at);
                self.log.push(format!("user namespace {} closes {:?}", user.who, user.at));
            }
            1 if !self.uses.is_empty() => {
                let at = self.random.below(self.uses.len());
                self.log.push(format!("the kernel has used {}", self.uses[at].0));
                self.uses.swap_remove(at);
            }
            2 | 3 if !self.ending.is_empty() => {
                let at = self.random.below(self.ending.len());
                let ((id, who), refuses) = (self.ending.swap_remove(at), self.random.one_in(4));
                self.log.push(format!("{id} has ended, or with {refuses} goes on"));
                self.end(id, refuses);
                self.holds_after(who, None)?;
            }
            _ => self.now += 300_000_000 * self.random.below(8) as u64,
        }
        self.end_idle()
    }

    fn step(&mut self, seed: u64, step: u32) -> Result<(), String> {
        self.random = Random(seed ^ u64::from(step).wrapping_mul(0xd6e8_feb8_6659_fd93));
        if self.random.one_in(4) {
            self.meanwhile()?;
            return self.nothing_is_left();
        }
        let who = self.random.below(3);
        let (before, said) = (self.rows(), self.log.len());
        let answer = self.call(who);
        self.calls += u32::from(self.log.len() > said);
        let after = self.rows();
        if let (Err(Errno(error)), Some(call)) = (answer, self.log.get_mut(said)) {
            *call += &format!(": error {error}");
        }
        match answer {
            Err(Errno(error)) => {
                if after.all != before.all {
                    return Err(format!("the error {error} changed something"));
                }
            }
            // What a lesser one does changes nothing for those above it.
            Ok(()) => {
                let above = |rows: &Rows| {
                    let is = |row: &&Row| self.owner(row.space).is_some_and(|owner| owner < who);
                    rows.all.iter().filter(is).map(|row| Row { peers: 0, master: 0, unbindable: false, ..row.clone() }).collect::<Vec<_>>()
                };
                // Unless one of those has made a mount of its own a peer of the lesser one's.
                let tied_up = || {
                    let is = |id: usize| before.get(id).and_then(|row| self.owner(row.space)).is_some_and(|owner| owner < who);
                    before.all.iter().any(|row| self.owner(row.space) >= Some(who) && before.receivers(row.id).into_iter().any(is))
                };
                if above(&before) != above(&after) && !tied_up() {
                    return Err(format!("the call of user namespace {who} reached one above it"));
                }
            }
        }
        // Then before the thread has run, and after.
        self.holds_after(who, Some(&after))?;
        self.end_idle()?;
        self.nothing_is_left()
    }

    /// What must hold at every moment. The call was one of user namespace `who`, which can show
    /// something to those below it.
    fn holds_after(&mut self, who: usize, rows: Option<&Rows>) -> Result<(), String> {
        let new;
        let rows = match rows {
            Some(rows) => rows,
            None => {
                new = self.rows();
                &new
            }
        };
        let covers = rows.all.iter().filter(|row| row.cover.is_some()).count();
        if covers != rows.on.len() {
            return Err("two mounts in one place".into());
        }
        for (space, owner) in &self.spaces {
            let there: Vec<&Row> = rows.all.iter().filter(|row| row.space == *space).collect();
            if there.len() > MOST {
                return Err(format!("{} mounts in namespace {space}", there.len()));
            }
            if there.iter().filter(|row| row.cover.is_none()).count() != 1 {
                return Err(format!("namespace {space} has not one root"));
            }
            for row in &there {
                if row.detached || row.loose || row.realm != Some(*owner) {
                    return Err(format!("mount {} is not as its namespace {space}", row.id));
                }
                // It has a path, by names that lead to it.
                let mut at = *row;
                for turn in 0.. {
                    let Some((on, dir)) = at.cover else { break };
                    let Some(below) = rows.get(on).filter(|below| below.space == *space && turn < MOST) else {
                        return Err(format!("mount {} has no path", row.id));
                    };
                    if name_from(below.root, dir).is_none() || at.parent.is_none_or(|parent| parent.0 != on) {
                        return Err(format!("mount {} is not where its mount shows it", at.id));
                    }
                    at = below;
                }
                // One that is tied is on something that it hides.
                if row.tied && row.cover.is_none() {
                    return Err(format!("mount {} is the root, and tied", row.id));
                }
            }
        }
        for row in &rows.all {
            if row.peers != 0 && rows.all.iter().any(|other| other.peers == row.peers && other.filesystem != row.filesystem) {
                return Err(format!("the peers of {} are another filesystem's", row.id));
            }
            if row.master != 0 && !rows.all.iter().any(|other| other.peers == row.master && other.filesystem == row.filesystem) {
                return Err(format!("mount {} is nobody's slave", row.id));
            }
        }
        for disk in &self.disks {
            if !rows.all.iter().any(|row| row.filesystem == *disk) {
                return Err(format!("the disk {disk} has gone, and was not ended"));
            }
        }
        for lesser in 1..3 {
            let seen = self.sees(rows, lesser);
            let may = |filesystem| self.may_see[lesser..].iter().fold(0, |all, may| all | may.get(filesystem).copied().unwrap_or(0));
            if lesser > who {
                add(&mut self.may_see[lesser], &seen);
            } else if let Some((filesystem, dirs)) = seen.iter().find(|(filesystem, dirs)| **dirs & !may(filesystem) != 0) {
                return Err(format!("user namespace {lesser} sees {:#b} of {filesystem}, which was hidden from it", dirs & !may(filesystem)));
            }
        }
        Ok(())
    }

    /// After the thread for idle mounts has run, besides: what is in no namespace has somebody who uses
    /// it, or a time at which its filesystem is asked again.
    fn nothing_is_left(&mut self) -> Result<(), String> {
        let rows = &self.rows();
        self.holds_after(3, Some(rows))?;
        let used = |id: usize| self.users.iter().any(|user| user.at.0 == id);
        for row in rows.all.iter().filter(|row| self.owner(row.space).is_none()) {
            let first = rows.get(row.space).ok_or_else(|| format!("the tree of {} has no first mount", row.id))?;
            let kernel = self.uses.iter().any(|(filesystem, _)| *filesystem == row.filesystem);
            let waits = row.ending || kernel || self.table.next_idle().is_some();
            if row.id == first.id && !row.detached || !used(first.id) && !waits {
                return Err(format!("mount {} is left without a user", row.id));
            }
        }
        if Arc::strong_count(&self.holds) - 1 != rows.all.iter().filter(|row| row.custody).count() {
            return Err("the hold of a place is left".into());
        }
        Ok(())
    }

    /// Each owner unmounts what is there, from the top, and the namespaces end.
    fn take_apart(&mut self) -> Result<(), String> {
        self.log.push("everything ends".into());
        self.users.clear();
        self.uses.clear();
        self.settle()?;
        for (space, owner) in self.spaces.clone() {
            loop {
                let rows = self.rows();
                // An unmount takes what is on top, and where that is tied there is none, for the
                // first user namespace neither: so Linux 6.12 has it.
                let may = |row: &&Row| row.space == space && rows.hidden_by(row.id, owner).is_some();
                let there: Vec<&Row> = rows.all.iter().filter(may).collect();
                let covered = |id: usize| rows.all.iter().any(|row| row.cover.is_some_and(|cover| cover.0 == id));
                if let Some(top) = there.iter().find(|row| !covered(row.id)) {
                    let id = top.id;
                    self.log.push(format!("umount {id} in {space}"));
                    self.unmount(id, owner).map_err(|error| format!("mount {id} on top cannot be unmounted: {}", error.0))?;
                } else if let Some(row) = there.first() {
                    let id = row.id;
                    self.log.push(format!("umount -l {id} in {space}"));
                    self.table.detach(id).map_err(|error| format!("mount {id} cannot be detached: {}", error.0))?;
                    self.release();
                } else {
                    break;
                }
                self.holds_after(owner, None)?;
                self.settle()?;
            }
        }
        for (space, _) in self.spaces.split_off(1) {
            self.table.detach_space(space);
            self.release();
        }
        self.settle()?;
        // The loop above left in the first namespace its root and what is below a tied one alone.
        let left: Vec<usize> = self.table.iter().filter(|m| m.space != INITIAL).map(|m| m.id).collect();
        if !left.is_empty() || self.table.next_idle().is_some() {
            return Err(format!("the mounts {left:?} are left"));
        }
        Ok(())
    }

    /// Everything that ends has ended.
    fn settle(&mut self) -> Result<(), String> {
        loop {
            self.now += 60_000_000_000;
            self.end_idle()?;
            if self.ending.is_empty() {
                return self.nothing_is_left();
            }
            for (id, who) in core::mem::take(&mut self.ending) {
                self.log.push(format!("{id} has ended"));
                self.end(id, false);
                self.holds_after(who, None)?;
            }
        }
    }
}

/// The `steps` of the order that `seed` gives, and then the end of all: how many calls that were,
/// or what does not hold, with the calls up to there.
pub fn order(seed: u64, steps: &[u32]) -> Result<u32, String> {
    let mut world = World::new();
    if seed % 2 == 0 {
        world.log.push("/ is shared".into());
        world.table.set_propagation(1, false, Kind::Shared).unwrap();
    }
    let run = std::panic::AssertUnwindSafe(|| {
        for step in steps {
            world.step(seed, *step)?;
        }
        world.take_apart()
    });
    let said = std::panic::catch_unwind(run).unwrap_or_else(|panic| {
        let said = panic.downcast_ref::<String>().cloned();
        Err(said.or(panic.downcast_ref::<&str>().map(|said| said.to_string())).unwrap_or("a panic".into()))
    });
    said.map(|()| world.calls).map_err(|said| {
        let mut log = core::mem::take(&mut world.log);
        log.push("Then there is:".into());
        for m in &world.rows().all {
            let Row { id, space, cover, root, filesystem, tied, peers, master, realm, .. } = m;
            log.push(format!("{id} in {space} on {cover:?}: {root} of {filesystem}, of {realm:?}, tied {tied}, peers {peers}, slave of {master}"));
        }
        // Nothing of a world that went wrong is asked again as it goes.
        core::mem::forget(world);
        format!("{said}\n  {}", log.join("\n  "))
    })
}

/// The fewest of the `steps` after which the same does not hold.
pub fn shortest(seed: u64, mut steps: Vec<u32>) -> Vec<u32> {
    let what = |said: String| said.lines().next().unwrap_or_default().replace(|c: char| c.is_ascii_digit(), "");
    let fails = |steps: &[u32]| order(seed, steps).err().map(what);
    let first = fails(&steps);
    let mut size = steps.len() / 2;
    while size > 0 {
        let mut at = 0;
        while at < steps.len() {
            let mut fewer = steps.clone();
            fewer.drain(at..(at + size).min(steps.len()));
            if fails(&fewer) == first { steps = fewer } else { at += size }
        }
        size /= 2;
    }
    steps
}

/// Orders in which something once did not hold.
const WRONG: &[(u64, &[u32])] = &[
    (3, &[2, 8, 26, 66, 68, 70, 98, 103]),
    (3, &[2, 8, 26, 53, 61, 66, 68, 70, 87, 91, 98, 112, 113, 127, 162, 200, 208, 209, 219]),
    (26, &[82, 107, 114, 122, 124, 189, 192]),
    (42, &[39, 82, 119, 121, 167, 171]),
    (49, &[9, 36, 69, 75, 80, 81, 84, 91, 93, 101, 105, 108, 113, 114, 118, 121, 122, 128, 136, 137, 138, 141, 148, 172, 190, 220, 240, 244]),
    (164, &[37, 45, 48, 49]),
    (1048, &[8, 12, 33, 39, 41, 46, 55, 68, 70, 73, 95, 97, 114, 139, 143, 156, 159, 190]),
    (1396, &[25, 72, 76, 85, 91, 96, 100, 104, 110, 114, 120, 121, 122, 125, 127, 128, 132, 133, 140, 151, 153, 155, 203]),
    (2804, &[3, 17, 18, 25, 35, 70, 74, 96, 98, 156, 159, 177, 179, 186, 212]),
    (4979, &[6, 12, 24, 45, 47, 52, 53, 56, 71, 79, 86, 96, 106, 107, 109, 175, 180]),
    (5422, &[55, 59, 93, 95, 109, 121, 134, 137, 141, 144, 146, 151, 171]),
];

#[test]
fn orders_that_went_wrong_hold() {
    for (seed, steps) in WRONG {
        if let Err(said) = order(*seed, steps) {
            panic!("seed {seed}, steps {steps:?}: {said}");
        }
    }
}

#[test]
fn a_million_calls_in_random_orders_hold() {
    use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
    let (next, calls) = (AtomicU64::new(0), AtomicU32::new(0));
    let some = || {
        while calls.load(Relaxed) < 1_000_000 {
            let seed = next.fetch_add(1, Relaxed);
            let steps: Vec<u32> = (0..250).collect();
            let Ok(made) = order(seed, &steps) else {
                let steps = shortest(seed, steps);
                panic!("seed {seed}, steps {steps:?}: {}", order(seed, &steps).unwrap_err());
            };
            calls.fetch_add(made, Relaxed);
        }
    };
    std::thread::scope(|scope| {
        for _ in 0..std::thread::available_parallelism().map_or(1, usize::from) {
            scope.spawn(some);
        }
    });
}
