//! What a change that fails takes back: all that it did, and nothing that
//! someone else did.
use crate::ext2::{block_group, errno::errno, file::get_block_num, write::Preallocation, writeback, Ext2Fs, EXT2_ROOT_INO};
use crate::fs::errno::Errno;
use crate::images::{disk, mount, write};
use crate::indexed::{check, e2fsprogs, folder};
use crate::short_memory::{check_blocks, mounted};
use crate::syscall::errno::ENOSPC;
use std::{cell::{Cell, RefCell}, rc::Rc};

const BLOCK: u64 = 4096;

fn free(fs: &Ext2Fs) -> u32 {
    fs.block_groups[0].bg_free_blocks_count.into()
}

/// Another file takes all blocks but `left`. Gives its number.
fn fill(fs: &mut Ext2Fs, left: u32) -> u32 {
    let ino = fs.create_node(2, "filler", 0o100600, 0, 0, 0).unwrap();
    for block in 0.. {
        if free(fs) == left {
            return ino;
        }
        fs.write_file_range(ino, block * BLOCK, &[1; BLOCK as usize]).unwrap();
    }
    unreachable!()
}

fn read(fs: &Ext2Fs, ino: u32, offset: u64, length: usize) -> Vec<u8> {
    fs.read_file_range(&fs.read_inode(ino).unwrap(), offset, length).unwrap()
}

fn has_block(fs: &Ext2Fs, ino: u32, block: u32) -> bool {
    get_block_num(fs.device.as_ref(), &fs.read_inode(ino).unwrap(), &fs.superblock, block).unwrap().is_some()
}

/// A write covers the last block behind the single pointers, a hole without a
/// table, and the first behind the double ones, which is there. The one free
/// block does not do for the hole and its table.
#[test]
fn a_write_that_is_cut_short_changes_nothing_behind_what_it_reports() {
    let (mut fs, ino, _) = mounted();
    let hole = 12 + 1024 - 1;
    fs.write_file_range(ino, (hole + 1) * BLOCK, &[1; BLOCK as usize]).unwrap();
    let before = fs.read_inode(ino).unwrap();
    fill(&mut fs, 1);
    let error = fs.write_file_range(ino, hole * BLOCK, &[7; 2 * BLOCK as usize]).unwrap_err();
    assert_eq!(errno(error), Errno(ENOSPC));
    assert!(read(&fs, ino, (hole + 1) * BLOCK, BLOCK as usize) == [1; BLOCK as usize], "a byte that was not reported");
    let after = fs.read_inode(ino).unwrap();
    assert_eq!((free(&fs), after.size(), { after.i_blocks }, { after.i_block }), (1, before.size(), { before.i_blocks }, { before.i_block }));
}

/// The file ends with the bytes that the disk had room for, with no block and
/// no table behind them.
#[test]
fn a_write_to_a_full_disk_ends_with_what_it_reports() {
    for (first, left, stored) in [(0, 3, 3), (0, 13, 12), (0, 14, 13), (11, 2, 1), (12 + 1024, 3, 1), (12 + 1024, 2, 0)] {
        for before in [0, 100] {
            let (mut fs, ino, _) = mounted();
            if before != 0 {
                fs.write_file_range(ino, first * BLOCK, &[1; 100][..before]).unwrap();
            }
            fill(&mut fs, left);
            // The first block is there already, and it has its tables.
            let stored = match first + u64::from(left) + 1 {
                _ if before == 0 => stored,
                end if first < 12 => end - first - u64::from(end > 12),
                _ => 1 + u64::from(left),
            };
            let start = first * BLOCK + before as u64;
            let length = 20 * BLOCK as usize;
            let count = write(&mut fs, ino, start as usize, &vec![7; length]) as u64;
            if count != 0 {
                assert_eq!(fs.read_inode(ino).unwrap().size(), start + count, "{first}, {left} free, {before} before");
            }
            let blocks = (before as u64 + count).div_ceil(BLOCK);
            assert_eq!(blocks, stored, "{first}, {left} free, {before} before");
            assert_eq!((before as u64 + count) % BLOCK, 0);
            let bytes = read(&fs, ino, start, length);
            assert!(bytes.len() as u64 == count && bytes.iter().all(|byte| *byte == 7));
            let inode = fs.read_inode(ino).unwrap();
            let end = inode.size().div_ceil(BLOCK) as u32;
            assert!((end..end + 40).all(|block| !has_block(&fs, ino, block)), "a block behind the end");
            let blocks = (0..end).filter(|block| has_block(&fs, ino, *block)).count() as u32;
            let tables = u32::from(end > 12 && first < 12) + 2 * u32::from(blocks != 0 && first > 1000);
            assert_eq!(inode.i_blocks / 8, blocks + tables, "{first}, {left} free, {before} before: a table without a block");
        }
    }
}

fn shorten(fs: &mut Ext2Fs, ino: u32, blocks: u64) {
    let size = fs.read_inode(ino).unwrap().size() - blocks * BLOCK;
    let ticket = fs.begin_resize_file_as(ino, size, false).unwrap().unwrap();
    fs.finish_host_shrink(ticket).unwrap();
}

/// Each step is one hold of the mount's guard, in an order that two programs
/// can have.
#[test]
fn a_full_disk_takes_no_block_from_a_preallocation_under_way() {
    // What meets the full disk: a write, or a second preallocation.
    for second in [false, true] {
        let (mut fs, ino, _) = mounted();
        // Sixteen blocks and the table of the last four.
        let filler = fill(&mut fs, 17);
        let mut first = Preallocation::new(&mut fs, ino, 0, 18 * BLOCK).unwrap();
        assert!(!first.advance(&mut fs, ino, 0, false).unwrap());
        assert_eq!(free(&fs), 0);
        let error = if second {
            let mut other = Preallocation::new(&mut fs, ino, 100 * BLOCK, 4 * BLOCK).unwrap();
            let error = other.advance(&mut fs, ino, 0, false).unwrap_err();
            drop(other);
            assert!(fs.begin_give_back(ino).unwrap().is_none(), "blocks that another one reserved");
            error
        } else {
            fs.write_file_range(ino, 100 * BLOCK, &[7; BLOCK as usize]).unwrap_err()
        };
        assert_eq!(errno(error), Errno(ENOSPC));
        shorten(&mut fs, filler, 4);
        assert!(first.advance(&mut fs, ino, 0, false).unwrap());
        first.succeeded(&mut fs);
        assert_eq!(fs.read_inode(ino).unwrap().size(), 18 * BLOCK);
        for block in 0..18 {
            assert!(has_block(&fs, ino, block), "block {block} was reserved");
        }
        if second {
            assert!(fs.begin_give_back(ino).unwrap().is_some_and(|ticket| fs.finish_host_shrink(ticket).is_ok()));
            assert!((0..18).all(|block| has_block(&fs, ino, block)));
        }
    }
}

#[test]
fn a_preallocation_that_fails_gives_its_blocks_back() {
    let (mut fs, ino, _) = mounted();
    fs.write_file_range(ino, 0, b"here").unwrap();
    fill(&mut fs, 30);
    let mut one = Preallocation::new(&mut fs, ino, 0, 60 * BLOCK).unwrap();
    assert!(!one.advance(&mut fs, ino, 0, false).unwrap());
    assert_eq!(errno(one.advance(&mut fs, ino, 0, false).unwrap_err()), Errno(ENOSPC));
    assert!(fs.begin_give_back(ino).unwrap().is_none(), "it has not ended");
    drop(one);
    let ticket = fs.begin_give_back(ino).unwrap().unwrap();
    fs.finish_host_shrink(ticket).unwrap();
    let inode = fs.read_inode(ino).unwrap();
    assert_eq!((free(&fs), inode.size(), { inode.i_blocks }), (30, 4, 8));
    assert!(fs.begin_give_back(ino).unwrap().is_none());
    check_blocks(&fs, ino, 31);
}

/// Nor the service, which would come back to it for ever.
#[test]
fn a_preallocation_that_fails_gives_nothing_of_a_damaged_map_back() {
    let (mut fs, ino, _) = mounted();
    let mut one = Preallocation::new(&mut fs, ino, 0, 60 * BLOCK).unwrap();
    assert!(!one.advance(&mut fs, ino, 0, false).unwrap());
    drop(one);
    let mut inode = fs.read_inode(ino).unwrap();
    inode.i_block[1] = inode.i_block[0];
    fs.write_inode(ino, &inode).unwrap();
    let left = free(&fs);
    assert!(fs.begin_give_back(ino).is_err_and(|error| errno(error) == Errno(crate::syscall::errno::EIO)));
    assert!(fs.host_given_up().is_empty());
    assert_eq!(free(&fs), left);
}

/// A program that is killed between two batches does nothing more for its blocks.
/// The service looks as soon as it is asked, and only then.
#[test]
fn the_end_of_a_preallocation_has_the_service_take_its_blocks() {
    let (mut fs, ino, _) = mounted();
    let before = free(&fs);
    let mut one = Preallocation::new(&mut fs, ino, 0, 60 * BLOCK).unwrap();
    assert!(!one.advance(&mut fs, ino, 0, false).unwrap());
    assert!(free(&fs) < before);
    let mut whole = Preallocation::new(&mut fs, ino, 0, 4 * BLOCK).unwrap();
    assert!(whole.advance(&mut fs, ino, 0, false).unwrap());
    let (fs, looks) = (Rc::new(RefCell::new(fs)), Rc::new(Cell::new(0)));
    let look = {
        let (fs, looks) = (fs.clone(), looks.clone());
        move || {
            looks.set(looks.get() + 1);
            let mut fs = fs.borrow_mut();
            for (_, ticket) in fs.host_given_up() { fs.finish_host_shrink(ticket).unwrap(); }
        }
    };
    writeback::SERVICE.set(Some(Box::new(look)));
    whole.succeeded(&mut fs.borrow_mut());
    assert_eq!(looks.get(), 0, "asked for a preallocation that has its blocks");
    drop(one);
    writeback::SERVICE.set(None);
    assert_eq!((looks.get(), free(&fs.borrow())), (1, before - 4), "blocks behind the end stay");
}

/// Defect: the service passed over the blocks of a killed caller as long as another reserved
/// some of the same file, and nobody asked it again when that one had succeeded.
#[test]
fn a_preallocation_that_succeeds_leaves_no_blocks_of_a_killed_one() {
    let (mut fs, ino, _) = mounted();
    let before = free(&fs);
    let mut killed = Preallocation::new(&mut fs, ino, 0, 60 * BLOCK).unwrap();
    assert!(!killed.advance(&mut fs, ino, 0, false).unwrap());
    let mut beside = Preallocation::new(&mut fs, ino, 0, 4 * BLOCK).unwrap();
    assert!(beside.advance(&mut fs, ino, 0, false).unwrap());
    let asked = Rc::new(Cell::new(0));
    writeback::SERVICE.set(Some(Box::new({
        let asked = asked.clone();
        move || asked.set(asked.get() + 1)
    })));
    drop(killed);
    assert_eq!(asked.replace(0), 1);
    assert!(fs.host_given_up().is_empty(), "the other one is under way");
    beside.succeeded(&mut fs);
    writeback::SERVICE.set(None);
    assert_eq!(asked.get(), 1, "nobody asked the service again");
    for (_, ticket) in fs.host_given_up() { fs.finish_host_shrink(ticket).unwrap(); }
    assert_eq!(free(&fs), before - 4, "blocks behind the end stay");
}

/// Defect: ten refusals ended the last writes of a mount, and the shutdown took that for an
/// error of the disk. Only time ends them, and a mount that has stopped.
#[test]
fn only_time_ends_the_last_writes_of_a_mount() {
    use crate::ext2::ending::{take_turns, Turn};
    const FOR_GOOD: &str = "the disk has gone";
    let turns = |deadline: u64, turn: &dyn Fn(u32) -> Result<Turn, &'static str>| {
        let (clock, count) = (Cell::new(1_000), Cell::new(0));
        let pause = |time| clock.set(clock.get() + time);
        let answer = take_turns(deadline, || clock.get(), pause, |error| error == FOR_GOOD, || {
            count.set(count.get() + 1);
            turn(count.get())
        });
        (answer.map_err(|error| errno(error).0), count.get(), clock.get())
    };
    let refused = |count| if count % 2 == 0 { Ok(Turn::Refused) } else { Err("No memory for ext2 mount") };
    // Both kinds of refusal, and then it goes.
    let (answer, count, _) = turns(10_000_000_000, &|count| if count < 900 { refused(count) } else { Ok(Turn::Done) });
    assert_eq!((answer, count), (Ok(()), 900));
    // The time is over, with the refusal that was last, or without one.
    let (answer, count, clock) = turns(1_000_000_000, &|_| Err("No memory for ext2 mount"));
    assert_eq!(answer, Err(crate::syscall::errno::ENOMEM));
    assert!(count > 10 && clock >= 1_000_000_000);
    for more in [|| Ok(Turn::More), || Ok(Turn::Refused)] {
        assert_eq!(turns(1_000_000_000, &|_| more()).0, Err(crate::syscall::errno::ETIMEDOUT));
    }
    // Without a deadline each refusal after some progress has ten seconds of its own.
    let (answer, _, clock) = turns(u64::MAX, &|count| match count {
        1..=900 => refused(count),
        901 => Ok(Turn::More),
        902..=1801 => refused(count),
        _ => Ok(Turn::Done),
    });
    assert_eq!(answer, Ok(()));
    assert!(clock > 10_000_000_000);
    let (answer, _, clock) = turns(u64::MAX, &|_| Ok(Turn::Refused));
    assert!(answer.is_err() && clock < 11_000_000_000);
    // No other turn for a disk that the mount has stopped for.
    assert_eq!(turns(u64::MAX, &|_| Err(FOR_GOOD)).1, 1);
}

/// The first of two has nothing to give back, as its file has no name any more.
#[test]
fn a_preallocation_of_a_file_without_a_name_hides_no_other() {
    let (mut fs, ino, _) = mounted();
    let gone = fs.create_node(2, "gone", 0o100600, 0, 0, 0).unwrap();
    for number in [gone, ino] {
        let mut one = Preallocation::new(&mut fs, number, 0, 60 * BLOCK).unwrap();
        assert!(!one.advance(&mut fs, number, 0, false).unwrap());
    }
    fs.unlink_in_dir(2, b"gone").unwrap();
    let given_up = fs.host_given_up();
    assert_eq!(given_up.iter().map(|(number, _)| *number).collect::<Vec<_>>(), [ino]);
    for (_, ticket) in given_up { fs.finish_host_shrink(ticket).unwrap(); }
    assert!((0..60).all(|block| !has_block(&fs, ino, block)));
}

/// Files and folders with attributes behind their inodes and with fractions of
/// their times: each change fails at each of its writes once, and leaves every
/// byte of the disk as it was.
#[test]
fn a_change_of_names_that_fails_leaves_every_byte_of_the_inodes() {
    crate::time::UNIX_TIME.set(1_798_000_000);
    let folder = folder("rollback");
    let (tree, image) = (folder.join("tree"), folder.join("image"));
    for name in ["a", "b", "b/empty"] {
        std::fs::create_dir_all(tree.join(name)).unwrap();
    }
    for name in ["a/one", "b/two"] {
        std::fs::write(tree.join(name), name).unwrap();
    }
    let path = image.to_str().unwrap();
    let args = ["-q", "-F", "-t", "ext2", "-b", "1024", "-I", "256", "-N", "64", "-d", tree.to_str().unwrap(), path, "1M"];
    let (status, said) = e2fsprogs("mke2fs", &args);
    assert_eq!(status, 0, "{said}");
    let mut orders = String::new();
    for name in ["/a", "/b", "/b/empty", "/a/one", "/b/two"] {
        orders += &format!("ea_set {name} user.kept a_value\n");
        for time in ["atime", "mtime", "ctime"] {
            // 0.8 s, above the two bits of the seconds.
            orders += &format!("set_inode_field {name} {time}_extra 3200000000\n");
        }
    }
    let script = folder.join("orders");
    std::fs::write(&script, orders).unwrap();
    let (status, said) = e2fsprogs("debugfs", &["-w", "-f", script.to_str().unwrap(), path]);
    assert_eq!(status, 0, "{said}");
    let made = std::fs::read(&image).unwrap();
    assert_eq!(check(&folder.join("made"), &made).0, 0);

    type Change = fn(&mut Ext2Fs) -> bool;
    let changes: [(&str, Change); 7] = [
        ("replace", |fs| rename(fs, "/a", "one", "/b", "two")),
        ("replace a folder", |fs| rename(fs, "/", "a", "/b", "empty")),
        ("move", |fs| rename(fs, "/b", "two", "/a", "new")),
        ("unlink", |fs| { let dir = fs.resolve_path("/b").unwrap(); fs.unlink_in_dir(dir, "two").is_ok() }),
        ("rmdir", |fs| { let dir = fs.resolve_path("/b").unwrap(); fs.remove_directory_in(dir, "empty").is_ok() }),
        ("link", |fs| { let ino = fs.resolve_path("/a/one").unwrap(); fs.link_in_dir(ino, EXT2_ROOT_INO, "again").is_ok() }),
        ("create", |fs| fs.create_node(EXT2_ROOT_INO, "new", 0o100644, 0, 0, 0).is_ok()),
    ];
    for (name, change) in changes {
        let mut failures = 0;
        for write in 0.. {
            let disk = disk(made.clone());
            let mut fs = mount(&disk).unwrap();
            // The folder's file `one` is what a moved folder has.
            if name == "replace a folder" {
                let dir = fs.resolve_path("/a").unwrap();
                fs.unlink_in_dir(dir, "one").unwrap();
            }
            let before = disk.bytes.lock().unwrap().clone();
            *disk.write_fails.lock().unwrap() = Some(write);
            let changed = change(&mut fs);
            let failed = disk.write_fails.lock().unwrap().take().is_none();
            assert_eq!(changed, !failed, "{name}, write {write}");
            if !failed {
                break;
            }
            failures += 1;
            let after = disk.bytes.lock().unwrap();
            let first = before.iter().zip(&*after).position(|(before, after)| before != after);
            assert_eq!(first, None, "{name}, write {write}: the first byte that is another");
        }
        assert!(failures > 3, "{name} makes {failures} writes");
    }
    std::fs::remove_dir_all(folder).unwrap();
}

fn rename(fs: &mut Ext2Fs, from: &str, name: &str, to: &str, new: &str) -> bool {
    let from = fs.pin_inode(fs.resolve_path(from).unwrap()).unwrap();
    let to = fs.pin_inode(fs.resolve_path(to).unwrap()).unwrap();
    fs.rename(&from, name, &to, new, false).is_ok()
}

/// A disk with a file that has blocks, pointers, and a block of attributes, and
/// two files that share such a block.
pub fn attributes(folder: &std::path::Path) -> Vec<u8> {
    let (tree, image) = (folder.join("tree"), folder.join("image"));
    std::fs::create_dir_all(&tree).unwrap();
    for (name, size) in [("own", 20 * 1024), ("one", 0), ("two", 0)] {
        std::fs::write(tree.join(name), vec![1; size]).unwrap();
    }
    let path = image.to_str().unwrap();
    let args = ["-q", "-F", "-t", "ext2", "-b", "1024", "-I", "128", "-N", "64", "-d", tree.to_str().unwrap(), path, "400K"];
    let (status, said) = e2fsprogs("mke2fs", &args);
    assert_eq!(status, 0, "{said}");
    for name in ["own", "one"] {
        let (status, said) = e2fsprogs("debugfs", &["-w", "-R", &format!("ea_set {name} user.kept a_value"), path]);
        assert_eq!(status, 0, "{said}");
    }
    let mut bytes = std::fs::read(&image).unwrap();
    let fs = mount(&disk(bytes.clone())).unwrap();
    let block = fs.read_inode(fs.resolve_path("/one").unwrap()).unwrap().i_file_acl;
    let two = fs.block_groups[0].bg_inode_table as usize * 1024 + (fs.resolve_path("/two").unwrap() as usize - 1) * 128;
    bytes[two + 28] = 2;
    bytes[two + 104..two + 108].copy_from_slice(&block.to_le_bytes());
    bytes[block as usize * 1024 + 4] = 2;
    assert_eq!(check(&folder.join("made"), &bytes), (0, check(&folder.join("made"), &bytes).1));
    bytes
}

/// Each write of a removal fails once, after it landed or without. Another file
/// takes every block that is free then, and a new one an inode, and the next try
/// takes nothing from them.
#[test]
fn a_release_that_fails_at_any_write_takes_nothing_from_another_file() {
    crate::time::UNIX_TIME.set(1_798_000_000);
    let folder = folder("release");
    let made = attributes(&folder);
    for (name, lost) in [("own", false), ("own", true), ("one", false), ("one", true)] {
        let mut failures = 0;
        for fails in 0.. {
            let mut disk = disk(made.clone());
            disk.write_is_lost = lost;
            let mut fs = mount(&disk).unwrap();
            let (gone, two) = (fs.resolve_path(&format!("/{name}")).unwrap(), fs.resolve_path("/two").unwrap());
            fs.unlink_in_dir(EXT2_ROOT_INO, name).unwrap();
            let mut gone = fs.host_gone(gone);
            *disk.write_fails.lock().unwrap() = Some(fails);
            let done = fs.give_back(&mut gone);
            let failed = disk.write_fails.lock().unwrap().take().is_none();
            assert_eq!(done, !failed, "{name}, write {fails}");
            let other = fs.create_node(EXT2_ROOT_INO, "other", 0o100600, 0, 0, 0).unwrap();
            let taken = write(&mut fs, other, 0, &vec![7; 400 << 10]);
            assert!(done || fs.give_back(&mut gone), "{name}, write {fails}: the next try");
            let what = format!("{name}, write {fails}, {}", if lost { "lost" } else { "landed" });
            assert!(read(&fs, other, 0, taken) == vec![7; taken], "{what}");
            assert_eq!(fs.attribute(two, b"user.kept").unwrap().as_deref(), Some(&b"a_value"[..]), "{what}");
            // What was held is free again, and the last who shares a block gives it back.
            fs.unlink_in_dir(EXT2_ROOT_INO, "two").unwrap();
            fs.host_reclaim(two);
            write(&mut fs, other, taken, &vec![7; 400 << 10]);
            assert_eq!(fs.statfs().free_blocks, 0, "{what}");
            fs.sync().unwrap();
            let (status, said) = check(&folder.join("now"), &disk.bytes.lock().unwrap());
            assert_eq!(status, 0, "{what}: {said}");
            if done {
                break;
            }
            failures += 1;
        }
        assert!(failures > 5, "{name}: {failures} writes");
    }
    std::fs::remove_dir_all(folder).unwrap();
}

/// Nobody tries this again, so the block stays out until the next mount.
#[test]
fn a_block_whose_release_fails_is_not_handed_out() {
    let folder = folder("held");
    let made = attributes(&folder);
    let first = disk(made);
    let mut fs = mount(&first).unwrap();
    let Ext2Fs { device, superblock, block_groups, .. } = &mut fs;
    let block = block_group::allocate_block(device.as_ref(), superblock, block_groups).unwrap();
    // The bits of the group are in two sectors.
    *first.write_fails.lock().unwrap() = Some(1);
    assert!(block_group::free_block(device.as_ref(), block, superblock, block_groups).is_err());
    let next = block_group::allocate_block(device.as_ref(), superblock, block_groups).unwrap();
    assert_ne!(next, block);
    drop(fs);
    let bytes = first.bytes.lock().unwrap().clone();
    let mut fs = mount(&disk(bytes)).unwrap();
    let Ext2Fs { device, superblock, block_groups, .. } = &mut fs;
    assert_eq!(block_group::allocate_block(device.as_ref(), superblock, block_groups), Ok(block), "the next mount");
    std::fs::remove_dir_all(folder).unwrap();
}
