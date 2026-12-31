//! An open directory of /dev that holds one device: /dev/input and /dev/net.
use super::entries::{Folder, FOLDER_MODE};
use crate::{
    ipc::object::IpcFile,
    syscall::{errno::*, fs::Stat, userptr},
};

#[derive(Debug)]
pub struct Directory {
    folder: &'static Folder,
    position: spin::Mutex<usize>,
}
impl Directory {
    pub fn open(folder: &'static Folder) -> Self {
        Self { folder, position: spin::Mutex::new(0) }
    }
}
impl IpcFile for Directory {
    fn virtual_directory(&self) -> Option<&str> {
        Some(self.folder.path)
    }
    fn as_any(&self) -> &dyn core::any::Any {
        self
    }
    fn fill_stat(&self, st: &mut Stat) {
        st.st_dev = 0xffff0002;
        st.st_ino = self.folder.ino;
        st.st_mode = FOLDER_MODE;
        st.st_nlink = 2;
        st.st_blksize = 4096;
    }
    fn read(&self, _buf: u64, _count: usize) -> Result<u64, u64> {
        Err(EISDIR as u64)
    }
    fn getdents(&self, dirp: u64, count: usize) -> Result<u64, u64> {
        let device = super::lookup(self.folder.device).map_or(0, |device| device.device_type.inode());
        let entries = [(self.folder.ino, 4u8, "."), (1, 4, ".."), (device, 2, self.folder.entry)];
        let mut position = self.position.lock();
        // An entry takes 19 bytes and its name, whose longest is `events`, rounded up to 8.
        let mut bytes = alloc::vec::Vec::new();
        bytes.try_reserve_exact(entries.len() * 32).map_err(|_| ENOMEM as u64)?;
        let mut next = *position;
        for &(ino, kind, name) in entries.iter().skip(*position) {
            let size = (19 + name.len() + 1 + 7) & !7;
            if bytes.len() + size > count {
                break;
            }
            next += 1;
            bytes.extend_from_slice(&ino.to_le_bytes());
            bytes.extend_from_slice(&(next as i64).to_le_bytes());
            bytes.extend_from_slice(&(size as u16).to_le_bytes());
            bytes.push(kind);
            bytes.extend_from_slice(name.as_bytes());
            bytes.resize(bytes.len() + size - 19 - name.len(), 0);
        }
        if next == *position && next < entries.len() {
            return Err(EINVAL as u64);
        }
        userptr::write_user_bytes(dirp, bytes.as_ptr(), bytes.len())?;
        *position = next;
        Ok(bytes.len() as u64)
    }
    fn seek(&self, offset: i64, whence: i32) -> Result<u64, u64> {
        if whence != 0 || !(0..=3).contains(&offset) {
            return Err(EINVAL as u64);
        }
        *self.position.lock() = offset as usize;
        Ok(offset as u64)
    }
}
