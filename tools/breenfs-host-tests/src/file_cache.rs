//! E3-6 (docs/plans/e3-page-cache.md 4.2-4.4, 12 and section 18): the
//! FileCache. A file's clean pages outlive the bindings that mapped them and
//! the VNodes that opened it: the mount's cache index keeps the cache while
//! it holds pages, and only reclaim, truncation, the inode's last link and
//! an observer's adoption of a newer generation take them out.
use super::*;
use super::fill_interface::{data_blocks, layout, map_bytes, Disk, YieldWait};
use crate::memory::file_map::EVICT_BUDGET;

/// A 16 MiB file, the stand-in for the rustc driver (4,096 pages, 16 MiB).
const DRIVER_PAGES: usize = 4096;

/// The driver fixture on a writable mount: one file of `DRIVER_PAGES`
/// pages. Returns the disk, the mount, the inode and its bytes.
fn driver(tag: u8, id: usize) -> (Arc<Disk>, Arc<BreenFs<YieldWait>>, u64, Vec<u8>, BTreeSet<u64>) {
    let disk = Arc::new(Disk::new());
    let (ino, extents, bytes) = layout(&disk, tag, &[(0, DRIVER_PAGES)]);
    let blocks = data_blocks(&extents);
    let fs = BreenFs::mount_writable(disk.clone(), Arc::new(BufferCache::new(YieldWait)), id, 1).unwrap();
    (disk, fs, ino, bytes, blocks)
}

/// The device reads since the last call that touch the file's data blocks.
fn data_reads(disk: &Disk, blocks: &BTreeSet<u64>) -> usize {
    disk.take_reads()
        .into_iter()
        .filter(|(block, count)| (*block..*block + *count as u64).any(|b| blocks.contains(&b)))
        .count()
}

/// Run the filesystem service's passes, the eviction pass among them,
/// until `node`'s cache asks for none.
fn settle(fs: &BreenFs<YieldWait>, node: &VNode) {
    for _ in 0..=DRIVER_PAGES / EVICT_BUDGET {
        fs.commit_due(0).unwrap();
        if !node.map.eviction_pending() {
            return;
        }
    }
}

/// Map the driver fixture, unmap it, run the production filesystem
/// service's eviction pass (the worker pass #3232's check drives), and map
/// it again with no memory pressure: the second map makes 0 device reads.
/// Red on the old tree, where an unbind requests the pass and the pass
/// retires every unbound clean page, so the second map read the file again;
/// the check runs the pass itself, since without it the old tree would also
/// read 0. This is the bimodal `rustc -vV` mechanism of audit R5.
#[test]
fn a_second_map_after_the_eviction_pass_reads_nothing() {
    let (disk, fs, ino, bytes, blocks) = driver(0x61, 3_406_001);
    let node = fs.open(ino).unwrap();
    let length = bytes.len() as u64;
    assert!(map_bytes(&node, length).expect("first map") == bytes, "the first map differs from the file");
    settle(&fs, &node);
    let _ = data_reads(&disk, &blocks);
    assert!(map_bytes(&node, length).expect("second map") == bytes, "the second map differs from the file");
    assert_eq!(data_reads(&disk, &blocks), 0, "device reads of the second map");
}

/// Map the driver fixture, close it (its last VNode goes), run the service,
/// and open it again: its pages are still cached, and a map of the new open
/// reads nothing. Red on the old tree, which built a new cache for the new
/// VNode, so the map read the file again.
#[test]
fn a_reopened_file_keeps_its_pages() {
    let (disk, fs, ino, bytes, blocks) = driver(0x62, 3_406_002);
    let length = bytes.len() as u64;
    let node = fs.open(ino).unwrap();
    assert!(map_bytes(&node, length).expect("first map") == bytes, "the first map differs from the file");
    settle(&fs, &node);
    drop(node);
    fs.commit_due(0).unwrap();
    let _ = data_reads(&disk, &blocks);
    let node = fs.open(ino).unwrap();
    assert_eq!(node.map.cache_counts().0, DRIVER_PAGES, "pages cached for the reopened file");
    assert!(map_bytes(&node, length).expect("map after reopen") == bytes, "the map after reopen differs");
    assert_eq!(data_reads(&disk, &blocks), 0, "device reads of the map after reopen");
}
