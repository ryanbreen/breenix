//! Dirty-limit admission for BreenFS writers and the commit worker, split
//! out of vfs.rs so host checks build it against a modeled mount.
use super::*;

impl<W: Wait + 'static> BreenFs<W> {
    pub(super) fn mutation_admission_lock(&self, op: CostOp) -> Result<MountGuard<'_, MountState<W>>, Errno> {
        let _wait = self.inner.costs.span(op, CostPhase::Wait);
        if matches!(op, CostOp::Writeback) {
            return Ok(self.materialized(self.inner.state.lock_interruptible()?));
        }
        // Data writes and fsync read inodes through the overlay (design 7).
        if matches!(op, CostOp::Write | CostOp::Fsync) {
            return self.foreground_lock_raw();
        }
        self.foreground_lock()
    }

    /// The foreground exclusion with the front end settled: the open view's
    /// tree holds each change the overlay shows.
    pub(super) fn foreground_lock(&self) -> Result<MountGuard<'_, MountState<W>>, Errno> {
        let state = self.foreground_lock_raw()?;
        self.front_settled(state)
    }

    pub(super) fn foreground_lock_raw(&self) -> Result<MountGuard<'_, MountState<W>>, Errno> {
        let _wait = self.inner.costs.span(CostOp::Foreground, CostPhase::MountExclusion);
        #[cfg(any(test, feature = "profile"))]
        let wait = self.inner.costs.span(CostOp::Foreground, CostPhase::ForegroundLockWait);
        let guard = self.inner.state.lock_interruptible();
        #[cfg(any(test, feature = "profile"))]
        drop(wait);
        let guard = guard?;
        #[cfg(any(test, feature = "profile"))]
        let _materialize = self.inner.costs.span(CostOp::Foreground, CostPhase::ForegroundMaterialize);
        Ok(self.materialized(guard))
    }

    /// Admit `incoming` dirty bytes (docs/plans/e3-page-cache.md 11.4, 11.5).
    /// The pages are charged to the dirty limit before they become dirty, by
    /// one compare-and-add that fails past `limit`, and the exclusion returned
    /// holds the charge until the write publishes them. When the open
    /// generation passes this mount's share of `background` the caller asks
    /// for a commit. A charge that does not fit parks the caller, holding no
    /// mount lock, in the dirty limit's queue in arrival order,
    /// after asking each mount that holds dirty pages to freeze: a writer
    /// does not commit (11.4). A part past the limit is admitted alone, once its
    /// mount holds no other charge and the global count is within the limit;
    /// write splits its calls at `limit / 2`.
    pub(super) fn admit(&self, incoming: u64, cost: CostOp) -> Result<MountGuard<'_, MountState<W>>, Errno> {
        let pages = incoming.div_ceil(BLOCK_SIZE as u64);
        let mut ticket: Option<QueueTicket> = None;
        let mut parked = false;
        loop {
            let mut state = self.mutation_admission_lock(cost)?;
            state.admits(cost)?;
            let dirty = state.dirty_charge.clone();
            let pool = dirty.pool();
            // Before the charge: a release after it wakes this caller's wait.
            let mut seen = pool.place(ticket.as_ref()).epoch();
            // A charge an earlier holder took and did not publish ends here.
            state.settle_dirty(false);
            let limits = pool.limits();
            // The worker's own threshold, so the write that makes its pass
            // due wakes it (#3408 review).
            if reaches_background(state.dirty_bytes + incoming, limits.mount_background(pool.writers())) {
                self.inner.signal.pressure.store(true, Ordering::Release);
                self.inner.signal.worker.wake();
            }
            if pages == 0 {
                return Ok(state);
            }
            // The commit worker charges past the queue: the writers in it
            // wait for the worker's progress.
            let worker = self.is_worker();
            // A loop device's worker charges past the queue and past the
            // limit: the dirty pages that fill it may be those of the mount
            // whose commit waits for this write (docs/devices/loop-devices.md).
            // It bounds what it leaves unsynced itself.
            let stacked = crate::block::stacked::is_worker(thread_token());
            if stacked && pool.count.charged().saturating_add(pages) > limits.limit {
                pool.ask_all(pages);
            }
            let limit = if stacked { u64::MAX } else { limits.limit };
            let may_charge = worker || stacked || ticket.as_ref().map_or_else(|| pool.open_to(pages, limit), QueueTicket::turn);
            if may_charge && pool.try_charge(&dirty, pages, limit) {
                state.dirty_in_flight = pages;
                if let Some(ticket) = ticket.take() {
                    ticket.depart();
                }
                return Ok(state);
            }
            drop(state);
            if worker {
                if self.worker_publish(cost)? {
                    continue;
                }
                return Err(Errno(EAGAIN));
            }
            if !core::mem::replace(&mut parked, true) {
                pool.note_throttle();
            }
            if may_charge {
                pool.ask_all(pages);
            }
            if ticket.is_none() {
                ticket = QueueTicket::enter(pool, pages);
                if ticket.is_some() {
                    // A release until now woke whoever was the head before.
                    seen = pool.place(ticket.as_ref()).epoch();
                    if pool.may_fit(&dirty, pages, limit) {
                        continue;
                    }
                }
            }
            // The host runs no worker thread unless a check runs one; stand
            // in for it, as sync_generation does.
            #[cfg(test)]
            if !self.host_worker_runs() {
                cause_count(cause::RQ_PUBLISH, 1);
                self.inner.signal.requested.store(true, Ordering::Release);
                let _publication = self.inner.costs.span(cost, CostPhase::Publication);
                if measurement::as_worker(self, || self.commit_due(monotonic_ns()))? {
                    continue;
                }
            }
            let _wait = self.inner.costs.span(cost, CostPhase::Wait);
            #[cfg(feature = "profile")]
            let _site = mutation_cost::wait_site(cost, mutation_cost::WaitSite::Dirty);
            pool.place(ticket.as_ref()).wait(seen, self.stop_limit()?)?;
        }
    }

    /// Admission on the commit worker, which stages mappings through it
    /// (design 7.3): past the limit it publishes the open generation itself,
    /// without servicing mappings recursively, since waiting would ask this
    /// same worker for that generation. Returns false when another publisher
    /// owns the detached generation: the worker does not park on progress it
    /// might be the one to make; it stops staging, its pass keeps the
    /// remaining mappings dirty, and that publisher's completion wakes its loop.
    pub(super) fn worker_publish(&self, cost: CostOp) -> Result<bool, Errno> {
        cause_count(cause::RQ_PUBLISH, 1);
        self.inner.signal.requested.store(true, Ordering::Release);
        let published = {
            let _publication = self.inner.costs.span(cost, CostPhase::Publication);
            self.commit_generation(monotonic_ns())?
        };
        if !published {
            self.inner.worker_deferred.store(true, Ordering::Release);
        }
        Ok(published)
    }

    /// Whether the caller is this mount's commit worker (design 7.3).
    pub(super) fn is_worker(&self) -> bool {
        let worker = self.inner.worker.load(Ordering::Acquire);
        worker != 0 && worker == thread_token()
    }
}

// Whether an open generation of `dirty_bytes` has reached a mount's `share`
// of `background` pages (docs/plans/e3-page-cache.md 11.4). The worker
// freezes at this threshold and admission wakes it at the same one.
pub(super) fn reaches_background(dirty_bytes: u64, share: u64) -> bool {
    dirty_bytes != 0 && dirty_bytes.div_ceil(BLOCK_SIZE as u64) >= share
}
