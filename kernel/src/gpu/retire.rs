//! Retirement of dropped resources and contexts after their last hold ends.
use super::*;

impl Core {
    /// A new context's internal resources, registered before their creation.
    pub(super) fn await_creation(&mut self, internal: [u32; 3]) {
        // No device object exists until its creation acknowledgement arrives.
        // A killed creator must not queue UNREF for the unsent suffix.
        for rid in internal {
            if let Some(r) = self.resources.get_mut(&rid) { r.lost = true; }
        }
    }

    pub(super) fn unhold(&mut self, id: u32) {
        if let Some(r) = self.resources.get_mut(&id) {
            r.holds = r.holds.saturating_sub(1);
        }
        self.free_if_unused(id);
    }

    /// Once neither the CPU owner nor a device request reads `id`, end its exclusion,
    /// release a deferred console hold, and retire otherwise unused storage.
    pub(super) fn end_reading(&mut self, id: u32) {
        if self.resources.get(&id).is_some_and(|r| r.cpu_reading)
            || self.syncs.values().any(|s| s.reading.contains(&id)) {
            return;
        }
        if let Some(r) = self.resources.get_mut(&id) {
            r.reading = false;
            r.progress_context = None;
        }
        self.canvas.retain(|(held, _)| *held != id);
        self.free_if_unused(id);
    }

    /// Free a resource whose handle is gone and that nothing holds.
    pub(super) fn free_if_unused(&mut self, id: u32) {
        let _ = self.retire_if_unused(id);
    }

    /// Return an unref receipt when removing an unused resource from the core.
    pub(super) fn retire_if_unused(&mut self, id: u32) -> Option<u64> {
        let r = self.resources.get(&id)?;
        if !r.dropped || r.holds > 0 || r.writers > 0 || r.reading || r.cpu_reading {
            return None;
        }
        let r = self.resources.remove(&id)?;
        gauge(&GPU_RESOURCES, -1);
        if let Some((serial, req)) = r.unref {
            if r.lost {
                self.retirement_slots -= 1;
                self.syncs.remove(&serial);
                return None;
            }
            let req = req.resource(serial, id, r.backing);
            return self.queue_retirement(r.epoch, serial, req);
        }
        // Backing owns its charges, including through other CPU or device holds.
        if r.lost {
            // A confirmed reset ended the device's use of it.
            // Native storage keeps its own mapping/backing registry across
            // reset. Retire that pin too; the storage acknowledgement is
            // unfenced and must not be queued to the replacement epoch.
            #[cfg(target_arch = "x86_64")]
            if dev::backend() == abi::backend::GK208 {
                let _ = dev::resource_unref(Tag::Background, id, Some(r.backing));
            }
            return None;
        }
        // The device may use the backing until it answers the unref, which keeps it.
        let epoch = r.epoch;
        let req = dev::resource_unref(Tag::Background, id, Some(r.backing))?;
        self.background_in(epoch, req)
    }

    /// Destroy the device context of a context that is dropped or quarantined once none of
    /// its submissions awaits its result, and forget a dropped context then.
    pub(super) fn settle(&mut self, id: u32) {
        let Some(c) = self.contexts.get_mut(&id) else { return };
        if c.busy || !c.inflight.is_empty() || c.state == CtxState::Creating
            || (c.dropped && self.syncs.values().any(|s| s.ctx == id)) {
            return;
        }
        let destroy = c.device_alive && (c.dropped || c.state == CtxState::Quarantined);
        if destroy {
            c.device_alive = false;
        }
        let dropped = c.dropped;
        if destroy {
            if let Some((serial, req)) = c.destroy.take() {
                let _ = self.queue_retirement(self.epoch, serial, req.context(serial, id));
            } else if let Some(req) = dev::ctx_destroy(Tag::Background, id) {
                self.background(req);
            }
        }
        if dropped {
            // Native contexts are logical registry entries. A reset cleared
            // device_alive, so the ordinary destroy above did not retire this ID.
            #[cfg(target_arch = "x86_64")]
            if !destroy && dev::backend() == abi::backend::GK208 {
                let _ = dev::ctx_destroy(Tag::Background, id);
            }
            if let Some(c) = self.contexts.remove(&id) {
                if let Some((serial, _)) = c.destroy {
                    self.retirement_slots -= 1;
                    self.syncs.remove(&serial);
                }
                gauge(&GPU_CONTEXTS, -1);
                if let Some(arena) = c.vertex_arena { self.unhold(arena.id); }
                for scratch in c.private_scratch { self.unhold(scratch.id); }
                for internal in [c.vb, c.scratch, c.scratch_texture] {
                    if let Some(r) = self.resources.get_mut(&internal) {
                        r.dropped = true;
                    }
                    self.free_if_unused(internal);
                }
            }
        }
    }
}
