//! What a loss of power leaves of a disk that is written by its journal: after a
//! replay, e2fsck's or ours, e2fsck finds nothing, the tree is one that was there
//! since the last sync, and each file has the bytes that belong to its size.
use crate::damage::Random;
use crate::ext2::{dir::raw_entries, Ext2Fs, EXT2_ROOT_INO, HOST_ROOM};
use crate::ext4_images::{open_disk, run};
use crate::images::{disk, use_all};
use crate::indexed::{e2fsprogs, folder, Disk};
use crate::power_cut::{work, Kept};
use crate::written::{assert_recovers, bytes, empty, Both, KINDS};
use std::collections::BTreeMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};

/// The kinds that have a journal.
fn kinds() -> impl Iterator<Item = (&'static str, &'static [&'static str], &'static str)> {
    KINDS.into_iter().filter(|(name, ..)| name.starts_with("journal"))
}

/// The paths of a tree, each with what it is: a folder, a link, or a file with
/// these bytes.
type State = BTreeMap<String, (char, u64)>;

fn hash(bytes: &[u8]) -> u64 {
    let mut hasher = DefaultHasher::new();
    bytes.hash(&mut hasher);
    hasher.finish()
}

fn of_disk(bytes: Vec<u8>) -> State {
    let fs = Ext2Fs::host_replay(Box::new(disk(bytes)), false).unwrap();
    let (mut state, mut folders) = (State::new(), vec![(String::new(), EXT2_ROOT_INO)]);
    while let Some((above, ino)) = folders.pop() {
        for entry in raw_entries(&fs.read_directory(&fs.read_inode(ino).unwrap()).unwrap()).map(Result::unwrap) {
            let name = String::from_utf8(entry.name.to_vec()).unwrap();
            if entry.inode == 0 || matches!(&name[..], "." | ".." | "lost+found") { continue }
            let path = format!("{above}/{name}");
            let inode = fs.read_inode(entry.inode).unwrap();
            let what = if inode.is_dir() {
                folders.push((path.clone(), entry.inode));
                ('d', 0)
            } else if inode.is_file() {
                ('f', hash(&fs.read_file_range(&inode, 0, usize::MAX).unwrap()))
            } else {
                ('l', hash(&fs.read_symlink_bytes(entry.inode).unwrap()))
            };
            state.insert(path, what);
        }
    }
    state
}

fn of_host(tree: &Path) -> State {
    let (mut state, mut folders) = (State::new(), vec![String::new()]);
    while let Some(above) = folders.pop() {
        for entry in std::fs::read_dir(format!("{}{above}", tree.display())).unwrap().map(Result::unwrap) {
            let path = format!("{above}/{}", entry.file_name().into_string().unwrap());
            let kind = entry.file_type().unwrap();
            let what = if kind.is_dir() {
                folders.push(path.clone());
                ('d', 0)
            } else if kind.is_file() {
                ('f', hash(&std::fs::read(entry.path()).unwrap()))
            } else {
                ('l', hash(std::fs::read_link(entry.path()).unwrap().to_str().unwrap().as_bytes()))
            };
            state.insert(path, what);
        }
    }
    state
}

/// Each `EXT4_CUTS`th sector is one after which the power goes; 1 is all of them. A
/// run without that variable looks at some.
fn each(normal: usize) -> usize {
    std::env::var("EXT4_CUTS").map_or(normal, |step| step.parse().unwrap())
}

/// The disks that a loss of power can leave: `made` with the sectors that were
/// written up to one of them, and with any of those after a flush. `look` gets it,
/// and how many sectors it has for certain.
fn cuts(made: &[u8], disk: &Disk, step: usize, look: impl Fn(usize, Vec<u8>, usize, String) + Sync) -> usize {
    let (writes, flushes) = (disk.writes.lock().unwrap(), disk.flushes.lock().unwrap());
    let mut jobs: Vec<(usize, Option<usize>)> = (0..=writes.len()).step_by(step).map(|cut| (cut, None)).collect();
    let mut from = 0;
    for end in flushes.iter().copied().chain([writes.len()]) {
        let parts = if step < 100 { 12 } else { usize::from(end % 3 == 0) };
        if end > from { jobs.extend(std::iter::repeat_n((from, Some(end)), parts)); }
        from = end;
    }
    jobs.sort();
    let (next, count) = (AtomicUsize::new(0), jobs.len());
    let write = |bytes: &mut [u8], (at, sector): &(usize, Vec<u8>)| bytes[*at..at + sector.len()].copy_from_slice(sector);
    std::thread::scope(|threads| for worker in 0..8 {
        let (jobs, writes, next, look, write) = (&jobs, &writes, &next, &look, &write);
        threads.spawn(move || {
            crate::time::UNIX_TIME.set(1_798_000_900);
            let (mut now, mut done) = (made.to_vec(), 0);
            loop {
                let job = next.fetch_add(1, Ordering::Relaxed);
                let Some(&(certain, end)) = jobs.get(job) else { break };
                writes[done..certain].iter().for_each(|sector| write(&mut now, sector));
                done = certain;
                let mut cut = now.clone();
                if let Some(end) = end {
                    let mut random = Random::new(job as u64);
                    let share = 1 + random.below(7);
                    writes[certain..end].iter().filter(|_| random.below(8) < share).for_each(|sector| write(&mut cut, sector));
                }
                look(worker, cut, certain, format!("sector {certain} of {}, {end:?}, job {job}", writes.len()));
            }
        });
    });
    count
}

/// How many blocks of the journal of each kind were written: descriptors, commits,
/// revocations, and superblocks.
fn blocks_of_journal(disk: &Disk) -> [usize; 4] {
    let writes = disk.writes.lock().unwrap();
    [1, 2, 5, 4].map(|kind| writes.iter().filter(|(_, sector)| sector.starts_with(&[0xc0, 0x3b, 0x39, 0x98, 0, 0, 0, kind])).count())
}

/// After each commit the journal has all of a change: a replay finds each bitmap with
/// the checksum and the count that its descriptor has.
fn look_at_commits(made: &[u8], disk: &Disk, what: &str) {
    let writes = disk.writes.lock().unwrap();
    let (mut now, mut commit) = (made.to_vec(), None);
    for (index, (at, sector)) in writes.iter().enumerate() {
        if commit.is_some_and(|end| end != *at) {
            Ext2Fs::host_check_maps(Box::new(crate::images::disk(now.clone())), &format!("{what}, the commit before sector {index}"));
            commit = None;
        }
        now[*at..at + sector.len()].copy_from_slice(sector);
        if commit.is_some() || sector.starts_with(&[0xc0, 0x3b, 0x39, 0x98, 0, 0, 0, 2]) { commit = Some(at + sector.len()); }
    }
}

/// For ../linux/cuts.py: the disk before it all, each sector, and each flush.
fn keep(name: &str, made: &[u8], disk: &Disk) {
    let Some(to) = std::env::var_os("EXT4_POWER").map(std::path::PathBuf::from) else { return };
    let (writes, flushes) = (disk.writes.lock().unwrap(), disk.flushes.lock().unwrap());
    let (mut log, mut flushes) = (Vec::new(), flushes.iter().peekable());
    for index in 0..=writes.len() {
        while flushes.next_if(|flush| **flush == index).is_some() { log.extend([0xff; 8]); }
        if let Some((at, sector)) = writes.get(index) {
            log.extend((*at as u64).to_le_bytes());
            log.extend(sector);
        }
    }
    std::fs::write(to.join(format!("{name}.made")), made).unwrap();
    std::fs::write(to.join(format!("{name}.writes")), log).unwrap();
}

/// Look at each cut: both replays, one more loss of power in ours, and the state
/// that `is_one` allows for so many sectors.
fn look_at_all(folder: &Path, name: &str, made: &[u8], disk: &Disk, step: usize, is_one: impl Fn(&Disk, usize, &str) + Sync) {
    keep(&format!("{}, {name}", folder.file_name().unwrap().to_str().unwrap().split('-').nth(2).unwrap()), made, disk);
    look_at_commits(made, disk, name);
    let count = cuts(made, disk, step, |worker, cut, certain, what| {
        let image = folder.join(format!("cut{worker}"));
        let what = format!("{name}, {what}");
        let ours = assert_recovers(&image, &cut, &what);
        let after = of_disk(bytes(&ours));
        let path = image.to_str().unwrap();
        std::fs::write(&image, &cut).unwrap();
        assert!(e2fsprogs("e2fsck", &["-p", path]).0 <= 1);
        assert!(of_disk(std::fs::read(&image).unwrap()) == after, "{what}: e2fsck has another tree");
        is_one(&ours, certain, &what);
        if certain % 5 == 0 {
            // The power goes in the middle of our replay.
            let (writes, flushes) = (ours.writes.lock().unwrap().clone(), ours.flushes.lock().unwrap().clone());
            let mut random = Random::new(certain as u64);
            let end = random.below(writes.len() + 1);
            let whole = flushes.into_iter().filter(|flush| *flush <= end).max().unwrap_or(0);
            let mut again = cut;
            for (index, (at, sector)) in writes[..end].iter().enumerate() {
                if index < whole || random.below(2) == 0 { again[*at..at + sector.len()].copy_from_slice(sector); }
            }
            let again = assert_recovers(&image, &again, &format!("{what}, and {end} of its replay"));
            assert!(of_disk(bytes(&again)) == after, "{what}: a second replay leaves another tree");
        }
    });
    println!("{name}: {count} disks, blocks of the journal: {:?}", blocks_of_journal(disk));
}

/// Some of all that programs do, with files that are written again in place, that
/// become shorter, and that lose their names.
#[test]
fn a_loss_of_power_leaves_what_was_synced() {
    crate::time::UNIX_TIME.set(1_798_000_000);
    let folder = folder("journal-power");
    for (number, (name, options, size)) in kinds().enumerate() {
        let mut options = options.to_vec();
        let inodes = options.iter().position(|option| *option == "-N").unwrap();
        options[inodes + 1] = "256";
        let made = empty(&folder, &options, &format!("{}M", size.trim_end_matches('M').parse::<u32>().unwrap() + 2));
        for room in [1 << 18, 1 << 22] {
            HOST_ROOM.set(room);
            let disk = disk(made.clone());
            let mut fs = open_disk(&disk, false).unwrap();
            let mut kept: Vec<Kept> = Vec::new();
            let block = fs.superblock.block_size();
            work(&mut fs, block, &|| disk.writes.lock().unwrap().len(), &mut kept);
            // One without a name that is still open, and so is on the list.
            let ino = fs.lookup_in_dir(&fs.read_inode(EXT2_ROOT_INO).unwrap(), "dir1").unwrap().unwrap();
            fs.unlink_in_dir(ino, "settled").unwrap();
            fs.sync().unwrap();
            fs.host_unmount().unwrap();
            drop(fs);
            look_at_all(&folder, name, &made, &disk, each(400 + number), |ours, certain, what| {
                let fs = Ext2Fs::host_replay(Box::new(crate::images::disk(bytes(ours))), false).unwrap();
                for file in kept.iter().filter(|file| file.from <= certain) {
                    match fs.resolve_path(&file.path).and_then(|ino| fs.read_inode(ino)) {
                        Ok(inode) => assert!(fs.read_file_range(&inode, 0, usize::MAX).unwrap() == file.bytes, "{} after {what}", file.path),
                        Err(error) => assert!(file.path == "/dir1/settled" && certain > kept[2].from, "{}: {error} after {what}", file.path),
                    }
                }
            });
        }
    }
    std::fs::remove_dir_all(folder).unwrap();
}

/// A tree that changes at random. What is there after a loss of power is one of the
/// trees since the last sync, as a whole.
#[test]
fn a_loss_of_power_leaves_a_tree_that_was() {
    crate::time::UNIX_TIME.set(1_798_000_000);
    let (folder, mut most) = (folder("journal-trees"), [0; 4]);
    for (number, (name, options, size)) in kinds().enumerate() {
        let mut options = options.to_vec();
        let inodes = options.iter().position(|option| *option == "-N").unwrap();
        options[inodes + 1] = "512";
        let made = empty(&folder, &options, &format!("{}M", size.trim_end_matches('M').parse::<u32>().unwrap() + 4));
        HOST_ROOM.set([1 << 18, 1 << 22][number % 2]);
        let disk = disk(made.clone());
        let tree = folder.join(name);
        std::fs::create_dir(&tree).unwrap();
        let mut both = Both::new(&disk, tree.clone(), 40 + number as u64);
        let (mut states, mut synced, mut random) = (vec![State::new()], vec![(0, 0)], Random::new(number as u64));
        for step in 1..=500 {
            both.step();
            states.push(of_host(&tree));
            match random.below(12) {
                0 => {
                    both.fs.sync().unwrap();
                    synced.push((disk.writes.lock().unwrap().len(), step));
                }
                1 | 2 => both.fs.device.write_most().unwrap(),
                3 => both.fs.device.write_back().unwrap(),
                _ => {}
            }
        }
        both.fs.host_unmount().unwrap();
        drop(both);
        let states = &states;
        look_at_all(&folder, name, &made, &disk, each(600 + number), |ours, certain, what| {
            let state = of_disk(bytes(ours));
            let first = synced.iter().filter(|(from, _)| *from <= certain).next_back().unwrap().1;
            // A new file is there before its bytes are.
            let empty = |path: &String| state.get(path) == Some(&('f', hash(&[]))) && state.len() > 0;
            let is_one = (first..states.len()).any(|at| states[at] == state || states.get(at + 1).is_some_and(|next| {
                let new: Vec<_> = state.keys().filter(|path| !states[at].contains_key(*path)).collect();
                new.len() == 1 && empty(new[0]) && next.contains_key(new[0]) && state.len() == states[at].len() + 1
                    && states[at].iter().all(|(path, is)| state.get(path) == Some(is))
            }));
            assert!(is_one, "{what}: this tree never was, from step {first} on: {} paths", state.len());
        });
        blocks_of_journal(&disk).iter().zip(&mut most).for_each(|(count, most)| *most = (*most).max(*count));
    }
    // One superblock at each end of a mount, and one each time that the journal is full.
    assert!(most[1] > 50 && most[3] > 2, "{most:?}");
    std::fs::remove_dir_all(folder).unwrap();
}

/// A file whose blocks are as many as some steps take, and many with small pieces: each
/// step that gives them back is whole, wherever the power goes, though others sync
/// between the steps.
#[test]
fn a_loss_of_power_in_a_delete_loses_no_block() {
    crate::time::UNIX_TIME.set(1_798_000_000);
    let folder = folder("journal-pieces");
    let gone = |fs: &mut Ext2Fs, names: &[String]| -> Vec<_> {
        names.iter().map(|name| {
            let ino = fs.lookup_in_dir(&fs.read_inode(EXT2_ROOT_INO).unwrap(), name).unwrap().unwrap();
            fs.unlink_in_dir(EXT2_ROOT_INO, name).unwrap();
            fs.host_gone(ino)
        }).collect()
    };
    // Five pieces of 4 MiB: the last one of a leaf is all that a step takes.
    let large = [("large", &["-t", "ext4", "-b", "4096", "-N", "128", "-J", "size=4"][..], "30M", 1, 5, &[1024][..])];
    let small = kinds().map(|(name, options, size)| (name, options, size, 6, 7, &[3, 40, 128][..]));
    for (name, options, size, files, pieces, budgets) in large.into_iter().chain(small) {
        let first = disk(empty(&folder, options, size));
        HOST_ROOM.set(1 << 22);
        let mut fs = open_disk(&first, false).unwrap();
        let block = fs.superblock.block_size();
        let names: Vec<_> = (0..files).map(|file| format!("file {file}")).collect();
        for (file, name) in names.iter().enumerate() {
            let ino = fs.create_node(EXT2_ROOT_INO, name, 0o100644, 0, 0, 0).unwrap();
            let mut at = 0;
            for piece in 0..pieces {
                let length = if files == 1 { 4 << 20 } else { (1 + (file * 7 + piece * 5) % 24) * block };
                assert_eq!(crate::images::write(&mut fs, ino, at, &vec![piece as u8 + 1; length]), length);
                at += length + block;
            }
        }
        fs.host_unmount().unwrap();
        drop(fs);
        let made = bytes(&first);
        let disk = disk(made.clone());
        let mut fs = open_disk(&disk, false).unwrap();
        let mut left = gone(&mut fs, &names);
        fs.sync().unwrap();
        for turn in 0.. {
            fs.host_turn(&mut left, budgets[turn % budgets.len()]);
            fs.sync().unwrap();
            if left.is_empty() { break }
            assert!(turn < 1000, "{name}: the turns do not end");
        }
        fs.host_unmount().unwrap();
        drop(fs);
        look_at_all(&folder, name, &made, &disk, each(150), |_, _, _| {});
    }
    std::fs::remove_dir_all(folder).unwrap();
}

/// The blocks of folders become those of files while the journal still has them.
#[test]
fn a_loss_of_power_puts_no_folder_over_a_file() {
    crate::time::UNIX_TIME.set(1_798_000_000);
    let folder = folder("journal-taken-back");
    for (number, (name, options, size)) in kinds().enumerate() {
        let made = empty(&folder, options, size);
        HOST_ROOM.set([1 << 18, 1 << 20][number % 2]);
        let disk = disk(made.clone());
        let mut fs = open_disk(&disk, false).unwrap();
        let block = fs.superblock.block_size();
        let new = |fs: &mut Ext2Fs, dir, name: &str, seed: u64, length: usize| {
            let ino = fs.create_node(dir, name, 0o100644, 0, 0, 0).unwrap();
            assert_eq!(crate::images::write(fs, ino, 0, &Random::new(seed).bytes(length)), length);
        };
        let gone = |fs: &mut Ext2Fs, dir, name: &str| {
            let ino = fs.lookup_in_dir(&fs.read_inode(dir).unwrap(), name).unwrap().unwrap();
            if fs.read_inode(ino).unwrap().is_dir() { fs.remove_directory_in(dir, name).unwrap() } else { fs.unlink_in_dir(dir, name).unwrap(); }
            fs.host_reclaim(ino);
        };
        // Little is free, so what a folder had is soon that of a file.
        let left = fs.statfs().free_blocks as usize - 160;
        let left = left - left / 60;
        for part in 0..left.div_ceil(60) {
            new(&mut fs, EXT2_ROOT_INO, &format!("filler {part}"), 0, (left - part * 60).min(60) * block);
        }
        let written = || disk.writes.lock().unwrap().len();
        // From when on, and until when, each file is there.
        let mut files = Vec::new();
        for round in 0..24 {
            let dir = fs.create_directory_in(EXT2_ROOT_INO, "folder", 0o755, 0, 0).unwrap();
            for index in 0..14 * block / 1024 {
                fs.link_in_dir(fs.resolve_path("/filler 0").unwrap(), dir, &format!("{index} {}", "x".repeat(240))).unwrap();
            }
            fs.device.write_back().unwrap();
            for index in 0..14 * block / 1024 {
                fs.unlink_in_dir(dir, &format!("{index} {}", "x".repeat(240))).unwrap();
            }
            gone(&mut fs, EXT2_ROOT_INO, "folder");
            fs.device.write_back().unwrap();
            new(&mut fs, EXT2_ROOT_INO, &format!("file {round}"), round, 60 * block);
            fs.sync().unwrap();
            files.push((written(), usize::MAX));
            if round > 0 {
                files[round as usize - 1].1 = written();
                gone(&mut fs, EXT2_ROOT_INO, &format!("file {}", round - 1));
            }
        }
        fs.host_unmount().unwrap();
        drop(fs);
        look_at_all(&folder, name, &made, &disk, each(900 + number), |ours, certain, what| {
            let fs = Ext2Fs::host_replay(Box::new(crate::images::disk(bytes(ours))), false).unwrap();
            for (round, (from, until)) in files.iter().enumerate() {
                match fs.resolve_path(&format!("/file {round}")).and_then(|ino| fs.read_inode(ino)) {
                    Ok(inode) if *from <= certain => {
                        assert!(fs.read_file_range(&inode, 0, usize::MAX).unwrap() == Random::new(round as u64).bytes(60 * block), "file {round} after {what}");
                    }
                    Err(error) if *from <= certain => assert!(certain >= *until, "file {round}: {error} after {what}"),
                    _ => {}
                }
            }
        });
        assert!(blocks_of_journal(&disk)[2] > 5, "{name}: {:?}", blocks_of_journal(&disk));
    }
    std::fs::remove_dir_all(folder).unwrap();
}

/// The disk takes no more writes from one of them on: the mount writes nothing that
/// would make it worse, and the next one finds it whole.
#[test]
fn a_disk_that_refuses_writes_is_whole() {
    crate::time::UNIX_TIME.set(1_798_000_000);
    let folder = folder("journal-refused");
    let (image, mut stopped) = (folder.join("image"), 0);
    for (number, (name, options, size)) in kinds().enumerate() {
        let made = empty(&folder, options, size);
        for case in 0..40 {
            let disk = disk(made.clone());
            HOST_ROOM.set([1 << 18, 1 << 20][case % 2]);
            let mut fs = open_disk(&disk, false).unwrap();
            // Now and then only one write is refused, and the second try is not.
            *disk.refuses.lock().unwrap() = Some((case * (3 + number), case % 4 == 0));
            use_all(&mut fs);
            let _ = fs.sync();
            use_all(&mut fs);
            let _ = fs.host_unmount();
            stopped += usize::from(fs.check_written().is_err());
            drop(fs);
            assert_recovers(&image, &bytes(&disk), &format!("{name}, case {case}"));
        }
    }
    assert!(stopped > 100, "only {stopped} mounts were stopped");
    std::fs::remove_dir_all(folder).unwrap();
}

/// A block that begins as one of the journal does is changed there, and is itself
/// again after a replay.
#[test]
fn a_block_that_looks_like_one_of_the_journal_is_escaped() {
    crate::time::UNIX_TIME.set(1_798_000_000);
    let folder = folder("journal-escaped");
    const MAGIC: [u8; 4] = [0xc0, 0x3b, 0x39, 0x98];
    let (name, _, _) = kinds().next().unwrap();
    for features in ["metadata_csum", "^metadata_csum,^64bit"] {
        let made = empty(&folder, &["-t", "ext4", "-b", "1024", "-g", "1024", "-N", "160", "-J", "size=1", "-O", features], "5M");
        let disk = disk(made);
        HOST_ROOM.set(1 << 20);
        let mut fs = open_disk(&disk, false).unwrap();
        // The inodes in use of the second group are those that these bits are for.
        let each = fs.superblock.s_inodes_per_group;
        let mut inos = std::collections::BTreeMap::new();
        for index in 0..150 {
            let name = format!("file {index}");
            match fs.create_node(EXT2_ROOT_INO, &name, 0o100644, 0, 0, 0) {
                Ok(ino) => _ = inos.insert(ino, name),
                Err(_) => break,
            }
        }
        for (ino, name) in inos.range(each + 1..=2 * each) {
            let bit = (ino - each - 1) as usize;
            if MAGIC.get(bit / 8).is_none_or(|byte| byte & 1 << (bit % 8) == 0) {
                fs.unlink_in_dir(EXT2_ROOT_INO, name).unwrap();
                fs.host_reclaim(*ino);
            }
        }
        fs.sync().unwrap();
        let home = fs.block_groups[1].bg_inode_bitmap as usize * 1024;
        let mut cut = bytes(&disk);
        assert_eq!(cut[home..home + 4], MAGIC);
        // Its place loses it, and a replay finds it in the journal.
        let map = cut[home..home + 1024].to_vec();
        let copy = [&[0; 4], &map[4..512]].concat();
        assert!(disk.writes.lock().unwrap().iter().any(|(_, sector)| *sector == copy), "{features}: it was not escaped");
        cut[home..home + 1024].fill(0xaa);
        let ours = assert_recovers(&folder.join("image"), &cut, name);
        assert!(bytes(&ours)[home..home + 1024] == map, "{features}");
    }
    std::fs::remove_dir_all(folder).unwrap();
}

/// The file with orphans, as Linux fills it (the documentation says how): each file
/// in it is ended, as e2fsck ends it, and damage of it lets nothing be written.
#[test]
fn a_mount_ends_the_files_of_the_orphan_file() {
    crate::time::UNIX_TIME.set(1_798_000_000);
    let folder = folder("journal-orphans");
    let image = folder.join("image");
    let path = image.to_str().unwrap();
    for (name, options, size) in kinds().filter(|(_, options, _)| !options.iter().any(|option| option.contains("^orphan_file"))) {
        let disk = disk(empty(&folder, options, size));
        let mut fs = open_disk(&disk, false).unwrap();
        let mut inos = Vec::new();
        for (index, name) in ["gone", "shorter", "kept"].into_iter().enumerate() {
            let ino = fs.create_node(EXT2_ROOT_INO, name, 0o100644, 0, 0, 0).unwrap();
            for part in 0..6 {
                fs.write_file_range(ino, part << 16, &[index as u8 + 1; 1 << 16]).unwrap();
            }
            inos.push(ino);
        }
        fs.host_unmount().unwrap();
        let (block, has_sums) = (fs.superblock.block_size(), { fs.superblock.s_feature_ro_compat } & 0x400 != 0);
        drop(fs);
        std::fs::write(&image, bytes(&disk)).unwrap();
        let word = |bytes: &[u8], at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
        let made = bytes(&disk);
        let own = word(&made, 1024 + 0x280);
        let said = e2fsprogs("debugfs", &["-R", &format!("bmap <{own}> 1"), path]).1;
        let place: usize = said.lines().find_map(|line| line.parse().ok()).unwrap();
        // debugfs gives the inodes and the superblock their checksums.
        let commands = ["unlink gone", &format!("sif <{}> links_count 0", inos[0]), &format!("sif <{}> size 70000", inos[1]), "feature orphan_present"];
        std::fs::write(folder.join("commands"), commands.join("\n") + "\n").unwrap();
        run("debugfs", &["-w", "-f", folder.join("commands").to_str().unwrap(), path]);
        let mut dirty = std::fs::read(&image).unwrap();
        let entries = &mut dirty[place * block..][..block];
        assert_eq!(word(entries, block - 8), 0x0b10_ca04);
        entries[12..16].copy_from_slice(&inos[0].to_le_bytes());
        entries[block - 16..block - 12].copy_from_slice(&inos[1].to_le_bytes());
        if has_sums {
            let seed = [&own.to_le_bytes()[..], &0u32.to_le_bytes(), &(place as u64).to_le_bytes()].concat();
            let generation = generation_of(path, own);
            let seed = [&seed[..4], &generation.to_le_bytes(), &seed[8..]].concat();
            let start = if word(&made, 1024 + 0x60) & 0x2000 != 0 { word(&made, 1024 + 0x270) } else { crc(!0, &made[1024 + 0x68..][..16]) };
            let sum = crc(crc(start, &seed), &entries[..block - 8]);
            entries[block - 4..].copy_from_slice(&sum.to_le_bytes());
        }
        let ours = assert_recovers(&image, &dirty, name);
        std::fs::write(&image, &dirty).unwrap();
        let (status, said) = e2fsprogs("e2fsck", &["-fy", path]);
        assert!(status <= 1 && !said.contains("orphan file is corrupt"), "{name}: {said}");
        let ended = of_disk(bytes(&ours));
        assert!(ended == of_disk(std::fs::read(&image).unwrap()) && ended.len() == 2, "{name}: {ended:?}");
        let fs = Ext2Fs::host_replay(Box::new(crate::images::disk(bytes(&ours))), false).unwrap();
        assert_eq!({ fs.superblock.s_feature_ro_compat } & 0x10000, 0);
        assert!(fs.read_file_range(&fs.read_inode(inos[1]).unwrap(), 0, usize::MAX).unwrap() == vec![2; 70000], "{name}");
        // The number of no inode, and, where that is told, a wrong checksum.
        for (at, byte) in [(block - 8, 0xff), (block - 13, 0x7f)] {
            let mut damaged = dirty.clone();
            damaged[place * block + at] ^= byte;
            let disk = crate::images::disk(damaged);
            let mut fs = open_disk(&disk, false).unwrap();
            fs.device.set_read_only(false);
            assert!(fs.is_read_only(), "{name}, {at}");
            let before = bytes(&disk);
            use_all(&mut fs);
            assert!(before == bytes(&disk));
        }
    }
    std::fs::remove_dir_all(folder).unwrap();
}

fn generation_of(path: &str, ino: u32) -> u32 {
    let said = e2fsprogs("debugfs", &["-R", &format!("stat <{ino}>"), path]).1;
    said.split("Generation:").nth(1).unwrap().split_whitespace().next().unwrap().parse().unwrap()
}

/// The checksum of ext4, bit by bit.
fn crc(start: u32, bytes: &[u8]) -> u32 {
    bytes.iter().fold(start, |sum, byte| (0..8).fold(sum ^ u32::from(*byte), |sum, _| sum >> 1 ^ if sum & 1 != 0 { 0x82f6_3b78 } else { 0 }))
}
