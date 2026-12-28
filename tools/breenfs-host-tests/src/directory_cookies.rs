//! #3078: a directory is emptied without a walk of its index for each name.
use super::*;
use super::fill_interface::{at, superblock, Disk};
use super::super::{commit::DeviceStore, preempt::context::{self, Event}};
use alloc::{format, rc::Rc, string::String, vec::Vec};
use core::cell::Cell;

const ROOT_DIR: u64 = 2;

#[test]
fn emptying_a_large_directory_walks_its_index_twice() {
    let disk = Disk::new();
    let mut files = Files::format(DeviceStore(&disk), &superblock(0x78)).unwrap();
    let mut names: Vec<String> = (0..2000).map(|n| format!("f{n}")).collect();
    for name in &names { files.create(ROOT_DIR, name.as_bytes(), 0o600, at(1)).unwrap(); }
    let walks = Rc::new(Cell::new(0));
    let seen = walks.clone();
    context::observer(Some(Box::new(move |event| {
        if matches!(event, Event::ReadDirectoryCookie) { seen.set(seen.get() + 1); }
    })));
    // The last ones first, which are the farthest from the start of the index.
    let mut unlink = |files: &mut Files<'_, _>, name: String| files.unlink(ROOT_DIR, name.as_bytes(), at(2)).unwrap();
    for name in names.split_off(1000).into_iter().rev() { unlink(&mut files, name); }
    // Names that come meanwhile, one of them again.
    for name in (1999..2100).map(|n| format!("f{n}")) {
        files.create(ROOT_DIR, name.as_bytes(), 0o600, at(3)).unwrap();
        names.push(name);
    }
    names.sort();
    for name in names { unlink(&mut files, name); }
    context::observer(None);
    assert_eq!(walks.get(), 2, "the first name's, and the one that reads all the cookies");
    assert!(files.directory_entries(ROOT_DIR, 0, 1).unwrap().is_empty());
    assert_eq!(files.unlink(ROOT_DIR, b"f1", at(4)).err(), Some(ops::Error::ENOENT));
}
