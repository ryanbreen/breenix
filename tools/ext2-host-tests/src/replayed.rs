//! Journals that are replayed: what is on the disk then is what e2fsck and
//! Linux make of the same disk, wherever the replay was cut off before.
use crate::ext2::{Access, Ext2Fs, EXT2_ROOT_INO};
use crate::ext4_images::{compare, open_disk, run, unfinished};
use crate::damage::{damage, Random};
use crate::images::{disk, use_all};
use crate::indexed::{check, e2fsprogs, folder, Disk};
use std::path::Path;

/// Whether the filesystem still says that its journal has something.
fn needs_replay(bytes: &[u8]) -> bool {
    bytes[1024 + 0x60] & 4 != 0
}

fn mount(bytes: Vec<u8>) -> (Ext2Fs, Disk) {
    crate::time::UNIX_TIME.set(1_798_000_000);
    let disk = disk(bytes);
    (open_disk(&disk, false).unwrap(), disk)
}

fn bytes(disk: &Disk) -> Vec<u8> {
    disk.bytes.lock().unwrap().clone()
}

/// Cut the disk off after each block of the replay, or each `step`th of them, and
/// mount it again: it is always the same in the end.
fn cut_off(dirty: &[u8], step: usize) {
    let (_, whole) = mount(dirty.to_vec());
    let (done, writes) = (bytes(&whole), whole.writes.lock().unwrap());
    assert!(writes.len() > 20, "nothing was replayed");
    let mut cut = dirty.to_vec();
    let mut number = 0;
    for (index, (to, sector)) in writes.iter().enumerate() {
        // A superblock is written whole, or not at all.
        let is_half = to % 1024 == 512 && index > 0 && writes[index - 1].0 + 512 == *to;
        number += usize::from(!is_half);
        if !is_half && number % step == 0 {
            let again = bytes(&mount(cut.clone()).1);
            let other: Vec<_> = (0..done.len()).filter(|at| again[*at] != done[*at]).collect();
            assert!(other.is_empty(), "cut off after {index} of {} sectors: {:x?} is {:x?}", writes.len(), &other[..other.len().min(9)],
                other.iter().take(9).map(|at| (again[*at], done[*at])).collect::<Vec<_>>());
        }
        cut[*to..to + sector.len()].copy_from_slice(sector);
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
        assert_eq!(fs.superblock.access(), Access::Read);
        drop(fs);
        // Past the superblock, which e2fsck gives its times, and the journal.
        let journal_from = e2fsprogs("debugfs", &["-R", "bmap <8> 0", image.to_str().unwrap()]).1;
        let journal_from: usize = journal_from.lines().find_map(|line| line.parse().ok()).unwrap();
        for block in (2..ours.len() / 1024).filter(|block| !(journal_from..journal_from + 1024 + 8).contains(block)) {
            assert!(ours[block * 1024..][..1024] == theirs[block * 1024..][..1024], "block {block}, {journal} {options:?}");
        }
        let (status, said) = check(&image, &ours);
        assert_eq!(status, 0, "{journal} {options:?}: {said}");
        cut_off(&dirty, 1);
    }
    std::fs::remove_dir_all(folder).unwrap();
}

/// A disk that takes no writes is read as it is with its journal, and one whose
/// journal is damaged before its end up to there: neither is changed.
#[test]
fn a_damaged_journal_stays_as_it_is() {
    let folder = folder("journal-damage");
    for (journal, options) in [FORMS[1], FORMS[4], FORMS[5]] {
        let [before, _, dirty] = unfinished(&folder, journal, options);
        // The first transaction, whose commit is there. Without checksums only
        // a tag that leads out of the disk tells.
        let start = [0xc03b_3998u32, 1, 1].map(u32::to_be_bytes).concat();
        let first = 1024 * dirty.chunks(1024).position(|block| block.starts_with(&start)).unwrap();
        let mut damaged = dirty.clone();
        damaged[first + 12] ^= 0x40;
        let (fs, disk) = mount(damaged.clone());
        assert!(fs.is_read_only() && fs.resolve_path("/old").is_ok());
        assert!(fs.resolve_path("/made/new").is_err());
        drop(fs);
        assert!(bytes(&disk) == damaged, "{journal} {options:?}");
        assert!(before != damaged);
    }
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

    // A list that comes back to itself is none.
    std::fs::write(&image, &made).unwrap();
    run("debugfs", &["-w", "-R", &format!("sif <{}> dtime {}", list[4], list[1]), image.to_str().unwrap()]);
    let (fs, disk) = mount(std::fs::read(&image).unwrap());
    assert_eq!({ fs.superblock.s_state } & 2, 2);
    drop(fs);
    assert_eq!(bytes(&disk)[1024 + 0xe8..][..4], [0; 4]);
    std::fs::write(&image, bytes(&disk)).unwrap();
    assert_eq!(e2fsprogs("e2fsck", &["-fy", image.to_str().unwrap()]).0, 1);
    std::fs::remove_dir_all(folder).unwrap();
}

/// Behind the filesystem, which no damage may lead to.
const BEHIND: usize = 64 << 10;

#[test]
fn ten_thousand_damaged_journals_stop_nothing() {
    let folder = folder("damaged-journals");
    // With and without checksums, and the list of orphans.
    let mut images: Vec<_> = [FORMS[0], FORMS[1], FORMS[2], FORMS[6]].into_iter().map(|(journal, options)| unfinished(&folder, journal, options)[2].clone()).collect();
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
        if let (Ok(mut fs), true) = (fs, index < ends.len()) {
            use_all(&mut fs);
        }
    }
    println!("{mounted} mounted, {written} written, and at most {most} bytes of memory asked for");
    assert!(most < 4 << 20);
    assert!(mounted > 5000 && written > 3000, "only {mounted} of the damaged disks were mounted, and {written} replayed");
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
        let is_ext3 = name.to_str().unwrap().contains("ext3");
        assert_eq!(fs.superblock.access(), if is_ext3 { Access::Write } else { Access::Read }, "{name:?}");
        drop(fs);
        let ours = bytes(&disk);
        assert!(!needs_replay(&ours), "{name:?}");
        if !is_ext3 {
            // Files without a name wait there for one who can remove them.
            std::fs::write(&image, &ours).unwrap();
            let (status, said) = e2fsprogs("e2fsck", &["-fp", image.to_str().unwrap()]);
            assert!(status <= 1, "{name:?}: {said}");
        }
        let (status, said) = check(&image, &if is_ext3 { ours } else { std::fs::read(&image).unwrap() });
        assert_eq!(status, 0, "{name:?}: {said}");
        if name.to_str().unwrap().ends_with("-3.img") {
            cut_off(&dirty, 9);
        }
        std::fs::remove_dir_all(&tree).unwrap();
    }
    println!("{} disks, {files} files", names.len());
    assert!(files > 100);
    std::fs::remove_dir_all(folder).unwrap();
}
