//! `/dev/host-clipboard`: a byte stream to the computer that this machine runs
//! on, for its clipboard (`docs/gui/shared-clipboard.md`). The bytes are the
//! compositor's and the host's affair.
//!
//! It is the seat's, as sound and the screen are: root and the account whose
//! desktop is in front may open it, one at a time, and a descriptor of an
//! account that no longer has the seat reads end of file.

use super::seat::Admission;
use crate::drivers::virtio::serial_mmio::{announce, wake, Device, DEVICE};
use crate::ipc::object::IpcFile;
use crate::ipc::poll::events::{POLLHUP, POLLIN, POLLOUT};
use crate::sync::IrqSpinLock;
use crate::syscall::errno::{EAGAIN, EBUSY, EINTR, ENOMEM, ENXIO, EPIPE};
use crate::syscall::userptr;
use crate::task::park::{self, WaitEnd, WaitMode};
use crate::task::waitqueue::WaitQueue;
use crate::window::events::now_ns;
use alloc::sync::Arc;
use alloc::vec::Vec;

/// The most bytes one call moves.
const MOST: usize = 64 * 1024;
/// How long the device may take to name its port and to take an earlier close.
const OPEN_NS: u64 = 100_000_000;

/// Who has the port: the number of the open, and what let it in. The lock is
/// taken before `DEVICE`, and both also where a last reference drops, which can
/// be in the scheduler.
static OWNER: IrqSpinLock<(u64, Option<Admission>)> = IrqSpinLock::new((0, None));

#[derive(Debug)]
pub struct File(u64);

impl File {
    pub fn open(admission: Admission) -> Result<Arc<dyn IpcFile>, u64> {
        let wake = wake().ok_or(ENXIO as u64)?;
        let number = {
            let mut owner = OWNER.lock();
            if owner.1.is_some_and(|owner| owner.holds()) {
                return Err(EBUSY as u64);
            }
            *owner = (owner.0 + 1, Some(admission));
            owner.0
        };
        // From here on, whoever fails gives the port back.
        let file = Self(number);
        let until = now_ns() + OPEN_NS;
        let mut closed = false;
        loop {
            let ready = file.device(|device| {
                device.service();
                if !core::mem::replace(&mut closed, true) {
                    device.close();
                }
                let ready = device.is_closed() && device.host_is_there();
                if ready {
                    device.open();
                }
                ready
            });
            announce();
            if ready == Some(true) {
                break;
            }
            if ready.is_none() || now_ns() >= until {
                return Err(ENXIO as u64);
            }
            let news = || DEVICE.lock().as_ref().is_some_and(Device::has_news);
            let _ = park::wait(wake, news, Some(until), WaitMode::Uninterruptible);
        }
        Ok(Arc::try_new(file).map_err(|_| ENOMEM as u64)?)
    }

    /// Use the port, if it is still this file's. Whoever gives the device
    /// buffers calls `announce` after it.
    fn device<R>(&self, use_it: impl FnOnce(&mut Device) -> R) -> Option<R> {
        let owner = OWNER.lock();
        if owner.0 != self.0 || !owner.1.is_some_and(|owner| owner.holds()) {
            return None;
        }
        DEVICE.lock().as_mut().map(use_it)
    }

    /// Do `step` until it has moved something, or the port has ended.
    fn until_moved(&self, nonblocking: bool, mut step: impl FnMut() -> usize, wanted: i16) -> Result<usize, u64> {
        loop {
            let moved = step();
            announce();
            if moved != 0 {
                return Ok(moved);
            }
            let events = self.poll_events();
            if events & POLLHUP != 0 {
                return Ok(0);
            }
            if events & wanted != 0 {
                continue;
            }
            if nonblocking {
                return Err(EAGAIN as u64);
            }
            let wake = wake().ok_or(ENXIO as u64)?;
            match park::wait(wake, || self.poll_events() & (wanted | POLLHUP) != 0, None, WaitMode::Interruptible) {
                Ok(WaitEnd::Interrupted(errno)) => return Err(errno as u64),
                Ok(WaitEnd::NoMemory) => return Err(ENOMEM as u64),
                Ok(WaitEnd::Killed) | Err(_) => return Err(EINTR as u64),
                Ok(_) => {}
            }
        }
    }
}

impl Drop for File {
    /// The host is told at the next open, because this can run in the scheduler.
    fn drop(&mut self) {
        let mut owner = OWNER.lock();
        if owner.0 == self.0 {
            owner.1 = None;
        }
    }
}

impl IpcFile for File {
    fn as_any(&self) -> &dyn core::any::Any {
        self
    }

    fn fill_stat(&self, st: &mut crate::syscall::fs::Stat) {
        let device = super::DeviceType::HostClipboard;
        if let Some(node) = super::lookup_by_inode(device.inode()) {
            crate::syscall::fs::fill_device_stat(st, device, node.rdev());
        }
    }

    fn poll_events(&self) -> i16 {
        let events = self.device(|device| {
            device.service();
            let mut events = 0;
            if device.can_read() {
                events |= POLLIN;
            }
            if !device.host_is_there() {
                events |= POLLIN | POLLHUP;
            } else if device.can_write() {
                events |= POLLOUT;
            }
            events
        });
        announce();
        events.unwrap_or(POLLIN | POLLHUP)
    }

    fn poll_queue(&self) -> Option<Arc<WaitQueue>> {
        wake().cloned()
    }

    fn read(&self, buf: u64, count: usize) -> Result<u64, u64> {
        self.read_with_status(buf, count, false)
    }

    fn read_with_status(&self, buf: u64, count: usize, nonblocking: bool) -> Result<u64, u64> {
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(count.min(MOST)).map_err(|_| ENOMEM as u64)?;
        bytes.resize(count.min(MOST), 0);
        if bytes.is_empty() {
            return Ok(0);
        }
        // A page at a time, so that no interrupt waits for the whole copy.
        let step = || {
            let mut taken = 0;
            while taken < bytes.len() {
                match self.device(|device| device.read(&mut bytes[taken..])) {
                    Some(count) if count != 0 => taken += count,
                    _ => break,
                }
            }
            taken
        };
        let taken = self.until_moved(nonblocking, step, POLLIN)?;
        userptr::write_user_bytes(buf, bytes.as_ptr(), taken)?;
        Ok(taken as u64)
    }

    fn write_buffer_size(&self, requested: usize) -> usize {
        requested.min(MOST)
    }

    fn write(&self, bytes: &[u8], append: bool) -> Result<u64, u64> {
        self.write_with_status(bytes, append, false)
    }

    /// Send what fits, after a wait for room if there is none.
    fn write_with_status(&self, bytes: &[u8], _append: bool, nonblocking: bool) -> Result<u64, u64> {
        if bytes.is_empty() {
            return Ok(0);
        }
        let step = || {
            let mut sent = 0;
            while sent < bytes.len() {
                match self.device(|device| device.write(&bytes[sent..])) {
                    Some(count) if count != 0 => sent += count,
                    _ => break,
                }
            }
            sent
        };
        match self.until_moved(nonblocking, step, POLLOUT)? {
            0 => Err(EPIPE as u64),
            sent => Ok(sent as u64),
        }
    }
}
