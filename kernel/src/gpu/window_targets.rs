//! Client-owned window targets on the GPU core. Tree pages remain window mappings.
//!
//! The window holds a resource reference independently of its public handle. GPU requests
//! retain the core's DMA holds; dropping a window revokes the handle, then drops its hold.

use super::*;

/// Replay and its source attachment share the native receipt wait. Passing an
/// outstanding draw to the timer-driven worker can delay the next window front
/// beyond its display period. Virtual backends retain their blocking policy.
fn replay_request(serial: u64, request: Request, ctx: u32, holds: &[u32], reading: &[u32]) -> Result<Done, i64> {
    send_sync(serial, request, ctx, holds, reading).map_err(|(e, _)| e)?;
    await_sync_traced(serial,
        #[cfg(target_arch = "x86_64")] None,
        #[cfg(target_arch = "x86_64")] true,
    ).map_err(|(e, _)| e)
}

/// Identity assigned at admission, before translation or the first device send.
/// Status publication and the end of DMA access are separate transitions.
pub(super) struct Writer {
    pub(super) ctx: u32,
    pub(super) n: u32,
    pub(super) serial: u64,
    pub(super) fence: u64,
    status: core::sync::atomic::AtomicU32,
    ended: core::sync::atomic::AtomicBool,
    cancelled: core::sync::atomic::AtomicBool,
}
impl Writer {
    pub(super) fn new(ctx: u32, n: u32, serial: u64, fence: u64) -> Self {
        Self { ctx, n, serial, fence, status: core::sync::atomic::AtomicU32::new(u32::MAX),
            ended: core::sync::atomic::AtomicBool::new(false),
            cancelled: core::sync::atomic::AtomicBool::new(false) }
    }
    pub(super) fn publish(&self, status: u32) { self.status.store(status, Ordering::Release); }
    pub(super) fn end_access(&self) { self.ended.store(true, Ordering::Release); }
    pub(super) fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
        self.end_access();
    }
    pub(super) fn ended(&self) -> bool { self.ended.load(Ordering::Acquire) }
}

#[derive(Clone)]
pub struct Seal {
    writers: Arc<Vec<Arc<Writer>>>,
    pub render_context: u32,
}
impl Seal {
    /// Pending until successful dependencies publish and end device access.
    pub fn outcome(&self) -> Option<Result<(), i32>> {
        let mut pending = false;
        for writer in self.writers.iter() {
            if writer.cancelled.load(Ordering::Acquire) { continue; }
            match writer.status.load(Ordering::Acquire) {
                u32::MAX => pending = true,
                fence_status::OK => pending |= !writer.ended(),
                _ => return Some(Err(EIO as i32)),
            }
        }
        (!pending).then_some(Ok(()))
    }
}

pub fn backing_len(width:u32,height:u32)->u64 {
    let pitch=console::pitch_of(kind::TARGET,format::B8G8R8A8,width);
    (pitch as u64*height as u64).div_ceil(PAGE as u64)*PAGE as u64
}

pub fn backend_code() -> u32 { with_core(|c| c.caps.backend).unwrap_or(0) }

static CONTEXTS: crate::irq_safe_mutex::IrqSafeMutex<Vec<(u64, Arc<Context>)>> =
    crate::irq_safe_mutex::IrqSafeMutex::new(Vec::new());

fn remove_cached_context(owner: u64, expected: Option<&Arc<Context>>) -> Option<Arc<Context>> {
    let mut contexts = CONTEXTS.lock();
    let at = contexts.binary_search_by_key(&owner, |entry| entry.0).ok()?;
    if expected.is_some_and(|expected| !Arc::ptr_eq(expected, &contexts[at].1)) {
        return None;
    }
    Some(contexts.remove(at).1)
}

struct Context {
    owner: u64,
    handle: u64,
    id: u32,
}

impl Context {
    fn get(owner: u64) -> Result<Arc<Self>, i64> {
        let cached = {
            let contexts = CONTEXTS.lock();
            contexts.binary_search_by_key(&owner, |entry| entry.0).ok()
                .map(|at| contexts[at].1.clone())
        };
        if let Some(context) = cached {
            let live = with_core(|c| c.contexts.get(&context.id)
                .is_some_and(|x| x.state == CtxState::Live && !x.dropped && x.device_alive)).unwrap_or(false);
            if live { return Ok(context); }
            drop(remove_cached_context(owner, Some(&context)));
        }
        let (handle, _) = create_context_with_catalogue(owner, false)?;
        let Some(id) = with_core(|c| c.ctx_of(owner, handle)).flatten() else {
            destroy_context(owner, handle);
            return Err(EIO);
        };
        let made = Arc::try_new(Self { owner, handle, id }).map_err(|_| ENOMEM)?;
        let mut contexts = CONTEXTS.lock();
        match contexts.binary_search_by_key(&owner, |entry| entry.0) {
            Ok(at) => Ok(contexts[at].1.clone()),
            Err(at) => {
                contexts.try_reserve(1).map_err(|_| ENOMEM)?;
                contexts.insert(at, (owner, made.clone()));
                Ok(made)
            }
        }
    }


}

impl Drop for Context {
    fn drop(&mut self) {
        destroy_context(self.owner, self.handle);
    }
}

/// End the process's private context cache. Buffer/capture references drain independently.
pub fn release_context(owner: u64) {
    drop(remove_cached_context(owner, None));
}

/// A window buffer. Handles are process-local; `id` is only for the compositor's core path.
pub struct Target {
    owner: u64,
    /// The private context the buffer was last attached to for a copy or a clear. The
    /// watchdog can give that context up, and the next replay uses the one made after it.
    attached: AtomicU32,
    id: u32,
    handle: u64,
    width: u32,
    height: u32,
    bytes: u64,
    /// The handle and the window's hold are gone (`end`).
    ended: bool,
    /// Shared with the capture still copying the buffer after its window let go of it.
    retire: Arc<Retire>,
}

/// What a window buffer's readers share past their own references (section 17.3): whether its
/// window let go of it, whether the operation that let go has given up its reference, and,
/// once a holder has ended it, the receipt of the unref that frees its backing. A capture whose
/// copy ends while DESTROY or RESIZE still holds the buffer to unmap it is not the last holder,
/// and waits on this.
#[derive(Default)]
struct Retire {
    let_go: AtomicBool,
    /// Set by [`release`] after it has ended the buffer or found another holder: from then on
    /// a reader waits only for a receipt already published.
    released: AtomicBool,
    receipt: AtomicU64,
}

/// `Retire::receipt` while no holder has ended the buffer. Core serials start at 1.
const NOT_ENDED: u64 = 0;
/// `Retire::receipt` of a buffer whose end left no unref to wait for.
const NO_RECEIPT: u64 = u64::MAX;

/// Let go of window buffers. The holder that lets go of a buffer's last reference waits until
/// the device has answered the buffer's unref, so its backing frames are free when this
/// returns: a destroyed or resized window's buffers are freed by DESTROY or RESIZE, or when the
/// capture still copying one ends (section 17.3). A buffer that device work still holds is
/// freed when that work ends, and the wait covers it too. A wait's error does not stop the
/// loop from ending the rest; the first error is returned (see [`wait_freed`]).
pub fn release(targets: impl IntoIterator<Item = Arc<Target>>) -> Result<(), i32> {
    let mut receipts = [0u64; 4];
    let mut n = 0;
    let mut ended = Ok(());
    for target in targets {
        let retire = target.retire.clone();
        // `into_inner` hands the value to exactly one of the holders releasing it.
        if let Some(serial) = Arc::into_inner(target).and_then(|mut target| target.end()) {
            if n == receipts.len() {
                ended = ended.and(wait_receipts(&receipts[..n]));
                n = 0;
            }
            receipts[n] = serial;
            n += 1;
        }
        // After `end` published the receipt, so a reader that sees this sees the receipt.
        retire.released.store(true, Ordering::Release);
    }
    ended.and(wait_receipts(&receipts[..n]))
}

/// A capture's copy of `target` has ended, and its pin is gone: let go of the pin's
/// reference. When the window let go of the buffer meanwhile, return once its frames are
/// free, whether this reference was the last or DESTROY or RESIZE still holds the buffer to
/// unmap it; that holder ends it and publishes the unref's receipt in `Retire`. When that
/// operation lets go and another reader still holds the buffer (a second capture still
/// copying it), this returns: that reader's copy to user memory has no device bound for the
/// watchdog to end, and as the last holder it frees the frames before it returns.
pub fn finish_read(target: Arc<Target>) -> Result<(), i32> {
    let retire = target.retire.clone();
    if let Some(mut target) = Arc::into_inner(target) {
        return wait_receipts(target.end().as_slice());
    }
    if !retire.let_go.load(Ordering::Acquire) {
        return Ok(());
    }
    wait_freed(|c| {
        // Read before the receipt: `release` publishes the receipt first.
        let released = retire.released.load(Ordering::Acquire);
        match retire.receipt.load(Ordering::Acquire) {
            NOT_ENDED => released,
            NO_RECEIPT => true,
            serial => !c.syncs.contains_key(&serial),
        }
    })
}

/// Wait until the device has answered each unref in `receipts`.
fn wait_receipts(receipts: &[u64]) -> Result<(), i32> {
    if receipts.is_empty() {
        return Ok(());
    }
    wait_freed(|c| receipts.iter().all(|serial| !c.syncs.contains_key(serial)))
}

/// Wait until `freed` holds under the core's lock. The reap drops an answered unref's request,
/// which keeps the backing, before its receipt goes, so the frames are free when this returns
/// Ok. The operation has already let go of the buffer, so a caught signal does not end the
/// wait: returning then would report the operation with the frames still held. The watchdog
/// bounds it: an unref left unanswered is marked hung and the device quarantined for reset; a
/// reset that completes ends the requests from before it (`finish_reset`). A failed one keeps the
/// receipts, since the device may still use the frames: the wait ends with EIO. A kill ends it
/// with EINTR, which no caller sees.
fn wait_freed(mut freed: impl FnMut(&Core) -> bool) -> Result<(), i32> {
    wait_for(None, false, |c| {
        if freed(c) {
            Some(Ok(()))
        } else if c.wedged.is_some() {
            Some(Err(EIO as i32))
        } else if crate::syscall::fatal_signal_pending() {
            Some(Err(EINTR as i32))
        } else {
            None
        }
    }).unwrap_or(Err(EINTR as i32))
}

impl Target {
    /// The window took this buffer out of its registry (DESTROY, RESIZE, RELEASE_REMNANT).
    /// Called with the registry held, so a capture that ends after it waits for the frames.
    pub fn let_go(&self) {
        self.retire.let_go.store(true, Ordering::Release);
    }

    /// Remove the owner's handle and end the window's hold. Returns the receipt of the unref
    /// that frees the backing: queued now when no other hold remains, or the one
    /// reserved at creation, which the last hold's end will queue.
    fn end(&mut self) -> Option<u64> {
        if core::mem::replace(&mut self.ended, true) {
            return None;
        }
        let _ = destroy_resource(self.owner, self.handle);
        let receipt = with_core(|c| {
            let reserved = c.resources.get_mut(&self.id).and_then(|r| {
                r.window_owner_hold = false;
                r.holds = r.holds.saturating_sub(1);
                r.unref.as_ref().map(|(serial, _)| *serial)
            });
            c.retire_if_unused(self.id).or(reserved)
        }).flatten();
        self.retire.receipt.store(receipt.unwrap_or(NO_RECEIPT), Ordering::Release);
        notify();
        receipt
    }

    pub fn new(owner: u64, width: u32, height: u32) -> Result<Arc<Self>, i32> {
        Self::make(owner, width, height).map_err(|e| e as i32)
    }

    fn make(owner: u64, width: u32, height: u32) -> Result<Arc<Self>, i64> {
        // Allocated before the resource exists, so a failure here has no resource to undo.
        let retire = Arc::try_new(Retire::default()).map_err(|_| ENOMEM)?;
        let context = Context::get(owner)?;
        let _creation = CreationGuard::acquire(owner)?;
        with_core(|c| c.reserve_handle(owner)).ok_or(ENODEV)??;
        let bytes = backing_len(width,height) as usize;
        let pages = device_frames(owner, bytes)?;
        let id = console::resource_with(context.id, kind::TARGET, format::B8G8R8A8,
            width, height, false, pages)?;
        let published = with_core(|c| {
            let handle = c.handle();
            let p = c.procs.get_mut(&owner).ok_or(EIO)?;
            let resource = c.resources.get_mut(&id).ok_or(EIO)?;
            resource.owner = owner;
            resource.window_owner_hold = true;
            p.resources.insert_reserved(handle, id);
            Ok::<u64,i64>(handle)
        }).ok_or(ENODEV).and_then(|result| result);
        let handle = match published {
            Ok(handle) => handle,
            Err(error) => {
                with_core(|c| {
                    if let Some(resource) = c.resources.get_mut(&id) { resource.dropped = true; }
                    c.unhold(id);
                });
                notify();
                return Err(error);
            }
        };
        let target = Arc::try_new(Self { owner, attached: AtomicU32::new(context.id), id, handle, width, height,
            bytes: bytes as u64, ended: false, retire }).map_err(|_| ENOMEM)?;
        let pairs = with_core(|c| {
            let proc = c.procs.get(&owner).ok_or(EIO)?;
            let mut pairs = Vec::new();
            pairs.try_reserve_exact(proc.contexts.len()).map_err(|_| ENOMEM)?;
            pairs.extend(proc.contexts.values().map(|&ctx| (ctx, id)));
            Ok::<_, i64>(pairs)
        }).ok_or(ENODEV)??;
        for attached in attach_all(&pairs)? { attached?; }
        target.clear()?;
        Ok(target)
    }

    pub fn revoke(&self) { let _ = destroy_resource(self.owner,self.handle); }

    pub fn handle(&self) -> u64 { self.handle }
    /// The core resource, for the composition path that samples this target (414 op 19).
    pub(super) fn id(&self) -> u32 { self.id }
    pub fn len(&self) -> u64 { self.bytes }

    /// Seal writes and capture admitted dependencies under the admission lock.
    pub fn seal_writes(&self) -> Result<Seal, i32> {
        with_core(|c| {
            let r = c.resources.get_mut(&self.id).ok_or(EIO)?;
            if r.lost || (r.invalid && r.writers == 0) { return Err(EIO); }
            let mut writers = Vec::new();
            writers.try_reserve_exact(r.accepted.len()).map_err(|_| ENOMEM)?;
            writers.extend(r.accepted.iter().cloned());
            let writers = Arc::try_new(writers).map_err(|_| ENOMEM)?;
            let render_context = writers.last().map_or(0, |w| w.ctx);
            r.window_sealed = true;
            Ok(Seal { writers, render_context })
        }).unwrap_or(Err(ENODEV)).map_err(|e| e as i32)
    }

    pub fn seal(&self, sealed: bool) -> Result<(), i32> {
        with_core(|c| {
            let r = c.resources.get_mut(&self.id).ok_or(EIO)?;
            if sealed { r.window_sealed = true; return Ok(()); }
            if r.lost { return Err(EIO); }
            if r.reading || r.accepted.iter().any(|w| !w.ended())
                || c.syncs.values().any(|s| s.reading.contains(&self.id)) { return Err(breengel_abi::errno::EBUSY as i64); }
            r.window_sealed = false;
            Ok(())
        }).unwrap_or(Err(ENODEV)).map_err(|e| e as i32)
    }

    /// Reset loses the whole pool's contents; replay cannot recover a lost front. ESTALE
    /// tells the owner to make new buffers with RESIZE.
    pub fn available(&self) -> Result<(), i32> {
        with_core(|c| match c.resources.get(&self.id) {
            Some(resource) if !resource.lost => Ok(()),
            _ => Err(ESTALE),
        }).unwrap_or(Err(ENODEV)).map_err(|e| e as i32)
    }

    /// Reuse requires real completion, including after watchdog failure publication.
    pub fn idle(&self) -> bool {
        with_core(|c| c.resources.get(&self.id).is_some_and(|r|
            !r.reading && r.accepted.iter().all(|w| w.ended()))
            && !c.syncs.values().any(|s| s.reading.contains(&self.id))).unwrap_or(false)
    }

    pub fn identity(&self) -> Result<(u64, u64, u64), i32> {
        let mut refused = None;
        let result = with_core(|c| {
            let r = c.resources.get(&self.id).ok_or(EIO)?;
            if r.lost || r.invalid {
                refused = Some((r.lost, r.invalid, r.invalidated_by, r.last.map_or(0, |w| w.serial)));
                return Err(EIO);
            }
            Ok((r.epoch, r.generation, r.last.map_or(0, |w| w.fence)))
        }).unwrap_or(Err(ENODEV));
        if let Some((lost, invalid, by, last)) = refused {
            log::warn!("GPU_WINDOW_IDENTITY_FAIL target={} lost={} invalid={} invalidated_by={} last={}", self.id, lost, invalid, by, last);
        } else if matches!(result, Err(EIO)) {
            log::warn!("GPU_WINDOW_IDENTITY_FAIL target={} missing=1", self.id);
        }
        result.map_err(|e| e as i32)
    }

    /// Wait for accepted renders before sampling, replay or capture; invalid contents return EIO.
    pub fn ready(&self) -> Result<(), i32> {
        wait_for(None, true, |c| {
            let Some(r) = c.resources.get(&self.id) else { return Some(Err(EIO)); };
            if r.lost { return Some(Err(EIO)); }
            if r.writers != 0 || r.accepted.iter().any(|w| !w.ended())
                || c.syncs.values().any(|s| s.reading.contains(&self.id)) { return None; }
            Some(if r.invalid { Err(EIO) } else { Ok(()) })
        }).map_err(|_| EINTR).and_then(|r| r).map_err(|e| e as i32)
    }

    pub fn clear(&self) -> Result<(), i64> {
        let mut words = Vec::new();
        words.try_reserve_exact(7).map_err(|_| ENOMEM)?;
        stream::encode::begin(&mut words, self.id as u64);
        stream::encode::clear(&mut words, 0xff000000);
        self.execute(&words, None)
    }

    pub fn copy_from(&self, source: &Target, rects: &[breengel_abi::Rect]) -> Result<(), i32> {
        source.ready()?;
        let mut words = Vec::new();
        let rects = rects.iter().filter(|r| !r.is_empty());
        let word_count = rects.clone().count().checked_mul(12).ok_or(ENOMEM as i32)?;
        words.try_reserve_exact(word_count).map_err(|_| ENOMEM as i32)?;
        for r in rects {
            if r.x < 0 || r.y < 0 || r.x as u32 + r.w as u32 > self.width.min(source.width)
                || r.y as u32 + r.h as u32 > self.height.min(source.height) { return Err(EINVAL as i32); }
            stream::encode::copy(&mut words, source.id as u64,
                [r.x as u32, r.y as u32, r.w as u32, r.h as u32], self.id as u64, [r.x as u32,r.y as u32]);
        }
        if words.is_empty() { return Ok(()); }
        self.execute(&words, Some(source)).map_err(|e| e as i32)
    }

    fn execute(&self, words: &[u32], source: Option<&Target>) -> Result<(), i64> {
        // Held to the end: the context the owner's buffers were made in, or the one made after
        // the watchdog gave that one up. A buffer is attached to each once.
        let context = Context::get(self.owner)?;
        let ctx = context.id;
        for target in [Some(self), source].into_iter().flatten() {
            if target.attached.load(Ordering::Acquire) == ctx { continue; }
            let serial = with_core(|c| c.serial()).ok_or(ENODEV)?;
            let request = dev::ctx_attach(Tag::Sync(serial), ctx, target.id).ok_or(ENOMEM)?;
            let answer = replay_request(serial, request, ctx, &[target.id], &[])?;
            if !dev::ok(answer.answer) { return Err(EIO); }
            target.attached.store(ctx, Ordering::Release);
        }
        wait_for(None, true, |c| {
            let context = c.contexts.get(&ctx)?;
            if context.state != CtxState::Live || context.dropped { return Some(Err(EIO)); }
            let r = c.resources.get(&self.id)?;
            if context.busy || !context.inflight.is_empty() || r.writers != 0 || r.reading { return None; }
            if c.syncs.values().any(|s| s.reading.contains(&self.id)) { return None; }
            if let Some(src) = source {
                let r = c.resources.get(&src.id)?;
                if r.lost || r.invalid { return Some(Err(EIO)); }
                // The copy only reads its source. A concurrent CAPTURE may keep
                // it pinned for CPU copyout while RESIZE reads the same front.
                if r.writers != 0 || r.accepted.iter().any(|w| !w.ended()) { return None; }
            }
            c.contexts.get_mut(&ctx)?.busy = true;
            c.resources.get_mut(&self.id)?.writers += 1;
            Some(Ok(()))
        }).map_err(|_| EINTR)??;
        let result = self.execute_taken(ctx, words, source);
        with_core(|c| {
            if let Some(context) = c.contexts.get_mut(&ctx) { context.busy = false; }
            if let Some(r) = c.resources.get_mut(&self.id) {
                r.writers = r.writers.saturating_sub(1);
                if result.is_err() { r.invalid = true; }
            }
        });
        // An interrupted wait leaves the request's read exclusions alive until the
        // device returns it or a confirmed reset ends its access.
        release_other(Some(self.id));
        notify();
        result
    }

    fn execute_taken(&self, ctx: u32, words: &[u32], source: Option<&Target>) -> Result<(), i64> {
        let bindings = Bindings { destination: self, source };
        let (mut objects, mut dx, vb, scratch, scratch_texture) = with_core(|c| {
            let x = c.contexts.get(&ctx).ok_or(EIO)?;
            Ok::<_, i64>((x.objects.try_copy().ok_or(ENOMEM)?, x.dx.try_copy().ok_or(ENOMEM)?,
                x.vb, x.scratch, x.scratch_texture))
        }).ok_or(ENODEV)??;
        let chunks = if dev::backend() == abi::backend::GK208 {
            #[cfg(target_arch = "x86_64")]
            {
                use crate::gk208::encode as native;
                let plan = stream::validate(words, &bindings).map_err(|_| EINVAL)?;
                let bytes = native::reservation_bytes(words, &plan, false).ok_or(ENOMEM)?;
                let charge = Charge::new(self.owner, bytes, true)?;
                let mut frame = native::translate_resident(words, &bindings)
                    .map_err(|e| if e == native::NO_MEMORY { ENOMEM } else { EINVAL })?;
                frame.compact().map_err(|_| ENOMEM)?;
                let mut backing = Pages::new(frame.data.len().div_ceil(PAGE)).ok_or(ENOMEM)?;
                backing.charge_copy(charge);
                backing.write(0, &frame.data);
                backing.maintain(0, frame.data.len(), false);
                let backing = Arc::try_new(backing).map_err(|_| ENOMEM)?;
                Chunks::Gk208(native::prepare(frame, backing).map_err(|_| ENOMEM)?)
            }
            #[cfg(not(target_arch = "x86_64"))]
            { return Err(ENODEV); }
        } else if dev::is_svga() {
            let extras = || svga::encode::Extras { scratch: [[self.width,self.height],[0,0]], data_width: 1,
                corrupt: None, suppress: None, swap: None };
            let mut sizing = dx.try_copy().ok_or(ENOMEM)?;
            let (sized,_) = svga::encode::translate(&mut sizing, &[], words, &bindings, extras(), None, None).ok_or(ENOMEM)?;
            let backing = svga::encode::Backing::allocate(&sized.sizes).ok_or(ENOMEM)?;
            let (out,_) = svga::encode::translate(&mut dx, &[], words, &bindings, extras(), Some(backing), None).ok_or(ENOMEM)?;
            Chunks::Svga(out.chunks)
        } else {
            let mut enc = encode::Enc::new();
            encode::translate(&mut enc,&mut objects,words,&bindings,encode::Extras {
                vertex_buffer: vb, scratch: [scratch,scratch_texture], clears: [false; 3], data:0,data_width:0,flip_y:FLIP_Y,
                corrupt:None,suppress:None,swap:None });
            Chunks::Virgl(enc.finish().ok_or(ENOMEM)?)
        };
        let mut requests = Vec::new();
        let count = match &chunks {
            Chunks::Virgl(chunks) => chunks.len(),
            #[cfg(target_arch = "x86_64")]
            Chunks::Gk208(chunks) => chunks.len(),
            Chunks::Svga(chunks) => chunks.len(),
        };
        requests.try_reserve_exact(count).map_err(|_| ENOMEM)?;
        match chunks {
            Chunks::Virgl(chunks) => for chunk in chunks {
                let (serial,fence) = with_core(|c| (c.serial(),c.device_fence())).ok_or(ENODEV)?;
                requests.push((dev::submit_virgl(Tag::Sync(serial),ctx,Some(fence),chunk).ok_or(ENOMEM)?, serial, fence));
            },
            #[cfg(target_arch = "x86_64")]
            Chunks::Gk208(chunks) => for chunk in chunks {
                let (serial,fence) = with_core(|c| (c.serial(),c.device_fence())).ok_or(ENODEV)?;
                requests.push((dev::submit_gk208(Tag::Sync(serial),fence,chunk), serial, fence));
            },
            Chunks::Svga(chunks) => for chunk in chunks {
                let (serial,fence) = with_core(|c| (c.serial(),c.device_fence())).ok_or(ENODEV)?;
                requests.push((dev::submit_svga(Tag::Sync(serial),ctx,Some(fence),chunk).ok_or(EIO)?, serial, fence));
            },
        }
        for (request, _, _) in &mut requests {
            request.prepare()?;
        }
        let ids = [self.id, vb, scratch, scratch_texture, source.map_or(self.id, |src| src.id)];
        let ids = &ids[..4 + usize::from(source.is_some())];
        let readers = [self.id, source.map_or(self.id, |src| src.id)];
        let readers = if source.is_some() { &readers[..] } else { &readers[..1] };
        let mut last = None;
        let mut admitted = false;
        let draws = (|| -> Result<(), i64> {
            for (request, serial, fence) in requests {
                send_sync(serial, request, ctx, ids, readers).map_err(|(errno, _)| errno)?;
                admitted = true;
                let answer = await_replay(serial).map_err(|(errno, _)| errno)?;
                if !dev::ok(answer.answer) || !answer.matches_fence(fence) { return Err(EIO); }
                last = Some(LastWrite { ctx,device_ctx:dev::context_id(ctx),fence:answer.echoed,serial,answer:answer.answer,kind:dev::draw_kind() });
            }
            Ok(())
        })();
        if let Err(error) = draws {
            if admitted { with_core(|c| c.quarantine(ctx, now_ns())); }
            return Err(error);
        }
        with_core(|c| {
            if let Some(x) = c.contexts.get_mut(&ctx) { x.objects = objects; x.dx = dx; }
            if let Some(r) = c.resources.get_mut(&self.id) {
                r.last = last; r.generation += 1; r.invalid = false;
                r.accepted.retain(|w| !w.ended());
            }
        });
        Ok(())
    }

    /// Device observation of a pinned target, independent of the public handle's lifetime.
    pub fn read_to(&self, dst: u64, pause_at: Option<u64>, pause: impl Fn()) -> Result<(), i32> {
        self.read_to_inner(dst,pause_at,pause).map_err(|e| e as i32)
    }

    fn read_to_inner(&self, dst: u64, pause_at: Option<u64>, pause: impl Fn()) -> Result<(), i64> {
        let owner = caller()?;
        let context = Context::get(owner)?;
        exec_ok(|t| dev::ctx_attach(t,context.id,self.id),context.id,&[self.id])?;
        let (last,backing,pitch) = wait_for(None,true,|c| {
            let Some(r) = c.resources.get_mut(&self.id) else { return Some(Err(EIO)); };
            if r.lost { return Some(Err(EIO)); }
            if r.writers != 0 || r.reading || r.accepted.iter().any(|w| !w.ended())
                || c.syncs.values().any(|s| s.reading.contains(&self.id)) { return None; }
            if r.invalid { return Some(Err(EIO)); }
            r.reading = true;
            r.cpu_reading = true;
            Some(Ok((r.last,r.backing.clone(),r.pitch)))
        }).map_err(|_| EINTR)??;
        let result = (|| {
            let stride = self.width as usize * 4;
            // Keep the generation pinned across larger transfers when quota permits.
            // Tight-limit captures retain the 16 KiB staging path; both sizes use
            // the same two poisoned observations before publishing their pixels.
            let minimum_rows = (16 * 1024 / stride).max(1).min(self.height as usize);
            let preferred_rows = (4 * 1024 * 1024 / stride).max(1).min(self.height as usize);
            let (rows, stage) = match Staging::new(owner, stride * preferred_rows) {
                Ok(stage) => (preferred_rows, stage),
                Err(ENOMEM) if preferred_rows > minimum_rows =>
                    (minimum_rows, Staging::new(owner, stride * minimum_rows)?),
                Err(error) => return Err(error),
            };
            let mut row = [0u8; 512];
            for first in (0..self.height as usize).step_by(rows) {
                let count = rows.min(self.height as usize - first);
                let args = abi::Readback { target:self.handle,y:first as u32,
                    width:self.width,height:count as u32,..abi::Readback::ZERO };
                let seen = observe(owner,self.id,last,&backing,pitch,format::B8G8R8A8,args,&stage.pages,Some(context.id), #[cfg(target_arch = "x86_64")] None)
                    .map_err(|(errno,_)| errno)?;
                if seen.unwritten != 0 { return Err(EIO); }
                for local in 0..count {
                    let y=first+local;
                    if pause_at == Some(y as u64) { pause(); }
                    for at in (0..stride).step_by(row.len()) {
                        let n = row.len().min(stride-at);
                        stage.pages.read(local*stride+at,&mut row[..n]);
                        for pixel in row[..n].chunks_exact_mut(4) { pixel[3] = 255; }
                        crate::syscall::userptr::write_user_bytes(dst+(y*stride+at) as u64,row.as_ptr(),n).map_err(|_| EFAULT)?;
                    }
                }
            }
            Ok(())
        })();
        release_cpu_read(self.id);
        result
    }
}

/// A reference dropped rather than passed to [`release`] queues the unref without waiting.
impl Drop for Target {
    fn drop(&mut self) {
        let _ = self.end();
    }
}

struct Bindings<'a> { destination: &'a Target, source: Option<&'a Target> }
impl Bindings<'_> {
    fn find(&self, handle: u64) -> Option<&Target> {
        if handle == self.destination.id as u64 { Some(self.destination) }
        else { self.source.filter(|s| s.id as u64 == handle) }
    }
}
impl encode::Bindings for Bindings<'_> {
    fn target(&self, handle: u64) -> Option<encode::TargetRes> {
        let t = self.find(handle)?;
        Some(encode::TargetRes { id:t.id,format:wire::format::B8G8R8A8_UNORM,
            info:TargetInfo { width:t.width,height:t.height,invalid:false,format:format::B8G8R8A8 } })
    }
    fn source(&self, handle: u64) -> Option<encode::SourceRes> {
        let t = self.find(handle)?;
        Some(encode::SourceRes { id:t.id,format:wire::format::B8G8R8A8_UNORM,width:t.width,height:t.height })
    }
    fn buffer_rect(&self, _handle:u64, _offset:u64) -> [i32;4] { [0;4] }
    fn buffer_word(&self, _handle:u64, _offset:u64) -> u32 { 0 }
}

#[cfg(target_arch = "x86_64")]
impl Resolver for Bindings<'_> {
    fn target(&self, handle: u64) -> Option<TargetInfo> {
        let t = (handle == self.destination.id as u64).then_some(self.destination)?;
        Some(TargetInfo { width: t.width, height: t.height, invalid: false, format: format::B8G8R8A8 })
    }
    fn source(&self, handle: u64) -> Option<stream::SourceInfo> {
        let t = self.find(handle)?;
        Some(stream::SourceInfo { width: t.width, height: t.height, invalid: false, format: format::B8G8R8A8 })
    }
    fn buffer_size(&self, _handle: u64) -> Option<u64> { None }
    fn buffer_rect(&self, _handle: u64, _offset: u64) -> [i32; 4] { [0; 4] }
}

#[cfg(target_arch = "x86_64")]
impl crate::gk208::encode::Bindings for Bindings<'_> {
    fn render_target(&self, handle: u64) -> Option<crate::gk208::encode::Target> {
        (handle == self.destination.id as u64).then_some(())?;
        crate::gk208::encode::target(self.destination.id, format::B8G8R8A8)
    }
    fn sampled_source(&self, handle: u64) -> Option<crate::gk208::encode::Target> {
        crate::gk208::encode::target(self.find(handle)?.id, format::B8G8R8A8)
    }
}

/// Charged private composition metadata, independent of client resource backing.
pub struct MetadataCharge { _charge: Charge }
impl MetadataCharge {
    pub fn new(owner: u64, bytes: usize) -> Result<Self, i32> {
        Charge::new(owner, bytes.div_ceil(PAGE) as u64 * PAGE as u64, true)
            .map(|charge| Self { _charge: charge }).map_err(|e| e as i32)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SceneEpoch {
    pub reset: u64,
    pub owner_sequence: u64,
    pub width: u32,
    pub height: u32,
    pub scale: u32,
}
pub fn scene_epoch(owner: u64, context: u64) -> Result<SceneEpoch, i32> {
    let mut refused = None;
    let result = with_core(|c| {
        if !display::owner(owner) { return Err(breengel_abi::errno::EPERM as i64); }
        let id = c.ctx_of(owner, context).ok_or(EINVAL)?;
        let ctx = c.contexts.get(&id).ok_or(EINVAL)?;
        if ctx.state != CtxState::Live || ctx.dropped {
            refused = Some((id, ctx.state, ctx.dropped, ctx.device_alive, ctx.errors_in_row, ctx.warm_failures));
            return Err(ESTALE);
        }
        let mode = c.display.modes[c.display.mode as usize];
        Ok(SceneEpoch { reset: c.epoch, owner_sequence: c.display.owner_sequence,
            width: mode.width, height: mode.height, scale: mode.scale })
    }).unwrap_or(Err(ENODEV));
    if let Some((id, state, dropped, alive, errors, warm)) = refused {
        log::warn!("GPU_SCENE_EPOCH_FAIL owner={owner} context={id} state={state:?} dropped={dropped} alive={alive} errors={errors} warm_failures={warm}");
    }
    result.map_err(|e| e as i32)
}
pub fn scene_handle(owner: u64) -> Result<u64, i32> {
    with_core(|c| if display::owner(owner) { Ok(c.handle()) } else { Err(breengel_abi::errno::EPERM) }).unwrap_or(Err(ENODEV as i32))
}

pub fn display_owner(owner: u64) -> bool { display::owner(owner) }
