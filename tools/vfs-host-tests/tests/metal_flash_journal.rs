//! The metal boot manager's BreenFS reader (scripts/metal/efi-stub/src/
//! breenfs_files.rs) on a v2 volume the production VFS wrote. The staged
//! files' newest bytes are durable only as committed journal entries (fsyncs
//! after the last checkpoint, then a crash), so a reader of the checkpoint
//! alone misses them. The stub must read what the kernel's read-only mount
//! reads after its journal replay, and refuse a journal it cannot replay.
use crate::fs::attrs::Kuid;
use crate::{
    attrs::InodeAttrs,
    block::cache::BufferCache,
    breenfs::{abi::*, commit::{Committer, DeviceStore}, crc32c, format::{Superblock, Time}, ops::Files, recover,
        vfs::BreenFs},
    read_conformance::{Disk, NoWait},
    vfs::*,
};
use std::sync::{Arc, Mutex};

#[path = "../../../scripts/metal/efi-stub/src/breenfs_files.rs"]
mod breenfs_files;
use breenfs_files::{Error, Reader, NODE};

const BLOCK: usize = 4096;
const TOTAL: u64 = 16384;
const STAGED: [&[u8]; 2] = [b"root", b".breenix-flash"];
const FILES: [&[u8]; 4] = [b"committed", b"manifest", b"kernel.img", b"stale"];
const RENAME: &RenameCheck<'_> = &|_, _, _, _| Ok(());

fn disk(bytes: Vec<u8>, writable: bool) -> Arc<Disk> {
    Arc::new(Disk { bytes: Mutex::new(bytes), writable })
}

/// A checkpoint holding /root/.breenix-flash with an old receipt and a stale
/// file, converted to a journalled volume as breenfs-convert does.
fn checkpoint() -> Arc<Disk> {
    let device = disk(vec![0; TOTAL as usize * BLOCK], true);
    let sb = Superblock { fs_uuid: [0x5a; 16], generation: 1, slot: 1, total_blocks: TOTAL, global_reserve: 4096,
        next_root_id: 2, dirhash_key: [0x27; 16], ..Superblock::default() };
    let mut files = Files::format(DeviceStore(device.as_ref()), &sb).unwrap();
    let home = files.mkdir(2, STAGED[0], 0o700, Time::default()).unwrap();
    let staged = files.mkdir(home, STAGED[1], 0o700, Time::default()).unwrap();
    for (name, bytes) in [(FILES[0], b"old receipt\n".as_slice()), (FILES[3], b"stale\n")] {
        let ino = files.create(staged, name, 0o600, Time::default()).unwrap();
        files.write(device.as_ref(), ino, 0, bytes, Time::default()).unwrap();
    }
    files.fsync(device.as_ref(), &mut Committer::format(sb)).unwrap();
    drop(files);
    let chosen = recover::recover(device.as_ref(), true).unwrap();
    crate::breenfs::journal_apply::add_region(device.as_ref(), chosen, 2048).unwrap().unwrap();
    device
}

fn kernel_image() -> Vec<u8> {
    // Past journal.rs INLINE_DATA_MAX, so the entry carries it in a run area.
    (0..300 * 1024 + 100).map(|i: usize| (i * 7 + i / BLOCK) as u8).collect()
}

/// The image after fsyncs that only the journal holds: the receipt
/// rewritten, a new manifest, the kernel staged under a temporary name and
/// renamed into place and the stale file removed, after a read-only
/// snapshot (which may checkpoint).
fn journalled() -> Vec<u8> {
    let device = checkpoint();
    let fs = BreenFs::mount_writable(device.clone(), Arc::new(BufferCache::new(NoWait)), 181, 1).unwrap();
    let mut request = SnapshotRequest { flags: SNAPSHOT_READ_ONLY, name_len: 6, name: [0; 256] };
    request.name[..6].copy_from_slice(b"frozen");
    fs.ioctl(&fs.open(2).unwrap(), SNAPSHOT_CREATE, &request as *const _ as u64).unwrap();
    let home = fs.lookup(2, STAGED[0]).unwrap();
    let staged = fs.lookup(home, STAGED[1]).unwrap();
    let write = |ino: u64, bytes: &[u8]| {
        let node = fs.open(ino).unwrap();
        let req = WriteReq { at: WriteAt::Offset(0), limit: u64::MAX, clear_setid: false };
        assert_eq!(fs.write(&node, req, bytes).unwrap().bytes, bytes.len());
        fs.fsync(&node, false).unwrap();
        node
    };
    let file = |name: &[u8]| fs.create(staged, name, NewNode::Regular { attrs: InodeAttrs::new(0o600, 0, 0) }).unwrap();
    let receipt = write(fs.lookup(staged, FILES[0]).unwrap(), b"11111111111111111111111111111111\n");
    write(file(FILES[1]), b"manifest 2\n");
    write(file(b"kernel.tmp"), &kernel_image());
    fs.rename(staged, b"kernel.tmp", staged, FILES[2], RenameMode::Replace, RENAME).unwrap();
    let stale = fs.lookup(staged, FILES[3]).unwrap();
    fs.remove(staged, FILES[3], Remove { directory: false, expected: stale, owner: Kuid::ROOT,
        parent: fs.getattr(staged).unwrap().attrs }).unwrap();
    fs.fsync(&receipt, false).unwrap();
    // The crash: the device as the fsyncs left it.
    let image = device.bytes.lock().unwrap().clone();
    drop(fs);
    image
}

/// What the kernel's read-only mount, which replays the journal into
/// memory, reads for each staged file.
fn kernel_reads(image: &[u8]) -> Vec<Option<Vec<u8>>> {
    let fs = BreenFs::mount(disk(image.to_vec(), false), Arc::new(BufferCache::new(NoWait)), 182, 1).unwrap();
    let staged = fs.lookup(fs.lookup(2, STAGED[0]).unwrap(), STAGED[1]).unwrap();
    FILES.iter().map(|name| {
        let node = fs.open(fs.lookup(staged, name).ok()?).unwrap();
        let mut bytes = vec![0; 1 << 20];
        let n = fs.read(&node, 0, &mut bytes).unwrap();
        bytes.truncate(n);
        Some(bytes)
    }).collect()
}

fn stub_open<'a>(image: &'a [u8], scratch: &'a mut [u8; NODE], memory: &'a mut Vec<u8>)
    -> Result<Reader<'a, impl FnMut(u64, &mut [u8]) -> Result<(), ()> + 'a>, Error>
{
    let read = move |block: u64, out: &mut [u8]| {
        let start = block as usize * BLOCK;
        out.copy_from_slice(image.get(start..start + out.len()).ok_or(())?);
        Ok(())
    };
    let bytes = Reader::journal_bytes(TOTAL, scratch, read)?;
    memory.resize(bytes, 0);
    Reader::open(TOTAL, scratch, memory, read)
}

/// What the stub reads for each staged file, and the snapshot's flags.
fn stub_reads(image: &[u8]) -> Result<(Vec<Option<Vec<u8>>>, Option<u32>), Error> {
    let (mut scratch, mut memory) = ([0; NODE], Vec::new());
    let mut reader = stub_open(image, &mut scratch, &mut memory)?;
    let mut files = Vec::new();
    for name in FILES {
        files.push(match reader.file(name) {
            Ok(file) => {
                let size = file.size;
                let mut bytes = vec![0; size.div_ceil(BLOCK) * BLOCK];
                reader.read_file(file, &mut bytes)?;
                bytes.truncate(size);
                Some(bytes)
            }
            Err(Error::NotFound) => None,
            Err(error) => return Err(error),
        });
    }
    Ok((files, reader.root_flags(b"frozen")?))
}

/// The newest valid superblock's journal fields: start, blocks, head.
fn journal_fields(image: &[u8]) -> (usize, usize, usize) {
    let newest = (16..20).map(|block| &image[block * BLOCK..(block + 1) * BLOCK])
        .filter(|sb| &sb[..8] == b"BREENFSS")
        .max_by_key(|sb| u64::from_le_bytes(sb[32..40].try_into().unwrap())).unwrap();
    let field = |at: usize| u64::from_le_bytes(newest[at..at + 8].try_into().unwrap()) as usize;
    (field(296), field(304), field(320))
}

/// The device offsets of the committed entries, oldest first.
fn entries(image: &[u8]) -> Vec<usize> {
    let (start, blocks, mut head) = journal_fields(image);
    let mut found = Vec::new();
    loop {
        let at = (start + head % blocks) * BLOCK;
        if &image[at..at + 8] != b"BFSJENT1" || found.contains(&at) {
            return found;
        }
        found.push(at);
        head += u32::from_le_bytes(image[at + 48..at + 52].try_into().unwrap()) as usize;
    }
}

fn reseal_entry(image: &mut [u8], at: usize) {
    let payload = u32::from_le_bytes(image[at + 52..at + 56].try_into().unwrap()) as usize;
    let end = at + (payload + 72).div_ceil(BLOCK) * BLOCK;
    let crc = crc32c::checksum(&image[at + 12..end]);
    image[at + 8..at + 12].copy_from_slice(&crc.to_le_bytes());
}

#[test]
fn the_stub_reads_staged_files_whose_newest_bytes_are_only_in_the_journal() {
    let image = journalled();
    assert!(entries(&image).len() > 1, "the fsyncs wrote journal entries");
    // The checkpoint alone still holds the old receipt and the stale file.
    let device = disk(image.clone(), false);
    let sb = recover::recover(device.as_ref(), false).unwrap();
    let files = Files::new(DeviceStore(device.as_ref()), &sb, 1, false).unwrap();
    let staged = files.lookup(files.lookup(2, STAGED[0]).unwrap(), STAGED[1]).unwrap();
    let mut old = [0; 64];
    let n = files.read(device.as_ref(), files.lookup(staged, FILES[0]).unwrap(), 0, &mut old).unwrap();
    assert_eq!(&old[..n], b"old receipt\n");
    assert!(files.lookup(staged, FILES[1]).is_err() && files.lookup(staged, FILES[3]).is_ok());

    let kernel = kernel_reads(&image);
    assert_eq!(kernel, [Some(b"11111111111111111111111111111111\n".to_vec()), Some(b"manifest 2\n".to_vec()),
        Some(kernel_image()), None]);
    assert_eq!(stub_reads(&image), Ok((kernel, Some(1))));

    // A torn last entry ends the prefix; both readers stop before it.
    let mut torn = image.clone();
    let last = *entries(&torn).last().unwrap();
    torn[last + 72] ^= 0xff;
    let kernel = kernel_reads(&torn);
    assert_ne!(kernel[3], None, "the torn entry held the stale file's removal");
    assert_eq!(stub_reads(&torn).map(|(files, _)| files), Ok(kernel));
}

#[test]
fn the_stub_refuses_a_journal_it_cannot_replay_and_unknown_incompat_bits() {
    let image = journalled();
    // A committed entry whose record does not decode: the kernel's replay
    // fails the mount, and the stub refuses rather than skip it.
    let mut malformed = image.clone();
    let first = entries(&malformed)[0];
    malformed[first + 72] = 99;
    reseal_entry(&mut malformed, first);
    assert!(BreenFs::mount(disk(malformed.clone(), false), Arc::new(BufferCache::new(NoWait)), 183, 1).is_err());
    assert_eq!(stub_reads(&malformed).err(), Some(Error::JournalMalformed));
    assert_eq!(Error::JournalMalformed.name(), "journal-malformed");

    // Incompat bit 4 is unknown to both.
    let mut unknown = image;
    for block in (16..20).chain(TOTAL as usize - 4..TOTAL as usize) {
        let sb = &mut unknown[block * BLOCK..(block + 1) * BLOCK];
        if &sb[..8] == b"BREENFSS" {
            sb[80] |= 16;
            let crc = crc32c::checksum(&sb[12..]);
            sb[8..12].copy_from_slice(&crc.to_le_bytes());
        }
    }
    assert_eq!(stub_reads(&unknown).err(), Some(Error::Incompat));
}

/// DEV-618 K35 and K46: a staged file put in place by renameat2(2)
/// RENAME_EXCHANGE, and a file given inode flags (ioctl_iflags(2)), first
/// only in the journal and then in a checkpoint that sets incompat
/// INODE_FLAGS. The stub reads what the kernel's read-only mount reads.
#[test]
fn the_stub_reads_an_exchanged_name_and_flagged_inodes_as_the_kernel_does() {
    const IMMUTABLE: u32 = 0x10;
    let device = checkpoint();
    let fs = BreenFs::mount_writable(device.clone(), Arc::new(BufferCache::new(NoWait)), 184, 1).unwrap();
    let staged = fs.lookup(fs.lookup(2, STAGED[0]).unwrap(), STAGED[1]).unwrap();
    let write = |name: &[u8], bytes: &[u8]| {
        let ino = fs.create(staged, name, NewNode::Regular { attrs: InodeAttrs::new(0o600, 0, 0) }).unwrap();
        let node = fs.open(ino).unwrap();
        let req = WriteReq { at: WriteAt::Offset(0), limit: u64::MAX, clear_setid: false };
        assert_eq!(fs.write(&node, req, bytes).unwrap().bytes, bytes.len());
        fs.fsync(&node, false).unwrap();
        node
    };
    // The new receipt is staged aside and exchanged with the old one.
    let receipt = write(b"committed.new", b"22222222222222222222222222222222\n");
    fs.rename(staged, b"committed.new", staged, FILES[0], RenameMode::Exchange, RENAME).unwrap();
    let manifest = write(FILES[1], b"manifest 3\n");
    fs.set_inode_flags(manifest.ino, 0, IMMUTABLE).unwrap();
    fs.fsync(&manifest, false).unwrap();
    fs.fsync(&receipt, false).unwrap();
    let journalled = device.bytes.lock().unwrap().clone();
    let expected = vec![Some(b"22222222222222222222222222222222\n".to_vec()), Some(b"manifest 3\n".to_vec()), None,
        Some(b"stale\n".to_vec())];
    assert_eq!(kernel_reads(&journalled), expected);
    assert_eq!(stub_reads(&journalled).map(|(files, _)| files), Ok(expected.clone()));

    // A checkpoint stores the flagged inode and sets incompat INODE_FLAGS.
    fs.sync().unwrap();
    fs.sync().unwrap();
    drop(fs);
    let checkpointed = device.bytes.lock().unwrap().clone();
    let incompat = (16..20).map(|block| &checkpointed[block * BLOCK..(block + 1) * BLOCK])
        .filter(|sb| &sb[..8] == b"BREENFSS")
        .max_by_key(|sb| u64::from_le_bytes(sb[32..40].try_into().unwrap()))
        .map(|sb| u64::from_le_bytes(sb[80..88].try_into().unwrap()));
    assert_eq!(incompat.map(|bits| bits & 4), Some(4), "the checkpoint sets INODE_FLAGS");
    assert_eq!(kernel_reads(&checkpointed), expected);
    assert_eq!(stub_reads(&checkpointed).map(|(files, _)| files), Ok(expected));
}
