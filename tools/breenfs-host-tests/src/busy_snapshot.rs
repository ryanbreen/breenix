//! #3544: making a snapshot, and deleting the last one, ends even while another
//! program changes the volume each time the request has written it out.
use super::fill_interface::{superblock, Disk, YieldWait};
use super::super::{abi::{SNAPSHOT_CREATE, SNAPSHOT_DELETE}, commit::DeviceStore};
use super::*;
use std::sync::{atomic::AtomicUsize, mpsc};

/// The writer gives up after this many rounds, and so ends a request that has no bound.
const ENDLESS: usize = 64;

fn control(fs: &BreenFs<YieldWait>, op: u64) -> Result<u64, Errno> {
    let mut request = SnapshotRequest { flags: 0, name_len: 4, name: [0; 256] };
    request.name[..4].copy_from_slice(b"snap");
    fs.ioctl(&fs.open(2).unwrap(), op, &request as *const _ as u64)
}
fn write(fs: &BreenFs<YieldWait>, ino: u64) {
    let at = WriteAt::Offset(0);
    fs.write(&fs.open(ino).unwrap(), WriteReq { at, limit: u64::MAX, clear_setid: false }, b"x").unwrap();
}

#[test]
fn a_snapshot_request_ends_while_others_write() {
    let disk = Arc::new(Disk::new());
    let sb = superblock(0x44);
    let mut files = Files::format(DeviceStore(disk.as_ref()), &sb).unwrap();
    files.fsync(disk.as_ref(), &mut Committer::format(sb)).unwrap();
    drop(files);
    let fs = BreenFs::mount_writable(disk, Arc::new(BufferCache::new(YieldWait)), 354_400, 1).unwrap();
    let ino = fs.create(2, b"busy", NewNode::Regular { attrs: InodeAttrs::new(0o600, 0, 0) }).unwrap();
    let writes = Arc::new(AtomicUsize::new(0));
    let (go, asked) = mpsc::channel::<()>();
    let writer = {
        let (fs, writes) = (fs.clone(), writes.clone());
        std::thread::spawn(move || {
            while asked.recv().is_ok() {
                write(&fs, ino);
                writes.fetch_add(1, Ordering::SeqCst);
            }
        })
    };
    for op in [SNAPSHOT_CREATE, SNAPSHOT_DELETE] {
        // The delete's first look finds something to write out.
        write(&fs, ino);
        let rounds = Arc::new(AtomicUsize::new(0));
        let (round, busy, writes, go) = (rounds.clone(), fs.clone(), writes.clone(), go.clone());
        // Between the request's sync and its look at the volume, the writer
        // writes once, or is seen to wait for the request.
        measurement::on_snapshot_synced(Some(Box::new(move || {
            if round.fetch_add(1, Ordering::SeqCst) >= ENDLESS { return; }
            let before = writes.load(Ordering::SeqCst);
            go.send(()).unwrap();
            while writes.load(Ordering::SeqCst) == before && busy.inner.freeze.waiting_for_thaw() == 0 {
                std::thread::yield_now();
            }
        })));
        let done = control(&fs, op);
        measurement::on_snapshot_synced(None);
        assert_eq!(done, Ok(0));
        let rounds = rounds.load(Ordering::SeqCst);
        assert!((2..ENDLESS).contains(&rounds), "the request ended after {rounds} rounds");
    }
    // Each writer that was held goes on.
    drop(go);
    writer.join().unwrap();
    write(&fs, ino);
    fs.sync().unwrap();
    fs.shutdown("busy-snapshot", u64::MAX).unwrap();
}
