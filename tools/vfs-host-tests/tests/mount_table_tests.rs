use crate::{
    adapter::Ext2Adapter,
    attrs::{InodeAttrs, Kgid, Kuid, MountFlags},
    errno::Errno,
    host_mounts::Fixture,
    mount_table::{Claimed, Entry, Kind, MountPin, MountTable, Places, Propagation, PutOld, Spot, Taken, INITIAL},
    process::user_ns::UserNs,
    syscall_errno::{EAGAIN, EBUSY, EINVAL, ELOOP, ENOENT, ENOSPC, EPERM},
    vfs::{FileSystem, NewNode, RenameMode},
};
use std::sync::Arc;

/// A user namespace below the first one.
pub fn lesser() -> UserNs {
    UserNs::new(&UserNs::FIRST, (Kuid::ROOT, Kgid::ROOT), false, u64::MAX, 9, None).unwrap()
}

fn add(
    table: &mut MountTable<()>,
    path: &[u8],
    flags: MountFlags,
    root: u64,
    cover: Option<(usize, u64)>,
    parent: Option<(usize, u64)>,
) -> usize {
    let id = table.allocate_id().unwrap();
    table
        .insert(Entry::new(
            id,
            path.to_vec(),
            "fixture",
            flags,
            (),
            root,
            cover,
            parent,
        ).unwrap())
        .unwrap();
    id
}

#[test]
fn cover_enters_by_inode_after_parent_rename() {
    let disk = Fixture::new();
    let fs = Ext2Adapter::new(disk.pin());
    let root = fs.root().unwrap();
    let dir = |parent, name| {
        fs.create(
            parent,
            name,
            NewNode::Directory {
                attrs: InodeAttrs::new(0o755, 0, 0),
            },
        )
        .unwrap()
    };
    let ancestor = dir(root, b"old");
    let covered = dir(ancestor, b"mount");
    let mut table = MountTable::new();
    let native = add(&mut table, b"/", MountFlags::default(), root, None, None);
    let user = add(
        &mut table,
        b"/old/mount",
        MountFlags::default(),
        1,
        Some((native, covered)),
        Some((native, ancestor)),
    );
    fs.rename(root, b"old", root, b"new", RenameMode::Replace, &|_, _, _, _| Ok(()))
        .unwrap();
    let moved = fs
        .lookup(fs.lookup(root, b"new").unwrap(), b"mount")
        .unwrap();
    assert_eq!(table.enter((native, moved)), Some((user, 1)));
    assert_eq!(table.get(user).unwrap().parent, Some((native, ancestor)));
}

#[test]
fn find_mount_takes_longest_whole_component() {
    let mut table = MountTable::new();
    let base = MountFlags::default();
    let root = add(&mut table, b"/", base, 2, None, None);
    let home = add(&mut table, b"/home", base, 2, None, None);
    let nested = add(&mut table, b"/home/shared", base, 2, None, None);
    assert_eq!(table.find_mount(b"/home/shared/file"), Some(nested));
    assert_eq!(table.find_mount(b"/home/sharedly/file"), Some(home));
    assert_eq!(table.find_mount(b"/home"), Some(home));
    assert_eq!(table.find_mount(b"/homeward"), Some(root));
}

#[test]
fn busy_mount_refuses_umount() {
    let mut table = MountTable::new();
    let id = add(&mut table, b"/mnt", MountFlags::default(), 2, None, None);
    let held = table.pin(id).unwrap();
    assert!(matches!(table.remove(id, false), Err(Errno(EBUSY))));
    assert!(table.get(id).is_some());
    drop(held);
    assert!(table.remove(id, false).is_ok());
    assert!(table.get(id).is_none());
}

#[test]
fn bind_enters_target_directory() {
    let disk = Fixture::new();
    let fs = Ext2Adapter::new(disk.pin());
    let root = fs.root().unwrap();
    let directory = |name| {
        fs.create(
            root,
            name,
            NewNode::Directory {
                attrs: InodeAttrs::new(0o755, 0, 0),
            },
        )
        .unwrap()
    };
    let target = directory(b"shared");
    let cover = directory(b"home");
    let child = fs
        .create(
            target,
            b"visible",
            NewNode::Regular {
                attrs: InodeAttrs::new(0o644, 0, 0),
            },
        )
        .unwrap();
    let mut table = MountTable::new();
    let native = add(&mut table, b"/", MountFlags::default(), root, None, None);
    let bind = add(
        &mut table,
        b"/home",
        MountFlags::default(),
        target,
        Some((native, cover)),
        Some((native, root)),
    );
    table.set_bind(bind, (native, target)).unwrap();
    let (entered, ino) = table.enter((native, cover)).unwrap();
    assert_eq!(entered, bind);
    assert_eq!(ino, target);
    assert_eq!(table.get(bind).unwrap().bind, Some((native, target)));
    assert_eq!(fs.lookup(ino, b"visible"), Ok(child));
    assert!(matches!(table.remove(native, false), Err(Errno(EBUSY))), "the bind is on it");
    table.remove(bind, false).unwrap();
    assert_eq!(table.enter((native, cover)), None);
}

#[test]
fn generation_root_hides_record_and_registers_shared_binds() {
    use crate::{ext2::generation::Namespace, host_mounts::{read_mount, write_mount}};
    use crate::syscall_errno::ENOENT;
    for shared_layout in [false, true] {
        let disk = Fixture::new();
        let fs = Ext2Adapter::new(disk.pin());
        let dir = |parent, name: &[u8]| fs.create(parent, name, NewNode::Directory {
            attrs: InodeAttrs::new(0o755, 0, 0),
        }).unwrap();
        let generation = dir(2, b"generation");
        let own_etc = dir(generation, b"etc");
        let own_root = dir(generation, b"root");
        let data = dir(2, b"root");
        let store = dir(2, b".breenix-shared");
        let mut mutable = [0; 6];
        if shared_layout {
            for (i, name) in [b"etc".as_slice(), b"var", b"opt", b"srv", b"tmp", b"run"].iter().enumerate() {
                if i != 0 { dir(generation, name); }
                mutable[i] = dir(store, name) as u32;
            }
        }
        let etc = if shared_layout { u64::from(mutable[0]) } else { own_etc };
        let record = fs.create(generation, b".complete", NewNode::Regular {
            attrs: InodeAttrs::new(0o644, 0, 0),
        }).unwrap();
        let child = fs.create(data, b"visible", NewNode::Regular {
            attrs: InodeAttrs::new(0o644, 0, 0),
        }).unwrap();
        let ns = Namespace { root: generation as u32, etc: etc as u32,
            data: data as u32, shared: store as u32, mutable };
        write_mount(disk.pin()).unwrap().as_mut().unwrap().host_set_namespace(ns);
        assert_eq!(fs.root(), Ok(generation));
        assert_eq!(fs.lookup(generation, b".complete"), Err(Errno(ENOENT)));
        assert_eq!(fs.lookup(generation, b"etc"), Ok(etc));
        assert_eq!(fs.lookup(generation, b"root"), Ok(data));
        assert_ne!(own_root, data);
        assert_eq!(fs.lookup(generation, b".breenix-shared"), Ok(store));
        let mut entries = Vec::new();
        fs.readdir(generation, 0, &mut |entry, _cookie| { entries.push(entry); Ok(true) }).unwrap();
        assert!(!entries.iter().any(|e| e.ino == record || e.name == b".complete"));
        for (name, ino) in [(b"etc".as_slice(), etc), (b"root", data), (b".breenix-shared", store)] {
            assert_eq!(entries.iter().filter(|e| e.name == name).map(|e| e.ino).collect::<Vec<_>>(), vec![ino]);
        }
        let mut table = MountTable::new();
        {
            let guard = read_mount(disk.pin()).unwrap();
            fs.register_root(guard.as_ref().unwrap(), MountFlags::default(), &mut table, || ()).unwrap();
        }
        let native = disk.pin().mount_id;
        let mut binds = vec![(b"etc".as_slice(), etc), (b"root", data),
            (b".breenix-shared", store)];
        if shared_layout {
            for (name, target) in [b"var".as_slice(), b"opt", b"srv", b"tmp", b"run"]
                .into_iter().zip(mutable[1..].iter()) {
                binds.push((name, u64::from(*target)));
            }
        }
        for (name, target) in binds {
            let path = [b"/".as_slice(), name].concat();
            let bind = table.find_mount(&path).unwrap();
            let entry = table.get(bind).unwrap();
            assert_eq!(entry.path, path);
            assert_eq!(entry.bind, Some((native, target)));
            assert_eq!(entry.parent, Some((native, generation)));
            assert_eq!(table.enter((native, target)), Some((bind, target)));
        }
        // Unlink sees the same translated inode as lookup, including the
        // synthetic shared-store bind that has no raw directory entry.
        let mut names = vec![b"root".as_slice(), b".breenix-shared"];
        if shared_layout {
            names.extend([b"etc".as_slice(), b"var", b"opt", b"srv", b"tmp", b"run"]);
        }
        for name in names {
            let expected = fs.lookup(generation, name).unwrap();
            let request = crate::vfs::Remove {
                directory: false,
                expected,
                owner: fs.getattr(expected).unwrap().attrs.uid,
                parent: fs.getattr(generation).unwrap().attrs,
            };
            assert_eq!(fs.remove(generation, name, request), Err(Errno(crate::syscall_errno::EISDIR)));
            assert_eq!(fs.lookup(generation, name), Ok(expected));
        }
        let (bind, target) = table.enter((native, fs.lookup(generation, b"root").unwrap())).unwrap();
        assert_ne!(bind, native);
        assert_eq!(fs.lookup(target, b"visible"), Ok(child));
    }
}

#[test]
fn device_id_comes_from_the_entry() {
    let mut table = MountTable::new();
    let id = table.allocate_id().unwrap();
    let mut entry = Entry::new(id, b"/dev".to_vec(), "devfs", MountFlags::default(), (), 0, None, None).unwrap();
    entry.device_id = 0xffff0002;
    table.insert(entry).unwrap();
    assert_eq!(table.device_id(id), Some(0xffff0002));
    assert_eq!(table.find_mount(b"/dev/mqueue").and_then(|id| table.device_id(id)), Some(0xffff0002));
    assert_eq!(table.device_id(id + 1), None);
}

/// Its features or its device can keep a filesystem from writing. Its mount says so.
#[test]
fn a_filesystem_that_cannot_write_is_mounted_read_only() {
    use crate::host_mounts::read_mount;
    let disk = Fixture::new();
    let home = MountFlags { nosuid: true, nodev: true, ..MountFlags::default() };
    for (read_only, shown) in [(false, "rw,nosuid,nodev"), (true, "ro,nosuid,nodev")] {
        if read_only {
            disk.remount_read_only();
        }
        let guard = read_mount(disk.pin()).unwrap();
        let mut table = MountTable::new();
        Ext2Adapter::new(disk.pin()).register_root(guard.as_ref().unwrap(), home, &mut table, || ()).unwrap();
        assert_eq!(table.get(disk.pin().mount_id).unwrap().flags().options(), shown);
    }
}

// E1-15 review M2: a root registration that fails at a later bind leaves no
// part of itself in the table, so the mounting caller can report the error
// without having exposed a root whose filesystem it did not install.
#[test]
fn failed_root_registration_leaves_no_entry() {
    use crate::{ext2::generation::Namespace, host_mounts::{read_mount, write_mount}};
    let disk = Fixture::new();
    let fs = Ext2Adapter::new(disk.pin());
    let dir = |parent, name: &[u8]| fs.create(parent, name, NewNode::Directory {
        attrs: InodeAttrs::new(0o755, 0, 0),
    }).unwrap();
    let generation = dir(2, b"generation");
    let etc = dir(generation, b"etc");
    let data = dir(2, b"root");
    let store = dir(2, b".breenix-shared");
    let ns = Namespace { root: generation as u32, etc: etc as u32,
        data: data as u32, shared: store as u32, mutable: [0; 6] };
    write_mount(disk.pin()).unwrap().as_mut().unwrap().host_set_namespace(ns);
    // "/etc" registers before "/root", whose path this entry already holds.
    let mut table = MountTable::new();
    table.insert(Entry::new(1000, b"/root".to_vec(), "test", MountFlags::default(), (), 2, None, None).unwrap()).unwrap();
    let registered = {
        let guard = read_mount(disk.pin()).unwrap();
        fs.register_root(guard.as_ref().unwrap(), MountFlags::default(), &mut table, || ())
    };
    assert_eq!(registered, Err(Errno(EBUSY)));
    let left: Vec<_> = table.iter().map(|entry| entry.path.clone()).collect();
    assert_eq!(left, [b"/root".to_vec()], "a failed root registration left entries");
}

#[test]
fn a_file_open_for_writing_refuses_a_read_only_remount() {
    let read_only = MountFlags { read_only: true, nosuid: true, ..MountFlags::default() };
    let mut table = MountTable::new();
    let id = add(&mut table, b"/mnt", MountFlags::default(), 2, None, None);
    let reader = table.hold(id, false).unwrap();
    let writer = table.hold(id, true).unwrap();
    assert!(matches!(table.set_flags(id, read_only), Err(Errno(EBUSY))));
    assert_eq!(table.get(id).unwrap().flags(), MountFlags::default());
    drop(writer);
    table.set_flags(id, read_only).unwrap();
    // A file already open sees the mount's flags as they are now.
    assert_eq!(reader.flags(), read_only);
    // A read-only mount counts no writer, so it goes back to read-write.
    let refused = table.hold(id, true).unwrap();
    assert!(refused.flags().read_only);
    table.set_flags(id, MountFlags::default()).unwrap();
    table.set_flags(id, read_only).unwrap();
    drop(refused);
    drop(reader);
    assert!(table.remove(id, false).is_ok());
}

#[test]
fn a_move_takes_the_mounts_below_it_along() {
    let mut table = MountTable::new();
    let flags = MountFlags::default();
    let root = add(&mut table, b"/", flags, 2, None, None);
    let outer = add(&mut table, b"/mnt/a", flags, 1, Some((root, 10)), Some((root, 9)));
    let inner = add(&mut table, b"/mnt/a/sub/b", flags, 1, Some((outer, 5)), Some((outer, 4)));
    let beside = add(&mut table, b"/mnt/ab", flags, 1, Some((root, 11)), Some((root, 9)));
    table.relocate(outer, b"/srv".to_vec(), (root, 20), (root, 2), None, &Places::default(), |_| Some(())).unwrap();
    assert_eq!(table.get(outer).unwrap().path, b"/srv");
    assert_eq!(table.enter((root, 11)), Some((beside, 1)));
    assert_eq!(table.enter((root, 20)), Some((outer, 1)));
    assert_eq!(table.enter((root, 10)), None);
    assert_eq!(table.enter((outer, 5)), Some((inner, 1)));
    assert_eq!(table.get(outer).unwrap().parent, Some((root, 2)));
}

#[test]
fn a_refused_move_changes_nothing() {
    let mut table = MountTable::new();
    let flags = MountFlags::default();
    let root = add(&mut table, b"/", flags, 2, None, None);
    let outer = add(&mut table, b"/a", flags, 1, Some((root, 10)), Some((root, 2)));
    let inner = add(&mut table, b"/a/b", flags, 1, Some((outer, 5)), Some((outer, 1)));
    let other = add(&mut table, b"/c", flags, 1, Some((root, 12)), Some((root, 2)));
    let mut refuse = |id, path: &[u8], cover, errno| {
        let error = table.relocate(id, path.to_vec(), cover, (root, 2), None, &Places::default(), |_| Some(())).err();
        assert_eq!(error, Some(Errno(errno)));
    };
    // mount(2): "source was not a mount, or was '/'".
    refuse(root, b"/x", (root, 30), EINVAL);
    // mount(2) ELOOP: "target is a descendant of source".
    refuse(outer, b"/a/x", (outer, 30), ELOOP);
    refuse(outer, b"/a/b/x", (inner, 30), ELOOP);
    refuse(outer, b"/c", (root, 12), EBUSY);
    assert_eq!(table.get(outer).unwrap().path, b"/a");
    assert_eq!(table.get(inner).unwrap().path, b"/a/b");
    assert_eq!(table.get(other).unwrap().path, b"/c");
    assert_eq!(table.enter((root, 10)), Some((outer, 1)));
}

/// `/`, a mount on it, a mount on that, and a bind of the first at `/b`.
fn small_tree(table: &mut MountTable<()>) -> [usize; 4] {
    let flags = MountFlags::default();
    let root = add(table, b"/", flags, 2, None, None);
    let outer = add(table, b"/a", flags, 1, Some((root, 10)), Some((root, 2)));
    let inner = add(table, b"/a/in", flags, 1, Some((outer, 5)), Some((outer, 1)));
    let bind = add(table, b"/b", flags, 1, Some((root, 11)), Some((root, 2)));
    table.set_bind(bind, (outer, 1)).unwrap();
    [root, outer, inner, bind]
}

/// Defect: the table kept the room of all the namespaces that there ever were at one time.
#[test]
fn the_table_gives_back_the_room_of_ended_namespaces() {
    let mut table = MountTable::new();
    let mounts = small_tree(&mut table);
    for _ in 0..40 {
        table.copy_space(INITIAL, &UserNs::FIRST, |_| Some(())).unwrap();
    }
    assert!(table.room() >= 164);
    let copies: Vec<_> = table.iter().map(|entry| entry.id).filter(|id| !mounts.contains(id)).collect();
    for id in copies.into_iter().rev() {
        table.remove(id, false).unwrap();
    }
    assert!(table.room() <= 32, "room for {}", table.room());
    assert_eq!(table.iter().map(|entry| entry.id).collect::<Vec<_>>(), mounts);
}

// mount_namespaces(7): "the mount list of the namespace is a copy of the mount
// list of the caller's previous mount namespace", and changes there are not
// seen here.
#[test]
fn a_copied_namespace_has_the_same_tree_and_changes_alone() {
    let mut table = MountTable::new();
    let [root, outer, inner, bind] = small_tree(&mut table);
    let (space, copies) = table.copy_space(INITIAL, &UserNs::FIRST, |_| Some(())).unwrap();
    assert_ne!(space, INITIAL);
    let copy = |id| copies.iter().find(|(from, _)| *from == id).unwrap().1;
    let ids: Vec<_> = table.iter().map(|entry| entry.id).collect();
    assert_eq!(ids.len(), 8);
    assert!(ids.iter().all(|id| ids.iter().filter(|other| *other == id).count() == 1), "{ids:?}");
    // Each copy is on the copy of what its original is on, and shows the
    // filesystem its original shows.
    assert_eq!(table.root(space).unwrap().id, copy(root));
    assert_eq!(table.root(INITIAL).unwrap().id, root);
    assert_eq!(table.enter((copy(root), 10)), Some((copy(outer), 1)));
    assert_eq!(table.enter((copy(outer), 5)), Some((copy(inner), 1)));
    for (id, storage) in [(root, root), (outer, outer), (inner, inner), (bind, outer)] {
        assert_eq!(table.get(copy(id)).unwrap().storage(), storage);
        assert_eq!(table.get(copy(id)).unwrap().space, space);
    }
    // Its flags are its own, and so are its mounts.
    let read_only = MountFlags { read_only: true, ..MountFlags::default() };
    table.set_flags(copy(outer), read_only).unwrap();
    assert!(!table.get(outer).unwrap().flags().read_only);
    let made = add(&mut table, b"/new", MountFlags::default(), 1, Some((copy(root), 12)), Some((copy(root), 2)));
    assert_eq!(table.get(made).unwrap().space, space, "a mount is in the namespace of what it covers");
    assert_eq!(table.enter((root, 12)), None);
    assert_eq!(table.find_mount(b"/new/x"), Some(root));
    table.remove(copy(inner), false).unwrap();
    assert_eq!(table.enter((outer, 5)), Some((inner, 1)));
    // A copy holds the filesystem and not the mount, so either goes first.
    assert!(!table.shared(inner) && table.shared(outer));
    table.remove(inner, false).unwrap();
    table.remove(bind, false).unwrap();
    table.remove(outer, false).unwrap();
    assert!(table.shared(copy(outer)), "the copied bind shows it still");
    // A directory that a mount covers in any namespace cannot be removed.
    assert_eq!(table.claim((root, 10), Claimed::Removal), Err(Errno(EBUSY)));
}

#[test]
fn a_copy_leaves_out_what_its_maker_does() {
    let mut table = MountTable::new();
    let [root, outer, inner, bind] = small_tree(&mut table);
    let before = table.iter().count();
    let (space, _) = table.copy_space(INITIAL, &UserNs::FIRST, |entry| (entry.id != outer).then_some(())).unwrap();
    // And what is on that mount, which would have nowhere to be.
    let kept: Vec<_> = table.iter().filter(|m| m.space == space).map(|m| m.path.clone()).collect();
    assert_eq!(kept, [b"/".to_vec(), b"/b".to_vec()]);
    assert_eq!(table.iter().count(), before + 2);
    let _ = (root, inner, bind);
}

// mount_namespaces(7), "SHARED SUBTREES", as far as it is about one mount: its type, what a
// new one and a copy get, and the calls that a type refuses.
#[test]
fn a_mount_keeps_its_propagation_type_and_what_that_refuses() {
    let private = Propagation::default();
    let unbindable = Propagation { unbindable: true, ..private };
    let shared = |table: &MountTable<()>, id| table.get(id).unwrap().propagation.peers != 0;
    let mut table = MountTable::new();
    let [root, outer, inner, bind] = small_tree(&mut table);
    let all = [root, outer, inner, bind];
    table.set_propagation(outer, true, Kind::Shared).unwrap();
    assert_eq!(all.map(|id| shared(&table, id)), [false, true, true, false]);
    let of = |table: &MountTable<()>, id: usize| table.get(id).unwrap().propagation;
    assert_ne!(of(&table, outer), of(&table, inner), "each is a peer group of its own");
    let on = |table: &mut MountTable<()>, id, ino| add(table, b"/x", MountFlags::default(), 1, Some((id, ino)), Some((id, 1)));
    let new = on(&mut table, outer, 40);
    assert!(shared(&table, new), "what is mounted on a shared mount is shared");
    // Nothing moves from a shared mount, and nothing unbindable onto one.
    let go = |table: &mut MountTable<()>, id, to| {
        table.relocate(id, b"/y".to_vec(), to, (to.0, 1), None, &Places::default(), |_| Some(())).map(|_| ())
    };
    assert_eq!(go(&mut table, inner, (root, 41)), Err(Errno(EINVAL)));
    table.set_propagation(bind, false, Kind::Unbindable).unwrap();
    assert_eq!(go(&mut table, bind, (outer, 41)), Err(Errno(EINVAL)));
    table.set_propagation(bind, false, Kind::Slave).unwrap();
    assert_eq!(of(&table, bind), unbindable, "MS_SLAVE changes a shared mount only");
    table.set_propagation(bind, false, Kind::Private).unwrap();
    go(&mut table, bind, (outer, 41)).unwrap();
    assert!(shared(&table, bind));
    // A namespace's copy is a peer, and a less privileged one's is a slave.
    table.set_propagation(inner, false, Kind::Unbindable).unwrap();
    let low = lesser();
    for (less, copied) in [(false, true), (true, false)] {
        let (space, copies) = table.copy_space(INITIAL, if less { &low } else { &UserNs::FIRST }, |_| Some(())).unwrap();
        let copy = |id| copies.iter().find(|(from, _)| *from == id).unwrap().1;
        assert_eq!([outer, inner, root].map(|id| shared(&table, copy(id))), [copied, false, false]);
        let peers = of(&table, outer).peers;
        assert_eq!(of(&table, copy(outer)), if less { Propagation { master: peers, ..private } } else { Propagation { peers, ..private } });
        assert_eq!(of(&table, copy(inner)), private);
        // "The parent mount of new_root" may not be shared.
        let old = PutOld { path: b"/o".to_vec(), cover: (copy(outer), 50), parent: (copy(outer), 1), custody: None };
        table.set_propagation(copy(root), false, Kind::Shared).unwrap();
        assert_eq!(table.pivot(copy(outer), old).err(), Some(Errno(EINVAL)));
        table.detach_space(space);
        ended(&mut table);
        assert!(table.iter().all(|entry| entry.space == INITIAL));
    }
    table.set_propagation(outer, true, Kind::Slave).unwrap();
    assert_eq!([outer, inner, new].map(|id| of(&table, id)), [private, unbindable, private]);
}

// mount_namespaces(7), "SHARED SUBTREES": a mount on a shared mount is on its peers and their
// slaves too, and an unmount takes it there, unless something is mounted on it.
#[test]
fn a_mount_spreads_to_peers_and_slaves_and_back() {
    let mut table = MountTable::new();
    let [root, outer, ..] = small_tree(&mut table);
    table.set_propagation(outer, false, Kind::Shared).unwrap();
    let low = lesser();
    let [peer, slave] = [false, true].map(|less| {
        let (_, copies) = table.copy_space(INITIAL, if less { &low } else { &UserNs::FIRST }, |_| Some(())).unwrap();
        copies.iter().find(|(from, _)| *from == outer).unwrap().1
    });
    let new = table.allocate_id().unwrap();
    let on = |id: usize| (Some((id, 40)), Some((id, 1)));
    let entry = || Entry::new(new, b"/a/x".to_vec(), "fixture", MountFlags::default(), (), 7, on(outer).0, on(outer).1).unwrap();
    // Without the place on the others nothing is mounted.
    let before = table.iter().count();
    assert_eq!(table.insert_spreading(entry(), &Places::default(), |_| Some(())), Err(Errno(EAGAIN)));
    assert_eq!(table.iter().count(), before);
    let mut places = Places::default();
    assert_eq!(table.unknown(outer, &places), Ok(Some(1)));
    places.add(1, Some(Spot { parent: 1, name: b"/x".to_vec() })).unwrap();
    assert_eq!(table.unknown(outer, &places), Ok(None));
    table.insert_spreading(entry(), &places, |_| Some(())).unwrap();
    let there = |table: &MountTable<()>, id: usize| table.enter((id, 40)).map(|(id, _)| id);
    let (at_peer, at_slave) = (there(&table, peer).unwrap(), there(&table, slave).unwrap());
    let of = |table: &MountTable<()>, id: usize| table.get(id).unwrap().propagation;
    let peers = of(&table, new).peers;
    assert_eq!((of(&table, at_peer).peers, of(&table, at_slave).master), (peers, peers));
    assert_eq!(table.get(at_slave).unwrap().path, b"/a/x");
    assert!(table.get(at_slave).unwrap().kept.is_some() && table.get(at_peer).unwrap().kept.is_none());
    // Something on the slave's copy alone keeps that.
    add(&mut table, b"/a/x/y", MountFlags::default(), 1, Some((at_slave, 41)), Some((at_slave, 1)));
    assert_eq!(table.copies_of(new, &[new], |_| false), Ok(vec![at_peer]));
    let user = table.pin(at_peer).unwrap();
    assert_eq!(table.take(new, |_| Ok(false)).err(), Some(Errno(EBUSY)));
    assert_eq!(there(&table, peer), Some(at_peer));
    drop(user);
    let (taken, copies) = table.take(new, |_| Ok(false)).unwrap();
    assert!(matches!(taken, Taken::Gone(entry) if entry.id == new));
    assert_eq!(copies.iter().map(|copy| copy.id).collect::<Vec<_>>(), [at_peer]);
    assert_eq!((there(&table, peer), there(&table, slave)), (None, Some(at_slave)));
    let _ = root;
}

/// Mount something at `dir` of mount `on`, and wherever that spreads, with what `bound` shows or a
/// filesystem of its own.
fn mount_on(table: &mut MountTable<()>, (on, dir): (usize, u64), bound: Option<usize>) -> usize {
    let id = table.allocate_id().unwrap();
    let mut entry = Entry::new(id, b"/x".to_vec(), "fixture", MountFlags::default(), (), 1, Some((on, dir)), Some((on, 1))).unwrap();
    if let Some(bound) = bound {
        (entry.bind, entry.propagation) = (Some((bound, 1)), table.get(bound).unwrap().propagation);
    }
    let mut places = Places::default();
    while let Some(root) = table.unknown(on, &places).unwrap() {
        let name = if dir == root { Vec::new() } else { b"/x".to_vec() };
        places.add(root, Some(Spot { parent: 1, name })).unwrap();
    }
    table.insert_spreading(entry, &places, |_| Some(())).unwrap();
    id
}

// umount2(2), MNT_DETACH: a mount on the root of one that goes along keeps a path, also where the
// tree that is unmounted is on such a one itself.
#[test]
fn what_is_on_a_mount_that_goes_along_keeps_its_path() {
    let mut table = MountTable::new();
    let root = add(&mut table, b"/", MountFlags::default(), 1, None, None);
    let on = |table: &MountTable<()>, key| table.enter(key).unwrap().0;
    let shown = mount_on(&mut table, (root, 10), None);
    table.set_propagation(shown, false, Kind::Shared).unwrap();
    let moved = mount_on(&mut table, (root, 11), None);
    let peer = mount_on(&mut table, (moved, 5), Some(shown));
    let first = mount_on(&mut table, (peer, 6), None);
    let copy = on(&table, (shown, 6));
    table.set_propagation(copy, false, Kind::Slave).unwrap();
    mount_on(&mut table, (first, 7), None);
    let stays = (on(&table, (copy, 7)), 1);
    let stays = mount_on(&mut table, stays, None);
    table.relocate(moved, b"/x".to_vec(), (copy, 1), (copy, 1), None, &Places::default(), |_| Some(())).unwrap();
    table.detach(moved).unwrap();
    assert_eq!(table.enter((shown, 6)), Some((stays, 1)));
    assert_eq!(ended(&mut table).len(), 6);
    assert_eq!(table.next_idle(), None);
    for id in [stays, shown] {
        assert!(matches!(table.take(id, |_| Ok(false)), Ok((Taken::Gone(_), _))));
    }
    assert_eq!(table.iter().count(), 1);
}

// The same where one that stays is being unmounted: what came on top of it has the place then.
#[test]
fn what_comes_on_a_mount_that_ends_gets_its_place() {
    let mut table = MountTable::new();
    let root = add(&mut table, b"/", MountFlags::default(), 1, None, None);
    let on = |table: &MountTable<()>, key| table.enter(key).unwrap().0;
    let shown = mount_on(&mut table, (root, 10), None);
    table.set_propagation(shown, false, Kind::Shared).unwrap();
    let peer = mount_on(&mut table, (root, 11), Some(shown));
    let first = mount_on(&mut table, (peer, 6), None);
    let copy = on(&table, (shown, 6));
    table.set_propagation(copy, false, Kind::Slave).unwrap();
    mount_on(&mut table, (first, 7), None);
    let below = on(&table, (copy, 7));
    let stays = mount_on(&mut table, (below, 1), None);
    let ends = mount_on(&mut table, (copy, 1), None);
    assert!(matches!(table.take(ends, |_| Ok(true)), Ok((Taken::Ending, _))));
    table.detach(first).unwrap();
    assert_eq!((table.enter((shown, 6)), table.enter((ends, 1))), (Some((ends, 1)), Some((stays, 1))));
    assert_eq!(table.finish(ends).unwrap().unwrap().id, ends);
    assert_eq!(table.enter((shown, 6)), Some((stays, 1)));
}

// mount_namespaces(7): what came with a more privileged namespace "may not be separated" from what
// it is on, for who has that open neither when it loses its name.
#[test]
fn a_tied_mount_stays_on_what_is_in_use() {
    let mut table = MountTable::new();
    let [root, outer, inner, bind] = small_tree(&mut table);
    for (owner, tied) in [(lesser(), true), (UserNs::FIRST, false)] {
        let (space, copies) = table.copy_space(INITIAL, &owner, |_| Some(())).unwrap();
        let copy = |id| copies.iter().find(|(from, _)| *from == id).unwrap().1;
        let user = table.pin(copy(root)).unwrap();
        table.detach_space(space);
        let stays = |id| tied.then_some((copy(id), 1));
        let ends = ended(&mut table);
        assert_eq!((table.enter((copy(root), 10)), table.enter((copy(outer), 5))), (stays(outer), stays(inner)));
        assert!(!table.get(copy(outer)).is_some_and(Entry::takes_mounts));
        drop(user);
        assert_eq!(table.dissolve(), tied);
        let more = ended(&mut table);
        assert_eq!((ends.len(), more.len()), if tied { (0, 4) } else { (3, 1) });
        let _ = bind;
    }
}

// open_tree(2) and move_mount(2): a tree without a place ends with its last user, and one that
// has got a place does not.
#[test]
fn a_tree_without_a_place_ends_with_its_user_or_gets_a_place() {
    let mut table = MountTable::new();
    let root = add(&mut table, b"/", MountFlags::default(), 2, None, None);
    let tree = |table: &mut MountTable<()>| {
        let id = table.allocate_id().unwrap();
        let mut entry = Entry::new(id, b"/".to_vec(), "fixture", MountFlags::default(), (), 1, None, None).unwrap();
        entry.space = id;
        table.insert(entry).unwrap();
        let below = add(table, b"/x", MountFlags::default(), 1, Some((id, 5)), Some((id, 1)));
        let last = add(table, b"/x/y", MountFlags::default(), 1, Some((below, 6)), Some((below, 1)));
        (id, below, table.let_loose(id, &UserNs::FIRST).unwrap(), last)
    };
    let (first, second) = (tree(&mut table), tree(&mut table));
    assert_eq!(ended(&mut table), []);
    let to = || PutOld { path: b"/to".to_vec(), cover: (root, 10), parent: (root, 2), custody: None };
    table.attach(first.0, to(), &Places::default(), |_| Some(())).unwrap();
    assert_eq!(table.attach(second.0, to(), &Places::default(), |_| Some(())), Err(Errno(EBUSY)));
    drop((first.2, second.2));
    assert!(table.dissolve());
    assert_eq!(ended(&mut table), [second.0, second.1, second.3]);
    assert_eq!((table.enter((root, 10)), table.enter((first.0, 5))), (Some((first.0, 1)), Some((first.1, 1))));
    assert!(table.get(first.1).unwrap().space == INITIAL && !table.get(first.0).unwrap().loose);
    // Who uses a mount of the tree keeps what is on that.
    let third = tree(&mut table);
    let user = table.pin(third.1).unwrap();
    drop(third.2);
    assert!(table.dissolve());
    assert_eq!(ended(&mut table), [third.0]);
    assert_eq!(table.enter((third.1, 6)), Some((third.3, 1)));
    drop(user);
    assert!(table.dissolve());
    assert_eq!(ended(&mut table), [third.1, third.3]);
}

// mount_setattr(2): with AT_RECURSIVE every mount below changes, or none does.
#[test]
fn attributes_change_for_a_whole_tree_or_not_at_all() {
    let mut table = MountTable::new();
    let [_, outer, inner, bind] = small_tree(&mut table);
    let read_only = MountFlags { read_only: true, ..MountFlags::default() };
    let nosuid = MountFlags { nosuid: true, ..MountFlags::default() };
    let none = MountFlags::default();
    let writer = table.hold(inner, true).unwrap();
    assert_eq!(table.set_attributes(outer, true, (read_only, none), None), Err(Errno(EBUSY)));
    assert!([outer, inner].iter().all(|id| table.get(*id).unwrap().flags() == none));
    drop(writer);
    table.set_attributes(outer, true, (nosuid, none), None).unwrap();
    table.set_attributes(outer, true, (read_only, nosuid), Some(Kind::Shared)).unwrap();
    assert!([outer, inner].iter().all(|id| table.get(*id).unwrap().flags() == read_only));
    assert!([outer, inner].iter().all(|id| table.get(*id).unwrap().propagation.peers != 0));
    assert_eq!(table.get(bind).unwrap().flags(), none);
    // What came with a more privileged namespace stays.
    table.get_mut(inner).unwrap().kept = Some(read_only);
    assert_eq!(table.set_attributes(outer, true, (none, read_only), None), Err(Errno(EPERM)));
    assert!([outer, inner].iter().all(|id| table.get(*id).unwrap().flags() == read_only));
}

// pivot_root(2): the restrictions under "ERRORS" and "NOTES", and the result.
#[test]
fn a_pivot_changes_the_root_of_one_namespace() {
    let mut table = MountTable::new();
    let [root, outer, inner, _] = small_tree(&mut table);
    let (space, copies) = table.copy_space(INITIAL, &UserNs::FIRST, |_| Some(())).unwrap();
    let copy = |id| copies.iter().find(|(from, _)| *from == id).unwrap().1;
    let (was, new, below) = (copy(root), copy(outer), copy(inner));
    let old = |cover: (usize, u64)| PutOld { path: b"/old".to_vec(), cover, parent: (cover.0, 1), custody: None };
    let refused = |table: &mut MountTable<()>, id, cover, errno| {
        assert_eq!(table.pivot(id, old(cover)).err(), Some(Errno(errno)));
        assert_eq!(table.root(space).unwrap().id, was);
    };
    refused(&mut table, was, (was, 30), EBUSY);
    refused(&mut table, new, (was, 30), EBUSY); // put_old is on the current root
    refused(&mut table, below, (new, 30), EINVAL); // put_old is not below new_root
    refused(&mut table, new, (new, 5), EBUSY); // something is mounted there
    // One that hides something from the caller stays on that.
    table.get_mut(new).unwrap().tied = true;
    refused(&mut table, new, (new, 30), EINVAL);
    refused(&mut table, new, (new, 1), EINVAL);
    table.get_mut(new).unwrap().tied = false;
    table.pivot(new, old((new, 30))).unwrap();
    assert_eq!(table.root(space).unwrap().id, new);
    assert_eq!(table.enter((new, 30)), Some((was, 2)));
    assert_eq!(table.enter((new, 5)), Some((below, 1)), "a mount below the new root moves with it");
    assert_eq!(table.enter((was, 10)), None);
    // The other namespace is as it was.
    assert_eq!(table.root(INITIAL).unwrap().id, root);
    assert_eq!(table.enter((root, 10)), Some((outer, 1)));
    // `pivot_root . .` stacks the old root on the new one.
    table.pivot(was, old((was, 31))).unwrap();
    table.pivot(new, PutOld { path: b"/".to_vec(), cover: (new, 1), parent: (new, 1), custody: None }).unwrap();
    assert_eq!(table.root(space).unwrap().id, new);
    assert_eq!(table.topmost((new, 1)), was);
}

/// While a filesystem ends, which can take long and is done with no lock held, its last mount
/// keeps its place, so that nobody uses what it covers, and gets no new user. If the
/// filesystem goes on, so does the mount, unless it was detached meanwhile.
#[test]
fn a_mount_keeps_its_place_while_its_filesystem_ends() {
    let mut table = MountTable::new();
    let root = add(&mut table, b"/", MountFlags::default(), 2, None, None);
    let id = add(&mut table, b"/a", MountFlags::default(), 1, Some((root, 10)), Some((root, 2)));
    let take = |table: &mut MountTable<()>| table.take(id, |_| Ok(true)).map(|(taken, _)| matches!(taken, Taken::Ending));
    let mount_there = |table: &mut MountTable<()>| {
        let new = table.allocate_id().unwrap();
        let entry = Entry::new(new, b"/a".to_vec(), "fixture", MountFlags::default(), (), 1, Some((root, 10)), Some((root, 2))).unwrap();
        table.insert(entry)
    };
    let user = table.pin(id).unwrap();
    assert_eq!(take(&mut table), Err(Errno(EBUSY)));
    drop(user);
    assert_eq!(take(&mut table), Ok(true));
    assert_eq!((table.enter((root, 10)), table.pin(id).err()), (Some((id, 1)), Some(Errno(ENOENT))));
    assert!(table.is_ending(id));
    assert_eq!((take(&mut table), mount_there(&mut table)), (Err(Errno(EAGAIN)), Err(Errno(EBUSY))));
    let moved = table.relocate(id, b"/b".to_vec(), (root, 11), (root, 2), None, &Places::default(), |_| Some(()));
    assert_eq!(moved.err(), Some(Errno(EBUSY)));
    assert_eq!(table.put_back(id, 0), None);
    table.put_off(id, 0);
    assert!(!table.is_ending(id));
    assert_eq!((table.enter((root, 10)), table.pin(id).err()), (Some((id, 1)), None));
    // Detached while it ends, it is not put back where it was, and is asked again.
    assert_eq!(take(&mut table), Ok(true));
    table.detach(id).unwrap();
    assert_eq!(mount_there(&mut table), Ok(()));
    while table.let_go().is_some() {}
    assert_eq!((table.idle(0, u64::MAX), table.next_idle()), (None, None), "it ends already");
    assert!(table.is_clearing(id) && !table.is_clearing(root));
    // A second later, then two, and in the end every minute.
    const SECOND: u64 = 1_000_000_000;
    let mut now = 0;
    for (at, wait) in [1, 2, 4, 8, 16, 32, 60, 60].into_iter().enumerate() {
        assert_eq!(table.put_back(id, now), Some(at as u32 + 1));
        assert!(!table.is_clearing(id), "nobody waits for it any more");
        assert_ne!(table.enter((root, 10)), Some((id, 1)));
        assert_eq!((table.next_idle(), table.idle(0, now + wait * SECOND - 1)), (Some(now + wait * SECOND), None));
        now += wait * SECOND;
        assert_eq!((table.idle(0, now), take(&mut table)), (Some(id), Ok(true)));
    }
    table.put_back(id, now);
    // So is one that could not be taken.
    table.put_off(id, now);
    assert_eq!(table.next_idle(), Some(now + 60 * SECOND));
    assert_eq!(ended(&mut table), [id]);
}

/// End the detached mounts that nobody uses, as `vfs::unmount` does: their numbers, in turn.
fn ended(table: &mut MountTable<()>) -> Vec<usize> {
    while table.let_go().is_some() {}
    let mut ids = Vec::new();
    while let Some(id) = table.idle(0, u64::MAX) {
        if let Taken::Ending = table.take(id, |_| Ok(true)).unwrap().0 {
            while table.finish(id).unwrap().is_some() {}
        }
        ids.push(id);
    }
    ids
}

// umount2(2), MNT_DETACH, and the end of a namespace: the names go at once, of every mount
// below too, and each mount goes by itself with its last user.
#[test]
fn a_detached_mount_ends_with_its_last_user() {
    let mut table = MountTable::new();
    let [root, ..] = small_tree(&mut table);
    let (space, copies) = table.copy_space(INITIAL, &UserNs::FIRST, |_| Some(())).unwrap();
    let [first, outer, inner, bind] = [0, 1, 2, 3].map(|at| copies[at].1);
    let user = table.pin(inner).unwrap();
    table.detach(outer).unwrap();
    let paths = |table: &MountTable<()>, space| {
        table.iter().filter(|m| m.space == space).map(|m| m.path.clone()).collect::<Vec<_>>()
    };
    assert_eq!(paths(&table, space), [b"/".to_vec(), b"/b".to_vec()]);
    // Nothing is on it, and it is on nothing.
    assert_eq!((table.enter((first, 10)), table.enter((outer, 5))), (None, None));
    assert_eq!(ended(&mut table), [outer]);
    // The user of the mount below has that one, and can use it again.
    let again = table.pin(inner).unwrap();
    drop(user);
    assert_eq!(ended(&mut table), []);
    drop(again);
    assert_eq!(ended(&mut table), [inner]);
    table.detach_space(space);
    assert_eq!(paths(&table, space), Vec::<Vec<u8>>::new());
    assert_eq!(ended(&mut table), [first, bind]);
    assert_eq!(table.iter().count(), 4);
    assert_eq!(table.root(INITIAL).unwrap().id, root);
    // A mount whose directory's namespace ended meanwhile has nowhere to go.
    let id = table.allocate_id().unwrap();
    let mut late = Entry::new(id, b"/x".to_vec(), "fixture", MountFlags::default(), (), 1,
        Some((outer, 9)), Some((outer, 1))).unwrap();
    late.space = space;
    assert_eq!(table.insert(late), Err(Errno(ENOENT)));
}

/// A tree without a place that `maker` made: its first mount, in the peer group `peers`, one on
/// that, and a use of it. Both are `flags`.
fn loose_tree(table: &mut MountTable<()>, maker: &UserNs, flags: MountFlags, peers: u32) -> (usize, usize, MountPin) {
    let id = table.allocate_id().unwrap();
    let mut entry = Entry::new(id, b"/".to_vec(), "fixture", flags, (), 1, None, None).unwrap();
    (entry.space, entry.propagation.peers) = (id, peers);
    table.insert(entry).unwrap();
    let below = add(table, b"/x", flags, 1, Some((id, 5)), Some((id, 1)));
    (id, below, table.let_loose(id, maker).unwrap())
}

// mount_namespaces(7), "Restrictions on mount namespaces", for a tree that gets a place in a less
// privileged namespace: what a copy of the namespace has, by who made the tree, and not by who
// has it.
#[test]
fn a_tree_of_another_user_namespace_is_lessened_at_its_place() {
    let low = lesser();
    let flags = MountFlags { nosuid: true, ..MountFlags::default() };
    let to = |on: usize, at: u64| PutOld { path: b"/to".to_vec(), cover: (on, at), parent: (on, 2), custody: None };
    for (maker, goes_low, less) in [(&UserNs::FIRST, true, true), (&low, true, false), (&low, false, false), (&UserNs::FIRST, false, false)] {
        let mut table = MountTable::new();
        let [root, outer, ..] = small_tree(&mut table);
        table.set_propagation(outer, false, Kind::Shared).unwrap();
        let peers = table.get(outer).unwrap().propagation.peers;
        let (_, copies) = table.copy_space(INITIAL, &low, |_| Some(())).unwrap();
        let on = if goes_low { copies[0].1 } else { root };
        let (id, below, _user) = loose_tree(&mut table, maker, flags, peers);
        assert_eq!([id, below].map(|id| table.get(id).unwrap().realm() == maker), [true; 2]);
        // A refusal leaves it as it was: the place is on a shared mount with a peer elsewhere.
        table.set_propagation(on, false, Kind::Shared).unwrap();
        let peer = table.allocate_id().unwrap();
        let mut entry = Entry::new(peer, b"/p".to_vec(), "fixture", flags, (), 3, Some((root, 60)), Some((root, 2))).unwrap();
        entry.propagation = table.get(on).unwrap().propagation;
        table.insert(entry).unwrap();
        assert_eq!(table.attach(id, to(on, 20), &Places::default(), |_| Some(())), Err(Errno(EAGAIN)));
        let of = |table: &MountTable<()>, id: usize| {
            let entry = table.get(id).unwrap();
            (entry.kept, entry.tied, entry.propagation)
        };
        let first = Propagation { peers, ..Propagation::default() };
        let (_, _, second) = of(&table, below);
        assert_eq!((of(&table, id), of(&table, below)), ((None, false, first), (None, false, second)));
        assert_ne!(second.peers, 0, "it is on a shared one");
        assert!(table.get(id).unwrap().loose && table.get(below).unwrap().space == id && table.get(below).unwrap().realm() == maker);
        table.remove(peer, false).unwrap();
        table.set_propagation(on, false, Kind::Private).unwrap();

        table.attach(id, to(on, 20), &Places::default(), |_| Some(())).unwrap();
        let kept = less.then_some(flags);
        let slave = Propagation { master: peers, ..Propagation::default() };
        assert_eq!(of(&table, id), (kept, false, if less { slave } else { first }));
        // That group has no other member.
        assert_eq!(of(&table, below), (kept, less, if less { Propagation::default() } else { second }));
        let refused = if less { Err(Errno(EPERM)) } else { Ok(()) };
        for id in [id, below] {
            assert_eq!(table.get(id).unwrap().realm(), if goes_low { &low } else { &UserNs::FIRST });
            assert_eq!(table.set_flags(id, MountFlags::default()), refused);
            table.set_flags(id, MountFlags { read_only: true, ..flags }).unwrap();
        }
        table.set_propagation(id, false, Kind::Private).unwrap();
        let moved = table.relocate(below, b"/y".to_vec(), (on, 21), (on, 2), None, &Places::default(), |_| Some(()));
        assert_eq!(moved.err(), less.then_some(Errno(EINVAL)), "it would show what it covers");
    }
}

// Linux 6.12: what is stacked on the copies that umount2(2) with MNT_DETACH takes along goes up to
// the mount that they were on, one on the other, and each is there after the one on it.
#[test]
fn what_is_on_the_copies_that_go_gets_the_place_of_the_first() {
    let mut table = MountTable::new();
    let flags = MountFlags::default();
    let [root, outer, ..] = small_tree(&mut table);
    table.set_propagation(outer, false, Kind::Shared).unwrap();
    let peer = table.allocate_id().unwrap();
    let mut entry = Entry::new(peer, b"/p".to_vec(), "fixture", flags, (), 1, Some((root, 12)), Some((root, 2))).unwrap();
    entry.propagation = table.get(outer).unwrap().propagation;
    table.insert(entry).unwrap();
    let mut places = Places::default();
    places.add(1, Some(Spot { parent: 1, name: b"/x".to_vec() })).unwrap();
    places.add(7, Some(Spot { parent: 7, name: b"/y".to_vec() })).unwrap();
    let mut mount = |table: &mut MountTable<()>, path: &[u8], on: usize, at: u64| {
        let id = table.allocate_id().unwrap();
        let parent = table.get(on).unwrap().root;
        let entry = Entry::new(id, path.to_vec(), "fixture", flags, (), 7, Some((on, at)), Some((on, parent))).unwrap();
        table.insert_spreading(entry, &places, |_| Some(())).unwrap();
        id
    };
    let there = |table: &MountTable<()>, key| table.enter(key).map(|(id, _)| id);
    let x = mount(&mut table, b"/a/x", outer, 40);
    let copy = there(&table, (peer, 40)).unwrap();
    // Two mounts on the first one, and something on the copy of each and on the first copy.
    let (_, _) = (mount(&mut table, b"/a/x/y", x, 41), mount(&mut table, b"/a/x/z", x, 42));
    let copies = [41, 42].map(|at| there(&table, (copy, at)).unwrap());
    let mut stays = Vec::new();
    for on in [copies[0], copies[1], copy] {
        // So that what is mounted there is there alone.
        let was = table.get(on).unwrap().propagation;
        table.get_mut(on).unwrap().propagation = Propagation::default();
        stays.push(mount(&mut table, b"/p/x/y", on, 7));
        table.get_mut(on).unwrap().propagation = was;
    }
    let deep = add(&mut table, b"/p/x/y/deep", flags, 1, Some((stays[0], 43)), Some((stays[0], 7)));
    let custody: Vec<Arc<dyn Send + Sync>> = (0..4).map(|n| Arc::new(n) as _).collect();
    for (id, held) in [copy, stays[0], stays[1], stays[2]].into_iter().zip(&custody) {
        table.get_mut(id).unwrap().custody = Some(held.clone());
    }
    table.detach(x).unwrap();
    assert!(custody[1..].iter().all(|held| Arc::strong_count(held) == 2), "the caller releases each, unlocked");
    while table.let_go().is_some() {}
    assert_eq!(custody.iter().map(Arc::strong_count).collect::<Vec<_>>(), [4, 1, 1, 1]);
    // All are in the one place, and one goes after the other.
    assert_eq!(there(&table, (stays[0], 43)), Some(deep));
    table.remove(deep, false).unwrap();
    let mut found = Vec::new();
    loop {
        let top = table.topmost((peer, 40));
        if top == peer {
            break;
        }
        assert_eq!(table.get(top).unwrap().path, b"/p/x");
        found.push(top);
        table.remove(top, false).unwrap();
    }
    found.sort();
    assert_eq!(found, stays);
    let mut gone = ended(&mut table);
    gone.sort();
    assert_eq!(gone.len(), 6, "the three and their copies");
}

// What Linux 6.12 said with /proc/sys/fs/mount-max at the number that is there: every call that
// makes a mount is refused, whole, and a copy of the namespace, a move, and a tree without a
// place are not.
#[test]
fn a_namespace_has_no_more_mounts_than_the_limit() {
    let none = Places::default();
    let mut table = MountTable::new();
    let [root, outer, inner, bind] = small_tree(&mut table);
    let count = |table: &MountTable<()>, space: usize| table.iter().filter(|m| m.space == space).count();
    table.most = 5;
    let new = |table: &mut MountTable<()>, at: u64| {
        let id = table.allocate_id().unwrap();
        Entry::new(id, b"/n".to_vec(), "fixture", MountFlags::default(), (), 1, Some((root, at)), Some((root, 2))).unwrap()
    };
    // Room for one, and the bind of a mount with another on it makes two.
    let entry = new(&mut table, 70);
    let chosen = [(inner, b"/in".to_vec())];
    assert_eq!(table.insert_tree(entry, outer, &chosen, &none, |_| Some(())), Err(Errno(ENOSPC)));
    assert_eq!(count(&table, INITIAL), 4);
    // So does one on a shared mount that has a peer.
    table.set_propagation(bind, false, Kind::Shared).unwrap();
    let peer = table.get(bind).unwrap().propagation;
    table.get_mut(outer).unwrap().propagation = peer;
    let mut places = Places::default();
    places.add(1, Some(Spot { parent: 1, name: b"/s".to_vec() })).unwrap();
    let shared = |table: &mut MountTable<()>| {
        let id = table.allocate_id().unwrap();
        let entry = Entry::new(id, b"/b/s".to_vec(), "fixture", MountFlags::default(), (), 1, Some((bind, 71)), Some((bind, 1))).unwrap();
        table.insert_spreading(entry, &places, |_| Some(()))
    };
    assert_eq!((shared(&mut table), count(&table, INITIAL)), (Err(Errno(ENOSPC)), 4));
    // A tree of two gets no place, and stays what it is.
    let (id, below, user) = loose_tree(&mut table, &UserNs::FIRST, MountFlags::default(), 0);
    let to = || PutOld { path: b"/to".to_vec(), cover: (root, 72), parent: (root, 2), custody: None };
    assert_eq!(table.attach(id, to(), &none, |_| Some(())), Err(Errno(ENOSPC)));
    assert!(table.get(id).unwrap().loose && table.get(below).unwrap().space == id);
    table.most = 6;
    table.attach(id, to(), &none, |_| Some(())).unwrap();
    drop(user);
    let entry = new(&mut table, 73);
    assert_eq!(table.insert(entry), Err(Errno(ENOSPC)));
    // At the limit.
    table.relocate(id, b"/o".to_vec(), (root, 74), (root, 2), None, &none, |_| Some(())).unwrap();
    table.most = 3;
    let (space, _) = table.copy_space(INITIAL, &UserNs::FIRST, |_| Some(())).unwrap();
    assert_eq!(count(&table, space), 6);
    let (_, _, _user) = loose_tree(&mut table, &UserNs::FIRST, MountFlags::default(), 0);
}
