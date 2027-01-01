//! How a mount, a move, and an unmount on a shared mount spread to its peers, to their slaves,
//! and so on (mount_namespaces(7), "SHARED SUBTREES"). What the page leaves open is what runs of
//! mount(8) and umount(8) on Linux showed.
use super::*;

/// How mounts and unmounts on a mount spread. Without a number it gets and gives nothing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Propagation {
    /// Its peer group, or 0 for a mount that is not shared.
    pub peers: u32,
    /// The peer group whose slave it is, or 0. A mount can be both.
    pub master: u32,
    /// Private, and no bind copies it.
    pub unbindable: bool,
}

/// A propagation type that mount(2) and mount_setattr(2) give.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Shared,
    Private,
    Slave,
    Unbindable,
}

/// Where a mount that has another root directory than the one something is mounted on has the
/// place.
pub struct Spot {
    /// The directory that has the name, or the root itself where that is the place.
    pub parent: u64,
    /// From the root of the mount, empty for the root itself.
    pub name: Vec<u8>,
}

/// The place by the root directory of each mount that gets what is mounted there: none where the
/// mount does not show it. Who asks the filesystem for it has no lock.
#[derive(Default)]
pub struct Places(Vec<(u64, Option<Spot>)>);

impl Places {
    pub fn add(&mut self, root: u64, spot: Option<Spot>) -> Result<(), Errno> {
        self.0.try_reserve(1).map_err(|_| Errno(ENOMEM))?;
        self.0.push((root, spot));
        Ok(())
    }

    fn of(&self, root: u64) -> Option<&Option<Spot>> {
        self.0.iter().find(|(known, _)| *known == root).map(|(_, spot)| spot)
    }
}

/// `MountTable::most` at the boot. What spreads can double with each call, and each walk of the
/// table has the lock.
pub(super) const MOST: usize = 16_384;

fn push<T>(list: &mut Vec<T>, item: T) -> Result<(), Errno> {
    list.try_reserve(1).map_err(|_| Errno(ENOMEM))?;
    list.push(item);
    Ok(())
}

/// The name `name`, which starts with `/` or is empty, below `stem`.
fn joined(stem: &[u8], name: &[u8]) -> Result<Vec<u8>, Errno> {
    let stem = if stem == b"/" { &[][..] } else { stem };
    let mut path = Vec::new();
    path.try_reserve_exact(stem.len() + name.len() + 1).map_err(|_| Errno(ENOMEM))?;
    path.extend_from_slice(stem);
    path.extend_from_slice(name);
    if path.is_empty() {
        path.push(b'/');
    }
    Ok(path)
}

impl<B> MountTable<B> {
    fn new_group(&mut self) -> u32 {
        self.groups = self.groups.wrapping_add(1).max(1);
        self.groups
    }

    /// The mount at `at` leaves its peer group, and is nobody's slave. The slaves of a group
    /// without a member are its master's.
    pub(super) fn leave_group(&mut self, at: usize) {
        let was = core::mem::take(&mut self.entries[at].propagation);
        self.left_group(was);
    }

    /// Call it after a mount that was `was` is out of its group.
    pub(super) fn left_group(&mut self, was: Propagation) {
        if was.peers == 0 || self.entries.iter().any(|m| m.propagation.peers == was.peers) {
            return;
        }
        for slave in self.entries.iter_mut().filter(|m| m.propagation.master == was.peers) {
            slave.propagation.master = was.master;
        }
    }

    pub(super) fn is_shared_mount(&self, id: usize) -> bool {
        self.get(id).is_some_and(|m| m.propagation.peers != 0)
    }

    /// Make the mount at `at` shared, if it is not yet.
    pub(super) fn share_mount(&mut self, at: usize) {
        if self.entries[at].propagation.peers == 0 {
            let peers = self.new_group();
            let propagation = &mut self.entries[at].propagation;
            (propagation.peers, propagation.unbindable) = (peers, false);
        }
    }

    /// Give mount `id`, and with `below` every mount under it, a propagation type
    /// (mount(2), MS_REC).
    pub fn set_propagation(&mut self, id: usize, below: bool, to: Kind) -> Result<(), Errno> {
        self.get(id).ok_or(Errno(ENOENT))?;
        for at in 0..self.entries.len() {
            if self.entries[at].id != id && !(below && self.above(self.entries[at].id).any(|on| on == id)) {
                continue;
            }
            let Propagation { peers, master, .. } = self.entries[at].propagation;
            match to {
                Kind::Shared => self.share_mount(at),
                // The slave of those that are left, or with none of its own master.
                Kind::Slave if peers != 0 => {
                    self.leave_group(at);
                    let left = self.entries.iter().any(|m| m.propagation.peers == peers);
                    self.entries[at].propagation.master = if left { peers } else { master };
                }
                Kind::Slave => {}
                Kind::Private | Kind::Unbindable => {
                    self.leave_group(at);
                    self.entries[at].propagation.unbindable = to == Kind::Unbindable;
                }
            }
        }
        Ok(())
    }

    /// The mounts that get what is mounted on mount `on`: its peers, the slaves of these, the
    /// peers of those, and so on, each group after the one whose slave it is. Those of a tree
    /// that has no place (`Entry::loose`) get nothing.
    fn receivers(&self, on: usize) -> Result<Vec<usize>, Errno> {
        let mut found = Vec::new();
        let first = self.get(on).map_or(0, |m| m.propagation.peers);
        if first == 0 {
            return Ok(found);
        }
        let mut groups = Vec::new();
        push(&mut groups, first)?;
        let mut next = 0;
        while let Some(&group) = groups.get(next) {
            next += 1;
            for m in self.entries.iter().filter(|m| m.id != on && !self.is_loose(m.space)) {
                let Propagation { peers, master, .. } = m.propagation;
                if peers == group || peers == 0 && master == group {
                    push(&mut found, m.id)?;
                } else if master == group && !groups.contains(&peers) {
                    push(&mut groups, peers)?;
                }
            }
        }
        Ok(found)
    }

    /// Whether namespace `space` is a tree of mounts that has no place.
    fn is_loose(&self, space: usize) -> bool {
        space != INITIAL && self.get(space).is_some_and(|root| root.loose)
    }

    /// The root directory of a mount that gets what is mounted on mount `on`, and that is not in
    /// `places` yet.
    pub fn unknown(&self, on: usize, places: &Places) -> Result<Option<u64>, Errno> {
        let roots = self.receivers(on)?.into_iter().filter_map(|id| Some(self.get(id)?.root));
        Ok(roots.into_iter().find(|root| places.of(*root).is_none()))
    }

    /// Mount `id` and every one below it, each after the one that it is on.
    fn tree(&self, id: usize) -> Result<Vec<usize>, Errno> {
        let mut tree = Vec::new();
        push(&mut tree, id)?;
        let mut next = 0;
        while let Some(&on) = tree.get(next) {
            next += 1;
            for m in self.entries.iter().filter(|m| m.parent.or(m.cover).is_some_and(|key| key.0 == on)) {
                if !tree.contains(&m.id) {
                    push(&mut tree, m.id)?;
                }
            }
        }
        Ok(tree)
    }

    /// `insert`, and a copy on each mount that gets it. An error leaves the table as it was.
    pub fn insert_spreading(
        &mut self, entry: Entry<B>, places: &Places, share: impl Fn(&Entry<B>) -> Option<B>,
    ) -> Result<(), Errno> {
        let id = entry.id;
        self.insert(entry)?;
        self.spread(id, places, None, share).inspect_err(|_| {
            self.take_back(&[id]);
        })
    }

    /// The mounts `ids` were not to be made.
    pub(super) fn take_back(&mut self, ids: &[usize]) {
        for id in ids.iter().rev() {
            if let Some(at) = self.entries.iter().position(|m| m.id == *id) {
                self.taken_out(at);
            }
        }
    }

    /// Copy the tree of mount `top`, which is in its place, to each mount that gets it. `there`
    /// is for a move, where one of the tree itself gets it too: the entries of the tree that the
    /// move has made shared, whose copies are not. A mount that has something in that place
    /// already has the copy below it. EAGAIN when `places` does not have all. An error changes
    /// nothing.
    pub(super) fn spread(
        &mut self, top: usize, places: &Places, there: Option<&[usize]>, share: impl Fn(&Entry<B>) -> Option<B>,
    ) -> Result<(), Errno> {
        let Some((on, place)) = self.get(top).and_then(|m| m.cover) else { return Ok(()) };
        let receivers = self.receivers(on)?;
        if receivers.is_empty() {
            return Ok(());
        }
        let first = self.get(on).map_or(0, |m| m.propagation.peers);
        let tree = self.tree(top)?;
        // For each peer group among the receivers the groups of the copies there, in the order of
        // `tree`, and for a new one the group whose slave it is.
        let mut groups: Vec<(u32, Vec<u32>)> = Vec::new();
        let mut masters: Vec<(u32, u32)> = Vec::new();
        let mut own = Vec::new();
        own.try_reserve_exact(tree.len()).map_err(|_| Errno(ENOMEM))?;
        own.extend(tree.iter().map(|id| self.get(*id).map_or(0, |m| m.propagation.peers)));
        push(&mut groups, (first, own))?;
        let of = |groups: &[(u32, Vec<u32>)], group: u32, n: usize| {
            groups.iter().find(|(known, _)| *known == group).map_or(0, |(_, copies)| copies[n])
        };

        let mut copies: Vec<Entry<B>> = Vec::new();
        // A mount that is in the place already, and the copy that goes below it.
        let mut covered: Vec<(usize, InodeKey)> = Vec::new();
        let mut next_id = self.next_id;
        for id in receivers {
            let at = self.entries.iter().position(|m| m.id == id).ok_or(Errno(ENOENT))?;
            let Propagation { mut peers, master, .. } = self.entries[at].propagation;
            if there.is_some_and(|shared| shared.contains(&at)) {
                peers = 0;
            }
            if peers != 0 && !groups.iter().any(|(known, _)| *known == peers) {
                let mut made = Vec::new();
                made.try_reserve_exact(tree.len()).map_err(|_| Errno(ENOMEM))?;
                for n in 0..tree.len() {
                    let group = self.new_group();
                    push(&mut masters, (group, of(&groups, master, n)))?;
                    made.push(group);
                }
                push(&mut groups, (peers, made))?;
            }
            if there.is_none() && tree.contains(&id) {
                continue;
            }
            let receiver = self.get(id).ok_or(Errno(ENOENT))?;
            let Some(spot) = places.of(receiver.root).ok_or(Errno(EAGAIN))? else { continue };
            // The copies for this receiver, in the order of `tree`.
            let from = copies.len();
            let earlier = copies.iter().filter(|copy| copy.space == receiver.space).count();
            let mut made: Vec<Option<usize>> = Vec::new();
            made.try_reserve_exact(tree.len()).map_err(|_| Errno(ENOMEM))?;
            for (n, mount) in tree.iter().enumerate() {
                let entry = self.get(*mount).ok_or(Errno(ENOENT))?;
                let above = if n == 0 { None } else {
                    let key = entry.parent.or(entry.cover).ok_or(Errno(EINVAL))?;
                    let at = tree.iter().position(|id| *id == key.0).and_then(|at| made.get(at).copied().flatten());
                    Some(at.and_then(|id| copies[from..].iter().find(|copy| copy.id == id)))
                };
                // On one that has no copy.
                let backend = if matches!(above, Some(None)) { None } else { share(entry) };
                let Some(backend) = backend else {
                    made.push(None);
                    continue;
                };
                self.has_room(receiver.space, earlier + copies.len() - from + 1)?;
                let mut copy = entry.again(next_id, receiver.space, backend)?;
                copy.subtree = true;
                copy.tied &= n != 0;
                copy.comes_to(receiver.realm(), n == 0);
                copy.propagation = Propagation {
                    peers: if peers == 0 { 0 } else { of(&groups, peers, n) },
                    master: if peers == first { entry.propagation.master } else { of(&groups, master, n) },
                    unbindable: false,
                };
                match above.flatten() {
                    None => {
                        copy.cover = Some((id, place));
                        copy.parent = Some((id, spot.parent));
                        copy.path = joined(&receiver.path, &spot.name)?;
                        if let Some(there) = self.entries.iter().find(|m| m.cover == copy.cover) {
                            push(&mut covered, (there.id, (copy.id, copy.root)))?;
                        }
                    }
                    Some(above) => {
                        for key in [&mut copy.cover, &mut copy.parent].into_iter().flatten() {
                            key.0 = above.id;
                        }
                        copy.path = joined(&above.path, &self.name_on(entry)?)?;
                    }
                }
                made.push(Some(next_id));
                push(&mut copies, copy)?;
                next_id = next_id.checked_add(1).ok_or(Errno(ENOSPC))?;
            }
        }
        // The slave of a group that nobody here is in is that of its master.
        let members = |group: u32| {
            self.entries.iter().chain(&copies).any(|m| m.propagation.peers == group)
        };
        let mut right = Vec::new();
        right.try_reserve_exact(copies.len()).map_err(|_| Errno(ENOMEM))?;
        right.extend(copies.iter().map(|copy| {
            let mut master = copy.propagation.master;
            while master != 0 && !members(master) {
                master = masters.iter().find(|(group, _)| *group == master).map_or(0, |(_, above)| *above);
            }
            master
        }));
        self.entries.try_reserve(copies.len()).map_err(|_| Errno(ENOMEM))?;
        for (copy, master) in copies.iter_mut().zip(right) {
            copy.propagation.master = master;
        }
        self.next_id = next_id;
        self.entries.append(&mut copies);
        for (id, below) in covered {
            if let Some(there) = self.get_mut(id) {
                (there.cover, there.parent) = (Some(below), Some(below));
            }
        }
        Ok(())
    }

    /// The name of `entry` from the root of the mount that it is on, empty for the root itself.
    pub(super) fn name_on(&self, entry: &Entry<B>) -> Result<Vec<u8>, Errno> {
        let on = entry.parent.or(entry.cover).and_then(|(on, _)| self.get(on));
        if on.is_some_and(|on| entry.cover == Some((on.id, on.root))) {
            return Ok(Vec::new());
        }
        match on.and_then(|on| below(&entry.path, &on.path)).filter(|name| *name != b"/") {
            Some(name) => copy_bytes(name),
            // One of them was moved since.
            None => {
                let mut name = Vec::new();
                name.try_reserve_exact(entry.name().len() + 1).map_err(|_| Errno(ENOMEM))?;
                name.push(b'/');
                name.extend_from_slice(entry.name());
                Ok(name)
            }
        }
    }

    /// The mounts that go with an unmount of those in `going`, which are no others' place: what is
    /// in the same place on each mount that got them, unless something is mounted on it. A mount
    /// on the root of one alone takes its place (`uncover`).
    pub fn copies_of(&self, going: &[usize]) -> Result<Vec<usize>, Errno> {
        let mut found = Vec::new();
        for (on, place) in going.iter().filter_map(|id| self.get(*id)?.cover) {
            for id in self.receivers(on)? {
                let there = self.entries.iter().find(|m| m.cover == Some((id, place)));
                if let Some(there) = there.filter(|m| !going.contains(&m.id) && !found.contains(&m.id)) {
                    push(&mut found, there.id)?;
                }
            }
        }
        loop {
            let stays = found.iter().position(|id| {
                self.on_it(*id).any(|m| !going.contains(&m.id) && !found.contains(&m.id) && !self.is_stacked(m))
            });
            match stays {
                Some(at) => found.swap_remove(at),
                None => return Ok(found),
            };
        }
    }

    fn on_it(&self, id: usize) -> impl Iterator<Item = &Entry<B>> {
        self.entries.iter().filter(move |m| m.id != id && m.parent.or(m.cover).is_some_and(|key| key.0 == id))
    }

    fn is_stacked(&self, entry: &Entry<B>) -> bool {
        self.stacked_on(entry).is_some()
    }

    /// Mount `id` goes with the others in `going`, which are still in the table: one on its root
    /// that stays is from now on where the lowest of those is that `id` is on, which is on a
    /// mount that stays. What came there before it is below it.
    fn uncover(&mut self, id: usize, going: &[usize]) {
        let stays = self.on_it(id).find(|m| !going.contains(&m.id) && self.is_stacked(m)).map(|m| m.id);
        let Some(stays) = stays else { return };
        let Some(lowest) = self.above(id).take_while(|on| going.contains(on)).last().and_then(|on| self.get(on)) else { return };
        let (Some(mut cover), mut parent, custody) = (lowest.cover, lowest.parent, lowest.custody.clone()) else { return };
        // Without memory for it the old text stays, which names nothing that `mount_point` does.
        let path = copy_bytes(&lowest.path).ok();
        while let Some(there) = self.entries.iter().find(|m| m.cover == Some(cover) && m.id != stays && !going.contains(&m.id)) {
            cover = (there.id, there.root);
            parent = Some(cover);
        }
        let Some(stays) = self.get_mut(stays) else { return };
        (stays.cover, stays.parent) = (Some(cover), parent);
        if let Some(path) = path {
            stays.path = path;
        }
        // For release outside the lock, with the mount that goes.
        let former = core::mem::replace(&mut stays.custody, custody);
        if let Some(gone) = self.get_mut(id) {
            gone.former = former;
        }
    }

    /// Take the `copies` (`copies_of`) of a mount that is unmounted now out of the table. EBUSY
    /// if somebody uses one. Each is for the caller to release with the table unlocked.
    pub fn take_copies(&mut self, copies: &[usize]) -> Result<Vec<Entry<B>>, Errno> {
        let mut taken = Vec::new();
        taken.try_reserve_exact(copies.len()).map_err(|_| Errno(ENOMEM))?;
        if copies.iter().filter_map(|id| self.get(*id)).any(|m| m.is_ending() || !m.unused()) {
            return Err(Errno(EBUSY));
        }
        for id in copies {
            self.uncover(*id, copies);
        }
        for id in copies {
            if let Some(at) = self.entries.iter().position(|m| m.id == *id) {
                taken.push(self.taken_out(at));
            }
        }
        Ok(taken)
    }

    /// `detach` for the `copies` of what mount `with` has below it.
    pub(super) fn detach_copies(&mut self, copies: &[usize], with: usize) {
        for id in copies {
            self.uncover(*id, copies);
        }
        for id in copies {
            if let Some(at) = self.entries.iter().position(|m| m.id == *id) {
                self.entries[at].detached_with = with;
                self.lose(at);
            }
        }
    }

    /// Mount `id` and every one below it, for `detach`.
    pub(super) fn detached_by(&self, id: usize) -> Result<Vec<usize>, Errno> {
        let mut going = Vec::new();
        for m in self.entries.iter().filter(|m| self.above(m.id).any(|on| on == id)) {
            push(&mut going, m.id)?;
        }
        Ok(going)
    }
}
