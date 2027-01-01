//! Exercise the filesystem interface, cache and BreenFS guest volumes.
mod breenfs_flushes;
mod cache_reread;
mod ext2_disk;
mod filesystem_read;
mod archive_metadata;
mod storage_needs;
mod fs_freeze_acl;
mod filesystem_checksum;
mod filesystem_enospc;
mod filesystem_power_cut;
#[path = "../../../kernel/src/fs/breenfs/fault_abi.rs"]
mod fault_abi;
pub mod filesystem_root;
pub mod root_expectations;
mod filesystem_snapshots;
mod filesystem_write;
mod new_disk;
use cache_reread::{reread_is_cached, REREAD_BYTES};
use breenix_suite::suite::{case, category, check, suite, CaseError, CaseResult, Suite};
use libbreenix::{fs as sysfs, io as sysio, types::Fd};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirEntryExt, FileExt, MetadataExt};
use std::path::PathBuf;
use std::process::{Child, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

static SUITE: Suite = suite("filesystem", "Copy-on-write filesystem", &[
    category("interface", "Mounts and file operations through the filesystem interface", &[
        case("mounts-listed", "Mounts are listed with their types and options", mounts_listed),
        case("cross-mount-exdev", "Links and renames across mounts fail with EXDEV", cross_mount_exdev),
        case("statfs-per-mount", "Each mount reports its own type and filesystem ID", statfs_per_mount),
        case("ino-consistent", "stat, fstat and getdents agree on an inode number", ino_consistent),
    ]),
    category("buffer-cache", "The shared buffer cache: verified misses, write groups and flush ordering", &[
        case("reread-from-cache", "A second file read issues no device reads", reread_from_cache),
        case("synced-writes-on-disk", "On ext2, a write through O_SYNC and one before fsync are on the disk when the call returns, and a plain write is seen at once by another program and is on the disk after sync", synced_writes_on_disk),
        case("fsync-flush", "fsync flush follows the file's last device write", fsync_flush),
        case("o-sync-flush", "Each write through O_SYNC or O_DSYNC flushes the disk before it returns", o_sync_flush),
    ]),
    category("read", "A host-built filesystem reads back as its manifest", &[
        case("manifest-equal", "Types, metadata, hashes and link groups equal the host manifest", filesystem_read::manifest_equal),
        case("holes-and-tail", "Holes and the mapped partial tail are zero with only mapped blocks counted", filesystem_read::holes_and_tail),
        case("readdir-resume", "Small directory reads and cookie seeks enumerate 5000 names exactly once", filesystem_read::readdir_resume),
        case("read-only-refusals", "Write, create and unlink are refused with EROFS", filesystem_read::read_only_refusals),
    ]),
    category("write", "File and directory operations commit through transactions", &[
        case("remount-reads-back", "An fsynced tree reads back unchanged after remount", filesystem_write::remount_reads_back),
        case("rename-replace-atomic", "Rename replacement preserves open files and publishes the new name atomically", filesystem_write::rename_replace_atomic),
        case("unlinked-open-file", "An unlinked open file remains readable until close and is gone after remount", filesystem_write::unlinked_open_file),
        case("truncate-sparse", "Sparse writes and truncate preserve data and zero-filled holes after remount", filesystem_write::truncate_sparse),
        case("mmap-msync", "Shared mapped stores survive MS_SYNC and remount", filesystem_write::mmap_msync),
        case("commit-without-fsync", "The periodic commit makes an unfsynced write durable", filesystem_write::commit_without_fsync),
    ]),
    category("enospc", "Space reservation: ENOSPC with nothing changed, freeing from the reserve", &[
        case("fill-enospc-unchanged", "A failed write leaves the tree unchanged across remount", filesystem_enospc::fill_enospc_unchanged),
        case("delete-when-full", "Unlink, rmdir and truncate succeed on a full filesystem", filesystem_enospc::delete_when_full),
        case("bavail-excludes-reserve", "Available blocks exclude the reserve", filesystem_enospc::bavail_excludes_reserve),
    ]),
    category("checksum", "Corrupt data and nodes return EIO and never panic", &[
        case("data-flip-eio", "Corrupt data returns EIO without making the mount read-only", filesystem_checksum::data_flip_eio),
        case("node-flip-eio-readonly", "Corrupt metadata returns EIO and makes the mount read-only", filesystem_checksum::node_flip_eio_readonly),
    ]),
    category("scrub", "Scrub finds and names corrupted blocks", &[
        case("scrub-names-block", "Scrub reports the corrupted data block", filesystem_checksum::scrub_names_block),
        case("scrub-recorded", "Scrub results survive a remount", filesystem_checksum::scrub_recorded),
    ]),
    category("snapshots", "Read-only snapshots, writable clones and resumable deletion", &[
        case("readonly-snapshot-frozen", "Read-only snapshots preserve original bytes and refuse writes", filesystem_snapshots::readonly_snapshot_frozen),
        case("clone-diverges", "Writable clones diverge from the live root", filesystem_snapshots::clone_diverges),
        case("delete-returns-space", "Deleting a snapshot returns its data blocks", filesystem_snapshots::delete_returns_space),
        case("delete-resumes-after-remount", "Snapshot deletion resumes after remount", filesystem_snapshots::delete_resumes_after_remount),
    ]),
    category("new-disk", "A person makes a file system on a new disk and mounts it", &[
        case("breenfs-made-here", "A BreenFS made here is found by its name, keeps a file over a remount, and is not replaced unasked", new_disk::breenfs_made_here),
        case("ext4-made-here", "An ext4 made here without options is written, filled to its end, and whole after that", new_disk::ext4_made_here),
        case("ext4-room-of-deleted", "On a full ext4, a write to an open file and a new folder have the room of a file that was just deleted", new_disk::ext4_room_of_deleted),
        case("ext4-told-read-only", "mount says that an ext4 with a feature that is not written becomes read-only, why, and what to do", new_disk::ext4_told_read_only),
        case("partition-beside-mounted", "With one partition mounted, its disk takes a new table and another partition, and refuses each write to the mounted one", new_disk::partition_beside_a_mounted_one),
    ]),
    category("test-root", "Every suite runs with the test root on the copy-on-write filesystem", &[
        case("root-is-breenfs", "The test root is mounted as breenfs", root_is_breenfs),
        case("mtime-ns", "Writes to two files in the same second have ordered nanosecond mtimes", mtime_ns),
        case("keep-size", "Preallocation keeps EOF, contents, and file offset", archive_metadata::keep_size),
        case("punch-hole", "A punched range frees whole blocks and zeroes its edges", archive_metadata::punch_hole),
        case("zero-range", "Zeroing allocates holes and obeys KEEP_SIZE", archive_metadata::zero_range),
        case("rmdir-loop", "Empty directories and their parents can be removed repeatedly", archive_metadata::rmdir_loop),
        case("vt-lock", "Only root can lock and unlock foreground switching", archive_metadata::vt_lock),
        case("seek-holes", "Sparse seeks find data and holes and preserve the cursor on failure", archive_metadata::seek),
        case("xattr-root", "Root can manage extended attributes through paths, links, and descriptors", archive_metadata::root),
        case("xattr-user", "Non-root extended attributes enforce namespaces and file permissions", archive_metadata::user),
        case("noatime", "Only the owner or a privileged caller can suppress read timestamps", archive_metadata::noatime),
        case("iflags-immutable", "An immutable file or directory refuses every change, root's included", storage_needs::immutable),
        case("iflags-append", "An append-only file only grows, and an append-only directory loses no names", storage_needs::append),
        case("fiemap", "FIEMAP reports stored runs and holes, and FIBMAP a block, to root", storage_needs::fiemap),
        case("fitrim", "FITRIM is EOPNOTSUPP to root and BLKDISCARD needs a node open for writing", storage_needs::fitrim),
        case("blkpg", "BLKPG adds, resizes, and deletes a partition in the kernel's copy of a GPT table", storage_needs::blkpg_partition),
        case("rename-exchange", "RENAME_EXCHANGE swaps two names in one step, across directories and kinds", storage_needs::rename_exchange),
        case("fsfreeze", "FIFREEZE holds the scratch volume's writers until FITHAW, for root only", fs_freeze_acl::fsfreeze),
        case("freeze-acl-tmpfs", "tmpfs and ext2 refuse FIFREEZE with EOPNOTSUPP, neither has an ACL on a plain folder, and access and default ACLs work on tmpfs as on BreenFS", fs_freeze_acl::other_filesystems),
        case("acl-access", "An access ACL grants named users what the mask allows, and only the owner sets it", fs_freeze_acl::acl_access),
        case("acl-default", "New files and directories inherit a default ACL instead of the umask", fs_freeze_acl::acl_default),
    ]),
]);

fn root_is_breenfs() -> CaseResult {
    let text = io(fs::read_to_string("/proc/mounts"))?;
    let roots: Vec<Vec<_>> = text.lines().map(|line| line.split_whitespace().collect())
        .filter(|fields: &Vec<_>| fields.len() == 6 && fields[1] == "/").collect();
    check(roots.len() == 1 && roots[0][2] == "breenfs", &format!("root mount is not breenfs: {roots:?}"))?;
    let path = std::ffi::CString::new("/").map_err(|e| e.to_string())?;
    let mut stats = sysfs::Statfs::default();
    #[cfg(target_arch = "x86_64")] const STATFS: u64 = 137;
    #[cfg(target_arch = "aarch64")] const STATFS: u64 = 43;
    let result = unsafe { libbreenix::syscall::raw::syscall2(STATFS, path.as_ptr() as u64, &mut stats as *mut _ as u64) } as i64;
    check(result == 0 && stats.f_type == filesystem_root::RootFs::Breenfs.magic() as i64,
        &format!("root statfs: result={result}, stats={stats:?}"))
}

fn io<T>(result: std::io::Result<T>) -> Result<T, String> { result.map_err(|e| e.to_string()) }

#[derive(Debug)]
struct CacheCounters { hits: u64, misses: u64, reads: u64, write_seq: u64, flush_seq: u64 }

fn cache_counters() -> Result<CacheCounters, String> {
    let text = io(fs::read_to_string("/proc/block/cache"))?;
    let mut rows = Vec::new();
    for line in text.lines() {
        let fields: Vec<_> = line.split_whitespace().collect();
        if fields.len() != 3 { return Err(format!("invalid cache counter row: {line}")); }
        let count = fields[1].parse::<u64>().map_err(|e| e.to_string())?;
        let sequence = fields[2].parse::<u64>().map_err(|e| e.to_string())?;
        rows.push((fields[0], count, sequence));
    }
    let names = ["hits", "misses", "device_reads", "device_writes", "pending_writes", "flushes"];
    if rows.len() != names.len() || rows.iter().zip(names).any(|(row, name)| row.0 != name) {
        return Err(format!("invalid cache counter table: {text:?}"));
    }
    Ok(CacheCounters { hits: rows[0].1, misses: rows[1].1, reads: rows[2].1, write_seq: rows[3].2,
        flush_seq: rows[5].2 })
}

struct CacheFile(PathBuf);
impl CacheFile {
    fn new(name: &str) -> Self { Self(PathBuf::from(format!("/tmp/filesystem-cache-{name}-{}", std::process::id()))) }
}
impl Drop for CacheFile { fn drop(&mut self) { let _ = fs::remove_file(&self.0); } }

fn mtime_ns() -> CaseResult {
    let build_path = CacheFile::new("build");
    let source_path = CacheFile::new("source");
    let mut build = io(File::create(&build_path.0))?;
    let mut source = io(File::create(&source_path.0))?;
    // Retry only a pair that straddles a wall-clock second.
    for _ in 0..3 {
        io(build.write_all(b"B"))?;
        io(source.write_all(b"S"))?;
        let a = sysfs::fstat(Fd::from_raw(build.as_raw_fd() as u64))?;
        let b = sysfs::fstat(Fd::from_raw(source.as_raw_fd() as u64))?;
        if a.st_mtime == b.st_mtime {
            let (first, second) = (a.st_mtime_nsec, b.st_mtime_nsec);
            return check(
                0 <= first && first < second && second < 1_000_000_000,
                &format!("same-second mtimes in ns: build={first}, source={second}"),
            );
        }
    }
    Err("no pair of writes landed in the same second".into())
}

fn reread_from_cache() -> CaseResult {
    let root = filesystem_root::declared()?;
    let expected = root_expectations::for_root(root);
    let path = CacheFile::new("reread");
    let data = vec![0x5a; REREAD_BYTES];
    { let mut file = io(File::create(&path.0))?; io(file.write_all(&data))?;
        // Design 1.2: publish dirty pages before measuring verified buffer hits.
        if root == filesystem_root::RootFs::Breenfs { io(file.sync_all())?; }
    }
    let mut first = Vec::new();
    io(io(File::open(&path.0))?.read_to_end(&mut first))?;
    check(first == data, "first read differs from written data")?;
    // Since E3-8 BreenFS serves file bytes from the page cache, not from
    // verified buffers, so its reread's hits are page-cache read hits; the
    // buffer cache must still see no miss and no device read (DEV-357(3c)).
    let breenfs = root == filesystem_root::RootFs::Breenfs;
    let pages_before = if breenfs { page_cache_read_hits()? } else { 0 };
    let before = cache_counters()?;
    let mut second = Vec::new();
    io(io(File::open(&path.0))?.read_to_end(&mut second))?;
    let after = cache_counters()?;
    let pages_after = if breenfs { page_cache_read_hits()? } else { 0 };
    check(second == data, "second read differs from written data")?;
    let (hits_before, hits_after) = if breenfs { (pages_before, pages_after) } else { (before.hits, after.hits) };
    check(reread_is_cached((hits_before, before.misses, before.reads),
        (hits_after, after.misses, after.reads), expected.cache_block_bytes),
        &format!("reread cache evidence failed: {before:?} -> {after:?}, page-cache read hits {pages_before} -> {pages_after}"))
}

/// `read_hits` of /proc/breenix/pagecache: cache pages reads copied without
/// filling them.
fn page_cache_read_hits() -> Result<u64, String> {
    let text = io(fs::read_to_string("/proc/breenix/pagecache"))?;
    let mut rows = text.lines().filter_map(|line| line.strip_prefix("read_hits "));
    let value = rows.next().ok_or_else(|| format!("no read_hits row: {text:?}"))?;
    if rows.next().is_some() {
        return Err(String::from("more than one read_hits row"));
    }
    value.parse::<u64>().map_err(|e| format!("read_hits {value:?}: {e}"))
}

/// A new file on ext2, whose writes go through the buffer cache: the root's
/// /tmp on an ext2 root, otherwise the ext2 volume a BreenFS-root boot
/// carries (/srv on the R240, /home on ARM64 QEMU).
fn ext2_cache_file(name: &str) -> Result<(CacheFile, File), CaseError> {
    let root = filesystem_root::declared()?;
    let text = io(fs::read_to_string("/proc/mounts"))?;
    let rows: Vec<Vec<_>> = text.lines().map(|line| line.split_whitespace().collect())
        .filter(|row: &Vec<_>| row.len() == 6).collect();
    let roots: Vec<_> = rows.iter().filter(|row| row[1] == "/").collect();
    check(roots.len() == 1 && roots[0][2] == root.name(),
        "root mount differs from the host declaration")?;
    // Prefer the root on default boots, otherwise exercise an ext2 mount the boot carries.
    let ext2 = rows.iter().find(|row| row[1] == "/" && row[2] == "ext2")
        .or_else(|| rows.iter().find(|row| row[2] == "ext2"));
    let Some(ext2) = ext2 else {
        return Err(CaseError::Skip("no ext2 mount in this boot (root is breenfs)".into()));
    };
    let directory = if ext2[1] == "/" { "/tmp" } else { ext2[1] };
    let path = CacheFile(PathBuf::from(directory)
        .join(format!("filesystem-cache-{name}-{}", std::process::id())));
    let file = io(File::create(&path.0))?;
    check(sysfs::fstatfs(Fd::from_raw(file.as_raw_fd() as u64))?.f_type == 0xef53,
        &format!("{name} file is not on ext2"))?;
    Ok((path, file))
}

/// write(2): "A successful return from write() does not make any guarantee that
/// data has been committed to disk." open(2) has that for O_SYNC, fsync(2) for
/// what came before it, and sync(2) for everything. What the disk has is read
/// from the disk, past the mount.
fn synced_writes_on_disk() -> CaseResult {
    use std::os::unix::fs::OpenOptionsExt;
    const O_SYNC: i32 = 0o4010000;
    extern "C" {
        fn sync();
    }
    let (path, file) = ext2_cache_file("synced-writes")?;
    let name = path.0.to_str().ok_or("the file's path")?;
    let device = ext2_disk::device_of(name)?.ok_or("the file's mount has no disk")?;
    let mut content = Vec::new();
    let mut write = |file: &File, byte: u8| {
        let at = content.len() as u64;
        content.resize(content.len() + 3000, byte);
        io(file.write_all_at(&[byte; 3000], at)).map(|()| content.clone())
    };
    let on_disk = |after: &str, expected: &[u8]| {
        let found = ext2_disk::read(&device, name)?;
        let same = found.iter().zip(expected).take_while(|(found, expected)| found == expected).count();
        check(found == expected, &format!("after {after}, {device} has {} bytes of the file, and {same} of {} as written",
            found.len(), expected.len()))
    };
    let through = io(File::options().write(true).custom_flags(O_SYNC).open(&path.0))?;
    on_disk("a write through O_SYNC", &write(&through, b'o')?)?;
    let expected = write(&file, b'f')?;
    io(file.sync_all())?;
    on_disk("fsync", &expected)?;
    let expected = write(&file, b'p')?;
    let seen = io(Command::new("/bin/cat").arg(&path.0).output())?;
    check(seen.status.success() && seen.stdout == expected,
        &format!("cat ended with {}, and got {} bytes of {}", seen.status, seen.stdout.len(), expected.len()))?;
    // SAFETY: sync(2) takes nothing.
    unsafe { sync() };
    on_disk("sync", &expected)
}

/// The root file's fsync. On ext2 the flush goes through the buffer cache
/// and follows the file's last counted write. BreenFS writes a journal entry
/// and flushes the device outside the buffer cache (design 3.2;
/// journal_space::a_journalled_fsync_bypasses_the_buffer_cache_counters), or,
/// on a mount without a journal, as a persistent install's root is, makes a
/// checkpoint. So there the root's own count of device flushes, which has both,
/// must advance across the fsync.
fn fsync_flush() -> CaseResult {
    if filesystem_root::declared()? == filesystem_root::RootFs::Breenfs {
        return breenfs_fsync_flush();
    }
    let (_path, mut file) = ext2_cache_file("fsync")?;
    io(file.write_all(&[0x37; 4096]))?;
    let after_write = cache_counters()?;
    io(file.sync_all())?;
    let after_sync = cache_counters()?;
    check(after_write.write_seq != 0 && after_sync.flush_seq > after_write.write_seq,
        &format!("flush did not follow write: {after_write:?} -> {after_sync:?}"))
}

fn on_breenfs(file: &File) -> CaseResult {
    check(sysfs::fstatfs(Fd::from_raw(file.as_raw_fd() as u64))?.f_type
        == filesystem_root::RootFs::Breenfs.magic() as i64, "the file is not on the BreenFS root")
}

fn breenfs_fsync_flush() -> CaseResult {
    let path = CacheFile::new("fsync");
    let mut file = io(File::create(&path.0))?;
    on_breenfs(&file)?;
    io(file.write_all(&[0x37; 4096]))?;
    let before = root_flushes()?;
    io(file.sync_all())?;
    let after = root_flushes()?;
    check(after > before, &format!("the root's fsync issued no device flush: device_flushes {before} -> {after}"))
}

fn root_flushes() -> Result<u64, String> {
    breenfs_flushes::root_flushes(&io(fs::read_to_string("/proc/breenix/fs-mutation-costs"))?, "device_flushes")
}

/// open(2): a write through O_SYNC returns as though an fsync(2) followed it, and
/// one through O_DSYNC as though an fdatasync(2) did. fcntl(2): F_GETFL has the
/// flags, and F_SETFL changes neither.
fn o_sync_flush() -> CaseResult {
    use std::os::unix::fs::OpenOptionsExt;
    #[repr(C)]
    struct IoVec(*const u8, usize);
    extern "C" {
        fn fcntl(fd: i32, command: i32, ...) -> i32;
        fn writev(fd: i32, vectors: *const IoVec, count: i32) -> isize;
        fn pwritev(fd: i32, vectors: *const IoVec, count: i32, offset: i64) -> isize;
    }
    const F_GETFL: i32 = 3;
    const F_SETFL: i32 = 4;
    const O_APPEND: i32 = 0o2000;
    const O_DSYNC: i32 = 0o10000;
    const O_SYNC: i32 = 0o4010000;
    if filesystem_root::declared()? != filesystem_root::RootFs::Breenfs {
        // synced-writes-on-disk looks at ext2's disk itself.
        return Ok(());
    }
    let path = CacheFile::new("o-sync");
    for flag in [O_SYNC, O_DSYNC] {
        let mut file = io(File::options().create(true).write(true).custom_flags(flag).open(&path.0))?;
        on_breenfs(&file)?;
        let fd = file.as_raw_fd();
        let word = || unsafe { fcntl(fd, F_GETFL) };
        check(word() & O_SYNC == flag, &format!("F_GETFL is {:#o} for {flag:#o}", word()))?;
        check(unsafe { fcntl(fd, F_SETFL, O_APPEND) } == 0 && word() & O_SYNC == flag
            && unsafe { fcntl(fd, F_SETFL, 0) } == 0 && word() & O_SYNC == flag,
            &format!("F_SETFL changed {flag:#o} to {:#o}", word()))?;
        let bytes = [0x4d; 5000];
        let pair = [IoVec(bytes.as_ptr(), 700), IoVec(bytes.as_ptr(), 900)];
        let mut whole = |way: &str, length: usize, write: &mut dyn FnMut(&mut File) -> std::io::Result<usize>| {
            let before = root_flushes()?;
            let written = io(write(&mut file))?;
            let after = root_flushes()?;
            check(written == length && after > before,
                &format!("{way} with {flag:#o} wrote {written} of {length}, device_flushes {before} -> {after}"))
        };
        let vectored = |result: isize| if result < 0 { Err(std::io::Error::last_os_error()) } else { Ok(result as usize) };
        whole("write", bytes.len(), &mut |file| file.write(&bytes))?;
        whole("pwrite", bytes.len(), &mut |file| file.write_at(&bytes, 9000))?;
        whole("writev", 1600, &mut |_| vectored(unsafe { writev(fd, pair.as_ptr(), 2) }))?;
        whole("pwritev", 1600, &mut |_| vectored(unsafe { pwritev(fd, pair.as_ptr(), 2, 30000) }))?;
    }
    Ok(())
}

struct Mount { dir: PathBuf, child: Option<Child>, output: Option<ChildStdout>, mounted: bool }
impl Mount {
    fn start() -> Result<Self, String> {
        let dir = PathBuf::from(format!("/tmp/filesystem-interface-{}", std::process::id()));
        io(fs::create_dir(&dir))?;
        let mut mount = Self { dir, child: None, output: None, mounted: false };
        let mut child = io(Command::new("/usr/libexec/breenix/memfsd_test").arg(&mount.dir)
            .stdout(Stdio::piped()).spawn())?;
        mount.output = child.stdout.take();
        mount.child = Some(child);
        mount.mounted = true;
        let output = mount.output.as_mut().ok_or("missing daemon output")?;
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut line = Vec::new();
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() { return Err("daemon acknowledgement watchdog expired".into()); }
            let mut poll = [sysio::PollFd::new(Fd::from_raw(output.as_raw_fd() as u64), sysio::poll_events::POLLIN)];
            sysio::poll(&mut poll, left.as_millis().min(10_000) as i32).map_err(|e| e.to_string())?;
            if poll[0].revents == 0 { continue; }
            let mut byte = [0];
            if io(output.read(&mut byte))? == 0 { return Err("daemon exited before acknowledgement".into()); }
            if byte[0] == b'\n' { break; }
            line.push(byte[0]);
            if line.len() >= 80 { return Err("oversized daemon acknowledgement".into()); }
        }
        if line != b"READY" { return Err("daemon did not acknowledge mount".into()); }
        Ok(mount)
    }
    fn finish(mut self) -> CaseResult {
        sysfs::umount2(self.dir.to_str().ok_or("mount path encoding")?, 0)?;
        self.mounted = false;
        if let Some(mut child) = self.child.take() {
            let status = io(child.wait())?;
            check(status.success(), &format!("daemon failed: {status}"))?;
        }
        io(fs::remove_dir_all(&self.dir))?;
        Ok(())
    }
}
impl Drop for Mount {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() { let _ = child.kill(); let _ = child.wait(); }
        if self.mounted && sysfs::umount2(self.dir.to_str().unwrap_or(""), 0).is_ok() { self.mounted = false; }
        if !self.mounted { let _ = fs::remove_dir_all(&self.dir); }
    }
}

fn mounts_listed() -> CaseResult {
    let root = filesystem_root::declared()?;
    let mount = Mount::start()?;
    let text = io(fs::read_to_string("/proc/mounts"))?;
    for (path, kind, options) in [("/", root.name(), "rw"), ("/dev", "devfs", "rw"),
        ("/proc", "proc", "rw"), (mount.dir.to_str().ok_or("mount path encoding")?, "ufs", "rw")] {
        let matches: Vec<_> = text.lines().filter_map(|line| {
            let fields: Vec<_> = line.split_whitespace().collect();
            (fields.len() == 6 && fields[1] == path).then_some(fields)
        }).collect();
        check(matches.len() == 1 && matches[0][2] == kind && matches[0][3] == options,
            &format!("mount {path} expected {kind} {options}, got {matches:?}"))?;
    }
    mount.finish()
}
fn cross_mount_exdev() -> CaseResult {
    let mount = Mount::start()?;
    let root_file = mount.dir.with_extension("file");
    let user_file = mount.dir.join("file");
    io(fs::write(&root_file, b"root"))?;
    io(fs::write(&user_file, b"user"))?;
    for (from, to) in [(&root_file, mount.dir.join("link")), (&user_file, mount.dir.with_extension("link"))] {
        let result = fs::hard_link(from, &to);
        check(result.as_ref().err().and_then(|e| e.raw_os_error()) == Some(18), &format!("link expected EXDEV: {result:?}"))?;
        let result = fs::rename(from, &to);
        check(result.as_ref().err().and_then(|e| e.raw_os_error()) == Some(18), &format!("rename expected EXDEV: {result:?}"))?;
    }
    io(fs::remove_file(root_file))?;
    mount.finish()
}
fn statfs_per_mount() -> CaseResult {
    let root = filesystem_root::declared()?;
    let mount = Mount::start()?;
    let mut ids = Vec::new();
    for (path, expected) in [("/", root.magic() as i64), ("/dev", 0x1373), ("/proc", 0x9fa0),
        (mount.dir.to_str().ok_or("mount path encoding")?, 0x55465331)] {
        let path = std::ffi::CString::new(path).map_err(|e| e.to_string())?;
        let mut stats = sysfs::Statfs::default();
        #[cfg(target_arch = "x86_64")] const STATFS: u64 = 137;
        #[cfg(target_arch = "aarch64")] const STATFS: u64 = 43;
        let result = unsafe { libbreenix::syscall::raw::syscall2(STATFS, path.as_ptr() as u64, &mut stats as *mut _ as u64) } as i64;
        check(result == 0 && stats.f_type == expected, &format!("statfs {path:?}: result={result}, stats={stats:?}"))?;
        check(stats.f_fsid != [0, 0] && !ids.contains(&stats.f_fsid), &format!("statfs {path:?} has duplicate or zero fsid {:?}", stats.f_fsid))?;
        ids.push(stats.f_fsid);
    }
    mount.finish()
}
fn ino_consistent() -> CaseResult {
    let dir = PathBuf::from(format!("/tmp/filesystem-inode-{}", std::process::id()));
    io(fs::create_dir(&dir))?;
    let path = dir.join("file");
    io(fs::write(&path, b"inode"))?;
    let file = io(File::open(&path))?;
    let stat = io(fs::metadata(&path))?.ino();
    let fstat = io(file.metadata())?.ino();
    let mut found = None;
    for entry in io(fs::read_dir(&dir))? {
        let entry = io(entry)?;
        if entry.file_name() == "file" { found = Some(entry.ino()); }
    }
    let result = check(stat != 0 && stat == fstat && found == Some(stat), &format!("inode mismatch: stat={stat}, fstat={fstat}, getdents={found:?}"));
    drop(file);
    io(fs::remove_dir_all(dir))?;
    result
}

fn power_cut_writer(root: filesystem_root::RootFs) -> CaseResult {
    check(root == filesystem_root::RootFs::Breenfs, "power-cut writer requires a breenfs test root")?;
    root_is_breenfs()?;
    io(fs::create_dir("/crash"))?;
    let mut log = io(fs::OpenOptions::new().read(true).append(true).create_new(true).open("/crash/log"))?;
    io(log.sync_all())?;
    io(File::open("/crash").and_then(|dir| dir.sync_all()))?;
    io(File::open("/").and_then(|dir| dir.sync_all()))?;
    let mut nonce = [0; 8];
    let received = libbreenix::crypto::rand::getrandom_bytes(&mut nonce);
    check(received == Ok(nonce.len()), "could not get a power-cut writer nonce")?;
    let nonce = u64::from_le_bytes(nonce);
    let mut serial = std::io::stdout().lock();
    io(writeln!(serial, "\nSUITE filesystem START cases=1 only=power-cut/writer nonce={nonce:016x}"))?;
    io(serial.flush())?;
    io(filesystem_power_cut::write_records(&mut log, &mut serial, nonce, File::sync_all, |log, seq| {
        use libbreenix::syscall::{nr, raw};
        let result = unsafe { raw::syscall3(nr::IOCTL, log.as_raw_fd() as u64, fault_abi::ARM_PUBLICATION, seq) } as i64;
        match result {
            0 | -25 => Ok(false), // ENOTTY on production kernels.
            1 => {
                // posix_fadvise (kernel/src/syscall/fs.rs) and its DONTNEED advice.
                #[cfg(target_arch = "x86_64")] const FADVISE: u64 = 221;
                #[cfg(target_arch = "aarch64")] const FADVISE: u64 = 223;
                const POSIX_FADV_DONTNEED: u64 = 4;
                let raw_result = |result: i64| match result {
                    0 => Ok(()),
                    error => Err(std::io::Error::from_raw_os_error((-error) as i32)),
                };
                filesystem_power_cut::probe_record(log, nonce, seq + 1, File::sync_all,
                    // SAFETY: sync takes no arguments and touches no user memory.
                    |_| raw_result(unsafe { raw::syscall0(nr::SYNC) } as i64),
                    // SAFETY: posix_fadvise takes four integers and touches no user memory.
                    |file, offset, len| raw_result(unsafe {
                        raw::syscall4(FADVISE, file.as_raw_fd() as u64, offset, len, POSIX_FADV_DONTNEED)
                    } as i64),
                    |file, offset, buf| file.read_at(buf, offset))?;
                Ok(true)
            }
            error => Err(std::io::Error::from_raw_os_error((-error) as i32)),
        }
    }))?;
    io(filesystem_power_cut::diagnostic_done(&mut serial, "power-cut/writer"))?;
    drop(serial);
    diagnostic_idle()
}

fn diagnostic_idle() -> ! {
    loop {
        std::thread::sleep(Duration::from_secs(60));
    }
}

fn power_cut_recovery() -> CaseResult {
    root_is_breenfs()?;
    let mut log = io(File::open("/crash/log"))?;
    let mut digest = libbreenix::crypto::sha256::Sha256::new();
    let mut bytes = 0u64;
    let mut buffer = [0; 4096];
    loop {
        let read = io(log.read(&mut buffer))?;
        if read == 0 {
            break;
        }
        digest.update(&buffer[..read]);
        bytes += read as u64;
    }
    check(bytes > 0 && bytes % 4096 == 0, "recovered crash log is empty or torn")?;
    let hex: String = digest.finalize().iter().map(|byte| format!("{byte:02x}")).collect();
    let mut serial = std::io::stdout().lock();
    io(writeln!(serial, "\nBREENFS POWER-CUT RECOVERY root-is-breenfs bytes={bytes} sha256={hex}"))?;
    io(filesystem_power_cut::diagnostic_done(&mut serial, "power-cut/recovery"))?;
    drop(serial);
    diagnostic_idle()
}

fn main() {
    let root = match filesystem_root::declared() {
        Ok(root) => root,
        Err(error) => { println!("SUITE filesystem ERROR {error}"); std::process::exit(1); }
    };
    println!("SUITE filesystem ROOT {}", root.name());
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    let selected = match args.as_slice() {
        [flag, name] if flag == "--case" => Some(name.as_str()),
        [flag, name, hostkeys, _] if flag == "--case" && hostkeys == "--hostkeys" => Some(name.as_str()),
        _ => None,
    };
    if selected == Some("power-cut/recovery") {
        if let Err(error) = power_cut_recovery() {
            println!("SUITE filesystem ERROR power-cut/recovery: {error:?}");
            std::process::exit(1);
        }
        return;
    }
    let writer_selected = selected == Some("power-cut/writer");
    if writer_selected {
        if let Err(error) = power_cut_writer(root) {
            println!("SUITE filesystem ERROR power-cut/writer: {error:?}");
            std::process::exit(1);
        }
        return;
    }
    if root == filesystem_root::RootFs::Breenfs {
        // A progress panel owns tty1 and independently vetoes VT_ACTIVATE.
        // Leave the console to the VT case until the final results panel.
        if matches!(selected, None | Some("breenfs-console" | "test-root" | "test-root/vt-lock")) {
            suite(SUITE.id, SUITE.title, SUITE.categories).defer_display().run();
        } else {
            SUITE.run();
        }
    }
    suite(SUITE.id, SUITE.title, &SUITE.categories[..SUITE.categories.len() - 1]).run()
}
