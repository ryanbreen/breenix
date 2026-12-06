//! DEV-285: a new file's first write shares the open transaction's SPACE
//! allowance (design 2.8) instead of retaining its own copy of it.
//!
//! Design 2.8 bounds a transaction's SPACE copy-on-write work by
//! min(changes * (height + 1), 2 * nodes + height), once for the whole
//! transaction. A small first write priced that tree term per file, so every
//! dirty file held about eight blocks per SPACE node until publication. On a
//! volume whose SPACE tree had grown, a few hundred small files filled FREE
//! with these retained grants and each further create waited for a
//! reservation-pressure publication.
use super::*;
use super::outstanding_grants::{populated_image, NoWait};
use std::sync::Mutex as HostMutex;

struct Disk(HostMutex<Vec<u8>>);
impl BlockDevice for Disk {
    fn block_size(&self) -> usize { 512 }
    fn num_blocks(&self) -> u64 { self.0.lock().unwrap().len() as u64 / 512 }
    fn read_block(&self, block: u64, bytes: &mut [u8]) -> Result<(), BlockError> {
        let start = block as usize * 512;
        bytes.copy_from_slice(&self.0.lock().unwrap()[start..start + bytes.len()]);
        Ok(())
    }
    fn write_block(&self, block: u64, bytes: &[u8]) -> Result<(), BlockError> {
        let start = block as usize * 512;
        self.0.lock().unwrap()[start..start + bytes.len()].copy_from_slice(bytes);
        Ok(())
    }
    fn flush(&self) -> Result<(), BlockError> { Ok(()) }
}

fn mount(total_blocks: u64) -> Arc<BreenFs<NoWait>> {
    let disk = Arc::new(Disk(HostMutex::new(populated_image(total_blocks))));
    BreenFs::mount_writable(disk, Arc::new(BufferCache::new(NoWait)), 0x285_0002, 1).unwrap()
}

fn new_file(fs: &BreenFs<NoWait>, dir: u64, name: &[u8]) -> Arc<VNode> {
    let ino = fs.create(dir, name, NewNode::Regular { attrs: InodeAttrs::new(0o644, 0, 0) }).unwrap();
    fs.open(ino).unwrap()
}

fn write_small(fs: &BreenFs<NoWait>, node: &VNode) {
    let req = WriteReq { at: WriteAt::Offset(0), limit: u64::MAX, clear_setid: false };
    assert_eq!(fs.write(node, req, &[0xa5; 128]).unwrap().bytes, 128);
}

fn outstanding(fs: &BreenFs<NoWait>) -> u64 {
    fs.inner.state.lock().reservations.outstanding()
}

#[test]
fn small_first_writes_share_one_space_allowance() {
    const FILES: u64 = 40;
    let fs = mount(200_000);
    let tmp = fs.lookup(2, b"tmp").unwrap();
    let nodes: Vec<Arc<VNode>> = (0..FILES)
        .map(|i| new_file(&fs, tmp, alloc::format!("small-{i:03}").as_bytes()))
        .collect();
    let (tree, generation) = {
        let s = fs.inner.state.lock();
        let paths = s.files.reservation_paths(tmp).unwrap();
        assert!(paths.space_height >= 1 && paths.space_nodes >= 8,
            "the populated volume has a grown SPACE tree: {} nodes at height {}",
            paths.space_nodes, paths.space_height);
        (4 * (2 * paths.space_nodes + paths.space_height), s.durable.generation)
    };
    let before = outstanding(&fs);
    write_small(&fs, &nodes[0]);
    let first = outstanding(&fs) - before;
    for node in &nodes[1..] {
        write_small(&fs, node);
    }
    let later = outstanding(&fs) - before - first;
    assert_eq!(fs.inner.state.lock().durable.generation, generation, "no publication between the writes");
    let per_file = later / (FILES - 1);
    println!("POOL tree={tree} first={first} later_per_file={per_file}");
    // The first write may retain the tree term; each later write retains
    // only its own data block and FS paths, which are below the tree term.
    assert!(first >= tree, "the first write retains the shared SPACE allowance ({first} < {tree})");
    assert!(per_file < tree,
        "each later small write retained {per_file} blocks, at least the whole SPACE tree term {tree}");
    // The retained allowance still funds publication.
    fs.fsync(&nodes[FILES as usize - 1], false).unwrap();
    let s = fs.inner.state.lock();
    assert!(!s.failed);
    assert_eq!(s.durable.generation, generation + 1);
}
