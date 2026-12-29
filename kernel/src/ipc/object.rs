//! Shared descriptor operations for IPC objects.
use crate::syscall::errno::EINVAL;
use alloc::vec::Vec;
use core::ops::Range;

/// Puts the bytes of one read in the caller's buffers. A short copy is an error.
pub type Deliver<'a> = dyn FnMut(&[u8]) -> Result<(), u64> + 'a;
/// Puts bytes at a place of the caller's buffers, and says how many they took.
pub type Scatter<'a> = dyn FnMut(usize, &[u8]) -> usize + 'a;
/// Gives a range of the bytes that one call writes, from the caller's buffers.
pub type Gather<'a> = dyn FnMut(Range<usize>) -> Result<Vec<u8>, u64> + 'a;

/// Where one write begins: at the description's position, at the end of the file
/// (O_APPEND), at the end while the position stays (pwritev2(2) with O_APPEND and an
/// offset), or at the offset that pwrite(2) names.
#[derive(Clone, Copy, Debug)]
pub enum WriteAt {
    Position,
    End,
    Append,
    Offset(u64),
}

/// Close hooks may run under PROCESS_MANAGER: object locks only, no wake or signal.
pub trait IpcFile: Send + Sync + core::fmt::Debug {
    fn as_any(&self) -> &dyn core::any::Any;
    fn fill_stat(&self, st: &mut crate::syscall::fs::Stat);
    /// What /proc/PID/fd shows for an object without a path (proc_pid_fd(5)).
    fn link_text(&self) -> &'static str {
        "anon_inode:[ipc]"
    }
    /// The object's own lines of /proc/PID/fdinfo (proc_pid_fdinfo(5)).
    fn describe(&self, _out: &mut dyn core::fmt::Write) -> core::fmt::Result {
        Ok(())
    }
    /// Synthetic directory used as the starting point of a relative lookup.
    fn virtual_directory(&self) -> Option<&str> {
        None
    }
    fn truncate(&self, _len: u64) -> Result<(), u64> {
        Err(EINVAL as u64)
    }
    /// fallocate(2) of `offset` to `end`, with a mode that `falloc::validate`
    /// took: ENODEV for an object that is no file.
    fn allocate(&self, _mode: u32, _offset: u64, _end: u64) -> Result<(), u64> {
        Err(crate::syscall::errno::ENODEV as u64)
    }
    /// Filesystem identity for fstatfs; shared memory defaults to TMPFS_MAGIC.
    fn statfs_magic(&self) -> u64 {
        0x01021994
    }
    fn poll_events(&self) -> i16 {
        0
    }
    /// The queue woken when `poll_events` may have changed, for poll, select and epoll to
    /// sleep on; None says that it never changes.
    fn poll_queue(&self) -> Option<alloc::sync::Arc<crate::task::waitqueue::WaitQueue>> {
        None
    }
    /// Counts that differ from an earlier look's once something has arrived to
    /// read, and once room has appeared to write, for edge-triggered epoll;
    /// None makes it report the object whenever it is ready. An object that is
    /// always ready has counts that never change.
    ///
    /// Epoll reads the counts and then `poll_events`, and takes a count it has
    /// recorded as reported. So a count moves only once `poll_events` can see
    /// what it counts. Seen early, the change would be recorded without being
    /// reported, and lost; seen late, it is at most reported twice.
    fn changes(&self) -> Option<(u64, u64)> {
        None
    }
    fn chmod(&self, _mode: u32, _cred: &crate::fs::permissions::Credentials) -> Result<(), u64> {
        Err(EINVAL as u64)
    }
    fn chown(
        &self,
        _uid: u32,
        _gid: u32,
        _cred: &crate::fs::permissions::Credentials,
    ) -> Result<(), u64> {
        Err(EINVAL as u64)
    }
    fn write(&self, _bytes: &[u8], _append: bool) -> Result<u64, u64> {
        Err(EINVAL as u64)
    }
    /// Write with the shared open description's current O_NONBLOCK state.
    fn write_with_status(&self, bytes: &[u8], append: bool, _nonblocking: bool) -> Result<u64, u64> {
        self.write(bytes, append)
    }
    /// pwrite(2) and pwritev(2) for an object that `takes_offset`. A device
    /// without a position ignores the offset.
    fn write_at(&self, _offset: u64, bytes: &[u8]) -> Result<u64, u64> {
        self.write(bytes, false)
    }
    /// fsync(2) and fdatasync(2): EINVAL for an object that has no synchronization.
    fn sync(&self) -> Result<(), u64> {
        Err(EINVAL as u64)
    }
    /// Whether a longer read or write goes on where one of the most bytes that the
    /// object takes at once ended, as a file's does. A whole call is then one
    /// `read_whole` or `write_whole`.
    fn goes_on(&self) -> bool {
        false
    }
    /// One read at the position, for an object that `goes_on`: up to `count`
    /// bytes, which no other read of the description gets as well.
    fn read_whole(&self, _count: usize, _scatter: &mut Scatter) -> Result<u64, u64> {
        Err(EINVAL as u64)
    }
    /// One write of `count` bytes, for an object that `goes_on`: no other write,
    /// of any description, comes between its bytes.
    fn write_whole(&self, _count: usize, _at: WriteAt, _gather: &mut Gather) -> Result<u64, u64> {
        Err(EINVAL as u64)
    }
    /// Bytes to snapshot for one write. Stream-like objects may accept a prefix;
    /// record-oriented objects retain the complete request by default.
    fn write_buffer_size(&self, requested: usize) -> usize {
        requested
    }
    fn seek(&self, _offset: i64, _whence: i32) -> Result<u64, u64> {
        Err(29)
    }
    /// Whether pread(2) and pwrite(2) may name this object. A device without a
    /// position ignores the offset; an object that is not a device gives ESPIPE.
    fn takes_offset(&self) -> bool {
        false
    }
    /// pread(2) and preadv(2) for an object that `takes_offset`: one read of at
    /// most `count` bytes. A record that `deliver` fails on stays to be read.
    fn read_at(&self, _count: usize, _offset: u64, _nonblocking: bool, _deliver: &mut Deliver) -> Result<u64, u64> {
        Err(EINVAL as u64)
    }
    /// Serialize F_SETFL with object attribute changes. Called after releasing
    /// PROCESS_MANAGER; queues hold their attribute lock while invoking update.
    fn update_status_flags(&self, update: &mut dyn FnMut()) {
        update();
    }
    /// Called after PM is released; the implementation owns its shared
    /// directory cookie and advances it only after copying records succeeds.
    fn getdents(&self, _dirp: u64, _count: usize) -> Result<u64, u64> {
        Err(20)
    }
    /// read(2) into user memory at `buf`, called after PM is released.
    fn read(&self, _buf: u64, _count: usize) -> Result<u64, u64> {
        Err(EINVAL as u64)
    }
    /// Whether a read gives whole records, by `read_records`.
    fn has_records(&self) -> bool {
        false
    }
    /// One read of at most `count` bytes by read(2), or by readv(2) over all of its
    /// buffers, for an object that `has_records`. Too few bytes for one, none among
    /// them, is an error.
    fn read_records(&self, _count: usize, _nonblocking: bool, _deliver: &mut Deliver) -> Result<u64, u64> {
        Err(EINVAL as u64)
    }
    /// Whether read(2) of no bytes gets the object's own answer, an error or a wait,
    /// and not 0.
    fn answers_empty_read(&self) -> bool {
        self.has_records()
    }
    /// Read with the shared open description's current O_NONBLOCK state.
    fn read_with_status(&self, buf: u64, count: usize, nonblocking: bool) -> Result<u64, u64> {
        if !self.has_records() {
            return self.read(buf, count);
        }
        let mut to = buf;
        self.read_records(count, nonblocking, &mut |bytes| {
            crate::syscall::userptr::write_user_bytes(to, bytes.as_ptr(), bytes.len())?;
            to = to.wrapping_add(bytes.len() as u64);
            Ok(())
        })
    }
    fn on_close(&self, _pid: crate::process::ProcessId) {}
}

/// The bytes of linux_dirent64 records one IPC directory read stages before
/// copying them out: 3 records of a 255-byte name fit, and past that the
/// call returns a short batch, which getdents(2) permits.
pub const DIRENT_BATCH: usize = 1024;

/// linux_dirent64 records staged on the stack, so listing an IPC directory
/// has no allocation to refuse: getdents(2) lists no ENOMEM. A record holds
/// d_ino at 0, d_off at 8, d_reclen at 16, d_type at 18 and the name at 19,
/// NUL-terminated and zero-padded to a multiple of 8 bytes.
pub struct DirentBatch {
    bytes: [u8; DIRENT_BATCH],
    len: usize,
}

impl DirentBatch {
    pub const fn new() -> Self {
        Self { bytes: [0; DIRENT_BATCH], len: 0 }
    }

    /// Append one record whose d_off is `next`, if it fits in the caller's
    /// `count` bytes and in the batch; false when it does not.
    pub fn push(&mut self, count: usize, ino: u64, next: u64, kind: u8, name: &[u8]) -> bool {
        let len = (19 + name.len() + 1 + 7) & !7;
        if self.len + len > count.min(DIRENT_BATCH) {
            return false;
        }
        let record = &mut self.bytes[self.len..self.len + len];
        record.fill(0);
        record[..8].copy_from_slice(&ino.to_ne_bytes());
        record[8..16].copy_from_slice(&next.to_ne_bytes());
        record[16..18].copy_from_slice(&(len as u16).to_ne_bytes());
        record[18] = kind;
        record[19..19 + name.len()].copy_from_slice(name);
        self.len += len;
        true
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes[..self.len]
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
}

/// IPC registrations belong to the process, including a close by another row
/// of a CLONE_THREAD group. Capture this before exec clears group membership.
pub fn close_owner(
    row: crate::process::ProcessId,
    thread_group_id: Option<u64>,
) -> crate::process::ProcessId {
    crate::process::ProcessId::new(thread_group_id.unwrap_or(row.as_u64()))
}

#[cfg(test)]
mod tests {
    use super::close_owner;
    use crate::process::ProcessId;

    #[test]
    fn close_owner_is_the_group_for_leaders_and_nonleaders() {
        assert_eq!(close_owner(ProcessId::new(20), None).as_u64(), 20);
        assert_eq!(close_owner(ProcessId::new(20), Some(20)).as_u64(), 20);
        assert_eq!(close_owner(ProcessId::new(21), Some(20)).as_u64(), 20);
    }
}
