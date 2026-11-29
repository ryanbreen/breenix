//! GPU scanout binding, modes and the ownership stack (gpu.md section 1.7).
//!
//! A `PRESENT` is a fenced operation of the context it names: SET_SCANOUT and a fenced
//! RESOURCE_FLUSH, numbered in that context's fence sequence with its `SUBMIT`s, so its
//! fence is a context fence `WAIT` accepts and record offset 184 carries.
use super::*;
use abi::errno::EPERM;
use alloc::borrow::Cow;

const EBUSY: i64 = 16;

/// Virtual panel modes (section 1.7): 1280x800 at scale 1 and 2560x1600 at scale 2.
pub(super) const PANEL_MODES: [abi::Mode; 2] = [
    abi::Mode { width: 1280, height: 800, scale: 1, reserved: 0 },
    abi::Mode { width: 2560, height: 1600, scale: 2, reserved: 0 },
];
/// The mode the display returns to when no process owns it (`restore`), which the
/// kernel's screen is drawn at.
pub(super) const KERNEL_MODE: usize = 1;

#[derive(Clone, Copy)]
pub(super) struct Binding {
    pub id: u32,
    /// Context fence of this binding; the native latch is tracked separately.
    pub fence: u64,
    pub answer: u32,
}

pub(super) struct Owner {
    pub group: u64,
    pub pid: u64,
    pub mode: u32,
    pub last: Option<Binding>,
}

pub(super) struct State {
    pub stack: Vec<Owner>,
    pub mode: u32,
    pub modes: Cow<'static, [abi::Mode]>,
    pub changing: bool,
    pub owner_sequence: u64,
    /// Latest completed binding, or latest GET-accepted binding on native G26.
    pub binding: Option<Binding>,
    /// Resources a sent bind could have installed, held until a later sent
    /// bind's flush completes or a confirmed reset ends device access.
    pub holds: Vec<u32>,
    /// Whether the binding command is known: a completed virtual flush, native
    /// GET acceptance, or a confirmed reset that cleared the binding.
    pub known: bool,
    /// `PRESENT`s sent, in order; native binding publication occurs at GET acceptance.
    pub sent: u64,
    /// Native G26 binding sequence most recently accepted by core-channel GET.
    pub accepted: u64,
    /// Presents still awaiting their virtual flush or native display latch.
    pub outstanding: u32,
    /// The latest sent `PRESENT` completed OK (initially true before a send).
    pub latest_ok: bool,
}
impl State {
    pub fn new() -> Self {
        Self {
            stack: Vec::new(),
            mode: KERNEL_MODE as u32,
            modes: Cow::Borrowed(&PANEL_MODES),
            changing: false,
            owner_sequence: 0,
            binding: None,
            holds: Vec::new(),
            known: true,
            sent: 0,
            accepted: 0,
            outstanding: 0,
            latest_ok: true,
        }
    }
}

/// What a `PRESENT` sub carries: the target it binds and its place among sent presents.
#[derive(Clone, Copy)]
pub(super) struct Presenting {
    pub id: u32,
    pub seq: u64,
    pub owner: u64,
}

/// Whether thread group `tgid` owns the display now. Ownership is recorded per thread
/// group with the take-over, so this reads one word and takes no lock.
pub(super) fn owner(tgid: u64) -> bool {
    crate::syscall::display::DISPLAY_OWNER_GROUP.load(Ordering::Acquire) == tgid
}

/// Whether `tgid` may observe target `id`: a possible scanout is the display owner's, or a
/// `window` observer's (one the window layer authorized for SCANOUT_READBACK), and only
/// while its binding is known. EIO carries reason 10, binding-unknown.
pub(super) fn readable(c: &Core, tgid: u64, id: u32, window: bool) -> Result<(), i64> {
    if c.display.holds.contains(&id)
        || c.display
            .stack
            .iter()
            .any(|o| o.last.is_some_and(|b| b.id == id))
    {
        if !window && !owner(tgid) {
            return Err(EPERM);
        }
        if !c.display.known {
            return Err(EIO);
        }
    }
    Ok(())
}

/// The completed binding of `id`, for record v2's flags bit 0 and offsets 184 and 192.
pub(super) fn binding(c: &Core, tgid: u64, id: u32, window: bool) -> Result<Option<Binding>, i64> {
    readable(c, tgid, id, window)?;
    Ok(c.display.binding.filter(|b| b.id == id))
}

/// Amended G26: retain outgoing/pending storage through the pending latch.
/// With no flip pending, a single-buffered client may draw its displayed target.
pub(super) fn write_blocked(c: &Core, written: &[u32]) -> bool {
    dev::backend() == abi::backend::GK208
        && c.display.outstanding != 0
        && written.iter().any(|id| c.display.holds.contains(id))
}

/// Synchronize the native stage's count sample with its accepted flip. A
/// PRESENT fence is ready at GET acceptance (G26), but its completed count
/// advances at latch. Both sides of a live draw's bracket must see that latch.
/// Virtual flushes already complete before PRESENT returns.
pub(super) fn present_counts() -> Result<Vec<(u64, u64)>, i64> {
    let counts = |c: &mut Core| {
        let mut counts = Vec::new();
        for (&tgid, process) in c.procs.iter().filter(|(_, process)| process.presents > 0) {
            counts.try_reserve(1).map_err(|_| ENOMEM)?;
            counts.push((tgid, process.presents));
        }
        Ok(counts)
    };
    if dev::backend() != abi::backend::GK208 {
        return with_core(counts).unwrap_or_else(|| Ok(Vec::new()));
    }
    wait_for(Some(now_ns().saturating_add(1_000_000_000)), true, |c| {
        if c.stalled { return Some(Err(EIO)); }
        (c.display.outstanding == 0).then(|| counts(c))
    }).map_err(|stop| match stop { Stop::Timeout => ETIMEDOUT, Stop::Interrupted => EINTR })?
}

impl Core {
    /// GET accepted the native UPDATE. Publish the named binding and syscall
    /// answer and context fence. Previous scanout holds still await the latch.
    #[cfg(target_arch = "x86_64")]
    pub(super) fn present_accepted(&mut self, serial: u64) {
        let Some(sub) = self.subs.get(&serial) else { return };
        let Some(p) = sub.present else { return };
        let Some(ctx) = self.contexts.get_mut(&sub.ctx) else { return };
        let answer = dev::success();
        self.display.binding = Some(Binding {
            id: p.id, fence: (ctx.ns as u64) << 32 | sub.n as u64, answer,
        });
        self.display.accepted = p.seq;
        self.display.known = p.seq == self.display.sent;
        self.publish(serial, fence_status::OK, answer);
    }
    /// A `PRESENT`'s flush came back: the latest one, completed OK, makes its binding
    /// known and ends the holds of resources only an earlier bind could have shown.
    /// The binding is known again once the outstanding count is 0 and the latest completed OK.
    pub(super) fn presented(&mut self, p: Presenting, ok: bool, fence: u64, answer: u32) {
        let d = &mut self.display;
        d.outstanding = d.outstanding.saturating_sub(1);
        let latest = p.seq == d.sent;
        if latest {
            d.latest_ok = ok;
        }
        d.known = d.outstanding == 0 && d.latest_ok;
        if ok {
            // The process's record already exists: it holds the presented target.
            if let Some(owner) = self.procs.get_mut(&p.owner) {
                owner.presents += 1;
            }
        }
        let d = &mut self.display;
        if !(latest && ok) {
            return;
        }
        d.binding = Some(Binding {
            id: p.id,
            fence,
            answer,
        });
        let saved = d.stack.last_mut().filter(|o| o.group == p.owner).map(|o| {
            o.last.replace(Binding {
                id: p.id,
                fence,
                answer,
            })
        });
        if let Some(previous) = saved {
            if previous.map(|b| b.id) != Some(p.id) {
                if let Some(r) = self.resources.get_mut(&p.id) {
                    r.holds += 1;
                }
                if let Some(b) = previous {
                    self.unhold(b.id);
                }
            }
        }
        self.unhold_scanouts_except(p.id);
    }

    fn unhold_scanouts_except(&mut self, kept: u32) {
        while let Some(index) = self.display.holds.iter().position(|&id| id != kept) {
            let id = self.display.holds.swap_remove(index);
            self.unhold(id);
        }
    }

    pub(super) fn hold_scanout(&mut self, id: u32) -> Result<(), i64> {
        if !self.display.holds.contains(&id) {
            let resource = self.resources.get_mut(&id).ok_or(EIO)?;
            self.display.holds.try_reserve(1).map_err(|_| ENOMEM)?;
            self.display.holds.push(id);
            resource.holds += 1;
        }
        Ok(())
    }

    /// Returning to the display-owned native console allocation ends the prior
    /// target's scanout hold after a confirmed EVO update. Pending
    /// requests retain their separate engine/submission holds until completion.
    #[cfg(target_arch = "x86_64")]
    pub(super) fn native_console_restored(&mut self) {
        let held = core::mem::take(&mut self.display.holds);
        self.display.binding = None;
        self.display.latest_ok = true;
        self.display.known = self.display.outstanding == 0;
        for id in held { self.unhold(id); }
    }

    /// A confirmed reset ended device access: the binding is cleared and marked known.
    pub(super) fn display_reset(&mut self) {
        let held = core::mem::take(&mut self.display.holds);
        self.display.binding = None;
        self.display.known = true;
        self.display.outstanding = 0;
        self.display.latest_ok = true;
        for index in 0..self.display.stack.len() {
            if let Some(binding) = self.display.stack[index].last.take() {
                self.unhold(binding.id);
            }
        }
        for id in held {
            self.unhold(id);
        }
    }
}

pub(super) fn present(arg: u64, len: u64) -> Result<u64, i64> {
    let mut a: abi::Present = read_arg(arg, len)?;
    if a.fence != 0 || a.answer != 0 || a.reserved != 0 {
        return Err(EINVAL);
    }
    let tgid = caller()?;
    // The fence is the caller's from the send on, even if the wait is interrupted.
    let (fence, status, answer) = present_as(tgid, a.context, a.target, &|fence| write_arg(arg, &abi::Present { fence, ..a }))?;
    a.fence = fence;
    a.answer = answer;
    write_arg(arg, &a)?;
    if status == fence_status::OK {
        Ok(0)
    } else {
        Err(EIO)
    }
}

/// Bind `target` of `tgid` to the scanout in `context` and wait for its flush answer
/// (native G26: GET acceptance, with internal latch tracking): the fence,
/// its status and the device's answer. `on_sent` receives the fence once the bind is queued;
/// its error, or an interrupted wait, leaves the queued present to complete on its own.
pub(super) fn present_as(tgid: u64, context: u64, target: u64, on_sent: &dyn Fn(u64) -> Result<(), i64>) -> Result<(u64, u32, u32), i64> {
    let a = abi::Present { context, target, ..abi::Present::ZERO };
    if !owner(tgid) {
        return Err(EPERM);
    }
    // Wait for the target's writers and the context's room, then send the bind and the
    // flush in the same critical section that checks ownership: SET_SCANOUT is queued only
    // while the caller owns the display.
    let sent = wait_for(None, true, |c| {
        if !owner(tgid) {
            return Some(Err(EPERM));
        }
        if c.display.changing {
            return None;
        }
        let Some(ctx_id) = c.ctx_of(tgid, a.context) else {
            return Some(Err(EINVAL));
        };
        let Some(id) = c.res_of(tgid, a.target) else {
            return Some(Err(EINVAL));
        };
        let Some(r) = c.resources.get(&id) else {
            return Some(Err(EINVAL));
        };
        if r.kind != kind::TARGET || !r.scanout {
            return Some(Err(EINVAL));
        }
        if r.lost || r.dropped {
            return Some(Err(EIO));
        }
        let (width, height, writers) = (r.width, r.height, r.writers);
        let Some(ctx) = c.contexts.get(&ctx_id) else {
            return Some(Err(EINVAL));
        };
        if ctx.state != CtxState::Live || !ctx.device_alive || ctx.dropped {
            return Some(Err(EIO));
        }
        if writers > 0 {
            return None;
        }
        if ctx.inflight.len() >= limits::IN_FLIGHT {
            return None;
        }
        if ctx.busy {
            return None;
        }
        let r = c.resources.get(&id)?;
        if r.invalid {
            return Some(Err(EIO));
        }
        // A target without a completed write has no contents to show.
        if r.last.is_none() {
            return Some(Err(EINVAL));
        }
        if c.stalled {
            return None;
        }
        if dev::backend() == abi::backend::GK208 && c.display.outstanding != 0 {
            return None;
        }
        // Count admitted display work across the device wait. A VT switch waits
        // for these presentations before drawing its foreground console.
        let Some(presentation) = crate::console::vt::Presentation::begin(true) else {
            // Rendering continues offscreen. Retain only the latest completed
            // frame for the terminal's return, without inventing a flush fence.
            let previous = c.display.stack.last_mut()?.last.replace(Binding { id, fence: 0, answer: 0 });
            if previous.map(|b| b.id) != Some(id) {
                c.resources.get_mut(&id)?.holds += 1;
                if let Some(old) = previous { c.unhold(old.id); }
            }
            crate::tracing::providers::gpu::GPU_PRESENTS_SUSPENDED.increment();
            // No device present was sent, so the completed-presents counter stays.
            return Some(Ok(None));
        };
        if c.queue_size < 2 {
            return Some(Err(ENOMEM));
        }
        let other = c.procs.get(&tgid).and_then(|p| {
            p.resources
                .values()
                .copied()
                .filter(|&rid| rid != id)
                .filter(|rid| {
                    c.resources
                        .get(rid)
                        .is_some_and(|r| r.scanout && !r.lost && !r.dropped)
                })
                .min()
        });
        let wrong =
            other.and_then(|_| crate::test_control::reserve(test_point::WRONG_SCANOUT, a.target));
        #[cfg(target_arch = "x86_64")]
        let requested = id;
        let id = if wrong.is_some() {
            other.unwrap_or(id)
        } else {
            id
        };
        if c.resources.get(&id).is_some_and(|r| r.writers != 0) {
            return None;
        }
        if let Some(wrong) = wrong {
            wrong.fire();
        }
        let (width, height) = c
            .resources
            .get(&id)
            .map(|r| (r.width, r.height))
            .unwrap_or((width, height));
        let skip = crate::test_control::take(test_point::SKIP_PRESENT_FLUSH, a.target).is_some();
        if skip {
            if let Err(error) = c.hold_scanout(id) {
                return Some(Err(error));
            }
            c.display.known = false;
            c.display.latest_ok = false;
            if let Some(req) = dev::set_scanout(Tag::Background, ctx_id, id, width, height) {
                c.background(req);
            }
            return Some(Err(EIO));
        }
        if c.reserve_backlog(2).is_err() {
            return Some(Err(ENOMEM));
        }
        if c.subs.try_reserve(1).is_err() {
            return Some(Err(ENOMEM));
        }
        let ctx = c.contexts.get_mut(&ctx_id)?;
        if ctx.reserve_fence().is_err() || ctx.inflight.try_reserve(1).is_err() || ctx.flushes.try_reserve().is_err() {
            return Some(Err(ENOMEM));
        }
        let serial = c.serial();
        let fence = c.device_fence();
        let bind = dev::set_scanout(Tag::Submit { ctx: ctx_id, serial, last: false }, ctx_id, id, width, height);
        let flush = dev::flush_resource(Tag::Submit { ctx: ctx_id, serial, last: true }, ctx_id, fence, id, width, height);
        let (Some(mut bind), Some(mut flush)) = (bind, flush) else {
            return Some(Err(EIO));
        };
        if let Err(e) = bind.prepare().and_then(|()| flush.prepare()) {
            return Some(Err(e));
        }
        let mut held = Vec::new();
        if held.try_reserve_exact(1).is_err() {
            return Some(Err(ENOMEM));
        }
        held.push(id);
        if let Err(error) = c.hold_scanout(id) {
            return Some(Err(error));
        }
        #[cfg(target_arch = "x86_64")]
        if dev::backend() == abi::backend::GK208 {
            // Record the submitted resources, not the test point's fired flag.
            crate::gk208::timing::scanout_binding(
                u64::from(dev::resource_id(requested).unwrap_or(0)),
                u64::from(dev::resource_id(id).unwrap_or(0)));
        }
        c.display.sent += 1;
        c.display.outstanding += 1;
        // MODES keeps naming the latest accepted native binding while the next
        // UPDATE awaits GET. Observation also waits for its acceptance below.
        if dev::backend() != abi::backend::GK208 { c.display.known = false; }
        let seq = c.display.sent;
        let ctx = c.contexts.get_mut(&ctx_id)?;
        ctx.issued += 1;
        let n = ctx.issued;
        let bgl_fence = (ctx.ns as u64) << 32 | n as u64;
        ctx.inflight.push_back(serial);
        ctx.flushes.register(n);
        // The sub holds the target until the device returns both requests; the binding
        // holds it until a later bind's flush completes or a confirmed reset.
        if let Some(r) = c.resources.get_mut(&id) {
            r.holds += 1;
        }
        c.subs.insert_reserved(
            serial,
            Sub {
                deliberate_error: false,
                writer: None,
                ctx: ctx_id,
                n,
                fence,
                native_fence: 0,
                sent_ns: None,
                progress_ns: None,
                error: None,
                mismatch: None,
                requests: 2,
                published: false,
                result: None,
                written: Vec::new(),
                whole: Vec::new(),
                held,
                #[cfg(target_arch = "x86_64")]
                sampled: None,
                present: Some(Presenting {
                    id,
                    seq,
                    owner: tgid,
                }),
                _charge: None,
                #[cfg(target_arch = "x86_64")]
                _native_scratch: None,
                #[cfg(target_arch = "x86_64")]
                native_probe_mask: 0,
            },
        );
        let epoch = c.epoch;
        bind.admit();
        c.backlog.push_back((epoch, bind));
        c.backlog.push_back((epoch, flush));
        c.flush();
        Some(Ok(Some((ctx_id, n, bgl_fence, presentation))))
    });
    let (ctx_id, n, bgl_fence, _presentation) = match sent {
        Ok(Ok(Some(s))) => s,
        Ok(Ok(None)) => return Ok((0, fence_status::OK, 0)),
        Ok(Err(e)) => return Err(e),
        Err(_) => return Err(EINTR),
    };
    let forget = || {
        with_core(|c| {
            if let Some(ctx) = c.contexts.get_mut(&ctx_id) {
                ctx.flushes.take(n);
            }
        });
    };
    if let Err(e) = on_sent(bgl_fence) {
        forget();
        return Err(e);
    }
    let outcome = wait_for_traced(None, true, |c| {
        let Some(ctx) = c.contexts.get_mut(&ctx_id) else {
            return Some((fence_status::DEVICE_RESET, 0));
        };
        // Acceptance publishes through the context sequence too: a PRESENT
        // cannot return ahead of an earlier unpublished context fence.
        if n > ctx.done_upto {
            return None;
        }
        #[cfg(target_arch = "x86_64")]
        if dev::backend() == abi::backend::GK208 {
            if let Some(answer) = ctx.flushes.take_ready(n) {
                return Some((fence_status::OK, answer));
            }
        }
        let answer = ctx.flushes.take(n);
        Some(
            ctx.outcomes
                .get(&n)
                .copied()
                .unwrap_or_else(|| match answer {
                    Some(answer) => (fence_status::OK, answer),
                    None => (fence_status::DEVICE_ERROR, 0),
                }),
        )
    }, #[cfg(target_arch = "x86_64")] None,
        #[cfg(target_arch = "x86_64")] true,
        #[cfg(target_arch = "x86_64")] None);

    let outcome = match outcome {
        Ok(o) => o,
        Err(_) => {
            forget();
            return Err(EINTR);
        }
    };
    Ok((bgl_fence, outcome.0, outcome.1))
}

/// Composite accounting needs actual native latch completion, while ordinary
/// PRESENT keeps G26's GET-acceptance semantics. No core lock spans the wait.
pub(super) fn composite_present_time(fence: u64, content_ready_ns: u64) -> Result<u64, i64> {
    #[cfg(target_arch = "x86_64")]
    if dev::backend() == abi::backend::GK208 {
        let id = wait_for_completion(None, true, CompletionWait::Worker, |c| {
            if c.display.outstanding != 0 { return None; }
            Some(c.display.binding.filter(|b| b.fence == fence && c.display.known)
                .map(|b| b.id).ok_or(EIO))
        }).map_err(|_| EINTR)??;
        let resource = dev::resource_id(id).ok_or(EIO)?;
        return wait_for_completion(None, true, CompletionWait::Presentation, |_| {
            match crate::gk208::completed_present_time(resource, content_ready_ns) {
                Ok(Some(at)) => Some(Ok(at)),
                Ok(None) => None,
                Err(_) => Some(Err(EIO)),
            }
        }).map_err(|_| EINTR)?;
    }
    // Virtual backends have no physical vblank: their completed flush is the
    // presentation event. Capture it here, before scene bookkeeping/copy-out.
    let _ = (fence, content_ready_ns);
    Ok(now_ns())
}

/// The current mode's geometry, without reading the firmware framebuffer. Surface
/// construction needs the UI scale, not MODES' full device diagnostics.
pub(super) fn current_mode(arg: u64, len: u64) -> Result<u64, i64> {
    let input: abi::Mode = read_arg(arg, len)?;
    if input != abi::Mode::ZERO {
        return Err(EINVAL);
    }
    let mode = with_core(|c| c.display.modes[c.display.mode as usize]).ok_or(ENODEV)?;
    write_arg(arg, &mode)?;
    Ok(0)
}

pub(super) fn modes(arg: u64, len: u64) -> Result<u64, i64> {
    let input: abi::Modes = read_arg(arg, len)?;
    if input != abi::Modes::ZERO {
        return Err(EINVAL);
    }
    #[cfg(target_arch = "x86_64")]
    if with_core(|c| c.display.stack.is_empty()).unwrap_or(false) {
        arch::with_interrupts(super::screen::await_binding)?;
    }
    // A display hand-back the render thread has yet to restore reports the restored binding,
    // as an observation does; a restore still owed after 1 s reports the binding as it is.
    let deadline = now_ns().saturating_add(1_000_000_000);
    if let Err(Stop::Interrupted) = wait_for(Some(deadline), true, |c| (!super::console::restoring(c.display.owner_sequence)).then_some(())) {
        return Err(EINTR);
    }
    let mut a = with_core(|c| {
        let mut a = abi::Modes::ZERO;
        a.version = 1;
        a.size = 256;
        a.count = c.display.modes.len() as u32;
        a.current = c.display.mode;
        a.max_width = c.caps.max_width;
        a.max_height = c.caps.max_height;
        a.owner_depth = c.display.stack.len() as u32;
        a.binding_known = c.display.known as u32;
        for (i, &mode) in c.display.modes.iter().enumerate() {
            if i < a.modes.len() { a.modes[i] = mode; }
            else { a.extra_modes[i - a.modes.len()] = mode; }
        }
        a.scanout_resource = c
            .display
            .binding
            .filter(|_| c.display.known)
            .and_then(|b| dev::resource_id(b.id))
            .map_or(0, u64::from);
        a
    })
    .ok_or(ENODEV)?;
    super::console::describe(&mut a);
    write_arg(arg, &a)?;
    Ok(0)
}
pub(super) fn set_mode(arg: u64, len: u64) -> Result<u64, i64> {
    let tgid = caller()?;
    if !owner(tgid) { return Err(EPERM); }
    let detailed = len == core::mem::size_of::<abi::ModeReport>() as u64;
    let a = if detailed {
        let input: abi::ModeReport = read_arg(arg, len)?;
        let mut expected = abi::ModeReport::ZERO;
        expected.index = input.index;
        if input != expected { return Err(EINVAL); }
        abi::SetMode { index: input.index, reserved: [0; 3] }
    } else { read_arg::<abi::SetMode>(arg, len)? };
    let start = now_ns();
    let refusal = |errno, phase, reason| abi::ModeReport::refused(a.index, errno, phase,
        now_ns().saturating_sub(start), [0; 4], reason);
    #[cfg(target_arch = "x86_64")]
    let mut attempt = None;
    let outcome = (|| {
        if a.reserved != [0; 3] || !with_core(|c| (a.index as usize) < c.display.modes.len()).unwrap_or(false) {
            return Err(refusal(EINVAL, abi::mode_phase::VALIDATION, "unsupported display mode"));
        }
        #[cfg(target_arch = "x86_64")]
        let _transition = Transition::for_mutation(tgid).map_err(|errno| {
            let pending = with_core(|c| c.display.outstanding).unwrap_or(0);
            abi::ModeReport::refused(a.index, errno, abi::mode_phase::SHARED_TRANSITION,
                now_ns().saturating_sub(start), [u64::from(pending), u64::from(u32::MAX), u64::from(u32::MAX), u64::from(u32::MAX)],
                if errno == EINTR { "display transition interrupted" } else { "display transition refused" })
        })?;
        #[cfg(target_arch = "x86_64")]
        { attempt = Some(activate_mode_report(a.index)?); }
        with_core(|c| {
            if !owner(tgid) { return Err(refusal(EPERM, abi::mode_phase::RECORD, "display owner changed")); }
            #[cfg(target_arch = "aarch64")]
            { c.display.mode = a.index; }
            if let Some(o) = c.display.stack.last_mut() { o.mode = a.index; }
            Ok(0)
        }).ok_or_else(|| refusal(ENODEV, abi::mode_phase::RECORD, "display device absent"))?
    })();
    // The shared transition and native session have both been released here.
    match outcome {
        Ok(value) => {
            #[cfg(target_arch = "x86_64")]
            if let Some(record) = attempt {
                crate::serial_println!("[gpu] SET_MODE ok {} fields=phase:elapsed_ns:pending:GET:PUT:notifier", record);
            }
            Ok(value)
        },
        Err(report) => {
            crate::serial_println!("[gpu] SET_MODE {} refused: {} errno={} phase={} elapsed_ns={} pending={} GET={} PUT={} notifier={}",
                report.index, report.reason(), report.errno, report.phase_name(), report.elapsed_ns,
                report.pending, report.get, report.put, report.notifier);
            if detailed { write_arg(arg, &report)?; }
            Err(report.errno)
        }
    }
}

#[cfg(target_arch = "x86_64")]
fn activate_mode_report(mode: u32) -> Result<crate::gk208::ModeAttempt, abi::ModeReport> {
    let attempt = match super::arch::with_interrupts(|| crate::gk208::set_mode(mode)) {
        Ok(attempt) => attempt,
        Err(report) => {
            // A refused UPDATE may already have changed what the head reads.
            with_core(|c| c.display.known = false);
            return Err(report);
        }
    };
    with_core(|c| {
        c.native_console_restored();
        c.display.mode = mode;
        attempt
    }).ok_or_else(|| abi::ModeReport::refused(mode, ENODEV, abi::mode_phase::RECORD,
        0, [0; 4], "display device absent"))
}

/// Confirm a mode inside a display transition, then publish that current mode.
/// The owner's requested mode is retained separately from a displaced frame.
pub(super) fn activate_mode(mode: u32) -> Result<(), i64> {
    #[cfg(target_arch = "x86_64")]
    { activate_mode_report(mode).map(|_| ()).map_err(|report| report.errno) }
    #[cfg(target_arch = "aarch64")]
    { with_core(|c| c.display.mode = mode).ok_or(ENODEV) }
}

pub(super) fn active() -> bool {
    with_core(|c| c.status == abi::status::ADMITTED).unwrap_or(false)
}
fn publish_owner(c: &mut Core) {
    c.display.owner_sequence += 1;
    let (group, pid) = c
        .display
        .stack
        .last()
        .map_or((u64::MAX, u64::MAX), |o| (o.group, o.pid));
    crate::syscall::display::DISPLAY_OWNER_GROUP.store(group, Ordering::Release);
    crate::syscall::display::DISPLAY_OWNER_PID.store(pid, Ordering::Release);
}

pub(super) struct Transition;
impl Transition {
    #[cfg(target_arch = "x86_64")]
    pub(super) fn for_mutation(group: u64) -> Result<Self, i64> {
        let guard = Self::acquire(None)?;
        if !owner(group) {
            return Err(EPERM);
        }
        Ok(guard)
    }
    pub(super) fn for_observation(group: u64) -> Result<Self, i64> {
        let guard = Self::observe(None)?;
        if !owner(group) {
            return Err(EPERM);
        }
        Ok(guard)
    }
    /// CRC reuses the native notifier, so acceptance alone is insufficient.
    /// Let the adapter consume the latch/ready receipt before excluding bindings.
    pub(super) fn for_crc(deadline: Option<u64>) -> Result<Self, i64> {
        Self::acquire(deadline)
    }
    /// A transition for SCANOUT_READBACK: the window layer authorized the observer, which
    /// need not own the display; the binding cannot change while it is held.
    pub(super) fn for_window_observer(deadline: Option<u64>) -> Result<Self, i64> {
        if deadline.is_some() {
            return Self::observe(deadline);
        }
        #[cfg(target_arch = "x86_64")]
        let native = dev::backend() == abi::backend::GK208;
        #[cfg(target_arch = "x86_64")]
        let pending = native && with_core(|c| c.display.outstanding != 0).unwrap_or(false);
        #[cfg(target_arch = "x86_64")]
        let start = crate::signal::monotonic_nanos();
        // Unlike owner READBACK (G26(d)), a window record certifies a latched
        // frame. Let the adapter retire its notifier before pinning the head.
        let result = Self::acquire(Some(now_ns().saturating_add(OBSERVATION_TIMEOUT_NS)));
        #[cfg(target_arch = "x86_64")]
        if native {
            crate::gk208::timing::scanout_wait(pending,
                crate::signal::monotonic_nanos().saturating_sub(start));
        }
        result
    }
    /// A transition for the kernel's screen: while no process owns the display, or while
    /// the owner's terminal is released and the kernel draws the foreground one (contract
    /// section 4.2).
    pub(super) fn for_console() -> Option<Self> {
        with_core(|c| {
            if c.display.changing
                || c.display.outstanding != 0
                || !(c.display.stack.is_empty() || crate::console::vt::presentation_suspended())
            {
                return None;
            }
            c.display.changing = true;
            Some(Self)
        })
        .flatten()
    }
    /// Mutations must let the adapter consume the retained latch identity before
    /// a modeset or ownership restore can reuse the native notifier (#2624).
    fn acquire(deadline: Option<u64>) -> Result<Self, i64> {
        wait_for(deadline, true, |c| {
            if c.display.changing || c.display.outstanding != 0 {
                return None;
            }
            c.display.changing = true;
            Some(())
        })
        .map_err(|stop| match stop { Stop::Timeout => ETIMEDOUT, Stop::Interrupted => EINTR })?;
        Ok(Self)
    }
    fn observe(deadline: Option<u64>) -> Result<Self, i64> {
        wait_for(deadline, true, |c| {
            // G26 observations name the accepted binding even before its latch.
            // The transition excludes a later PRESENT throughout the readback.
            if c.display.changing || (c.display.outstanding > 0
                && !(dev::backend() == abi::backend::GK208 && c.display.known
                    && c.display.accepted == c.display.sent)) {
                return None;
            }
            c.display.changing = true;
            Some(())
        })
        .map_err(|stop| match stop { Stop::Timeout => ETIMEDOUT, Stop::Interrupted => EINTR })?;
        Ok(Self)
    }
}
impl Drop for Transition {
    fn drop(&mut self) {
        with_core(|c| c.display.changing = false);
        notify();
    }
}

pub(super) fn take(group: u64, pid: u64, vt: usize) -> Result<(), i64> {
    // Refuse before changing VT custody. Hold a transition while installing both
    // owners. Take the console lock after releasing the core lock.
    let acquired = wait_for(None, false, |c| {
        if c.display.stack.last().is_some_and(|o| o.group == group) {
            return Some(Ok(false));
        }
        if c.display.stack.len() >= 4 || c.display.stack.iter().any(|o| o.group == group) {
            return Some(Err(EBUSY));
        }
        if c.display.changing || c.display.outstanding != 0 {
            return None;
        }
        c.display.changing = true;
        Some(Ok(true))
    }).unwrap_or(Err(ENODEV))?;
    if !acquired {
        // Repeated takeover still owes the foreground-VT check.
        return crate::console::vt::take_display(group, vt).map_err(|e| e as i64);
    }
    let _transition = Transition;
    crate::console::vt::take_display_nested(group, vt).map_err(|e| e as i64)?;
    with_core(|c| {
        c.display.stack.push(Owner {
            group,
            pid,
            mode: c.display.mode,
            last: None,
        });
        publish_owner(c);
    });
    Ok(())
}

/// `GIVE_DISPLAY` (414 op 27, breengel.md section 18.3): the current owner `giver` hands the
/// display to process `pid`, which becomes owner directly above it. The giver's mode,
/// binding and backing stay on the stack; no compositor claim moves with the display. The
/// target is resolved once to its live thread group, so a later process given the same
/// number is not the owner.
pub(super) fn give(giver: u64, pid: u32) -> Result<(), i64> {
    const ESRCH: i64 = 3;
    let target = crate::process::with_process_manager(|m| {
        let p = m.get_process(crate::process::ProcessId::new(pid as u64))?;
        (!p.is_terminated()).then(|| p.thread_group_id.unwrap_or(pid as u64))
    })
    .flatten()
    .ok_or(ESRCH)?;
    // Refuse before changing VT custody; hold a transition while installing the owner.
    wait_for(None, true, |c| {
        if !owner(giver) {
            return Some(Err(EPERM));
        }
        if target == giver || c.display.stack.iter().any(|o| o.group == target) || c.display.stack.len() >= 4 {
            return Some(Err(EBUSY));
        }
        if c.display.changing || c.display.outstanding != 0 {
            return None;
        }
        if c.display.stack.try_reserve(1).is_err() {
            return Some(Err(ENOMEM));
        }
        c.display.changing = true;
        Some(Ok(()))
    })
    .map_err(|_| EINTR)??;
    let _transition = Transition;
    // The display goes with the giver's terminal.
    let vt = crate::console::vt::display_owner().map_or(1, |(_, vt)| vt);
    crate::console::vt::take_display_nested(target, vt).map_err(|e| e as i64)?;
    with_core(|c| {
        let mode = c.display.mode;
        c.display.stack.push(Owner { group: target, pid: pid as u64, mode, last: None });
        publish_owner(c);
    });
    crate::process::with_process_manager(|m| {
        if let Some(p) = m.get_process_mut(crate::process::ProcessId::new(pid as u64)) {
            p.has_display_ownership = true;
        }
    });
    Ok(())
}

pub(super) fn back(group: u64) -> Result<(), i64> {
    let _transition = Transition::acquire(None)?;
    let removed = with_core(|c| {
        if !owner(group) {
            return Err(EPERM);
        }
        let o = c.display.stack.pop().ok_or(EPERM)?;
        Ok(o)
    })
    .ok_or(ENODEV)??;
    match restore() {
        Ok(()) => {
            if with_core(|c| !c.display.stack.is_empty()).unwrap_or(false) {
                crate::console::vt::give_back_display();
            }
            with_core(|c| {
                publish_owner(c);
                if let Some(b) = removed.last {
                    c.unhold(b.id);
                }
            });
            Ok(())
        }
        Err(e) => {
            with_core(|c| {
                c.display.stack.push(removed);
                c.display.known = false;
                super::console::request_restore(c.display.owner_sequence);
            });
            Err(e)
        }
    }
}

/// Remove an ended owner and ask the render thread to restore a displaced frame.
pub(super) fn ended(c: &mut Core, group: u64) {
    let was_top = c.display.stack.last().is_some_and(|o| o.group == group);
    if let Some(i) = c.display.stack.iter().position(|o| o.group == group) {
        let o = c.display.stack.remove(i);
        if let Some(b) = o.last {
            c.unhold(b.id);
        }
        if was_top {
            publish_owner(c);
            c.display.known = false;
            super::console::request_restore(c.display.owner_sequence);
        }
    }
}

pub(super) fn restore() -> Result<(), i64> {
    let owned = with_core(|c| !c.display.stack.is_empty()).unwrap_or(false);
    let Some(_presentation) = crate::console::vt::Presentation::begin(owned) else {
        // The foreground console retains scanout until the graphics VT returns.
        return Ok(());
    };
    // An owner that has not presented yet was shown what was on the screen when it took
    // custody: the frame of the nearest owner below it that presented.
    let (saved, current, owned) = with_core(|c| {
        let current = c.display.binding.filter(|_| c.display.known);
        (c.display.stack.iter().rev().find_map(|o| o.last), current, !c.display.stack.is_empty())
    })
    .unwrap_or((None, None, false));
    // The selection belongs to the owner; the saved frame retains its own extent.
    let (mode, current_mode) = with_core(|c| (
        c.display.stack.last().map_or(KERNEL_MODE as u32, |o| o.mode), c.display.mode))
        .ok_or(ENODEV)?;
    if mode == current_mode && saved.is_some_and(|b| current.is_some_and(|c| c.id == b.id)) {
        return Ok(());
    }
    activate_mode(mode)?;
    match saved {
        Some(b) => super::screen::bind_saved(b),
        // No owner on the stack has presented: the kernel's screen as it was left.
        None if owned => super::screen::show_saved(),
        // No owner: the screen console has the display again (ruling F25).
        None => super::screen::restore(),
    }
}

/// Publish a synchronous restore only after its flush echoed the requested fence.
pub(super) fn restored(b: Binding) -> Result<(), i64> {
    with_core(|c| {
        if !c.display.holds.contains(&b.id) {
            return Err(EIO);
        }
        c.display.binding = Some(b);
        c.display.known = true;
        c.display.latest_ok = true;
        c.unhold_scanouts_except(b.id);
        Ok(())
    }).ok_or(ENODEV)?
}

pub(super) fn restore_pending() -> Result<(), i64> {
    let _transition = Transition::acquire(None)?;
    // Owner exit publishes its request under the core lock too: deciding that a request
    // is obsolete and clearing it must not straddle publication of the next request.
    let seq = with_core(|c| {
        let seq = c.display.owner_sequence;
        if super::console::restoring(seq) {
            Some(seq)
        } else {
            super::console::restored_pending();
            None
        }
    }).ok_or(ENODEV)?;
    let Some(seq) = seq else { return Ok(()) };
    let outcome = restore();
    with_core(|c| {
        if outcome.is_ok() && c.display.owner_sequence == seq {
            super::console::restored_pending();
        }
    });
    outcome
}
