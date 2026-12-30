//! Disks of e2fsprogs' own making: a long mix of changes that its checker finds
//! nothing wrong with, and damage that no operation may stop the kernel over.
use crate::damage::{damage, Random};
use crate::ext2::{dir::raw_entries, Access, Ext2BlockGroupDesc, Ext2Fs, Ext2Superblock, EXT2_ROOT_INO};
use crate::ext2::write::Preallocation;
use crate::indexed::{e2fsprogs, folder, Disk};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

/// A mount asks these before it reads anything else (`Ext2Fs::mount`).
pub fn mount(disk: &Disk) -> Option<Ext2Fs> {
    let superblock = Ext2Superblock::read_from(disk).ok()?;
    let length = disk.bytes.lock().unwrap().len() as u64;
    if superblock.access() == Access::None || u64::from(superblock.s_blocks_count) * superblock.block_size() as u64 > length {
        return None;
    }
    let groups = Ext2BlockGroupDesc::read_table(disk, &superblock).ok()?;
    Some(Ext2Fs::host_new(Box::new(disk.clone()), superblock, groups))
}

pub fn disk(bytes: Vec<u8>) -> Disk {
    let mut disk = Disk::default();
    disk.bytes = Arc::new(Mutex::new(bytes));
    disk
}

pub fn resize(fs: &mut Ext2Fs, ino: u32, size: u64) -> Result<(), &'static str> {
    match fs.begin_resize_file_as(ino, size, false)? {
        Some(ticket) => fs.finish_host_shrink(ticket),
        None => Ok(()),
    }
}

fn unlink(fs: &mut Ext2Fs, dir: u32, name: &str) -> Result<(), &'static str> {
    let inode = fs.read_inode(dir)?;
    let ino = fs.lookup_in_dir(&inode, name)?.ok_or("File not found")?;
    fs.unlink_in_dir(dir, name)?;
    if fs.read_inode(ino)?.i_links_count == 0 {
        fs.host_reclaim(ino);
    }
    Ok(())
}

/// The bytes that a write stores before the disk is full, as the adapter
/// counts them: one that fails is made again block by block.
pub fn write(fs: &mut Ext2Fs, ino: u32, at: usize, bytes: &[u8]) -> usize {
    let mut done = fs.write_file_range(ino, at as u64, bytes).unwrap_or(0);
    let block = fs.superblock.block_size();
    while done < bytes.len() {
        let count = (block - (at + done) % block).min(bytes.len() - done);
        match fs.write_file_range(ino, (at + done) as u64, &bytes[done..done + count]) {
            Ok(written) => done += written,
            Err(error) => {
                assert_eq!(error, "No free blocks available");
                break;
            }
        }
    }
    done
}

/// A tree with small and large files, a link, a hole, attributes, and a folder
/// with an index, on inodes of `inode` bytes.
fn image(folder: &Path, block: &str, inode: &str, size: &str) -> Vec<u8> {
    image_of(folder, &["-t", "ext2", "-b", block, "-I", inode, "-N", "128"], size)
}

pub fn image_of(folder: &Path, kind: &[&str], size: &str) -> Vec<u8> {
    let (tree, image) = (folder.join("tree"), folder.join("image"));
    std::fs::create_dir_all(tree.join("dir/below")).unwrap();
    std::fs::write(tree.join("small"), "small\n").unwrap();
    std::fs::write(tree.join("large"), Random::new(1).bytes(400_000)).unwrap();
    std::fs::write(tree.join("dir/below/file"), vec![7; 5000]).unwrap();
    std::fs::write(tree.join("shares"), "attributes\n").unwrap();
    for i in 0..60 {
        std::fs::write(tree.join(format!("dir/a file with a longer name, number {i}")), "").unwrap();
    }
    let link = |target: &str, name: &str| {
        let _ = std::fs::remove_file(tree.join(name));
        std::os::unix::fs::symlink(target, tree.join(name)).unwrap();
    };
    link("small", "link");
    link(&"long/".repeat(30), "long-link");
    let (tree, path) = (tree.to_str().unwrap(), image.to_str().unwrap());
    // The same disk each time, so that a case of the damage below is one too.
    let same = "7d1f8a52-3c64-4b0e-9a17-5e2c90b4d6f3";
    let seed = format!("hash_seed={same}");
    let (status, said) = e2fsprogs("mke2fs", &[&["-q", "-F", "-U", same, "-E", &seed], kind, &["-d", tree, path, size]].concat());
    assert_eq!(status, 0, "{said}");
    e2fsprogs("e2fsck", &["-fyD", path]);
    // A block of attributes that belongs to two files, as e2fsprogs writes one.
    let value = folder.join("value");
    std::fs::write(&value, "v".repeat(300)).unwrap();
    let set = format!("ea_set -f {} /shares user.long", value.display());
    let (_, said) = e2fsprogs("debugfs", &["-w", "-R", &set, path]);
    assert_eq!(said.lines().count(), 1, "{said}");
    std::fs::read(&image).unwrap()
}

#[test]
fn a_long_mix_of_changes_leaves_nothing_for_e2fsck() {
    crate::time::UNIX_TIME.set(1_798_000_000);
    let folder = folder("mix");
    for (seed, (block, inode)) in [("1024", "128"), ("1024", "256"), ("4096", "256"), ("2048", "512")].into_iter().enumerate() {
        let disk = disk(image(&folder, block, inode, "3M"));
        mix(&folder, &disk, seed, inode == "256", &format!("{block} {inode}"));
    }
    std::fs::remove_dir_all(folder).unwrap();
}

/// The changes, and the check. `/shares` has a block of attributes if it is `shared`.
pub fn mix(folder: &Path, disk: &Disk, seed: usize, shared: bool, kind: &str) {
    {
        // Little room for what is held back, and much.
        let has_journal = Ext2Superblock::read_from(disk).unwrap().has_journal();
        let mut fs = if has_journal {
            crate::ext2::HOST_ROOM.set([1 << 18, 1 << 20][seed % 2]);
            crate::ext4_images::open_disk(disk, false).unwrap()
        } else {
            mount(disk).unwrap().host_hold_back([1 << 14, 1 << 20][seed % 2])
        };
        let mut random = Random::new(seed as u64 + 1);
        if let Ok(shares) = fs.resolve_path("/shares") {
            assert!(!shared || fs.read_inode(shares).unwrap().i_file_acl != 0, "no block of attributes");
            unlink(&mut fs, EXT2_ROOT_INO, "shares").unwrap();
        }
        // A disk with a journal of large blocks has too much room for this.
        let room = fs.statfs().free_blocks as usize * fs.superblock.block_size();
        if room > 3 << 20 {
            let ino = fs.create_node(EXT2_ROOT_INO, "filler", 0o100644, 0, 0, 0).unwrap();
            for at in (0..room - (5 << 19)).step_by(1 << 16) {
                assert_eq!(write(&mut fs, ino, at, &[1; 1 << 16]), 1 << 16);
            }
        }
        let work = fs.create_directory_in(EXT2_ROOT_INO, "work", 0o755, 0, 0).unwrap();
        let mut files: BTreeMap<String, Vec<u8>> = BTreeMap::new();
        let mut full = 0;
        for step in 0..1200 {
            let name = format!("{} {}", "n".repeat(1 + random.below(40)), random.below(25));
            let picked = files.keys().nth(random.below(files.len().max(1))).cloned().unwrap_or_default();
            match random.below(8) {
                0 | 1 if !files.contains_key(&name) => match fs.create_node(work, &name, 0o100644, 0, 0, 0) {
                    Ok(_) => _ = files.insert(name, Vec::new()),
                    Err(error) => assert!(error.starts_with("No "), "{error}"),
                },
                2 | 3 if !picked.is_empty() => {
                    let data = files.get_mut(&picked).unwrap();
                    let ino = fs.resolve_path(&format!("/work/{picked}")).unwrap();
                    let at = random.below(data.len() + 9000);
                    let length = 1 + random.below(120_000);
                    let bytes = random.bytes(length);
                    let written = write(&mut fs, ino, at, &bytes);
                    full += u32::from(written < length);
                    if written != 0 {
                        let end = data.len().max(at + written);
                        data.resize(end, 0);
                        data[at..at + written].copy_from_slice(&bytes[..written]);
                    }
                    assert_eq!(fs.read_inode(ino).unwrap().size(), data.len() as u64);
                }
                4 if !picked.is_empty() => {
                    let data = files.get_mut(&picked).unwrap();
                    let ino = fs.resolve_path(&format!("/work/{picked}")).unwrap();
                    let size = random.below(2 * data.len() + 2);
                    resize(&mut fs, ino, size as u64).unwrap();
                    data.resize(size, 0);
                }
                5 if !picked.is_empty() => {
                    unlink(&mut fs, work, &picked).unwrap();
                    files.remove(&picked);
                }
                6 if !picked.is_empty() && !files.contains_key(&name) => {
                    let dir = fs.pin_inode(work).unwrap();
                    match fs.rename(&dir, &picked, &dir, &name, false) {
                        Ok(_) => {
                            let data = files.remove(&picked).unwrap();
                            files.insert(name, data);
                        }
                        Err(_) => assert!(files.contains_key(&picked)),
                    }
                }
                7 if !picked.is_empty() => {
                    // Room beforehand, for which a full disk gives nothing.
                    let data = files.get_mut(&picked).unwrap();
                    let ino = fs.resolve_path(&format!("/work/{picked}")).unwrap();
                    let (at, length) = (random.below(data.len() + 5000), 1 + random.below(60_000));
                    let mut room = Preallocation::new(&mut fs, ino, at as u64, length as u64).unwrap();
                    let done = loop {
                        match room.advance(&mut fs, ino, 0, false) {
                            Ok(false) => {}
                            done => break done,
                        }
                    };
                    match done {
                        Ok(_) => {
                            room.succeeded(&mut fs);
                            data.resize(data.len().max(at + length), 0);
                        }
                        Err(error) => {
                            assert_eq!(error, "No free blocks available");
                            drop(room);
                            if let Some(ticket) = fs.begin_give_back(ino).unwrap() {
                                fs.finish_host_shrink(ticket).unwrap();
                            }
                        }
                    }
                }
                _ => {}
            }
            if step % 400 == 399 {
                fs.sync().unwrap();
                crate::written::assert_clean(folder, disk, &format!("{kind}, step {step}"));
            }
        }
        assert!(full != 0 && files.len() > 3, "{kind}: the mix never filled the disk");
        // Mounted again, it has what was written.
        drop(fs);
        let fs = crate::ext4_images::open_disk(disk, false).unwrap();
        for (name, data) in &files {
            let inode = fs.read_inode(fs.resolve_path(&format!("/work/{name}")).unwrap()).unwrap();
            assert_eq!(fs.read_file_range(&inode, 0, usize::MAX).unwrap(), *data, "{name}");
        }
    }
}

/// Everything that a program can ask of the filesystem, once.
pub fn use_all(fs: &mut Ext2Fs) {
    let mut folders = vec![EXT2_ROOT_INO];
    let mut seen = std::collections::BTreeSet::new();
    let mut files = Vec::new();
    while let Some(ino) = folders.pop() {
        if !seen.insert(ino) || seen.len() > 40 {
            continue;
        }
        let Ok(inode) = fs.read_inode(ino) else { continue };
        if let Ok(records) = fs.read_directory(&inode) {
            for entry in raw_entries(&records).map_while(Result::ok) {
                folders.push(entry.inode);
                files.push((ino, entry.inode, String::from_utf8_lossy(entry.name).into_owned()));
            }
        }
        let _ = fs.read_symlink_bytes(ino);
        let _ = fs.attribute(ino, b"user.long");
        let _ = fs.attributes(ino, &|_| true);
        for offset in [0, 11_000, 300_000, inode.size().saturating_sub(10)] {
            let _ = fs.read_file_range(&inode, offset, 5000);
        }
    }
    let _ = fs.resolve_path("/link");
    let _ = fs.create_directory_in(EXT2_ROOT_INO, "new", 0o755, 0, 0);
    if let Ok(ino) = fs.create_node(EXT2_ROOT_INO, "new file", 0o100644, 0, 0, 0) {
        let _ = fs.write_file_range(ino, 3000, &[9; 20_000]);
    }
    for (index, (dir, ino, name)) in files.iter().take(12).enumerate() {
        let regular = fs.read_inode(*ino).is_ok_and(|inode| inode.is_file());
        if regular {
            let _ = fs.write_file_range(*ino, 100 + 5000 * index as u64, &[8; 3000]);
            let _ = resize(fs, *ino, 2000);
        }
        if index % 3 == 0 {
            if let (Ok(from), Ok(to)) = (fs.pin_inode(*dir), fs.pin_inode(EXT2_ROOT_INO)) {
                let _ = fs.rename(&from, name, &to, "moved", false);
            }
        }
        let _ = unlink(fs, *dir, name);
        let _ = fs.remove_directory_in(*dir, name);
    }
}

#[test]
fn ten_thousand_damaged_disks_stop_nothing() {
    crate::time::UNIX_TIME.set(1_798_000_000);
    let folder = folder("damage");
    // Blocks of a kilobyte: 1 and 2 are the superblock and the groups, and the
    // bitmaps, the inodes, and the root directory follow.
    let images = [image(&folder, "1024", "128", "1M"), image(&folder, "1024", "256", "1M")];
    let mut mounted = 0;
    for case in 0..10_000 {
        let mut random = Random::new(case);
        let mut bytes = images[case as usize % 2].clone();
        let end = if case % 2 == 0 { 24 } else { 40 };
        damage(&mut bytes, &[1024..1024 + 128, 2048..2048 + 32, 3 * 1024..end * 1024, end * 1024..200 * 1024], &mut random);
        let length = bytes.len();
        let disk = disk(bytes);
        if let Some(mut fs) = mount(&disk) {
            mounted += 1;
            use_all(&mut fs);
        }
        assert_eq!(disk.bytes.lock().unwrap().len(), length);
        // Case 9413 has a map that names more blocks than the disk has. Its
        // removal once ran for minutes, and wrote gigabytes.
        let written = disk.writes.lock().unwrap().len();
        assert!(written < 20 * length / 512, "case {case} wrote {written} sectors");
    }
    assert!(mounted > 5000, "only {mounted} of the damaged disks were mounted");
    std::fs::remove_dir_all(folder).unwrap();
}
