//! Setting and removing extended attributes: what a file has is what was asked for,
//! e2fsck finds nothing, and a loss of power or a write that fails leaves all that
//! there was or all that was to be.
use crate::attrs::posix_acl::{self, Acl};
use crate::damage::Random;
use crate::ext2::{Ext2Fs, EXT2_ROOT_INO};
use crate::ext4_images::{open_disk, run};
use crate::images::disk;
use crate::indexed::{check, e2fsprogs, folder, Disk};
use crate::written::{assert_clean, bytes, empty, KINDS};
use std::collections::BTreeMap;
use std::path::Path;

/// The attributes of some files.
type State = Vec<BTreeMap<Vec<u8>, Vec<u8>>>;

const PLAIN: [(&str, &[&str], &str); 3] = [
    ("ext2", &["-t", "ext2", "-b", "1024", "-I", "128", "-N", "128"], "3M"),
    ("ext2, large inodes", &["-t", "ext2", "-b", "2048", "-I", "256", "-N", "128"], "3M"),
    ("ext3", &["-t", "ext3", "-b", "1024", "-I", "256", "-N", "128", "-J", "size=1"], "4M"),
];

fn names(fs: &Ext2Fs, ino: u32) -> Vec<Vec<u8>> {
    let names = fs.attributes(ino, &|_| true).unwrap();
    names.split(|byte| *byte == 0).filter(|name| !name.is_empty()).map(<[u8]>::to_vec).collect()
}

fn state(fs: &Ext2Fs, files: usize) -> State {
    (0..files).map(|file| {
        let ino = fs.resolve_path(&format!("/file {file}")).unwrap();
        names(fs, ino).into_iter().map(|name| {
            let value = fs.attribute(ino, &name).unwrap().unwrap();
            (name, value)
        }).collect()
    }).collect()
}

/// Files without attributes, and their inodes.
fn files(fs: &mut Ext2Fs, count: usize) -> Vec<u32> {
    (0..count).map(|file| fs.create_node(EXT2_ROOT_INO, format!("file {file}"), 0o100644, 0, 0, 0).unwrap()).collect()
}

/// A random change of one of the files, here and there alike.
fn change(fs: &mut Ext2Fs, files: &[u32], random: &mut Random, state: &mut State, largest: usize) -> bool {
    let file = random.below(files.len());
    let had: Vec<_> = state[file].keys().cloned().collect();
    if !had.is_empty() && random.below(5) < 2 {
        let name = &had[random.below(had.len())];
        fs.edit_attribute(files[file], name, None, None).unwrap();
        state[file].remove(name);
        return true;
    }
    let name = if !had.is_empty() && random.below(3) == 0 {
        had[random.below(had.len())].clone()
    } else {
        let prefix = ["user.", "trusted.", "security.", "user.\u{e9}"][random.below(4)];
        [prefix.as_bytes(), "n".repeat([1, 3, 20, 200][random.below(4)]).as_bytes(), &[b'a' + random.below(9) as u8]].concat()
    };
    let size = [0, 1, 7, 40, 200, largest][random.below(6)];
    let value = { let size = random.below(size + 1); random.bytes(size) };
    match fs.edit_attribute(files[file], &name, Some(&value), None) {
        Ok(()) => _ = state[file].insert(name, value),
        Err(error) => {
            assert_eq!(error, "No space for extended attributes");
            return false;
        }
    }
    true
}

#[test]
fn what_is_set_is_there_and_e2fsck_finds_nothing() {
    crate::time::UNIX_TIME.set(1_798_000_000);
    let folder = folder("attributes-set");
    for (seed, (name, options, size)) in PLAIN.into_iter().chain(KINDS).enumerate() {
        let disk = disk(empty(&folder, options, size));
        let (mut random, mut full, mut state_now) = (Random::new(seed as u64), 0, vec![BTreeMap::new(); 6]);
        {
            let mut fs = open_disk(&disk, false).unwrap();
            let files = files(&mut fs, 6);
            let free = fs.statfs().free_blocks;
            for step in 0..600 {
                full += u32::from(!change(&mut fs, &files, &mut random, &mut state_now, 3000));
                assert_eq!(state(&fs, 6), state_now, "{name}, step {step}");
                if step % 150 == 149 {
                    fs.sync().unwrap();
                    assert_clean(&folder, &disk, &format!("{name}, step {step}"));
                }
            }
            assert!(full > 3, "{name}: every attribute had room");
            for (file, ino) in files.iter().enumerate() {
                for name in std::mem::take(&mut state_now[file]).into_keys() {
                    fs.edit_attribute(*ino, &name, None, None).unwrap();
                }
                assert_eq!({ fs.read_inode(*ino).unwrap().i_file_acl }, 0);
            }
            assert_eq!(fs.statfs().free_blocks, free, "{name}: a block is lost");
            for _ in 0..30 { change(&mut fs, &files, &mut random, &mut state_now, 300); }
            fs.host_unmount().unwrap();
        }
        assert_clean(&folder, &disk, name);
        assert_eq!(state(&open_disk(&disk, false).unwrap(), 6), state_now, "{name}, mounted again");
        // Another reader of the format has the same.
        let image = folder.join("now");
        std::fs::write(&image, bytes(&disk)).unwrap();
        for (file, all) in state_now.iter().enumerate() {
            for (name, value) in all {
                let name = String::from_utf8(name.clone()).unwrap();
                let to = folder.join("value");
                let _ = std::fs::remove_file(&to);
                let order = format!("ea_get -f {} \"/file {file}\" {name}", to.display());
                e2fsprogs("debugfs", &["-R", &order, image.to_str().unwrap()]);
                assert_eq!(std::fs::read(&to).unwrap_or_default(), *value, "{name} by debugfs");
            }
        }
    }
    std::fs::remove_dir_all(folder).unwrap();
}

/// The disk with each number of the sectors that were written since `made`.
fn each_cut(made: &[u8], disk: &Disk, mut look: impl FnMut(usize, Vec<u8>)) {
    let writes = disk.writes.lock().unwrap();
    let mut now = made.to_vec();
    look(0, now.clone());
    for (index, (at, sector)) in writes.iter().enumerate() {
        now[*at..at + sector.len()].copy_from_slice(sector);
        // A block is whole or is not there: only a journal keeps one that is torn.
        if writes.get(index + 1).is_none_or(|(next, _)| *next != at + sector.len() || next % 1024 == 0) {
            look(index + 1, now.clone());
        }
    }
}

/// The power goes after each block that the disk gets. What e2fsck has to do loses no
/// attribute, and each file has those that it had or those that it was to have.
#[test]
fn a_loss_of_power_leaves_the_old_attributes_or_the_new_ones() {
    crate::time::UNIX_TIME.set(1_798_000_000);
    let folder = folder("attributes-power");
    let kinds = PLAIN.into_iter().take(2).chain(KINDS.into_iter().filter(|(name, ..)| matches!(*name, "inodes" | "checksums" | "extents, checksums" | "journal" | "journal, no checksums")));
    for (seed, (name, options, size)) in kinds.enumerate() {
        let (name, options) = (name, [options, &["-b", "1024"][..]].concat());
        let first = disk(empty(&folder, &options, size));
        let mut random = Random::new(70 + seed as u64);
        let mut states = vec![vec![BTreeMap::new(); 3]];
        {
            let mut fs = open_disk(&first, false).unwrap();
            files(&mut fs, 3);
            fs.host_unmount().unwrap();
        }
        let made = bytes(&first);
        let now = disk(made.clone());
        let mut synced = vec![0];
        {
            let mut fs = open_disk(&now, false).unwrap();
            let inodes: Vec<u32> = (0..3).map(|file| fs.resolve_path(&format!("/file {file}")).unwrap()).collect();
            fs.sync().unwrap();
            synced[0] = now.writes.lock().unwrap().len();
            for _ in 0..40 {
                let mut next = states.last().unwrap().clone();
                change(&mut fs, &inodes, &mut random, &mut next, 500);
                fs.sync().unwrap();
                states.push(next);
                synced.push(now.writes.lock().unwrap().len());
            }
            fs.host_unmount().unwrap();
        }
        let image = folder.join("cut");
        let path = image.to_str().unwrap();
        let mut cuts = 0;
        each_cut(&made, &now, |cut, bytes| {
            cuts += 1;
            let what = format!("{name}, block {cut}");
            let least = synced.iter().rposition(|from| *from <= cut).unwrap_or(0);
            let allowed = &states[least..(least + 2).min(states.len())];
            std::fs::write(&image, &bytes).unwrap();
            let fs = open_disk(&disk(bytes), false).unwrap();
            assert!(allowed.contains(&state(&fs, 3)), "{what}: these attributes never were");
            drop(fs);
            let (status, said) = e2fsprogs("e2fsck", &["-fy", path]);
            assert!(status <= 1 && !said.contains("xtended attribute"), "{what}: {said}");
            let fs = open_disk(&disk(std::fs::read(&image).unwrap()), false).unwrap();
            assert!(allowed.contains(&state(&fs, 3)), "{what}: e2fsck took attributes: {said}");
        });
        println!("{name}: {cuts} cuts");
    }
    std::fs::remove_dir_all(folder).unwrap();
}

/// Each write of a change fails once: the change did not happen, or it did and only
/// gave its old block not back.
#[test]
fn a_change_that_fails_leaves_the_attributes_as_they_were() {
    crate::time::UNIX_TIME.set(1_798_000_000);
    let folder = folder("attributes-fail");
    let long = |byte: u8| vec![byte; 600];
    for (kind, options) in [("ext2", &["-t", "ext2", "-I", "128"][..]), ("ext2, large inodes", &["-t", "ext2", "-I", "256", "-O", "extra_isize"])] {
        let image = folder.join("image");
        run("mke2fs", &[&["-q", "-F", "-b", "1024", "-N", "64"], options, &[image.to_str().unwrap(), "1M"]].concat());
        let first = disk(std::fs::read(&image).unwrap());
        {
            let mut fs = open_disk(&first, false).unwrap();
            let files = files(&mut fs, 2);
            for (name, value) in [("user.long", long(1)), ("user.short", vec![2; 9])] {
                fs.edit_attribute(files[0], name.as_bytes(), Some(&value), None).unwrap();
            }
            fs.host_unmount().unwrap();
        }
        let made = bytes(&first);
        let edits: [(&str, usize, &[u8], Option<Vec<u8>>, Option<u32>); 6] = [
            ("a new block", 1, b"user.long", Some(long(3)), None),
            ("another value", 0, b"user.long", Some(long(4)), None),
            ("a list and the mode", 0, posix_acl::DEFAULT_NAME, Some(vec![1; 300]), Some(0o600)),
            ("a small one", 0, b"user.short", Some(vec![5; 8]), None),
            ("the last of the block", 0, b"user.long", None, Some(0o640)),
            ("no attribute", 1, b"user.none", None, Some(0o640)),
        ];
        for (what, file, name, value, mode) in edits {
            let mut writes = 0;
            for write in 0.. {
                let disk = disk(made.clone());
                let mut fs = open_disk(&disk, false).unwrap();
                let (before, ino) = (state(&fs, 2), fs.resolve_path(&format!("/file {file}")).unwrap());
                *disk.write_fails.lock().unwrap() = Some(write);
                let result = fs.edit_attribute(ino, name, value.as_deref(), mode);
                let failed = disk.write_fails.lock().unwrap().take().is_none();
                let what = format!("{kind}, {what}, write {write}: {result:?}");
                let mut after = before.clone();
                match &value {
                    Some(value) => _ = after[file].insert(name.to_vec(), value.clone()),
                    None => _ = after[file].remove(name),
                }
                assert!(state(&fs, 2) == if result.is_ok() { after } else { before }, "{what}");
                let now = u32::from(fs.read_inode(ino).unwrap().i_mode) & 0o777;
                assert_eq!(now, mode.filter(|_| result.is_ok()).unwrap_or(0o644), "{what}");
                fs.sync().unwrap();
                drop(fs);
                let (status, said) = check(&folder.join("now"), &bytes(&disk));
                // Its old block can stay taken, or be counted when it is not.
                assert!(status == 0 || (failed && result.is_ok() && !said.contains("xtended attribute") && !said.contains(": +")), "{what}: {said}");
                if !failed { break }
                writes += 1;
            }
            assert!(writes > 0, "{what} writes nothing");
        }
    }
    std::fs::remove_dir_all(folder).unwrap();
}

/// A block that two files share stays the other's.
#[test]
fn a_shared_block_is_copied() {
    crate::time::UNIX_TIME.set(1_798_000_000);
    let folder = folder("attributes-shared");
    let made = crate::repairs::attributes(&folder);
    for (name, value, files) in [("user.kept", None, 1), ("user.kept", Some(&b"another"[..]), 2), ("user.more", Some(&[7; 90]), 2)] {
        let disk = disk(made.clone());
        let mut fs = open_disk(&disk, false).unwrap();
        let [one, two] = ["/one", "/two"].map(|path| fs.resolve_path(path).unwrap());
        assert_eq!({ fs.read_inode(one).unwrap().i_file_acl }, { fs.read_inode(two).unwrap().i_file_acl });
        let free = fs.statfs().free_blocks;
        fs.edit_attribute(one, name.as_bytes(), value, None).unwrap();
        assert_eq!(fs.attribute(one, name.as_bytes()).unwrap().as_deref(), value);
        assert_eq!(fs.attribute(two, b"user.kept").unwrap().as_deref(), Some(&b"a_value"[..]));
        assert_eq!(free - fs.statfs().free_blocks, files - 1);
        // Then `two` has its block alone, and it goes with its attribute.
        fs.edit_attribute(two, b"user.kept", None, None).unwrap();
        assert_eq!(fs.statfs().free_blocks, free + 2 - files);
        fs.sync().unwrap();
        drop(fs);
        let (status, said) = check(&folder.join("now"), &bytes(&disk));
        assert_eq!(status, 0, "{name}: {said}");
    }
    std::fs::remove_dir_all(folder).unwrap();
}

/// A list of rights goes where the other attributes are, and chmod(2) and a new file
/// in the folder find it there.
#[test]
fn lists_are_set_beside_other_attributes() {
    crate::time::UNIX_TIME.set(1_798_000_000);
    let folder = folder("attributes-lists");
    let entries = [(1u16, 7u16, u32::MAX), (2, 5, 1000), (2, 7, 70_000), (4, 5, u32::MAX), (16, 7, u32::MAX), (32, 5, u32::MAX)];
    let value: Vec<u8> = 2u32.to_le_bytes().into_iter()
        .chain(entries.iter().flat_map(|(tag, rights, id)| [&tag.to_le_bytes()[..], &rights.to_le_bytes(), &id.to_le_bytes()].concat())).collect();
    let acl = Acl::parse(&value).unwrap().unwrap();
    for (name, options, size) in PLAIN {
        let disk = disk(empty(&folder, options, size));
        let mut fs = open_disk(&disk, false).unwrap();
        let dir = fs.create_directory_in(EXT2_ROOT_INO, "dir", 0o755, 0, 0).unwrap();
        fs.edit_attribute(dir, b"user.a", Some(&[1; 120]), None).unwrap();
        for default in [false, true] {
            fs.edit_list(dir, default, Some(&acl), (!default).then(|| acl.mode_bits())).unwrap();
            assert_eq!(fs.acl(dir, default).unwrap().unwrap().1.encode().unwrap(), value, "{name}");
        }
        fs.change_access(dir, 0o750, 0o775).unwrap();
        fs.edit_attribute(dir, b"user.a", None, Some(0o750)).unwrap();
        let (attrs, list) = fs.acl(dir, false).unwrap().unwrap();
        assert_eq!((attrs.mode & 0o777, list.mode_bits(), list.group_obj()), (0o750, 0o750, 5), "{name}");
        fs.edit_list(dir, false, None, Some(0o750)).unwrap();
        assert!(fs.acl(dir, false).unwrap().is_none() && fs.acl(dir, true).unwrap().is_some());
        fs.host_unmount().unwrap();
        drop(fs);
        assert_clean(&folder, &disk, name);
    }
    std::fs::remove_dir_all(folder).unwrap();
}

/// A filesystem without the feature gets no attribute.
#[test]
fn the_feature_is_asked_for() {
    let folder = folder("attributes-feature");
    for (options, has) in [(&["-t", "ext2", "-O", "^ext_attr"][..], false), (&["-t", "ext2"], true), (&["-t", "ext2", "-E", "revision=0"], false)] {
        let image = folder.join("image");
        let path: &Path = &image;
        run("mke2fs", &[&["-q", "-F", "-b", "1024"], options, &[path.to_str().unwrap(), "1M"]].concat());
        let disk = disk(std::fs::read(path).unwrap());
        assert_eq!(open_disk(&disk, false).unwrap().has_attributes(), has, "{options:?}");
    }
    std::fs::remove_dir_all(folder).unwrap();
}
