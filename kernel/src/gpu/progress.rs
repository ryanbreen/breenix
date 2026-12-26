//! Synchronous request enrollment, and `kgpu`'s turn.
use super::*;

impl Core {
    /// Register synchronous request `serial`, take its holds and queue it. A request of the
    /// warm-up step carries the step's fence in `warm`; nobody waits for it.
    pub(super) fn start_sync(&mut self, serial: u64, req: Request, ctx: u32, holds: &[u32], reading: &[u32], warm: Option<u64>) -> Result<(), i64> {
        self.queue_sync(serial, req, ctx, holds, reading, warm)?;
        self.flush();
        Ok(())
    }

    /// Enroll DMA holds without notifying the device from a waiting caller.
    pub(super) fn queue_sync(&mut self, serial: u64, mut req: Request, ctx: u32, holds: &[u32], reading: &[u32], warm: Option<u64>) -> Result<(), i64> {
        if !self.can_queue(&req) {
            return Err(EIO);
        }
        // A reset between preparation and queueing invalidates resource identities.
        if holds.iter().any(|id| self.resources.get(id).is_none_or(|r| r.epoch != self.epoch || r.lost)) {
            return Err(EIO);
        }
        let mut held = Vec::new();
        let mut readers = Vec::new();
        held.try_reserve_exact(holds.len()).map_err(|_| ENOMEM)?;
        readers.try_reserve_exact(reading.len()).map_err(|_| ENOMEM)?;
        self.reserve_backlog(1)?;
        self.syncs.try_reserve(1).map_err(|_| ENOMEM)?;
        if warm.is_none() {
            self.done.try_reserve(1).map_err(|_| ENOMEM)?;
        }
        req.prepare()?;
        if warm.is_none() {
            self.done.insert_reserved(serial, None);
        }
        held.extend_from_slice(holds);
        readers.extend_from_slice(reading);
        for id in holds {
            if let Some(r) = self.resources.get_mut(id) {
                r.holds += 1;
            }
        }
        let upload = req.is_upload().then(|| holds.first().copied().zip(req.fence())).flatten();
        self.syncs.insert_reserved(serial, SyncReq {
            upload, created: None, ctx, sent_ns: None, holds: held, reading: readers, failed: false,
            why: 0, warm,
        });
        req.admit();
        self.backlog.push_back((self.epoch, req));
        Ok(())
    }

    /// The waiter of `serial` left: drop its answer if it came, or when it comes.
    pub(super) fn abandon(&mut self, serial: u64) {
        self.done.remove(&serial);
    }

    /// `kgpu`'s turn: take the completions the device has returned and the watchdog's
    /// decisions, and send the queued requests that now fit.
    pub(super) fn pump(&mut self) {
        self.reap_all();
        self.watchdog(now_ns());
        self.flush();
    }
}
