//! Synchronous request enrollment and the QEMU progress readback.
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

    /// Drain queued QEMU rendering through a fenced one-pixel transfer of the drawn target.
    /// Publication still waits for the native render fences. kgpu sends the transfer, keeping
    /// device notification out of the waiter's CPU time; its own fence retains the DMA hold.
    pub(super) fn progress_readback(&mut self) {
        let reaper = REAPER.load(Ordering::Acquire);
        if reaper == 0 || crate::per_cpu::current_thread().is_none_or(|t| t.id == reaper) { return; }
        if self.queue_progress_readback() {
            // Waiters enroll only; kgpu owns device notification.
            SENT.fetch_add(1, Ordering::AcqRel);
            wake_reaper();
        }
    }

    /// Enroll one drain; the caller must hand it to kgpu or send it in this pump.
    pub(super) fn queue_progress_readback(&mut self) -> bool {
        if !platform_config::is_qemu() || dev::is_svga() || self.reset_wanted || self.resetting || self.stalled
            || !self.backlog.is_empty() { return false; }
        let target = self.subs.values().filter(|s| !s.published && s.requests > 0 && s.sent_ns.is_some())
            .find_map(|s| s.written.iter().chain(s.present.as_ref().map(|p| &p.id)).find_map(|rid| {
                let r = self.resources.get(rid)?;
                let active = r.accepted.iter().filter(|w| !w.ended()).count();
                let writing = r.writers > 0 || s.present.as_ref().is_some_and(|p| p.id == *rid);
                (r.kind == kind::TARGET && writing && active == r.writers as usize
                    && r.accepted.iter().filter(|w| !w.ended()).all(|w| w.ctx == s.ctx)
                    && !r.reading && !r.invalid && !r.lost)
                    .then(|| (s.ctx, *rid, r.backing.clone(), r.pitch))
            }));
        let Some((ctx, rid, backing, pitch)) = target else { return false; };
        let serial = self.serial();
        let fence = self.device_fence();
        let Some(req) = virgl::transfer_from_host(Tag::Sync(serial), ctx, fence, rid, backing, 0, 0, 1, 1, 0, pitch)
            .map(Request::Virgl) else { return false; };
        if !self.dev.as_ref().is_some_and(|d| d.has_room(req.segment_count())) { return false; }
        if let Some(r) = self.resources.get_mut(&rid) { r.reading = true; r.progress_context = Some(ctx); }
        if self.queue_sync(serial, req, ctx, &[rid], &[rid], None).is_ok() {
            self.abandon(serial);
            true
        } else {
            self.end_reading(rid);
            false
        }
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
        // The first flush can send a render after its waiter last inspected it.
        // Enroll and send its QEMU drain before this worker blocks; no waiter
        // timeout or unrelated submission is needed to make that fence visible.
        if self.queue_progress_readback() { self.flush(); }
    }
}

/// Whether an ordinary CPU readback of a written resource holds a submission.
/// Progress DMA has no CPU consumer. Later GPU writes can follow it;
/// ordinary CPU readbacks still exclude writes until observation finishes.
pub(super) fn cpu_read_excludes(resources: &Rows<u32, Res>, written: &[u32]) -> bool {
    written.iter().any(|rid| resources.get(rid).is_some_and(|r| r.reading && r.progress_context.is_none()))
}
