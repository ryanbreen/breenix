//! Disks of ext3 and ext4 as e2fsprogs makes them: everything on them is read
//! back equal, with what only the journal has, and damaged ones stop nothing.
use crate::damage::{damage, Random};
use crate::ext2::{dir::raw_entries, file::get_block_num, Access, Ext2Fs, EXT2_ROOT_INO};
use crate::images::{disk, use_all};
use crate::indexed::{check, e2fsprogs, folder, Disk};
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::Path;

pub fn run(program: &str, args: &[&str]) {
    let (status, said) = e2fsprogs(program, args);
    assert_eq!(status, 0, "{program} {args:?}: {said}");
}

/// Files of the sizes at which something changes, holes, many names, and links.
fn plant(tree: &Path) {
    let mut random = Random::new(4);
    std::fs::create_dir_all(tree.join("dir/below/it")).unwrap();
    for many in ["many", "more"] { std::fs::create_dir_all(tree.join(many)).unwrap(); }
    // In the inode, in the inode and an attribute behind it, and in blocks.
    for size in [0, 1, 59, 60, 61, 120, 159, 160, 161, 1023, 1024, 1025, 4096, 4097, 70_000, 1_500_000] {
        std::fs::write(tree.join(format!("size-{size}")), random.bytes(size)).unwrap();
    }
    // Every second block of any size, which takes a tree of some levels.
    let holes = std::fs::File::create(tree.join("holes")).unwrap();
    for index in 0..700 {
        holes.write_all_at(&random.bytes(4096), index * 8192 + 4096).unwrap();
    }

    // Behind the double indirect blocks of a disk with small ones.
    let far = std::fs::File::create(tree.join("far")).unwrap();
    far.write_all_at(b"near", 0).unwrap();
    far.write_all_at(b"far", 90_000_000).unwrap();
    for index in 0..1500 {
        std::fs::write(tree.join(format!("many/a name of a file, and its number is {index}")), "").unwrap();
        std::fs::write(tree.join(format!("more/the name of one file, its number is {index}")), "").unwrap();
    }
    for index in 0..4 {
        std::fs::write(tree.join(format!("dir/{index}")), format!("{index}\n")).unwrap();
    }
    for (name, target) in [("short", "dir/1".into()), ("59", "x".repeat(59)), ("60", "y".repeat(60)), ("long", "far/".repeat(100))] {
        std::os::unix::fs::symlink::<String, _>(target, tree.join(name)).unwrap();
    }
    std::fs::hard_link(tree.join("size-61"), tree.join("dir/below/same")).unwrap();
}

/// Two folders of as many blocks, each found by names that only it has.
fn look_up(fs: &Ext2Fs) {
    let root = fs.read_inode(EXT2_ROOT_INO).unwrap();
    let folders = ["many", "more"].map(|name| fs.read_inode(fs.lookup_in_dir(&root, name).unwrap().unwrap()).unwrap());
    assert_eq!(folders[0].size(), folders[1].size());
    for index in [0, 700, 1499] {
        let names = [format!("a name of a file, and its number is {index}"), format!("the name of one file, its number is {index}")];
        for (at, folder) in folders.iter().enumerate() {
            for (of, name) in names.iter().enumerate() {
                assert_eq!(fs.lookup_in_dir(folder, name).unwrap().is_some(), at == of, "{name}");
            }
        }
    }
}

/// Whether folder `ino` has what `tree` has, and no more. Gives the entries.
pub fn compare(fs: &Ext2Fs, ino: u32, tree: &Path, is_root: bool) -> usize {
    let records = fs.read_directory(&fs.read_inode(ino).unwrap()).unwrap();
    let mut names: Vec<(String, u32)> = raw_entries(&records)
        .map(|entry| entry.unwrap())
        .filter(|entry| entry.inode != 0)
        .map(|entry| (String::from_utf8(entry.name.to_vec()).unwrap(), entry.inode))
        .collect();
    for special in [".", ".."] {
        let at = names.iter().position(|(name, _)| name == special).unwrap_or_else(|| panic!("no {special} in {tree:?}"));
        names.remove(at);
    }
    names.retain(|(name, _)| !(is_root && name == "lost+found"));
    names.sort();
    let mut expected: Vec<_> = std::fs::read_dir(tree).unwrap().map(|entry| entry.unwrap().file_name().into_string().unwrap()).collect();
    expected.sort();
    assert_eq!(names.iter().map(|(name, _)| name).collect::<Vec<_>>(), expected.iter().collect::<Vec<_>>(), "{tree:?}");
    let mut count = names.len();
    for (name, ino) in names {
        let path = tree.join(&name);
        let (inode, meta) = (fs.read_inode(ino).unwrap(), std::fs::symlink_metadata(&path).unwrap());
        assert_eq!(u32::from(inode.i_mode), meta.mode(), "{path:?}");
        if meta.is_dir() {
            count += compare(fs, ino, &path, false);
        } else if meta.is_symlink() {
            assert_eq!(fs.read_symlink_bytes(ino).unwrap(), std::fs::read_link(&path).unwrap().as_os_str().as_encoded_bytes());
        } else {
            assert_eq!((inode.size(), u64::from(inode.i_links_count)), (meta.len(), meta.nlink()), "{path:?}");
            let file = std::fs::File::open(&path).unwrap();
            // In pieces that begin and end in the middle of blocks.
            let mut at = 0;
            while at < meta.len() {
                let mut piece = vec![0; (meta.len() - at).min(700_001) as usize];
                file.read_exact_at(&mut piece, at).unwrap();
                assert!(fs.read_file_range(&inode, at, piece.len()).unwrap() == piece, "{path:?} differs behind {at}");
                at += piece.len() as u64;
            }
            assert!(fs.read_file_range(&inode, at, 10).unwrap().is_empty());
        }
    }
    count
}

fn open(bytes: Vec<u8>, noload: bool) -> Result<Ext2Fs, &'static str> {
    open_disk(&disk(bytes), noload)
}

pub fn open_disk(disk: &Disk, noload: bool) -> Result<Ext2Fs, &'static str> {
    Ext2Fs::host_open(Box::new(disk.clone()), noload)
}

#[test]
fn what_e2fsprogs_writes_is_read_back_equal() {
    let folder = folder("ext4");
    let (tree, image) = (folder.join("tree"), folder.join("image"));
    plant(&tree);
    let (source, path) = (tree.to_str().unwrap(), image.to_str().unwrap());
    let mut formats = vec![
        ("ext4", "1024", "64M", vec![]),
        ("ext4", "2048", "64M", vec![]),
        ("ext4", "4096", "64M", vec![]),
        ("ext4", "1024", "64M", vec!["-O", "^metadata_csum"]),
        ("ext4", "4096", "64M", vec!["-O", "^metadata_csum,^64bit,^flex_bg,^extra_isize", "-I", "128"]),
        ("ext4", "1024", "64M", vec!["-O", "inline_data", "-I", "256"]),
        ("ext4", "4096", "64M", vec!["-O", "inline_data,^metadata_csum", "-I", "512"]),
        ("ext4", "4096", "64M", vec!["-O", "^extent,^64bit"]),
        ("ext4", "4096", "64M", vec!["-O", "metadata_csum_seed,mmp,large_dir,ea_inode"]),
        // Four times as many groups as one block has descriptors.
        ("ext4", "1024", "64M", vec!["-O", "meta_bg,^resize_inode,^flex_bg", "-g", "1024"]),
        ("ext4", "1024", "64M", vec!["-O", "meta_bg,^resize_inode,sparse_super2", "-g", "1024"]),
        ("ext3", "1024", "64M", vec![]),
        ("ext3", "4096", "64M", vec![]),
    ];
    for (kind, block, size, options) in &mut formats {
        let access = if options.iter().any(|option| option.contains("inline_data") || option.contains("mmp")) { Access::Read } else { Access::Write };
        let mut args = vec!["-q", "-F", "-t", *kind, "-b", *block, "-N", "4096", "-d", source];
        args.append(options);
        args.extend([path, *size]);
        run("mke2fs", &args);
        for has_index in [false, true] {
            if has_index {
                e2fsprogs("e2fsck", &["-fyD", path]);
            }
            let bytes = std::fs::read(&image).unwrap();
            let (status, said) = check(&image, &bytes);
            assert_eq!(status, 0, "{args:?}: {said}");
            let mut fs = open(bytes.clone(), false).unwrap_or_else(|error| panic!("{args:?}: {error}"));
            assert_eq!(fs.superblock.access(), access);
            if has_index && { fs.superblock.s_feature_ro_compat } & 0x400 != 0 {
                // Where Linux made the index, its root ends as a block of names does.
                let root = fs.read_inode(EXT2_ROOT_INO).unwrap();
                let many = fs.read_inode(fs.lookup_in_dir_bytes(&root, b"many").unwrap().unwrap()).unwrap();
                let first = get_block_num(fs.device.as_ref(), &many, &fs.superblock, 0).unwrap().unwrap();
                let end = (first as usize + 1) * fs.superblock.block_size();
                let mut bytes = bytes;
                bytes[end - 8..end - 4].copy_from_slice(b"\x0c\0\0\xde");
                fs = open(bytes, false).unwrap();
            }
            assert!(compare(&fs, EXT2_ROOT_INO, &tree, true) > 3000, "{args:?}");
            look_up(&fs);
            // The file with holes alone has 700.
            assert!(places_are_those_of_each_block(&fs, EXT2_ROOT_INO) > 700, "{args:?}");
        }
    }
    std::fs::remove_dir_all(folder).unwrap();
}

/// A block that was reserved for a file is no block with old data of others.
#[test]
fn what_was_reserved_reads_as_zeros() {
    let folder = folder("reserved");
    let (file, image) = (folder.join("file"), folder.join("image"));
    std::fs::write(&file, vec![0xee; 3 << 20]).unwrap();
    let path = image.to_str().unwrap();
    run("mke2fs", &["-q", "-F", "-t", "ext4", "-b", "4096", path, "16M"]);
    // All of it was once in use.
    run("debugfs", &["-w", "-R", &format!("write {} old", file.display()), path]);
    run("debugfs", &["-w", "-R", "rm old", path]);
    std::fs::write(&file, "new").unwrap();
    run("debugfs", &["-w", "-R", &format!("write {} new", file.display()), path]);
    run("debugfs", &["-w", "-R", "fallocate new 1 500", path]);
    run("debugfs", &["-w", "-R", "set_inode_field new size 2052096", path]);
    let fs = open(std::fs::read(&image).unwrap(), false).unwrap();
    let inode = fs.read_inode(fs.resolve_path("/new").unwrap()).unwrap();
    assert!(inode.i_blocks as u64 * 512 >= inode.size(), "nothing was reserved");
    let mut expected = vec![0; 2_052_096];
    expected[..3].copy_from_slice(b"new");
    assert!(fs.read_file_range(&inode, 0, usize::MAX).unwrap() == expected);
    let runs = fs.places(fs.resolve_path("/new").unwrap(), 0, usize::MAX).unwrap();
    let blocks = |flags| runs.iter().filter(|run| run.flags == flags).map(|run| run.length / 4096).sum::<u64>();
    assert_eq!((blocks(0), blocks(crate::fiemap::FIEMAP_EXTENT_UNWRITTEN)), (1, 500));
    std::fs::remove_dir_all(folder).unwrap();
}

#[test]
fn attributes_are_read_from_each_place_they_can_be_in() {
    let folder = folder("attributes");
    let (value, image) = (folder.join("value"), folder.join("image"));
    let path = image.to_str().unwrap();
    for (kind, options, largest) in [
        ("ext2", vec!["-I", "128"], 700),
        ("ext2", vec!["-I", "256"], 700),
        ("ext4", vec![], 700),
        ("ext4", vec!["-O", "inline_data"], 700),
        ("ext4", vec!["-O", "ea_inode"], 1024),
    ] {
        let mut args = vec!["-q", "-F", "-t", kind, "-b", "1024"];
        args.extend(options.iter());
        args.extend([path, "4M"]);
        run("mke2fs", &args);
        std::fs::write(&value, "content").unwrap();
        run("debugfs", &["-w", "-R", &format!("write {} file", value.display()), path]);
        let mut random = Random::new(8);
        let values: Vec<_> = [("user.a", 3), ("user.none", 0), ("trusted.b", 20), ("security.c", 70), ("user.large", largest)]
            .into_iter()
            .map(|(name, size)| (name, random.bytes(size)))
            .collect();
        for (name, bytes) in &values {
            std::fs::write(&value, bytes).unwrap();
            let (_, said) = e2fsprogs("debugfs", &["-w", "-R", &format!("ea_set -f {} /file {name}", value.display()), path]);
            assert_eq!(said.lines().count(), 1, "{kind} {options:?} {name}: {said}");
        }
        let fs = open(std::fs::read(&image).unwrap(), false).unwrap();
        let ino = fs.resolve_path("/file").unwrap();
        for (name, bytes) in &values {
            assert_eq!(fs.attribute(ino, name.as_bytes()).unwrap().as_ref(), Some(bytes), "{kind} {options:?} {name}");
        }
        assert_eq!(fs.attribute(ino, b"user.other").unwrap(), None);
        // Behind an inode of 128 bytes there is no room, and all of them are in a block.
        let place = fs.attribute_place(ino).unwrap().unwrap();
        let (at, length) = (place.physical.unwrap(), place.length);
        assert_eq!((at % 1024 == 0, length == 1024, place.flags == 0), [options.contains(&"128"); 3].into(), "{kind} {options:?}");
        assert!(at / 1024 > 1 && length <= 1024, "{kind} {options:?}: {place:?}");
        let names = fs.attributes(ino, &|name| !name.starts_with(b"trusted.")).unwrap();
        let mut names: Vec<_> = names.strip_suffix(b"\0").unwrap().split(|byte| *byte == 0).collect();
        names.sort();
        assert_eq!(names, [&b"security.c"[..], b"user.a", b"user.large", b"user.none"]);
    }
    std::fs::remove_dir_all(folder).unwrap();
}

/// A disk whose last changes, a folder and files, only the journal has: the
/// disk without them, with them, and with them in the journal.
pub fn unfinished(folder: &Path, journal: &str, options: &[&str]) -> [Vec<u8>; 3] {
    let (image, tree) = (folder.join("image"), folder.join("before"));
    let _ = std::fs::remove_dir_all(&tree);
    // Nothing of the disk before it.
    let _ = std::fs::remove_file(&image);
    std::fs::create_dir_all(&tree).unwrap();
    std::fs::write(tree.join("old"), vec![1; 9000]).unwrap();
    let path = image.to_str().unwrap();
    let mut args = vec!["-q", "-F", "-t", "ext4", "-b", "1024", "-J", "size=1", "-N", "64", "-d", tree.to_str().unwrap()];
    args.extend(options);
    args.extend([path, "3M"]);
    run("mke2fs", &args);
    let before = std::fs::read(&image).unwrap();
    // A file with the number that begins every block of a journal.
    let new = folder.join("new");
    std::fs::write(&new, [0xc03b_3998u32.to_be_bytes().to_vec(), vec![2; 5000]].concat()).unwrap();
    for command in ["mkdir made", &format!("write {} made/new", new.display()), "rm old"] {
        run("debugfs", &["-w", "-R", command, path]);
    }
    let after = std::fs::read(&image).unwrap();
    let mut changed: Vec<usize> = (0..before.len() / 1024).filter(|block| before[block * 1024..][..1024] != after[block * 1024..][..1024]).collect();
    assert!(changed.len() > 8);
    // Without the last transaction there is junk in no superblock.
    changed.rotate_right(1);
    let list = |blocks: &[usize]| blocks.iter().map(|block| block.to_string()).collect::<Vec<_>>().join(",");
    let content = |blocks: &[usize], file: &str| {
        let bytes: Vec<u8> = blocks.iter().flat_map(|block| after[block * 1024..][..1024].to_vec()).collect();
        std::fs::write(folder.join(file), bytes).unwrap();
        folder.join(file).display().to_string()
    };
    std::fs::write(&image, &before).unwrap();
    std::fs::write(folder.join("junk"), vec![0xaa; 2048]).unwrap();
    // Junk for two of the blocks; the rest of the content; and that of the first,
    // where the other is taken back. (debugfs writes the next transaction over
    // the end of one that takes back something, so that one is the last. What it
    // takes back in a journal with checksums, e2fsck finds damaged.)
    let has_sums = journal.contains("-c");
    let (first, rest) = changed.split_at(1);
    let free = after.len() / 1024 - 5;
    let commands = [
        format!("jo {journal}"),
        format!("jw -b {},{free} {}/junk", first[0], folder.display()),
        format!("jw -b {} {}", list(rest), content(rest, "two")),
        format!("jw -b {} {} {}", list(first), if has_sums { String::new() } else { format!("-r {free}") }, content(first, "one")),
        "jc".into(),
    ];
    std::fs::write(folder.join("commands"), commands.join("\n") + "\n").unwrap();
    let (_, said) = e2fsprogs("debugfs", &["-w", "-f", folder.join("commands").to_str().unwrap(), path]);
    assert!(said.lines().all(|line| line.starts_with("debugfs") || line.starts_with("Setting csum")), "{said}");
    let mut dirty = std::fs::read(&image).unwrap();
    if has_sums {
        return [before, after, dirty];
    }
    // Behind them comes the first once more, as a fourth that was not completed.
    let find = |kind, number| {
        let start = [0xc03b_3998u32, kind, number].map(u32::to_be_bytes).concat();
        1024 * dirty.chunks(1024).position(|block| block.starts_with(&start)).expect("a transaction is missing")
    };
    let (one, end) = (find(1, 1), find(2, 3) + 1024);
    assert!(dirty[end..end + 4096].iter().all(|byte| *byte == 0));
    dirty.copy_within(one..one + 3072, end);
    dirty[end + 11] = 4;
    [before, after, dirty]
}

#[test]
fn what_only_the_journal_has_is_read() {
    let folder = folder("journal");
    for (journal, options) in [
        ("", vec![]),
        ("-c -v 3", vec!["-O", "^metadata_csum"]),
        ("-c -v 3", vec![]),
        ("", vec!["-O", "^metadata_csum,^64bit"]),
        ("-c -v 3", vec!["-O", "^64bit,^extent"]),
    ] {
        let [before, after, dirty] = unfinished(&folder, journal, &options);
        // e2fsck's reading of the journal is the measure.
        let image = folder.join("replayed");
        std::fs::write(&image, &dirty).unwrap();
        let (status, said) = e2fsprogs("e2fsck", &["-fy", image.to_str().unwrap()]);
        assert!(status <= 1 && said.contains("recovering journal"), "{journal} {options:?}: {said}");
        let replayed = open(std::fs::read(&image).unwrap(), false).unwrap();
        let expected = open(after.clone(), false).unwrap();
        let fs = open(dirty.clone(), false).unwrap();
        let free = after.len() as u32 / 1024 - 5;
        for (fs, whose) in [(&replayed, "e2fsck's"), (&fs, "ours")] {
            for path in ["/made", "/made/new"] {
                let read = |fs: &Ext2Fs| fs.read_file_range(&fs.read_inode(fs.resolve_path(path).unwrap()).unwrap(), 0, usize::MAX).unwrap();
                assert!(read(fs) == read(&expected), "{path}, {whose}, {journal} {options:?}");
            }
            assert!(fs.resolve_path("/old").is_err(), "{whose}, {journal} {options:?}");
            let mut block = [0; 1024];
            fs.device.read_blocks(2 * u64::from(free), 2, &mut block).unwrap();
            let expected = if journal.is_empty() { &before[free as usize * 1024..][..1024] } else { &[0xaa; 1024] };
            assert_eq!(block[..], *expected, "{whose}, {journal} {options:?}");
        }
        assert!(!fs.is_read_only());
        // Without the journal it is as it was before.
        let fs = open(dirty, true).unwrap();
        assert!(fs.resolve_path("/old").is_ok() && fs.resolve_path("/made").is_err() && fs.is_read_only());
    }
    std::fs::remove_dir_all(folder).unwrap();
}

/// Where the numbers are that lead to others: the superblock, the groups, the
/// inodes, the folders, the blocks of extents, and the start of the journal.
fn places(bytes: &[u8]) -> Vec<std::ops::Range<usize>> {
    let fs = open(bytes.to_vec(), true).unwrap();
    let inodes = fs.block_groups[0].bg_inode_table as usize * 1024;
    let mut places = vec![1024..1024 + 0x180, 2048..2048 + 64, inodes..inodes + 14 * 256];
    for ino in (1..=64).filter_map(|ino| fs.read_inode(ino).ok().map(|inode| (ino, inode))).filter(|(_, inode)| inode.i_mode != 0) {
        let (ino, inode) = ino;
        let blocks = if ino == 8 { 0..60 } else if inode.is_dir() { 0..1 } else { 0..0 };
        for block in blocks {
            if let Ok(Some(block)) = get_block_num(fs.device.as_ref(), &inode, &fs.superblock, block) {
                places.push(block as usize * 1024..block as usize * 1024 + 128);
            }
        }
    }
    for block in 3..bytes.len() / 1024 {
        if bytes[block * 1024..][..2] == [0x0a, 0xf3] {
            places.push(block * 1024..block * 1024 + 128);
        }
    }
    places
}

#[test]
fn ten_thousand_damaged_disks_of_ext4_stop_nothing() {
    let folder = folder("damaged-ext4");
    let mut images = Vec::new();
    let tree = folder.join("tree");
    std::fs::create_dir_all(tree.join("dir/below")).unwrap();
    std::os::unix::fs::symlink("dir/below", tree.join("link")).unwrap();
    let holes = std::fs::File::create(tree.join("holes")).unwrap();
    for index in 0..120 {
        holes.write_all_at(&[7; 1024], index * 8192).unwrap();
    }
    for index in 0..9 {
        std::fs::write(tree.join(format!("dir/a file with some name {index}")), vec![index; 40 * index as usize]).unwrap();
    }
    let path = folder.join("image");
    for features in ["^metadata_csum", "^metadata_csum,inline_data", "metadata_csum"] {
        let args = ["-q", "-F", "-t", "ext4", "-O", features, "-I", "256", "-b", "1024", "-J", "size=1", "-N", "64", "-d", tree.to_str().unwrap(),
            path.to_str().unwrap(), "3M"];
        run("mke2fs", &args);
        images.push(std::fs::read(&path).unwrap());
    }
    images.push(unfinished(&folder, "", &["-O", "^metadata_csum"])[2].clone());
    images.push(unfinished(&folder, "-c -v 3", &["-O", "^metadata_csum"])[2].clone());
    let images: Vec<_> = images.into_iter().map(|bytes| (places(&bytes), bytes)).collect();
    assert!(images[0].0.len() > 10, "{:?}", images[0].0);
    let mut mounted = 0;
    for case in 0..10_000 {
        let mut random = Random::new(case);
        let (places, bytes) = &images[case as usize % images.len()];
        let mut bytes = bytes.clone();
        damage(&mut bytes, places, &mut random);
        if let Ok(mut fs) = open(bytes, case % 7 == 0) {
            mounted += 1;
            use_all(&mut fs);
        }
    }
    assert!(mounted > 5000, "only {mounted} of the damaged disks were mounted");
    std::fs::remove_dir_all(folder).unwrap();
}

/// Every block of every file of `fs` below `ino`, as its runs have it and as one look-up each does.
fn places_are_those_of_each_block(fs: &Ext2Fs, ino: u32) -> usize {
    let inode = fs.read_inode(ino).unwrap();
    let unit = fs.superblock.block_size() as u64;
    let mut runs = fs.places(ino, 0, usize::MAX).unwrap();
    if inode.is_dir() {
        let below: usize = raw_entries(&fs.read_directory(&inode).unwrap())
            .map(|entry| entry.unwrap())
            .filter(|entry| entry.inode != 0 && entry.name != b"." && entry.name != b"..")
            .map(|entry| places_are_those_of_each_block(fs, entry.inode))
            .sum();
        return below + runs.len();
    }
    if !inode.is_file() {
        return 0;
    }
    if runs.iter().any(|run| run.flags & crate::fiemap::FIEMAP_EXTENT_DATA_INLINE != 0) {
        assert_eq!((runs.len(), runs[0].logical, runs[0].length), (1, 0, inode.size()));
        let at = runs[0].physical.unwrap();
        let (mut sector, device) = (vec![0; fs.device.block_size()], fs.device.as_ref());
        device.read_block(at / sector.len() as u64, &mut sector).unwrap();
        let within = at as usize % sector.len();
        let few = (inode.size() as usize).min(60);
        assert_eq!(sector[within..][..few], fs.read_file_range(&inode, 0, few).unwrap());
        return 1;
    }
    let all = runs.len();
    for index in 0..inode.size().div_ceil(unit) {
        let expected = get_block_num(fs.device.as_ref(), &inode, &fs.superblock, index as u32).unwrap();
        let run = runs.iter().find(|run| (run.logical..run.logical + run.length).contains(&(index * unit)));
        assert_eq!(run.map(|run| (run.physical.unwrap() + index * unit - run.logical) / unit), expected.map(u64::from), "{ino}: {index}");
    }
    // From the middle of a run on, and no more runs than are asked for.
    if let Some(long) = runs.iter().position(|run| run.length > unit) {
        let mut rest = runs.split_off(long);
        rest[0] = crate::fiemap::FileExtent {
            logical: rest[0].logical + unit, physical: rest[0].physical.map(|at| at + unit), length: rest[0].length - unit, flags: rest[0].flags,
        };
        rest.truncate(3);
        // Nothing of a file without extents is looked for behind its last byte.
        let within = (rest[0].logical + 5).min(inode.size() - 1);
        assert_eq!(fs.places(ino, within, 3).unwrap(), rest);
    }
    all
}
