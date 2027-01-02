//! bwm's composition on the GPU core (`docs/gui/breengel.md` section 18, ruling B13).
//!
//! bwm draws the desktop (background, taskbar, window frames and app bar) with BreenGL into
//! its own GPU target D. Each frame it reserves a scene snapshot (window op 29), which names
//! each shown window's published front by a sample-only alias, and encodes the scene in
//! userspace: within each damaged rectangle of its persistent scene target C, the desktop,
//! then each window bottom to top (its shadow blended over what lies beneath, its frame's
//! rounded outline from D, its content from the alias inside that outline, and the curve of
//! its border), the app bar from D, a drag's label, and the pointer on top. The desktop and each window are
//! encoded within the bounds of what the app bar and the opaque parts of the windows above
//! leave of them, and not at all where those cover them. The stream ends with the copy of C into
//! whichever of the two scanout targets A and B is not shown. COMPOSITE (window op 19)
//! validates and submits that stream, waits for it and presents the target. No client pixel
//! passes through the CPU.
//!
//! The first frame, and each client window's first shown frame, are read back from the
//! scanout and compared pixel for pixel with what the frame must show, built from sources
//! independent of the composition: D read back, each client's committed front read back by
//! CAPTURE (the commit the composite sampled), the shadow and border that `look` computes,
//! and the pointer's bitmap. `check_fills` reads
//! single scanout pixels and compares them with the desktop's colours.

use libbreenix::gpu::{self, abi};
use libbreenix::window::{self, abi as wabi};
use abi::stream::{cmd, encode};
use libgfx::surface::{Format, Surface};
use wabi::{op, Plain};

use libbreenix::window::abi::cursor_shape;

use super::look::{self, Piece};

/// How long bwm waits for the GPU core to admit its device before giving up.
const ADMISSION_WAIT_MS: u32 = 5000;

/// Bound each of the two independent readback buffers, while amortizing transfer
/// setup over larger rectangles than the former 32-row calls.
const CHECK_BAND_BYTES: u32 = 4 * 1024 * 1024;
/// The most pieces the still-visible region may split into before it is taken as its bounds.
const MAX_VISIBLE_PARTS: usize = 32;

/// How long one composite retries a snapshot that went stale or busy.
const RETRY_MS: u64 = 2000;

/// The pointer's fill and outline as the look gives them, as opaque words.
fn pointer_colours() -> [u32; 2] {
    look::active().pointer.map(|[r, g, b]| 0xFF00_0000 | u32::from(r) << 16 | u32::from(g) << 8 | u32::from(b))
}
const BLACK: u32 = 0xFF00_0000;

/// Exact byte equality for a desktop-only row. Use bounded word loads rather
/// than routing megabytes through the process C library's scalar comparator.
fn equal_row(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() { return false; }
    let mut at = 0;
    while left.len() - at >= 8 {
        // SAFETY: both eight-byte words are inside their slices; neither needs
        // alignment, including a clipped row beginning between pixel pairs.
        let a = unsafe { core::ptr::read_unaligned(left.as_ptr().add(at).cast::<u64>()) };
        let b = unsafe { core::ptr::read_unaligned(right.as_ptr().add(at).cast::<u64>()) };
        if a != b { return false; }
        at += 8;
    }
    while at < left.len() {
        if left[at] != right[at] { return false; }
        at += 1;
    }
    true
}

/// One client window as the frame shows it, bottom to top.
#[derive(Clone)]
pub struct Layer {
    pub window_id: u64,
    /// The window's decorations, drawn beneath its content. Chromeless windows have no frame.
    pub frame: Option<Frame>,
    /// Where the window's content goes: x, y, width, height.
    pub content: [i32; 4],
}

/// A window's frame: its outline from the desktop target, with a shadow around it.
#[derive(Clone, Copy)]
pub struct Frame {
    pub rect: [i32; 4],
    pub focused: bool,
    /// The first row the shadow may darken: the one below the taskbar.
    pub shadow_top: i32,
}

/// The pointer as the frame draws it.
#[derive(Clone, Copy)]
pub struct Pointer {
    pub x: i32,
    pub y: i32,
    pub shape: u32,
}

/// The label beside the pointer during a drag, over everything but the pointer: a face, with
/// the outline and shadow of a window behind the front one.
pub struct Label {
    pub face: Surface,
    pub copying: bool,
    /// Where it lies (x0, y0, x1, y1).
    pub rect: [i32; 4],
}

/// What a read-back of the scanout (target 0) showed.
pub struct Scanout {
    /// The device resource the display shows, from the read-back's record.
    pub resource: u64,
    pub width: u32,
    pub height: u32,
}

/// Why a frame was not composed.
pub enum FrameError {
    /// bwm is not the display owner holding the compositor claim (EPERM): another process
    /// took the display, and gives it back by giving it back or exiting.
    NotOwner,
    Failed(String),
}

impl core::fmt::Display for FrameError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            FrameError::NotOwner => f.write_str("bwm does not own the display"),
            FrameError::Failed(e) => f.write_str(e),
        }
    }
}

/// Why a frame check did not pass.
pub enum CheckError {
    /// A client committed again after the composite sampled it, so its front no longer
    /// holds the pixels the frame shows; the check is made again on a later frame.
    Moved(String),
    Failed(String),
}

/// A window the last composite sampled: its id, the published commit and client size.
#[derive(Clone, Copy)]
struct Sampled {
    id: u64,
    sample: u64,
    commit_id: u64,
    width: u32,
    height: u32,
}

/// Reused CPU observation storage. A check borrows the current scene's pixels;
/// retaining capacity keeps deferred validation from cycling resident mappings.
#[derive(Default)]
struct CheckWorkspace {
    clients: Vec<(u64, [i32; 4], u32, Vec<u8>)>,
    band: Vec<u8>,
    desktop: Vec<u8>,
    want: Vec<u8>,
    last_ns: u64,
}

impl CheckWorkspace {
    /// Admit capture capacity with the scene, before idle validation can be
    /// deferred by animation. Reserve sizes individually, largest first.
    fn prepare_clients(&mut self, sampled: &[Sampled]) {
        let mut sizes: Vec<_> = sampled.iter().filter(|s| s.sample != 0)
            .map(|s| s.width as usize * s.height as usize * 4).collect();
        sizes.sort_unstable_by(|a, b| b.cmp(a));
        self.clients.sort_unstable_by_key(|c| core::cmp::Reverse(c.3.capacity()));
        for (index, bytes) in sizes.into_iter().enumerate() {
            if index == self.clients.len() { self.clients.push((0, [0; 4], 0, Vec::new())); }
            resize_readback(&mut self.clients[index].3, bytes);
        }
    }
}

/// Match an admitted capacity to the capture order without consuming a large
/// slot for a smaller client that has a fitting slot of its own.
fn client_buffer(clients: &mut Vec<(u64, [i32; 4], u32, Vec<u8>)>, index: usize, bytes: usize)
    -> &mut (u64, [i32; 4], u32, Vec<u8>) {
    if index == clients.len() { clients.push((0, [0; 4], 0, Vec::new())); }
    if let Some(best) = clients[index..].iter().enumerate()
        .filter(|(_, c)| c.3.capacity() >= bytes).min_by_key(|(_, c)| c.3.capacity())
        .map(|(offset, _)| index + offset) {
        clients.swap(index, best);
    }
    resize_readback(&mut clients[index].3, bytes);
    &mut clients[index]
}

fn resize_readback(bytes: &mut Vec<u8>, len: usize) {
    if bytes.capacity() < len {
        *bytes = prefaulted_bytes(len);
    } else {
        bytes.resize(len, 0);
    }
}

pub struct Compositor {
    context: u64,
    width: u32,
    height: u32,
    scene: u64,
    /// The windows' shadows and border curves (`look::atlas`), premultiplied.
    atlas: u64,
    scanout: [u64; 2],
    /// The most recently completed window composite.
    pub last_serial: u64,
    pub last_timing: super::pace::Timing,
    /// The scanout target the next frame writes: the one not shown.
    next: usize,
    /// The desktop: background, taskbar, window frames and app bar.
    pub desktop: Surface,
    /// The background alone, which each repaint of the desktop copies.
    pub background: Surface,
    /// Frames are not checked while there is one.
    pub label: Option<Label>,
    sampled: Vec<Sampled>,
    check_first: u64,
    check_workspace: CheckWorkspace,
    appbar_top: i32,
    /// Pointer pixels per bitmap cell: the UI scale.
    scale: i32,
    /// The next frame repaints the whole of C: after opening, and after a failed frame.
    full: bool,
}

impl Drop for Compositor {
    fn drop(&mut self) {
        self.destroy_targets();
        if self.context != 0 { gpu::context_destroy(self.context); }
    }
}

impl Compositor {
    /// Open the GPU core for a `width` x `height` screen: a context, the scene target and two
    /// scanout targets, each cleared by a completed GPU clear, and the desktop and background
    /// targets, which the caller draws. The pointer is drawn at `scale` pixels per bitmap cell.
    /// The context-independent targets are allocated while the caller's renderer claim is pending.
    /// Only after `ready` returns may CONTEXT_CREATE consume the reserved renderer.
    pub fn open_during<T>(width: u32, height: u32, appbar_height: u32, scale: u32,
        ready: impl FnOnce() -> T,
    ) -> (Result<Self, String>, T) {
        let allocated = Self::allocate(width, height, appbar_height, scale);
        let ready = ready();
        let opened = allocated.and_then(|mut c| {
            c.make_context()?;
            Ok(c)
        });
        (opened, ready)
    }

    /// A context, and in it the first drawing on the targets.
    fn make_context(&mut self) -> Result<(), String> {
        libuitest::startup::mark("context-begin");
        self.context = gpu::context_create_for(super::render_requirements::SCENE_PIPELINES)
            .map_err(|e| format!("context: errno {}", -e))?;
        libuitest::startup::mark("context-ready");
        self.clear_targets()?;
        self.paint_atlas()
    }

    fn allocate(width: u32, height: u32, appbar_height: u32, scale: u32) -> Result<Self, String> {
        wait_for_admission()?;
        let desktop = Surface::new(width as usize, height as usize, Format::BGRX);
        libuitest::startup::mark("desktop-target-ready");
        let background = Surface::new(width as usize, height as usize, Format::BGRX);
        libuitest::startup::mark("background-target-ready");
        let (desktop, background) = match (desktop, background) {
            (Ok(d), Ok(b)) => (d, b),
            (d, b) => {
                return Err(format!("desktop targets: {:?}", d.err().or(b.err())));
            }
        };
        let mut c = Self {
            context: 0,
            width,
            height,
            scene: 0,
            atlas: 0,
            scanout: [0; 2],
            last_serial: 0,
            last_timing: super::pace::Timing::default(),
            next: 0,
            desktop,
            background,
            label: None,
            sampled: Vec::new(),
            check_first: 0,
            check_workspace: CheckWorkspace::default(),
            appbar_top: height.saturating_sub(appbar_height) as i32,
            scale: scale as i32,
            full: true,
        };
        c.make_targets()?;
        Ok(c)
    }

    fn destroy_targets(&mut self) {
        for t in [self.scene, self.atlas, self.scanout[0], self.scanout[1]] {
            if t != 0 {
                gpu::resource_destroy(t);
            }
        }
        (self.scene, self.atlas, self.scanout) = (0, 0, [0; 2]);
    }

    fn make_targets(&mut self) -> Result<(), String> {
        self.destroy_targets();
        // The scanout targets first: test point 26 binds the process's lowest other scanout.
        for slot in 0..2 {
            self.scanout[slot] = gpu::scanout_target_create(abi::format::B8G8R8A8, self.width, self.height)
                .map_err(|e| format!("scanout target: errno {}", -e))?;
            libuitest::startup::mark(if slot == 0 { "scanout-a-ready" } else { "scanout-b-ready" });
        }
        self.scene = gpu::target_create(abi::format::B8G8R8A8, self.width, self.height)
            .map_err(|e| format!("scene target: errno {}", -e))?;
        libuitest::startup::mark("scene-target-ready");
        let [w, h] = look::active().atlas_size(self.scale);
        self.atlas = gpu::target_create(abi::format::B8G8R8A8, w as u32, h as u32)
            .map_err(|e| format!("shadow target: errno {}", -e))?;
        self.next = 0;
        self.full = true;
        Ok(())
    }

    fn clear_targets(&mut self) -> Result<(), String> {
        let mut words = Vec::new();
        for t in [self.scanout[0], self.scanout[1], self.scene] {
            encode::begin(&mut words, t);
            encode::clear(&mut words, BLACK);
        }
        let (r, s) = gpu::submit(self.context, &words);
        if r != 0 {
            return Err(format!("clear: errno {}", -r));
        }
        match gpu::wait(self.context, s.fence, 2_000_000_000) {
            (0, _) => Ok(()),
            (r, w) => Err(format!("clear: errno {}, status {}", -r, w.status)),
        }
    }

    /// Fill the atlas with the shadows and border curves that each frame blends.
    pub fn paint_atlas(&self) -> Result<(), String> {
        let mut words = Vec::new();
        encode::begin(&mut words, self.atlas);
        for (colour, rects) in look::active().atlas(self.scale) {
            encode::draw(&mut words, abi::pipeline::SOLID, colour, &rects);
        }
        let (r, s) = gpu::submit(self.context, &words);
        if r != 0 { return Err(format!("shadow submit: errno {}", -r)); }
        let (r, w) = gpu::wait(self.context, s.fence, 2_000_000_000);
        if r != 0 || w.status != abi::fence_status::OK {
            return Err(format!("shadow wait: errno {}, status {}", -r, w.status));
        }
        libuitest::startup::mark("shadow-ready");
        Ok(())
    }

    /// Use the compositor context while the font worker owns libgfx's drawing context.
    pub fn paint_background(&mut self) -> Result<(), String> {
        let mut words = Vec::new();
        encode::begin(&mut words, self.background.handle());
        super::chrome::background_runs(self.width as usize, self.height as usize, |colour, rects| {
            encode::draw(&mut words, abi::pipeline::SOLID, colour, rects);
        });
        let (result, submitted) = gpu::submit(self.context, &words);
        if result != 0 { return Err(format!("background submit: errno {}", -result)); }
        let (result, waited) = gpu::wait(self.context, submitted.fence, 2_000_000_000);
        if result != 0 || waited.status != abi::fence_status::OK {
            return Err(format!("background wait: errno {}, status {}", -result, waited.status));
        }
        Ok(())
    }

    /// Replace the context and its targets after a failed frame (a quarantined context or
    /// a device reset). The caller draws the background and the desktop again. Each goes before
    /// the one that replaces it is made: two whole sets, with the copies that the contexts keep,
    /// are more than a process may have on a large screen, and no later try would fit either.
    pub fn reopen(&mut self) -> Result<(), String> {
        self.destroy_targets();
        if self.context != 0 { gpu::context_destroy(core::mem::take(&mut self.context)); }
        wait_for_admission()?;
        for surface in [&mut self.desktop, &mut self.background] {
            *surface = Surface::new(self.width as usize, self.height as usize, Format::BGRX)
                .map_err(|e| format!("desktop targets: {e:?}"))?;
        }
        self.make_targets()?;
        self.make_context()?;
        (self.last_serial, self.last_timing, self.label) = (0, super::pace::Timing::default(), None);
        self.sampled.clear();
        Ok(())
    }

    /// Rebuild mode-sized targets while retaining the admitted renderer context.
    /// Allocation failure leaves the existing targets available for rollback.
    pub fn resize(&mut self, width: u32, height: u32, appbar_height: u32, scale: u32) -> Result<(), String> {
        let mut next = Self::allocate(width, height, appbar_height, scale)?;
        next.context = self.context;
        let cleared = next.clear_targets().and_then(|()| next.paint_atlas());
        next.context = 0;
        cleared?;
        core::mem::swap(&mut next.context, &mut self.context);
        *self = next;
        Ok(())
    }

    pub fn repaint_all(&mut self) { self.full = true; }

    /// Present startup chrome without a window snapshot or client presentation receipt.
    /// Real window composition starts only after the surviving clients are discovered.
    pub fn present_startup_desktop(&mut self, pointer: Option<Pointer>) -> Result<(), FrameError> {
        self.desktop.wait().map_err(|e| FrameError::Failed(format!("desktop drawing: errno {}", -e)))?;
        let mut words = Vec::new();
        self.encode(&mut words, &[[0, 0, self.width as i32, self.height as i32]], &[], &[], pointer);
        let (r, submitted) = gpu::submit(self.context, &words);
        if r != 0 {
            return Err(FrameError::Failed(format!("startup drawing: errno {}", -r)));
        }
        let (r, completed) = gpu::wait(self.context, submitted.fence, RETRY_MS * 1_000_000);
        if r != 0 || completed.status != abi::fence_status::OK {
            return Err(FrameError::Failed(format!("startup drawing: errno {}, status {}", -r, completed.status)));
        }
        let (r, _) = gpu::present(self.context, self.scanout[self.next]);
        if r != 0 {
            return Err(FrameError::Failed(format!("startup present: errno {}", -r)));
        }
        self.next ^= 1;
        self.sampled.clear();
        self.full = true;
        Ok(())
    }

    /// Query window damage without reserving a scene snapshot. The scene descriptor also
    /// wakes for changes without damage, including bwm's own COMPOSITE.
    pub fn pending(&self) -> bool {
        let mut q = wabi::SceneSnapshot::ZERO;
        q.context = self.context;
        call(op::COMPOSITE_SNAPSHOT, &mut q) == 0 && (q.damage_count > 0 || q.flags & 1 != 0)
    }

    /// Compose a frame: redraw `damage` (screen rectangles `(x0, y0, x1, y1)`), and whatever
    /// the scene snapshot names as damaged, in C from the desktop, the windows in `layers`
    /// and the pointer, then show it. The whole of C is redrawn after opening or a failure.
    pub fn compose(&mut self, layers: &[Layer], pointer: Option<Pointer>, damage: &[[i32; 4]]) -> Result<(), FrameError> {
        let began_ns=monotonic_ns();
        const EPERM: i64 = -(wabi::errno::EPERM as i64);
        const ENOENT: i64 = -(wabi::errno::ENOENT as i64);
        const EAGAIN: i64 = -(wabi::errno::EAGAIN as i64);
        const EBUSY: i64 = -(wabi::errno::EBUSY as i64);
        const EINVAL: i64 = -(wabi::errno::EINVAL as i64);
        const EIO: i64 = -(wabi::errno::EIO as i64);
        self.desktop.wait().map_err(|e| FrameError::Failed(format!("desktop drawing: errno {}", -e)))?;
        if let Some(label) = &self.label {
            label.face.wait().map_err(|e| FrameError::Failed(format!("label drawing: errno {}", -e)))?;
        }
        let deadline = monotonic_ms() + RETRY_MS;
        loop {
            let mut q = wabi::SceneSnapshot::ZERO;
            q.context = self.context;
            let mut r = call(op::COMPOSITE_SNAPSHOT, &mut q);
            let mut windows = vec![wabi::SceneWindow::ZERO; q.window_count as usize];
            let mut kernel_damage = vec![wabi::Rect::ZERO; q.damage_count as usize];
            let mut s = wabi::SceneSnapshot::ZERO;
            if r == 0 {
                if (q.width, q.height) != (self.width, self.height) {
                    return Err(FrameError::Failed(format!("the display changed to {}x{} under bwm's {}x{} desktop", q.width, q.height, self.width, self.height)));
                }
                // A request without room for any window or damage would be a sizing query.
                if windows.is_empty() && kernel_damage.is_empty() {
                    windows.push(wabi::SceneWindow::ZERO);
                }
                s.context = self.context;
                s.windows = windows.as_mut_ptr() as u64;
                s.window_capacity = windows.len() as u32;
                s.damage = kernel_damage.as_mut_ptr() as u64;
                s.damage_capacity = kernel_damage.len() as u32;
                r = call(op::COMPOSITE_SNAPSHOT, &mut s);
            }
            // Stale or busy metadata, or a count that grew since the sizing query.
            if matches!(r, EAGAIN | EBUSY | EINVAL) && monotonic_ms() < deadline {
                let _ = libbreenix::time::sleep_ms(1);
                continue;
            }
            if r == EPERM {
                return Err(FrameError::NotOwner);
            }
            if r != 0 {
                return Err(FrameError::Failed(format!("scene snapshot: errno {}", -r)));
            }
            windows.truncate(s.window_count as usize);
            kernel_damage.truncate(s.damage_count as usize);
            let full = self.full || s.flags & 1 != 0;
            let rects = self.damage_rects(full, damage, &kernel_damage);
            let mut words = Vec::new();
            self.encode(&mut words, &rects, layers, &windows, pointer);
            let mut c = wabi::Composite::ZERO;
            c.snapshot = s.snapshot;
            c.target = self.scanout[self.next];
            c.stream = words.as_ptr() as u64;
            c.length = (words.len() * 4) as u64;
            c.scene_target = self.scene;
            let userspace_prepare=monotonic_ns().saturating_sub(began_ns);
            libuitest::startup::mark("client-compose-begin");
            let r = call(op::COMPOSITE, &mut c);
            match r {
                0 => {
                    // Scheduling hints cannot undo an already completed COMPOSITE.
                    self.last_timing=super::session::timing(c.serial).unwrap_or_default();
                    if self.last_timing.presented_ns != 0 && windows.iter().any(|w| w.sample != 0 && w.commit_id != 0) {
                        libuitest::startup::at("first-composite", self.last_timing.presented_ns);
                    }
                    self.last_timing.prepare_ns=self.last_timing.prepare_ns.saturating_add(userspace_prepare);
                    self.next ^= 1;
                    self.last_serial = c.serial;
                    self.full = false;
                    self.sampled.clear();
                    self.sampled.extend(windows.iter().map(|w| Sampled {
                        id: w.id, sample: w.sample, commit_id: w.commit_id, width: w.width, height: w.height,
                    }));
                    self.check_workspace.prepare_clients(&self.sampled);
                    return Ok(());
                }
                // A client can destroy its window after the snapshot, before
                // admission. The consumed reservation must be replaced; encode
                // then omits that window's sample from the fresh snapshot.
                EAGAIN | ENOENT if monotonic_ms() < deadline => {
                    let _ = libbreenix::time::sleep_ms(1);
                }
                // The destination is still the scanout's binding: compose into the other one.
                EBUSY if monotonic_ms() < deadline => {
                    self.next ^= 1;
                    let _ = libbreenix::time::sleep_ms(1);
                }
                EPERM => {
                    self.full = true;
                    return Err(FrameError::NotOwner);
                }
                EIO => {
                    self.full = true;
                    return Err(FrameError::Failed(format!("composite: EIO, reason {}, phase {}", c.reason, c.phase)));
                }
                r => {
                    self.full = true;
                    return Err(FrameError::Failed(format!("composite: errno {}, stream error {} at {}", -r, c.error, c.error_index)));
                }
            }
        }
    }

    /// The rectangles to redraw: the whole screen, or bwm's own damage and the snapshot's,
    /// clipped to the screen. More than 16 become their bounding box.
    fn damage_rects(&self, full: bool, own: &[[i32; 4]], kernel: &[wabi::Rect]) -> Vec<[i32; 4]> {
        let (w, h) = (self.width as i32, self.height as i32);
        if full {
            return vec![[0, 0, w, h]];
        }
        let kernel = kernel.iter().map(|r| [r.x, r.y, r.x.saturating_add(r.w), r.y.saturating_add(r.h)]);
        let mut rects: Vec<[i32; 4]> = own.iter().copied().chain(kernel)
            .map(|r| [r[0].max(0), r[1].max(0), r[2].min(w), r[3].min(h)])
            .filter(|r| r[0] < r[2] && r[1] < r[3])
            .collect();
        if rects.len() > 16 {
            let b = rects.iter().fold([w, h, 0, 0], |a, r| [a[0].min(r[0]), a[1].min(r[1]), a[2].max(r[2]), a[3].max(r[3])]);
            rects = vec![b];
        }
        rects
    }

    /// The stream of one frame: within each of `rects` in C, the desktop, the layers bottom to
    /// top, the app bar and the pointer; then the whole of C into the next scanout target.
    fn encode(&self, out: &mut Vec<u32>, rects: &[[i32; 4]], layers: &[Layer], windows: &[wabi::SceneWindow], pointer: Option<Pointer>) {
        let desktop = self.desktop.handle();
        let (w, h) = (self.width as i32, self.height as i32);
        let copy = |out: &mut Vec<u32>, source: u64, origin: [i32; 2], area: [i32; 4], d: [i32; 4]| {
            if let Some(i) = intersect(area, d) {
                let src = [(i[0] - origin[0]) as u32, (i[1] - origin[1]) as u32, (i[2] - i[0]) as u32, (i[3] - i[1]) as u32];
                encode::copy(out, source, src, self.scene, [i[0] as u32, i[1] as u32]);
            }
        };
        if !rects.is_empty() {
            encode::begin(out, self.scene);
        }
        let contents: Vec<_> = layers.iter().map(|layer| content_rect(layer, windows)).collect();
        for &d in rects {
            out.extend([cmd::SCISSOR, 6, d[0] as u32, d[1] as u32, d[2] as u32, d[3] as u32]);
            let (shown, desktop_shown) = self.visible(d, layers, &contents);
            if let Some(v) = desktop_shown {
                copy(out, desktop, [0, 0], [0, 0, w, h], v);
            }
            for ((layer, content), v) in layers.iter().zip(&contents).zip(shown) {
                let Some(v) = v else { continue };
                match layer.frame {
                    Some(frame) => self.encode_window(out, frame, *content, v, [frame.shadow_top, self.appbar_top]),
                    None => if let Some((sample, r)) = *content {
                        copy(out, sample, [r[0], r[1]], r, v);
                    }
                }
            }
            // The app bar stays above the windows.
            copy(out, desktop, [0, 0], [0, self.appbar_top, w, h], d);
            if let Some(label) = &self.label {
                let frame = Frame { rect: label.rect, focused: false, shadow_top: 0 };
                self.encode_window(out, frame, Some((label.face.handle(), label.rect)), d, [0, h]);
            }
            if let Some(p) = pointer {
                let [fill, outline] = pointer_colours();
                let (white, black) = pointer_rects(p, self.scale);
                let white: Vec<[i32; 4]> = white.into_iter().filter_map(|r| intersect(r, d)).collect();
                let black: Vec<[i32; 4]> = black.into_iter().filter_map(|r| intersect(r, d)).collect();
                if !white.is_empty() {
                    encode::draw(out, abi::pipeline::SOLID, fill, &white);
                }
                if !black.is_empty() {
                    encode::draw(out, abi::pipeline::SOLID, outline, &black);
                }
            }
        }
        encode::begin(out, self.scanout[self.next]);
        encode::copy(out, self.scene, [0, 0, self.width, self.height], self.scanout[self.next], [0, 0]);
    }

    /// The part of `d` to encode each layer in, and the desktop beneath them: the bounds of what
    /// `d` less the app bar and the opaque parts of the layers above leaves showing, when some
    /// of it shows. On virgl a piece of a shadow, a border curve or a corner run is a draw of
    /// its own, so a layer is encoded once, inside those bounds. Drawing a layer where a window
    /// above covers it is safe, since the topmost window opaque at a pixel draws there later;
    /// so is a region split past `MAX_VISIBLE_PARTS`, which is taken whole as its bounds.
    fn visible(&self, d: [i32; 4], layers: &[Layer], contents: &[Option<(u64, [i32; 4])>]) -> (Vec<Option<[i32; 4]>>, Option<[i32; 4]>) {
        let mut open = vec![d];
        subtract_rect(&mut open, [0, self.appbar_top, self.width as i32, self.height as i32]);
        let mut shown = vec![None; layers.len()];
        for (index, (layer, content)) in layers.iter().zip(contents).enumerate().rev() {
            shown[index] = bounds(&open);
            for cover in self.opaque(layer, *content) {
                subtract_rect(&mut open, cover);
            }
            if open.len() > MAX_VISIBLE_PARTS {
                open = bounds(&open).into_iter().collect();
            }
        }
        (shown, bounds(&open))
    }

    /// The parts of a layer a frame paints opaquely, whatever lies beneath: a frame's outline
    /// less its corner squares (the border's curves blend in those, the shadow outside it),
    /// or a chromeless window's content.
    fn opaque(&self, layer: &Layer, content: Option<(u64, [i32; 4])>) -> Vec<[i32; 4]> {
        match layer.frame {
            None => content.map(|(_, r)| r).into_iter().collect(),
            Some(frame) if !look::active().rounded(frame.rect, self.scale) => vec![frame.rect],
            Some(frame) => {
                let ([x0, y0, x1, y1], r) = (frame.rect, look::active().radius * self.scale);
                vec![[x0, y0 + r, x1, y1 - r], [x0 + r, y0, x1 - r, y0 + r], [x0 + r, y1 - r, x1 - r, y1]]
            }
        }
    }

    /// One framed window within `d`: its shadow over what lies beneath, its outline from the
    /// desktop and its client's `content`, then its border's curves over their stepped edge. The
    /// shadow darkens only the rows from `shadow[0]` up to `shadow[1]`.
    fn encode_window(&self, out: &mut Vec<u32>, frame: Frame, content: Option<(u64, [i32; 4])>, d: [i32; 4], shadow: [i32; 2]) {
        let s = self.scale;
        let shaded = [d[0], d[1].max(shadow[0]), d[2], d[3].min(shadow[1])];
        for pieces in look::active().shadow_pieces(frame.rect, frame.focused, s, shaded) {
            self.encode_over(out, &pieces);
        }
        let (mut from_desktop, mut from_client) = (Vec::new(), Vec::new());
        for run in look::active().outline(frame.rect, s) {
            let Some(run) = intersect(run, d) else { continue };
            from_desktop.push(run);
            if let Some(shown) = content.and_then(|(_, r)| intersect(r, run)) { from_client.push(shown); }
        }
        if let Some((sample, r)) = content {
            subtract_rect(&mut from_desktop, r);
            self.encode_copies(out, self.desktop.handle(), [0, 0], &from_desktop);
            self.encode_copies(out, sample, [r[0], r[1]], &from_client);
        } else {
            self.encode_copies(out, self.desktop.handle(), [0, 0], &from_desktop);
        }
        for pieces in look::active().ring_pieces(frame.rect, frame.focused, s, d) {
            self.encode_over(out, &pieces);
        }
    }

    /// Copy each of `rects` from `source`, whose first pixel lies at `origin` on the screen.
    /// The many short runs of a window's corners share one draw.
    fn encode_copies(&self, out: &mut Vec<u32>, source: u64, origin: [i32; 2], rects: &[[i32; 4]]) {
        let mut short = Vec::new();
        for r in rects {
            if r[3] - r[1] < look::active().radius * self.scale {
                let mut params = [0; 16];
                (params[0], params[1]) = (-origin[0] as u32, -origin[1] as u32);
                short.push(abi::draw::Instance { rect: *r, params });
            } else {
                let src = [(r[0] - origin[0]) as u32, (r[1] - origin[1]) as u32, (r[2] - r[0]) as u32, (r[3] - r[1]) as u32];
                encode::copy(out, source, src, self.scene, [r[0] as u32, r[1] as u32]);
            }
        }
        if !short.is_empty() {
            abi::draw::encode(out, abi::pipeline::COPY, 0, source, 0, 0, &short);
        }
    }

    /// Blend disjoint pieces of the atlas over the scene.
    fn encode_over(&self, out: &mut Vec<u32>, pieces: &[Piece]) {
        let instances: Vec<_> = pieces.iter().map(|p| {
            let mut params = [0; 16];
            params[..4].copy_from_slice(&[p.rect[0], p.rect[1], p.source[0], p.source[1]].map(|v| v as u32));
            abi::draw::Instance { rect: p.rect, params }
        }).collect();
        abi::draw::encode(out, abi::pipeline::OVER, abi::draw::DESTINATION_OPAQUE, self.atlas, 0, 0, &instances);
    }

    /// The client windows a frame composed from `layers` shows, top first: each window's id
    /// and the screen area its decorations and content cover (x0, y0, x1, y1).
    pub fn shown_clients(&self, layers: &[Layer], pointer: Option<Pointer>) -> Vec<(u64, [u32; 4])> {
        layers.iter().enumerate().rev().filter_map(|(index, l)| {
            let content = self.sampled_content(l)?;
            let area = l.frame.map_or(content, |f| look::active().reach(f.rect, self.scale));
            let clip = |v: i32, max: u32| v.clamp(0, max as i32) as u32;
            let area = [clip(area[0], self.width), clip(area[1], self.height), clip(area[2], self.width), clip(area[3], self.height)];
            // Keep only client pixels that compose actually leaves on screen. A
            // bounding box alone admits clients hidden by other layers.
            let mut exposed = vec![[content[0].max(0), content[1].max(0),
                content[2].min(self.width as i32), content[3].min(self.appbar_top)]];
            exposed.retain(|r| r[0] < r[2] && r[1] < r[3]);
            for above in &layers[index + 1..] {
                if let Some(frame) = above.frame {
                    subtract_rect(&mut exposed, frame.rect);
                }
                if let Some(rect) = self.sampled_content(above) {
                    subtract_rect(&mut exposed, rect);
                }
            }
            if let Some(p) = pointer {
                let (white, black) = pointer_rects(p, self.scale);
                for rect in white.into_iter().chain(black) {
                    subtract_rect(&mut exposed, rect);
                }
            }
            (!exposed.is_empty()).then_some((l.window_id, area))
        }).collect()
    }

    /// The content rectangle the last composite drew from a layer's window, when it sampled
    /// a published front: the content area, no larger than the client's frame.
    fn sampled_content(&self, layer: &Layer) -> Option<[i32; 4]> {
        let s = self.sampled.iter().find(|s| s.id == layer.window_id && s.sample != 0)?;
        let [x, y, cw, ch] = layer.content;
        let (w, h) = (cw.min(s.width as i32), ch.min(s.height as i32));
        (w > 0 && h > 0).then_some([x, y, x + w, y + h])
    }

    /// Read the displayed frame back from the device and compare each pixel with what the
    /// last frame composed from `layers` must show, prioritizing the client window `subject`
    /// (0 for the desktop). Returns the number of pixels compared.
    pub fn check(&mut self, subject: u64, layers: &[Layer], pointer: Option<Pointer>) -> Result<u64, CheckError> {
        self.check_area(subject, layers, pointer, [0, 0, self.width, self.height], false).map(|(count, _)| count)
    }

    pub fn sampled_commit(&self, id: u64) -> Option<u64> {
        self.sampled.iter().find(|sample| sample.id == id).map(|sample| sample.commit_id)
    }

    pub fn validation_delay_ms(&self) -> u64 { self.check_workspace.last_ns.div_ceil(1_000_000) }

    pub fn check_while(&mut self, subject: u64, layers: &[Layer], pointer: Option<Pointer>, idle: impl FnMut() -> bool)
        -> Option<Result<u64, CheckError>> {
        self.check_area_while(subject, layers, pointer, [0, 0, self.width, self.height], idle)
    }

    /// `check`, for the part of the frame inside `area` (x0, y0, x1, y1) only.
    ///
    /// CAPTURE reads the clients shown in the area. A captured commit differing from the
    /// composite's sample requires retrying the check on a later frame. The comparison
    /// covers the requested rectangle, including other clients' content. When requested,
    /// return the subject tree and its commit from the same capture as its pixels.
    pub fn check_area(&mut self, subject: u64, layers: &[Layer], pointer: Option<Pointer>, area: [u32; 4], want_tree: bool) -> Result<(u64, Option<(u64, Vec<u8>)>), CheckError> {
        self.check_area_with(subject, layers, pointer, area, want_tree, || true).expect("uninterruptible frame check")
    }

    /// New work leaves validation pending; only a complete comparison returns a verdict.
    pub fn check_area_while(&mut self, subject: u64, layers: &[Layer], pointer: Option<Pointer>, area: [u32; 4], idle: impl FnMut() -> bool)
        -> Option<Result<u64, CheckError>> {
        self.check_area_with(subject, layers, pointer, area, false, idle).map(|result| result.map(|(count, _)| count))
    }

    fn check_area_with(&mut self, subject: u64, layers: &[Layer], pointer: Option<Pointer>, area: [u32; 4], want_tree: bool, mut idle: impl FnMut() -> bool)
        -> Option<Result<(u64, Option<(u64, Vec<u8>)>), CheckError>> {
        let mut workspace = core::mem::take(&mut self.check_workspace);
        let began = monotonic_ns();
        let result = self.check_area_into(subject, layers, pointer, area, want_tree, &mut workspace, &mut idle);
        let elapsed = monotonic_ns().saturating_sub(began);
        workspace.last_ns = workspace.last_ns.max(elapsed);
        // Retain storage on success, stale-front retry and readback refusal alike.
        self.check_workspace = workspace;
        match result { Ok(Some(pixels)) => Some(Ok(pixels)), Ok(None) => None, Err(error) => Some(Err(error)) }
    }

    fn check_area_into(&mut self, subject: u64, layers: &[Layer], pointer: Option<Pointer>, area: [u32; 4], want_tree: bool, workspace: &mut CheckWorkspace, idle: &mut impl FnMut() -> bool) -> Result<Option<(u64, Option<(u64, Vec<u8>)>)>, CheckError> {
        let [x0, y_top, x1, y1] = area;
        let w = x1.saturating_sub(x0);
        if w == 0 || y_top >= y1 {
            return Err(CheckError::Failed(format!("the area ({}, {})..({}, {}) is empty", x0, y_top, x1, y1)));
        }
        libuitest::startup::mark("frame-check-begin");
        // The clients this area shows, the subject first, with their sampled pixels.
        let clients = &mut workspace.clients;
        let mut client_count = 0;
        let mut subject_tree = None;
        let mut shown: Vec<_> = layers.iter().filter_map(|l| self.sampled_content(l).map(|r| (l.window_id, r)))
            .filter(|(_, r)| intersect(*r, [x0 as i32, y_top as i32, x1 as i32, y1 as i32]).is_some()).collect();
        // A source that changed during a previous capture goes first next time. Stable
        // clients' readbacks must not systematically make an animating source stale.
        shown.sort_by_key(|(id, _)| (*id != self.check_first, *id != subject));
        for (id, r) in shown {
            if !idle() { return Ok(None); }
            let s = self.sampled.iter().find(|s| s.id == id).expect("sampled_content found it");
            let (stored_id, stored_rect, stored_width, px) = client_buffer(
                clients, client_count, s.width as usize * s.height as usize * 4,
            );
            (*stored_id, *stored_rect, *stored_width) = (id, r, s.width);
            let mut tree = (want_tree && id == subject)
                .then(|| prefaulted_bytes(wabi::limits::MAX_TREE_KIB as usize * 1024));
            let c = match window::capture(s.id, px, tree.as_deref_mut()) {
                Ok(c) => c,
                Err(e) => {
                    // A concurrent enlarge can make the sampled-size output too small.
                    // Confirm the size race through LIST; other CAPTURE errors stay fatal.
                    if matches!(e, libbreenix::error::Error::Os(libbreenix::errno::Errno::EINVAL)) {
                        let mut infos = vec![wabi::WinInfo::ZERO; layers.len().max(32)];
                        if let Ok(n) = window::list(&mut infos) {
                            if infos[..n.min(infos.len())].iter().any(|i| i.id == id
                                && (i.width, i.height) != (s.width, s.height)) {
                                self.check_first = id;
                                return Err(CheckError::Moved(format!("window {} resized after the composite sampled {}x{}", id, s.width, s.height)));
                            }
                        }
                    }
                    return Err(CheckError::Failed(format!("CAPTURE of window {}: {}", s.id, e)));
                }
            };
            if !idle() { return Ok(None); }
            if c.commit_id != s.commit_id || (c.width, c.height) != (s.width, s.height) {
                self.check_first = id;
                return Err(CheckError::Moved(format!(
                    "window {} captured commit {} at {}x{} after the composite sampled commit {} at {}x{}",
                    s.id, c.commit_id, c.width, c.height, s.commit_id, s.width, s.height
                )));
            }
            if let Some(tree) = tree { subject_tree = Some((c.commit_id, tree)); }
            client_count += 1;
        }
        let band_rows = (CHECK_BAND_BYTES / (w * 4)).max(1).min(y1 - y_top);
        let clients = &clients[..client_count];
        let band = &mut workspace.band;
        let desk = &mut workspace.desktop;
        let want = &mut workspace.want;
        resize_readback(band, (w * band_rows * 4) as usize);
        resize_readback(desk, (w * band_rows * 4) as usize);
        resize_readback(want, (w * 4) as usize);
        let mut record = Box::new([0u8; abi::record::SIZE]);
        // SAFETY: the record is one live allocation.
        unsafe { core::ptr::write_volatile(record.as_mut_ptr(), 0) };
        let pointer = pointer.map(|p| (p, pointer_bitmap(p.shape)));
        libuitest::startup::mark("frame-buffers-ready");
        let mut compared = 0u64;
        let mut y0 = y_top;
        while y0 < y1 {
            if !idle() { return Ok(None); }
            let rows = band_rows.min(y1 - y0);
            let len = (w * rows * 4) as usize;
            // These immutable sources are independent. Start D's transfer while
            // reading scanout, then compare only after both observations return.
            let ((r, a), desktop) = std::thread::scope(|scope| {
                let source = &self.desktop;
                let output = &mut desk[..len];
                let pending = scope.spawn(move || {
                    let result = source.read_rect([x0 as usize, y0 as usize, w as usize, rows as usize], output, w as usize * 4);
                    libuitest::startup::mark("frame-desktop-return");
                    result
                });
                let scanout = gpu::readback_why(0, [x0, y0, w, rows], &mut band[..len], w * 4, &mut *record);
                libuitest::startup::mark("frame-scanout-return");
                let desktop = pending.join().map_err(|_| CheckError::Failed("desktop readback worker panicked".into()))?;
                Ok::<_, CheckError>((scanout, desktop))
            })?;
            if r != 0 {
                return Err(CheckError::Failed(format!("readback of rows {}..{}: errno {}, reason {}", y0, y0 + rows, -r, a.reason)));
            }
            desktop.map_err(|e| CheckError::Failed(format!("desktop readback of rows {}..{}: errno {}", y0, y0 + rows, -e)))?;
            if !idle() { return Ok(None); }
            for row in 0..rows {
                let y = (y0 + row) as i32;
                // Frames and uncovered pixels both come from D. Only a sampled client, a
                // shadow, a border's curve or the pointer needs another source on this row.
                let desktop_row = (y >= self.appbar_top || (clients.iter().all(|(_, r, _, _)| y < r[1] || y >= r[3])
                    && layers.iter().filter_map(|l| l.frame).all(|f| {
                        let reach = look::active().reach(f.rect, self.scale);
                        !look::active().rounded(f.rect, self.scale) || y < reach[1] || y >= reach[3]
                    }))) && pointer.is_none_or(|(p, bitmap)| {
                    let top = p.y - hotspot(p.shape).1 * self.scale;
                    y < top || y >= top + bitmap.len() as i32 * self.scale
                });
                let start = (row * w * 4) as usize;
                let end = start + (w * 4) as usize;
                let (shown, from_desktop) = (&band[start..end], &desk[start..end]);
                let want: &[u8] = if desktop_row { from_desktop } else {
                    self.expected_row(&mut want[..(w * 4) as usize], from_desktop, layers, clients, pointer, x0 as i32, y);
                    &want[..(w * 4) as usize]
                };
                // Equal bytes satisfy the RGB comparison for this whole row. A difference
                // still takes the pixel path, including X masking and the exact
                // first-mismatch diagnostic.
                if equal_row(shown, want) {
                    compared += u64::from(w);
                    continue;
                }
                for (x, (got, want)) in (x0..).zip(shown.chunks_exact(4).zip(want.chunks_exact(4))) {
                    let got = u32::from_le_bytes([got[0], got[1], got[2], got[3]]);
                    let want = u32::from_le_bytes([want[0], want[1], want[2], want[3]]);
                    // The X byte is not compared (breengel.md section 2).
                    if got & 0x00FF_FFFF != want & 0x00FF_FFFF {
                        return Err(CheckError::Failed(format!(
                            "pixel ({}, {}) is {:#010x}, the frame must show {:#010x} ({} pixels matched before it)",
                            x, y, got, want, compared
                        )));
                    }
                    compared += 1;
                }
            }
            libuitest::startup::mark("frame-pixels-ready");
            y0 += rows;
        }
        Ok(Some((compared, subject_tree)))
    }

    /// Read the scanout itself (READBACK target 0) at each `(x, y, want)` sample and require
    /// the pixel `want`, and require each sample's record to describe the display's completed
    /// binding: the scanout flag set, a `width` x `height` resource, the same resource each
    /// time. Returns that resource and its size.
    pub fn check_fills(&self, samples: &[(u32, u32, u32)]) -> Result<Scanout, String> {
        if samples.is_empty() || samples.iter().any(|&(x, y, _)| x >= self.width || y >= self.height) {
            return Err(String::from("no samples or sample outside scanout"));
        }
        let mut samples = samples.to_vec();
        samples.sort_by_key(|sample| sample.1);
        let band_rows = (CHECK_BAND_BYTES / (self.width * 4)).max(1);
        let mut pixels = Vec::new();
        let mut record = Box::new([0u8; abi::record::SIZE]);
        // SAFETY: the record is one live allocation.
        unsafe { core::ptr::write_volatile(record.as_mut_ptr(), 0) };
        let mut shown: Option<Scanout> = None;
        let mut first = 0;
        while first < samples.len() {
            let y = samples[first].1;
            let mut end = first + 1;
            while end < samples.len() && samples[end].1 - y < band_rows { end += 1; }
            let group = &samples[first..end];
            let x = group.iter().map(|p| p.0).min().unwrap();
            let read_width = group.iter().map(|p| p.0).max().unwrap() - x + 1;
            let read_height = group.last().unwrap().1 - y + 1;
            resize_readback(&mut pixels, (read_width * read_height * 4) as usize);
            let (r, a) = gpu::readback_why(0, [x, y, read_width, read_height], &mut pixels, read_width * 4, &mut *record);
            if r != 0 {
                return Err(format!("scanout readback of ({}, {}): errno {}, reason {}", x, y, -r, a.reason));
            }
            let u32_at = |o: usize| u32::from_le_bytes([record[o], record[o + 1], record[o + 2], record[o + 3]]);
            let flags = u32_at(abi::record::FLAGS);
            let (width, height) = (u32_at(abi::record::TARGET_WIDTH), u32_at(abi::record::TARGET_HEIGHT));
            let resource = u32_at(abi::record::RESOURCE) as u64 | (u32_at(abi::record::RESOURCE + 4) as u64) << 32;
            if flags & 1 == 0 {
                return Err(format!("the read-back of ({}, {}) is not of the scanout (record flags {:#x})", x, y, flags));
            }
            if (width, height) != (self.width, self.height) {
                return Err(format!(
                    "the scanout is resource {} at {}x{}, bwm composed {}x{}",
                    resource, width, height, self.width, self.height
                ));
            }
            if let Some(s) = &shown {
                if s.resource != resource {
                    return Err(format!("the scanout changed from resource {} to {} during the check", s.resource, resource));
                }
            }
            for &(sx, sy, want) in group {
                let offset = ((sy - y) as usize * read_width as usize + (sx - x) as usize) * 4;
                let got = u32::from_le_bytes(pixels[offset..offset + 4].try_into().unwrap());
                if got & 0x00FF_FFFF != want & 0x00FF_FFFF {
                    return Err(format!("scanout pixel ({}, {}) is {:#010x}, the desktop has {:#010x}", sx, sy, got, want));
                }
            }
            shown = Some(Scanout { resource, width, height });
            first = end;
        }
        shown.ok_or_else(|| String::from("no samples"))
    }

    /// The pixels row `y` of the frame must show from column `x0`, in the order the stream
    /// draws them: the desktop's, then each layer's bottom to top (its shadow over what is
    /// there, its frame from the desktop, its client's committed pixels within the outline
    /// and its border's curves), then the pointer. The app bar's rows show no layer.
    fn expected_row(&self, want: &mut [u8], desk: &[u8], layers: &[Layer], clients: &[(u64, [i32; 4], u32, Vec<u8>)],
        pointer: Option<(Pointer, &[&[u8]])>, x0: i32, y: i32) {
        let (s, look) = (self.scale, look::active());
        want.copy_from_slice(desk);
        let x1 = x0 + (want.len() / 4) as i32;
        // The bytes of columns `from..to`, within this row.
        let bytes = |from: i32, to: i32| {
            let from = from.clamp(x0, x1);
            (from - x0) as usize * 4..(to.clamp(from, x1) - x0) as usize * 4
        };
        let blend = |pixel: &mut [u8], colour: look::Rgb, alpha: u8| {
            let [r, g, b] = look::over(colour, alpha, [pixel[2], pixel[1], pixel[0]]);
            pixel.copy_from_slice(&[b, g, r, 255]);
        };
        for layer in layers.iter().filter(|_| y < self.appbar_top) {
            let outline = layer.frame.map(|f| look.row(f.rect, s, y));
            if let Some(f) = layer.frame.filter(|f| look.rounded(f.rect, s) && y >= f.shadow_top) {
                let area = look.style(f.focused).shadow.area(f.rect, s);
                // The outline's own pixels are drawn over next.
                let (left, right) = outline.flatten().unwrap_or((area[2], area[2]));
                if y >= area[1] && y < area[3] {
                    for (from, to) in [(area[0], left), (right, area[2])] {
                        for (x, pixel) in (from.max(x0)..).zip(want[bytes(from, to)].chunks_exact_mut(4)) {
                            blend(pixel, [0; 3], look.shadow_at(f.rect, f.focused, s, x, y));
                        }
                    }
                }
            }
            if let Some(Some((left, right))) = outline {
                want[bytes(left, right)].copy_from_slice(&desk[bytes(left, right)]);
            }
            if let Some((_, r, width, px)) = clients.iter().find(|c| c.0 == layer.window_id && y >= c.1[1] && y < c.1[3]) {
                let (left, right) = match outline { None => (r[0], r[2]), Some(run) => run.unwrap_or((0, 0)) };
                let (left, right) = (left.max(r[0]).max(x0), right.min(r[2]).min(x1));
                if left < right {
                    let row = (y - r[1]) as usize * *width as usize * 4;
                    want[bytes(left, right)].copy_from_slice(&px[row + (left - r[0]) as usize * 4..row + (right - r[0]) as usize * 4]);
                }
            }
            if let Some(f) = layer.frame {
                let reach = look.radius * s;
                for from in [f.rect[0], f.rect[2] - reach] {
                    for (x, pixel) in (from.max(x0)..).zip(want[bytes(from, from + reach)].chunks_exact_mut(4)) {
                        if let Some((colour, alpha)) = look.ring_at(f.rect, f.focused, s, x, y) { blend(pixel, colour, alpha); }
                    }
                }
            }
        }
        if let Some((p, bitmap)) = pointer {
            let (hx, hy) = hotspot(p.shape);
            let (left, top) = (p.x - hx * s, p.y - hy * s);
            if let Some(cells) = usize::try_from((y - top).div_euclid(s)).ok().and_then(|row| bitmap.get(row)) {
                for (cell, left) in cells.iter().zip((left..).step_by(s as usize)) {
                    let colour = match cell { b'#' => pointer_colours()[1], b'o' => pointer_colours()[0], _ => continue };
                    for pixel in want[bytes(left, left + s)].chunks_exact_mut(4) { pixel.copy_from_slice(&colour.to_le_bytes()); }
                }
            }
        }
    }
}

/// The alias and destination rectangle of a layer's content, when the snapshot names a
/// published front for its window: the content area, no larger than the client's frame.
fn content_rect(layer: &Layer, windows: &[wabi::SceneWindow]) -> Option<(u64, [i32; 4])> {
    let s = windows.iter().find(|w| w.id == layer.window_id && w.sample != 0)?;
    let [x, y, cw, ch] = layer.content;
    let (w, h) = (cw.min(s.width as i32), ch.min(s.height as i32));
    (w > 0 && h > 0).then_some((s.sample, [x, y, x + w, y + h]))
}

/// The windows of `layers` that show no pixel of their client above the app bar, whose first
/// row is `bottom`: the outlines of the windows over them, corners as they are drawn, the bar,
/// and the screen's edges hide it all.
pub fn covered(layers: &[Layer], [width, bottom]: [i32; 2], scale: i32) -> Vec<u64> {
    let client = |layer: &Layer| { let [x, y, w, h] = layer.content; [x, y, x + w, y + h] };
    let painted: Vec<Vec<[i32; 4]>> = layers.iter().map(|layer| match layer.frame {
        Some(frame) => look::active().outline(frame.rect, scale),
        None => vec![client(layer)],
    }).collect();
    let shows = |(index, layer): (usize, &Layer)| {
        let Some(on_screen) = intersect(client(layer), [0, 0, width, bottom]) else { return false };
        let mut open: Vec<_> = painted[index].iter().filter_map(|&r| intersect(r, on_screen)).collect();
        for &cover in painted[index + 1..].iter().flatten().filter(|&&r| intersect(r, on_screen).is_some()) {
            subtract_rect(&mut open, cover);
        }
        !open.is_empty()
    };
    layers.iter().enumerate().filter(|&(index, layer)| layer.window_id != 0 && !shows((index, layer)))
        .map(|(_, layer)| layer.window_id).collect()
}

/// The bounding rectangle of `rects`, when the slice holds at least one.
fn bounds(rects: &[[i32; 4]]) -> Option<[i32; 4]> {
    rects.iter().copied().reduce(|a, r| [a[0].min(r[0]), a[1].min(r[1]), a[2].max(r[2]), a[3].max(r[3])])
}

fn intersect(a: [i32; 4], b: [i32; 4]) -> Option<[i32; 4]> {
    let r = [a[0].max(b[0]), a[1].max(b[1]), a[2].min(b[2]), a[3].min(b[3])];
    (r[2] > r[0] && r[3] > r[1]).then_some(r)
}

/// The window op `op` on `value`: the kernel's raw return.
fn call<T: Plain>(op: u32, value: &mut T) -> i64 {
    // SAFETY: `value` is a live plain structure of its own size.
    unsafe { window::raw_call(op, value as *mut T as *mut u8, core::mem::size_of::<T>()) }
}

fn monotonic_ns() -> u64 {
    libbreenix::time::now_monotonic().map_or(0, |t| t.as_nanos() as u64)
}

fn monotonic_ms() -> u64 {
    libbreenix::time::now_monotonic().map_or(0, |t| (t.as_nanos() / 1_000_000) as u64)
}

/// Remove the part of each rectangle covered by an opaque rectangle.
fn subtract_rect(rects: &mut Vec<[i32; 4]>, cover: [i32; 4]) {
    let mut remaining = Vec::new();
    for r in rects.drain(..) {
        let cut = [r[0].max(cover[0]), r[1].max(cover[1]),
            r[2].min(cover[2]), r[3].min(cover[3])];
        if cut[0] >= cut[2] || cut[1] >= cut[3] {
            remaining.push(r);
            continue;
        }
        for part in [[r[0], r[1], r[2], cut[1]], [r[0], cut[3], r[2], r[3]],
            [r[0], cut[1], cut[0], cut[3]], [cut[2], cut[1], r[2], cut[3]]] {
            if part[0] < part[2] && part[1] < part[3] {
                remaining.push(part);
            }
        }
    }
    *rects = remaining;
}

/// The display the GPU core shows (`MODES`, gpu.md section 1.7): the current mode's index,
/// once the core has admitted its device.
pub fn display() -> Result<(u32, abi::Mode), String> {
    wait_for_admission()?;
    let (r, m) = gpu::modes();
    if r != 0 {
        return Err(format!("MODES: errno {}", -r));
    }
    let mode = m.current_mode().ok_or_else(|| format!("MODES: current mode {} of {}", m.current, m.count))?;
    Ok((m.current, mode))
}

/// The device resource the display shows, while its binding is known (`MODES`).
pub fn scanout_resource() -> Result<u64, String> {
    let (r, m) = gpu::modes();
    if r != 0 {
        return Err(format!("MODES: errno {}", -r));
    }
    if m.binding_known == 0 {
        return Err(String::from("MODES: the binding is not known"));
    }
    Ok(m.scanout_resource)
}

/// Wait, bounded, for the GPU core to admit its device.
fn wait_for_admission() -> Result<(), String> {
    let mut waited = 0;
    loop {
        let (r, caps) = gpu::caps();
        if r == 0 && caps.status == abi::status::ADMITTED {
            return Ok(());
        }
        if waited >= ADMISSION_WAIT_MS {
            let reason = caps.reason.iter().take_while(|&&b| b != 0).map(|&b| b as char).collect::<String>();
            return Err(if r != 0 {
                format!("CAPS: errno {}", -r)
            } else {
                format!("the GPU core has not admitted a device (status {}, {})", caps.status, reason)
            });
        }
        let _ = libbreenix::time::sleep_ms(100);
        waited += 100;
    }
}

/// A zeroed buffer whose pages are mapped, for the kernel's copy into it.
fn prefaulted_bytes(len: usize) -> Vec<u8> {
    let mut v = vec![0u8; len];
    for i in (0..len).step_by(4096) {
        // SAFETY: `i` is inside the vector.
        unsafe { core::ptr::write_volatile(v.as_mut_ptr().add(i), 0) };
    }
    v
}

// ─── Pointer ────────────────────────────────────────────────────────────────
// `#` is the outline, `o` the fill, anything else transparent.

const ARROW: &[&[u8]] = &[
    b"#",
    b"##",
    b"#o#",
    b"#oo#",
    b"#ooo#",
    b"#oooo#",
    b"#ooooo#",
    b"#oooooo#",
    b"#ooooooo#",
    b"#oooooooo#",
    b"#ooooooooo#",
    b"#oooooo#####",
    b"#oooo#",
    b"#oo#oo#",
    b"#o# #oo#",
    b"##  #oo#",
    b"#    #o#",
    b"     ##",
];

const RESIZE_NS: &[&[u8]] = &[
    b"    #",
    b"   #o#",
    b"  #ooo#",
    b" #ooooo#",
    b"####o####",
    b"   #o#",
    b"   #o#",
    b"   #o#",
    b"   #o#",
    b"   #o#",
    b"   #o#",
    b"####o####",
    b" #ooooo#",
    b"  #ooo#",
    b"   #o#",
    b"    #",
];

const RESIZE_EW: &[&[u8]] = &[
    b"    #      #",
    b"   ##      ##",
    b"  #o#      #o#",
    b" #oo########oo#",
    b"#oooooooooooooo#",
    b" #oo########oo#",
    b"  #o#      #o#",
    b"   ##      ##",
    b"    #      #",
];

const RESIZE_NWSE: &[&[u8]] = &[
    b"######",
    b"#oooo#",
    b"#ooo#",
    b"#oooo#",
    b"#o##oo#",
    b"##  #oo#",
    b"     #oo#",
    b"      #oo#",
    b"       #oo##",
    b"        #oo#o#",
    b"         #oooo#",
    b"          #ooo#",
    b"         #oooo#",
    b"         ######",
];

const RESIZE_NESW: &[&[u8]] = &[
    b"         ######",
    b"         #oooo#",
    b"          #ooo#",
    b"         #oooo#",
    b"        #oo##o#",
    b"       #oo#  ##",
    b"      #oo#",
    b"     #oo#",
    b"   ##oo#",
    b"  #o#oo#",
    b" #oooo#",
    b" #ooo#",
    b" #oooo#",
    b" ######",
];

/// Over text a press puts the caret in.
const TEXT: &[&[u8]] = &[
    b"### ###",
    b"#oo#oo#",
    b"###o###",
    b"  #o#",
    b"  #o#",
    b"  #o#",
    b"  #o#",
    b"  #o#",
    b"  #o#",
    b"  #o#",
    b"  #o#",
    b"  #o#",
    b"  #o#",
    b"###o###",
    b"#oo#oo#",
    b"### ###",
];

/// Over a link: a hand with a finger up.
const HAND: &[&[u8]] = &[
    b"     ##",
    b"    #oo#",
    b"    #oo#",
    b"    #oo#",
    b"    #oo#",
    b"    #oo###",
    b"    #oo#oo###",
    b"    #oo#oo#oo##",
    b" ## #oo#oo#oo#o#",
    b"#oo##ooooooooooo#",
    b"#ooo#ooooooooooo#",
    b" #ooooooooooooo#",
    b"  #oooooooooooo#",
    b"  #oooooooooooo#",
    b"   #oooooooooo#",
    b"   #oooooooooo#",
    b"    #oooooooo#",
    b"    ##########",
];

fn pointer_bitmap(shape: u32) -> &'static [&'static [u8]] {
    match shape {
        cursor_shape::RESIZE_NS => RESIZE_NS,
        cursor_shape::RESIZE_EW => RESIZE_EW,
        cursor_shape::RESIZE_NWSE => RESIZE_NWSE,
        cursor_shape::RESIZE_NESW => RESIZE_NESW,
        cursor_shape::TEXT => TEXT,
        cursor_shape::HAND => HAND,
        // The window under it draws what the hand holds.
        cursor_shape::HIDDEN => &[],
        _ => ARROW,
    }
}

/// The bitmap cell that sits at the pointer's position.
fn hotspot(shape: u32) -> (i32, i32) {
    match shape {
        cursor_shape::RESIZE_NS => (4, 8),
        cursor_shape::RESIZE_EW => (7, 4),
        cursor_shape::RESIZE_NWSE | cursor_shape::RESIZE_NESW => (7, 7),
        cursor_shape::TEXT => (3, 8),
        cursor_shape::HAND => (5, 0),
        _ => (0, 0),
    }
}

/// The screen area the pointer covers at `p` (x0, y0, x1, y1).
pub fn pointer_footprint(p: Pointer, scale: i32) -> [i32; 4] {
    let (hx, hy) = hotspot(p.shape);
    let bitmap = pointer_bitmap(p.shape);
    let cols = bitmap.iter().map(|r| r.len()).max().unwrap_or(0) as i32;
    let (ox, oy) = (p.x - hx * scale, p.y - hy * scale);
    [ox, oy, ox + cols * scale, oy + bitmap.len() as i32 * scale]
}

/// The pointer's fill and outline as horizontal runs of rectangles, `scale` pixels per cell.
fn pointer_rects(p: Pointer, scale: i32) -> (Vec<[i32; 4]>, Vec<[i32; 4]>) {
    let (hx, hy) = hotspot(p.shape);
    let (ox, oy) = (p.x - hx * scale, p.y - hy * scale);
    let mut white = Vec::new();
    let mut black = Vec::new();
    for (row, cells) in pointer_bitmap(p.shape).iter().enumerate() {
        let y = oy + row as i32 * scale;
        let mut col = 0;
        while col < cells.len() {
            let c = cells[col];
            let start = col;
            while col < cells.len() && cells[col] == c {
                col += 1;
            }
            let rect = [ox + start as i32 * scale, y, ox + col as i32 * scale, y + scale];
            match c {
                b'#' => black.push(rect),
                b'o' => white.push(rect),
                _ => {}
            }
        }
    }
    (white, black)
}
