//! Journals that are replayed: what is on the disk then is what e2fsck and
//! Linux make of the same disk, wherever the replay was cut off before.
use crate::ext2::{Access, Ext2Fs, EXT2_ROOT_INO};
use crate::ext4_images::{compare, open_disk, run, unfinished};
use crate::damage::{damage, Random};
use crate::images::{disk, disk as disk_of, use_all};
use crate::indexed::{check, e2fsprogs, folder, Disk};
use std::path::Path;

/// Whether the filesystem still says that its journal has something.
fn needs_replay(bytes: &[u8]) -> bool {
    bytes[1024 + 0x60] & 4 != 0
}

/// The replay alone: the mount does not begin to write.
fn mount(bytes: Vec<u8>) -> (Ext2Fs, Disk) {
    crate::time::UNIX_TIME.set(1_798_000_000);
    let disk = disk(bytes);
    let fs = Ext2Fs::host_replay(Box::new(disk.clone()), false).unwrap();
    if fs.device.has_log() {
        fs.device.set_read_only(true);
    }
    (fs, disk)
}

fn bytes(disk: &Disk) -> Vec<u8> {
    disk.bytes.lock().unwrap().clone()
}

/// Cut the disk off after each sector of the replay, or each `step`th of them, and
/// mount it again: it is always the same in the end. A disk can also have any of
/// the sectors since the last flush, and not the others.
fn cut_off(dirty: &[u8], step: usize) {
    let (fs, whole) = mount(dirty.to_vec());
    let is_ours = fs.device.has_log();
    let (done, writes, flushes) = (bytes(&whole), whole.writes.lock().unwrap(), whole.flushes.lock().unwrap());
    assert!(writes.len() > 20, "nothing was replayed");
    // How often a journal was begun differs.
    let own = if is_ours { journal_in(dirty) } else { 0..0 };
    let is_same = |cut: Vec<u8>, what: &str| {
        let again = bytes(&mount(cut).1);
        let other: Vec<_> = (0..done.len()).filter(|at| again[*at] != done[*at] && !own.contains(at)).collect();
        assert!(other.is_empty(), "cut off after {what} of {} sectors: {:x?} is {:x?}", writes.len(), &other[..other.len().min(9)],
            other.iter().take(9).map(|at| (again[*at], done[*at])).collect::<Vec<_>>());
    };
    let write = |disk: &mut [u8], (to, sector): &(usize, Vec<u8>)| disk[*to..to + sector.len()].copy_from_slice(sector);
    let mut cut = dirty.to_vec();
    for (index, sector) in writes.iter().enumerate() {
        if index % step == 0 {
            is_same(cut.clone(), &format!("{index}"));
        }
        write(&mut cut, sector);
    }
    let (mut flushed, mut from, mut random) = (dirty.to_vec(), 0, Random::new(writes.len() as u64));
    for end in flushes.iter().copied().chain([writes.len()]) {
        for part in 0..(12 / step).max(2) * usize::from(end > from) {
            let mut cut = flushed.clone();
            writes[from..end].iter().filter(|_| random.below(2) == 0).for_each(|sector| write(&mut cut, sector));
            is_same(cut, &format!("part {part} of {from} to {end}"));
        }
        writes[from..end].iter().for_each(|sector| write(&mut flushed, sector));
        from = end;
    }
}

/// Every form of a journal that debugfs writes. A journal with checksums belongs
/// to a filesystem with them, except where Linux is told otherwise.
const FORMS: [(&str, &[&str]); 7] = [
    ("", &[]),
    ("", &["-O", "^metadata_csum,^64bit"]),
    ("", &["-O", "^metadata_csum"]),
    ("-c -v 2", &[]),
    ("-c -v 2", &["-O", "^64bit"]),
    ("-c -v 3", &[]),
    ("-c -v 3", &["-O", "^64bit,^extent"]),
];

#[test]
fn a_replay_leaves_what_e2fsck_does() {
    let folder = folder("replayed");
    let image = folder.join("replayed");
    for (journal, options) in FORMS {
        let [_, _, dirty] = unfinished(&folder, journal, options);
        assert!(needs_replay(&dirty));
        std::fs::write(&image, &dirty).unwrap();
        // It wants to replay the journal first, and may not.
        let (status, said) = e2fsprogs("e2fsck", &["-fy", image.to_str().unwrap()]);
        assert!(status <= 1 && said.contains("recovering journal"), "{journal} {options:?}: {said}");
        let theirs = std::fs::read(&image).unwrap();
        let (fs, disk) = mount(dirty.clone());
        let ours = bytes(&disk);
        assert!(!needs_replay(&ours));
        assert_eq!(fs.superblock.access(), Access::Write);
        drop(fs);
        // Past the superblock, which e2fsck gives its times, and the journal.
        let own = journal_of(&image);
        for block in (2..ours.len() / 1024).filter(|block| !own.contains(block)) {
            assert!(ours[block * 1024..][..1024] == theirs[block * 1024..][..1024], "block {block}, {journal} {options:?}");
        }
        let (status, said) = check(&image, &ours);
        assert_eq!(status, 0, "{journal} {options:?}: {said}");
        cut_off(&dirty, 1);
    }
    std::fs::remove_dir_all(folder).unwrap();
}

/// The bytes of a journal that is in one piece.
fn journal_in(bytes: &[u8]) -> std::ops::Range<usize> {
    let size = 1024 << bytes[1024 + 0x18];
    let is_superblock = |block: &[u8]| block.starts_with(&[0xc0, 0x3b, 0x39, 0x98, 0, 0, 0, 4]);
    let first = bytes.chunks(size).position(is_superblock).expect("there is no journal");
    let length = u32::from_be_bytes(bytes[first * size + 0x10..][..4].try_into().unwrap()) as usize;
    first * size..(first + length) * size
}

/// The blocks of the journal of `image`, a disk of `unfinished`.
fn journal_of(image: &Path) -> std::ops::Range<usize> {
    let said = e2fsprogs("debugfs", &["-R", "bmap <8> 0", image.to_str().unwrap()]).1;
    let first: usize = said.lines().find_map(|line| line.parse().ok()).unwrap();
    first..first + 1024 + 8
}

/// Where the block of kind `kind` of transaction `number` of the journal is.
fn block_of(bytes: &[u8], kind: u32, number: u32) -> usize {
    let start = [0xc03b_3998u32, kind, number].map(u32::to_be_bytes).concat();
    1024 * bytes.chunks(1024).position(|block| block.starts_with(&start)).expect("a block of the journal is missing")
}

/// It is read as it is with its journal and is as it was, whoever asks for what.
fn stays(damaged: Vec<u8>, what: &str) -> Ext2Fs {
    let (mut fs, disk) = mount(damaged.clone());
    fs.device.set_read_only(false);
    assert!(fs.is_read_only(), "{what}");
    use_all(&mut fs);
    let _ = fs.sync();
    assert!(bytes(&disk) == damaged, "{what}");
    fs
}

/// What ext3 has, so that this driver writes it.
const EXT3: &[&str] = &["-O", "^metadata_csum,^64bit,^extent,^flex_bg,^huge_file,^uninit_bg,^dir_nlink,^extra_isize"];

/// A journal is damaged where something that belongs there does not hold, or
/// where something newer lies behind its end. A replay of the part before that
/// would leave a disk that never was.
#[test]
fn a_damaged_journal_stays_as_it_is() {
    let folder = folder("journal-damage");
    for (journal, options) in [FORMS[1], ("", EXT3), FORMS[4], FORMS[5]] {
        let [.., dirty] = unfinished(&folder, journal, options);
        let what = |what: &str| format!("{what}, {journal} {options:?}");
        // The first transaction, whose commit is there. Without checksums only
        // a tag that leads out of the disk tells.
        let mut damaged = dirty.clone();
        damaged[block_of(&dirty, 1, 1) + 12] ^= 0x40;
        let fs = stays(damaged, &what("a tag"));
        assert!(fs.resolve_path("/old").is_ok() && fs.resolve_path("/made/new").is_err());
        // Its commit is no commit any more, and what comes next is.
        let mut damaged = dirty.clone();
        damaged[block_of(&dirty, 2, 1)] = 0;
        assert!(stays(damaged, &what("a commit")).resolve_path("/old").is_ok());
        // The same as far away as it can be, and in a disk that has it alone.
        let second = block_of(&dirty, 2, 2);
        let mut damaged = dirty.clone();
        damaged.copy_within(second..second + 1024, block_of(&dirty, 1, 1) + 1000 * 1024);
        for at in [block_of(&dirty, 2, 1), block_of(&dirty, 1, 2), second] {
            damaged[at] = 0;
        }
        stays(damaged, &what("a commit far away"));
        // The last one is none: this is what a loss of power leaves.
        let mut cut = dirty.clone();
        cut[block_of(&dirty, 2, 3)..][..1024].fill(0);
        if journal.is_empty() {
            // Behind it is the beginning of one more.
            stays(cut.clone(), &what("a commit before another transaction"));
            cut[block_of(&dirty, 1, 4)] = 0;
        }
        let (_, disk) = mount(cut);
        assert!(!needs_replay(&bytes(&disk)), "{}", what("no last commit"));
        if journal.is_empty() {
            // What it takes back is no number of a block, or no whole number.
            for (at, byte) in [(16, 0x40), (15, 1), (14, 0x40)] {
                let mut damaged = dirty.clone();
                damaged[block_of(&dirty, 5, 3) + at] ^= byte;
                stays(damaged, &what("a revocation"));
            }
        } else {
            let mut damaged = dirty.clone();
            damaged[block_of(&dirty, 2, 3) + 0x33] ^= 1;
            stays(damaged, &what("the last commit"));
        }
        // Whoever else can have it mounted may be the one who writes it.
        if !options.is_empty() && options[1].starts_with("^metadata_csum") {
            let mut guarded = dirty.clone();
            guarded[1024 + 0x61] |= 1;
            let fs = stays(guarded, &what("a guard"));
            assert!(fs.resolve_path("/old").is_err() && fs.resolve_path("/made/new").is_ok());
        }
        // Without its journal nothing is written either.
        let disk = crate::images::disk(dirty.clone());
        let fs = open_disk(&disk, true).unwrap();
        fs.device.set_read_only(false);
        assert!(fs.is_read_only() && bytes(&disk) == dirty);
    }
    std::fs::remove_dir_all(folder).unwrap();
}

/// A commit far behind the damage: more blocks than any part of the journal that
/// one could look at instead of all of it.
#[test]
fn a_large_journal_is_read_to_its_end() {
    let folder = folder("journal-large");
    let (image, junk) = (folder.join("image"), folder.join("junk"));
    let path = image.to_str().unwrap();
    run("mke2fs", &["-q", "-F", "-t", "ext3", "-b", "1024", "-J", "size=24", path, "64M"]);
    std::fs::write(&junk, vec![0xaa; 1024]).unwrap();
    let write = format!("jw -b 40000 {}", junk.display());
    std::fs::write(folder.join("commands"), ["jo", &write, &write, "jc"].join("\n") + "\n").unwrap();
    run("debugfs", &["-w", "-f", folder.join("commands").to_str().unwrap(), path]);
    let dirty = std::fs::read(&image).unwrap();
    let mut damaged = dirty.clone();
    let second = block_of(&dirty, 2, 2);
    damaged.copy_within(second..second + 1024, second + 20_000 * 1024);
    for at in [block_of(&dirty, 2, 1), block_of(&dirty, 1, 2), second] {
        damaged[at] = 0;
    }
    stays(damaged.clone(), "a commit 20,000 blocks away");
    damaged[second + 20_000 * 1024] = 0;
    assert!(!needs_replay(&bytes(&mount(damaged).1)));
    std::fs::remove_dir_all(folder).unwrap();
}

/// A disk of ext3 with files that are to be ended: the numbers of the list.
fn with_orphans(folder: &Path) -> (Vec<u8>, [u32; 5]) {
    let (tree, image) = (folder.join("orphans"), folder.join("image"));
    std::fs::create_dir_all(tree.join("folder")).unwrap();
    std::fs::write(tree.join("large"), vec![3; 700_000]).unwrap();
    std::fs::write(tree.join("longer"), vec![4; 500_000]).unwrap();
    std::fs::write(tree.join("small"), "5").unwrap();
    std::fs::write(tree.join("kept"), vec![6; 5000]).unwrap();
    std::os::unix::fs::symlink("to/".repeat(50), tree.join("link")).unwrap();
    let path = image.to_str().unwrap();
    run("mke2fs", &["-q", "-F", "-t", "ext3", "-b", "1024", "-J", "size=1", "-N", "64", "-d", tree.to_str().unwrap(), path, "4M"]);
    let fs = open_disk(&disk(std::fs::read(&image).unwrap()), false).unwrap();
    let (names, root) = (["large", "folder", "longer", "link", "small"], fs.read_inode(EXT2_ROOT_INO).unwrap());
    let list = names.map(|name| fs.lookup_in_dir(&root, name).unwrap().unwrap());
    let mut commands = vec![format!("ssv last_orphan {}", list[0]), format!("sif <{}> size 100000", list[2]), "sif <2> links_count 3".into()];
    for (index, ino) in list.into_iter().enumerate() {
        commands.push(format!("sif <{ino}> dtime {}", list.get(index + 1).unwrap_or(&0)));
        if index != 2 {
            commands.push(format!("unlink {}", names[index]));
            commands.push(format!("sif <{ino}> links_count 0"));
        }
    }
    std::fs::write(folder.join("commands"), commands.join("\n") + "\n").unwrap();
    let (_, said) = e2fsprogs("debugfs", &["-w", "-f", folder.join("commands").to_str().unwrap(), path]);
    assert!(said.lines().all(|line| line.starts_with("debugfs")), "{said}");
    (std::fs::read(&image).unwrap(), list)
}

#[test]
fn a_mount_ends_the_files_of_the_list() {
    let folder = folder("orphans");
    let image = folder.join("ended");
    let (made, list) = with_orphans(&folder);
    let (fs, disk) = mount(made.clone());
    let longer = fs.read_inode(list[2]).unwrap();
    assert!(fs.read_file_range(&longer, 0, usize::MAX).unwrap() == vec![4; 100_000]);
    assert!(fs.resolve_path("/kept").is_ok());
    // Its data, and one block of numbers.
    assert_eq!({ longer.i_blocks }, 2 * (98 + 1));
    drop(fs);
    let (status, said) = check(&image, &bytes(&disk));
    assert_eq!(status, 0, "{said}");
    cut_off(&made, 1);

    // A list that comes back to itself is none, and so is one whose third inode
    // cannot be, or names a block twice. It stays for e2fsck.
    for damage in [
        format!("sif <{}> dtime {}", list[4], list[1]), format!("sif <{}> mode 0", list[2]), format!("sif <{}> block[1] {}", list[2], { longer.i_block }[0]),
    ] {
        std::fs::write(&image, &made).unwrap();
        run("debugfs", &["-w", "-R", &damage, image.to_str().unwrap()]);
        let damaged = std::fs::read(&image).unwrap();
        let (fs, disk) = mount(damaged.clone());
        fs.device.set_read_only(false);
        assert!(fs.is_read_only(), "{damage}");
        assert!(bytes(&disk) == damaged, "{damage}");
        assert_eq!(e2fsprogs("e2fsck", &["-fy", image.to_str().unwrap()]).0, 1, "{damage}");
        assert_eq!(e2fsprogs("e2fsck", &["-fn", image.to_str().unwrap()]).0, 0, "{damage}");
    }
    // Without the journal there is no list either.
    let disk = crate::images::disk(made.clone());
    assert!(open_disk(&disk, true).unwrap().is_read_only() && bytes(&disk) == made);
    std::fs::remove_dir_all(folder).unwrap();
}

/// Behind the filesystem, which no damage may lead to.
const BEHIND: usize = 64 << 10;

#[test]
fn ten_thousand_damaged_journals_stop_nothing() {
    let folder = folder("damaged-journals");
    // With and without checksums, and the list of orphans.
    let forms = [FORMS[0], FORMS[1], FORMS[2], FORMS[3], FORMS[4], FORMS[5], FORMS[6]];
    let mut journals = Vec::new();
    let mut images: Vec<_> = forms.into_iter().map(|(journal, options)| {
        let [.., dirty] = unfinished(&folder, journal, options);
        journals.push(journal_of(&folder.join("image")));
        dirty
    }).collect();
    // With checksums, what is left behind a replay is that of all of it, or of all
    // but the last transaction, whose commit can be gone.
    let outside = |bytes: &[u8], own: &std::ops::Range<usize>| [&bytes[2048..own.start * 1024], &bytes[own.end * 1024..]].concat();
    let whole: Vec<Vec<Vec<u8>>> = images.iter().zip(forms).zip(&journals).map(|((image, (journal, _)), own)| {
        if journal.is_empty() {
            return Vec::new();
        }
        assert!(own.contains(&(block_of(image, 1, 1) / 1024)));
        let mut cut = image.clone();
        cut[block_of(image, 2, 3)] = 0;
        [image.clone(), cut].map(|bytes_of| outside(&bytes(&mount(bytes_of).1), own)).to_vec()
    }).collect();
    let ends: Vec<_> = images.iter().map(|bytes| bytes.len()).collect();
    images.push(with_orphans(&folder).0);
    let places: Vec<Vec<_>> = images.iter().enumerate().map(|(index, bytes)| {
        if index == ends.len() {
            // The number of the first, and the inodes.
            let table = 1024 * u32::from_le_bytes(bytes[2048 + 8..2048 + 12].try_into().unwrap()) as usize;
            return vec![1024 + 0xe8..1024 + 0xec, table + 10 * 256..table + 20 * 256];
        }
        (0..bytes.len()).step_by(1024).filter(|at| bytes[*at..].starts_with(&[0xc0, 0x3b, 0x39, 0x98])).map(|at| at..at + 96).collect()
    }).collect();
    assert!(places[0].len() > 6, "{:?}", places[0]);
    let (mut mounted, mut written, mut most) = (0, 0, 0);
    for case in 0..10_000 {
        let mut random = Random::new(case);
        let index = case as usize % images.len();
        let mut bytes = images[index].clone();
        damage(&mut bytes, &places[index], &mut random);
        let end = bytes.len();
        let damaged = bytes.clone();
        bytes.resize(end + BEHIND, 0xee);
        crate::time::UNIX_TIME.set(1_798_000_000);
        let disk = disk(bytes);
        let (fs, asked) = crate::fail_alloc::bytes_asked(|| open_disk(&disk, false));
        // Of these the disk's record of the writes has some.
        most = most.max(asked);
        mounted += usize::from(fs.is_ok());
        let writes = disk.writes.lock().unwrap().len();
        written += usize::from(writes > 0);
        // A replay writes no block twice but the two superblocks, and an end of
        // orphans each table and bitmap once for so many blocks.
        assert!(writes <= 2 * end / 512, "case {case}: {writes} sectors");
        assert!(disk.bytes.lock().unwrap()[end..].iter().all(|byte| *byte == 0xee), "case {case}");
        // One that says that it has no checksums is another one.
        let features = |bytes: &[u8]| bytes[journals[index].start * 1024 + 0x28..][..4].to_vec();
        let has_sums = index < journals.len() && !whole[index].is_empty() && features(&images[index]) == features(&damaged);
        if let (Some(whole), true) = (whole.get(index).filter(|_| has_sums), writes > 0) {
            let now = outside(&disk.bytes.lock().unwrap()[..end], &journals[index]);
            // Some damage is outside of the journal.
            let [was, hit] = [&images[index], &damaged].map(|bytes| outside(bytes, &journals[index]));
            let is_one = |whole: &Vec<u8>| (0..now.len()).all(|at| now[at] == whole[at] || now[at] == hit[at] && hit[at] != was[at]);
            assert!(whole.iter().any(is_one), "case {case} is no state that the disk was in");
        }
        if let (Ok(mut fs), true) = (fs, index < ends.len()) {
            use_all(&mut fs);
        }
    }
    println!("{mounted} mounted, {written} written, and at most {most} bytes of memory asked for");
    assert!(most < 4 << 20);
    assert!(mounted > 5000 && written > 2000, "only {mounted} of the damaged disks were mounted, and {written} replayed");
    std::fs::remove_dir_all(folder).unwrap();
}

/// The disks of ../linux/journals.py, from the folder that this variable names:
/// `EXT4_JOURNALS=FOLDER cargo test linux_journals -- --ignored`.
#[test]
#[ignore = "reads disks that a Linux wrote"]
fn linux_journals() {
    let from = std::env::var("EXT4_JOURNALS").expect("the folder with the disks");
    let folder = folder("linux-journals");
    let (image, tree) = (folder.join("image"), folder.join("tree"));
    let mut names: Vec<_> = std::fs::read_dir(&from).unwrap().map(|entry| entry.unwrap().path()).filter(|path| path.extension().is_some_and(|end| end == "img")).collect();
    names.sort();
    let mut files = 0;
    for name in names.iter().filter(|name| name.with_extension("tar").exists()) {
        std::fs::create_dir_all(&tree).unwrap();
        run("tar", &["-xpf", name.with_extension("tar").to_str().unwrap(), "-C", tree.to_str().unwrap()]);
        let dirty = std::fs::read(name).unwrap();
        assert!(needs_replay(&dirty), "{name:?}");
        let (fs, disk) = mount(dirty.clone());
        files += compare(&fs, EXT2_ROOT_INO, Path::new(&tree), true);
        assert_eq!(fs.superblock.access(), Access::Write, "{name:?}");
        drop(fs);
        let ours = bytes(&disk);
        assert!(!needs_replay(&ours), "{name:?}");
        let (status, said) = check(&image, &ours);
        assert_eq!(status, 0, "{name:?}: {said}");
        // And it is written after that.
        let disk = disk_of(std::fs::read(&image).unwrap());
        let mut both = crate::written::Both::new(&disk, tree.clone(), files as u64).with_all();
        for _ in 0..200 {
            both.step();
        }
        both.fs.host_unmount().unwrap();
        crate::written::assert_clean(&folder, &disk, name.to_str().unwrap());
        compare(&both.fs, EXT2_ROOT_INO, &tree, true);
        drop(both);
        if name.to_str().unwrap().ends_with("-3.img") {
            cut_off(&dirty, 9);
        }
        std::fs::remove_dir_all(&tree).unwrap();
    }
    println!("{} disks, {files} files", names.len());
    assert!(files > 100);
    std::fs::remove_dir_all(folder).unwrap();
}
