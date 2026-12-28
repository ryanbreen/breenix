//! The device behind the GPU core: the VirGL backend (`virgl`, virtio-gpu) or the SVGA3D DX
//! backend (`svga`, VMware's SVGA3). The core builds requests and takes answers through
//! this module; each builder names the device operation and makes it in the active
//! backend's own commands. Answers keep their native values (`docs/gui/gpu.md` section
//! 1.8, ruling 47): VirtIO response types on VirGL, command-buffer statuses on SVGA3D.

use alloc::sync::Arc;
use core::sync::atomic::{AtomicU32, Ordering};

use gpu_abi::{backend, kind};

use super::dma::{Pages, WordBuf};
use super::{svga, virgl};
pub use virgl::Tag;

static BACKEND: AtomicU32 = AtomicU32::new(backend::VIRGL);

/// The active backend's number (record v2 offset 16, CAPS offset 16).
pub fn backend() -> u32 {
    BACKEND.load(Ordering::Acquire)
}

/// The native output control is a driver boundary. ARM's virtual displays
/// retain latched-binding readback/host-renderer attestation and refuse the arm.
pub fn output_perturb_supported() -> bool {
    cfg!(target_arch = "x86_64") && backend() == gpu_abi::backend::GK208
}

/// DISARM_ALL restores any output method saved by the native checkpoint control.
/// Virtual backends, including ARM's counterpart, have no saved hardware method.
pub fn restore_output_perturbation() -> Result<(), i32> {
    #[cfg(target_arch = "x86_64")]
    if backend() == backend::GK208 {
        return crate::gk208::display_crc::restore_perturbation().map_err(|_| crate::syscall::errno::EIO);
    }
    Ok(())
}

/// Period and advance deadline for physical presentation. VirGL and SVGA's
/// ARM-capable counterpart uses completion-driven presents, with no periodic deadline.
pub fn presentation_schedule() -> Option<(u64,u64)> {
    match backend() {
        #[cfg(target_arch = "x86_64")]
        backend::GK208 => crate::gk208::presentation_schedule().ok(),
        backend::VIRGL | backend::SVGA3D_DX => Some((0,0)),
        _ => None,
    }
}

/// Physical-latch wake hint. VirGL/SVGA on ARM publish on completion and
/// have no periodic latch; their existing completion events wake the worker.
pub fn presentation_probe(include_acknowledged: bool) -> Option<u64> {
    #[cfg(target_arch = "x86_64")]
    if backend() == backend::GK208 {
        return crate::gk208::presentation_probe(include_acknowledged);
    }
    let _ = include_acknowledged;
    None
}

pub fn is_svga() -> bool {
    backend() == backend::SVGA3D_DX
}

pub fn select_svga() {
    BACKEND.store(backend::SVGA3D_DX, Ordering::Release);
}

/// Select native builders after the sole startup owner has restored its
/// allocator session. This does not install a device or grant admission.
#[cfg(target_arch = "x86_64")]
pub(crate) fn select_gk208() {
    BACKEND.store(backend::GK208, Ordering::Release);
}

/// The active backend's device identity, distinct from the public handle.
pub fn context_id(ctx: u32) -> Option<u32> {
    match backend() {
        #[cfg(target_arch = "x86_64")]
        backend::GK208 => crate::gk208::resource::context_id(ctx),
        backend::VIRGL => Some(ctx), backend::SVGA3D_DX => svga::cid_of(ctx), _ => None }
}
pub fn resource_id(id: u32) -> Option<u32> {
    match backend() {
        #[cfg(target_arch = "x86_64")]
        backend::GK208 => crate::gk208::resource::resource_id(id),
        backend::VIRGL => Some(id), backend::SVGA3D_DX => svga::sid_of(id), _ => None }
}
pub fn success() -> u32 { crate::gpu_backend_answers::success(backend()).unwrap_or(0) }
pub fn ok(answer: u32) -> bool { crate::gpu_backend_answers::ok(backend(), answer) }
pub fn draw_kind() -> u32 { crate::gpu_backend_answers::draw_kind(backend()).unwrap_or(0) }
pub fn upload_kind() -> u32 { crate::gpu_backend_answers::upload_kind(backend()).unwrap_or(0) }

pub enum Device {
    Virgl(virgl::Device),
    Svga(svga::Device),
    #[cfg(target_arch = "x86_64")]
    Gk208(crate::gk208::adapter::Device),
}

pub enum Request {
    Virgl(virgl::Request),
    Svga(svga::Request),
    #[cfg(target_arch = "x86_64")]
    Gk208(crate::gk208::adapter::Request),
}

/// Backing allocated at object creation, consumed when the object retires.
pub(super) enum Retirement {
    Virgl(virgl::Request),
    Svga(svga::Retirement),
}

impl Retirement {
    pub(super) fn resource(self, serial: u64, id: u32, pages: Arc<Pages>) -> Request {
        match self {
            Self::Virgl(req) => Request::Virgl(virgl::resource_unref(req, serial, id, pages)),
            Self::Svga(reserved) => Request::Svga(svga::resource_unref(Tag::Sync(serial), id, pages, reserved)),
        }
    }

    pub(super) fn context(self, serial: u64, id: u32) -> Request {
        match self {
            Self::Virgl(req) => Request::Virgl(req),
            Self::Svga(reserved) => Request::Svga(svga::ctx_destroy(Tag::Sync(serial), id, reserved)),
        }
    }
}

/// A request the device has returned: the answer, the fence it echoes, and whether the
/// answer carries a fence at all.
pub struct Done {
    pub tag: Tag,
    /// Admission identity, independent of native queue order.
    pub fence: Option<u64>,
    pub native_fence: Option<u64>,
    pub answer: u32,
    pub echoed: u64,
    pub fenced: bool,
}

impl Done {
    /// Check both the request identity and the device's unmodified native echo.
    pub fn matches_fence(&self, fence: u64) -> bool {
        crate::gpu_completion::matches_echo(self.fence, self.native_fence, self.echoed, self.fenced, fence)
    }

    /// The answer of a request a confirmed reset ended.
    pub fn none(tag: Tag) -> Done {
        Done { tag, fence: None, native_fence: None, answer: 0, echoed: 0, fenced: false }
    }
}

pub enum Reap {
    Empty,
    /// Native display accepted the binding; its context fence is still pending.
    #[cfg(target_arch = "x86_64")]
    Accepted(Tag),
    Done(Done),
    Fault,
    /// A native engine reset ended this request without losing peer objects.
    #[cfg(target_arch = "x86_64")]
    Reset(Tag),
}

impl Request {
    /// Fallible preparation before the core publishes this request. SVGA
    /// dispatch consumes this storage before it assigns the physical fence.
    pub(super) fn prepare(&mut self) -> Result<(), i64> {
        if let Self::Svga(req) = self {
            req.prepare().map_err(|err| match err {
                svga::Error::NoMemory => crate::syscall::errno::ENOMEM as i64,
                _ => crate::syscall::errno::EIO as i64,
            })?;
        }
        Ok(())
    }

    pub(super) fn admit(&mut self) {
        if let Self::Svga(req) = self {
            req.admit();
        }
    }

    pub fn tag(&self) -> Tag {
        match self {
            Request::Virgl(r) => r.tag,
            Request::Svga(r) => r.tag,
            #[cfg(target_arch = "x86_64")]
            Request::Gk208(r) => r.tag,
        }
    }
    pub fn set_tag(&mut self, tag: Tag) {
        match self {
            Request::Virgl(r) => r.tag = tag,
            Request::Svga(r) => r.tag = tag,
            #[cfg(target_arch = "x86_64")]
            Request::Gk208(r) => r.tag = tag,
        }
    }
    pub fn fence(&self) -> Option<u64> {
        match self {
            Request::Virgl(r) => r.fence,
            Request::Svga(r) => r.fence,
            #[cfg(target_arch = "x86_64")]
            Request::Gk208(r) => r.fence,
        }
    }
    /// Queue slots the request takes: descriptors on VirGL, one command buffer on SVGA3.
    pub fn segment_count(&self) -> usize {
        match self {
            Request::Virgl(r) => r.segment_count(),
            Request::Svga(_) => 1,
            #[cfg(target_arch = "x86_64")]
            Request::Gk208(_) => 1,
        }
    }
    /// An upload of a texture's contents, whose completion the core accounts.
    pub fn is_upload(&self) -> bool {
        match self {
            Request::Virgl(r) => r.command_type() == virgl::wire::cmd::TRANSFER_TO_HOST_3D,
            Request::Svga(r) => r.is_upload(),
            #[cfg(target_arch = "x86_64")]
            Request::Gk208(r) => r.is_upload(),
        }
    }
}

impl Device {
    pub fn send(&mut self, req: Request) -> Result<(), Request> {
        self.send_traced(req, #[cfg(target_arch = "x86_64")] None)
    }
    pub fn send_traced(&mut self, req: Request,
        #[cfg(target_arch = "x86_64")] trace: Option<&crate::gk208::timing::Submit>) -> Result<(), Request> {
        match (self, req) {
            (Device::Virgl(d), Request::Virgl(r)) => d.send(r).map_err(Request::Virgl),
            (Device::Svga(d), Request::Svga(r)) => d.send(r).map_err(Request::Svga),
            #[cfg(target_arch = "x86_64")]
            (Device::Gk208(d), Request::Gk208(r)) => d.send_traced(r, trace).map_err(Request::Gk208),
            (_, r) => Err(r),
        }
    }
    pub fn reap(&mut self) -> Reap {
        match self {
            Device::Virgl(d) => match d.reap() {
                virgl::Reap::Empty => Reap::Empty,
                virgl::Reap::Fault => Reap::Fault,
                virgl::Reap::Done(x) => {
                    let fenced = x.resp.u32_at(virgl::wire::HDR_FLAGS) & virgl::wire::FLAG_FENCE != 0;
                    Reap::Done(Done { tag: x.tag, fence: x.fence, native_fence: x.native_fence, answer: x.answer, echoed: x.echoed, fenced })
                }
            },
            #[cfg(target_arch = "x86_64")]
            Device::Gk208(d) => d.reap(),
            Device::Svga(d) => match d.reap() {
                svga::Reap::Empty => Reap::Empty,
                svga::Reap::Fault => Reap::Fault,
                svga::Reap::Done(x) => Reap::Done(Done { tag: x.tag, fence: x.fence, native_fence: x.fence, answer: x.answer, echoed: x.echoed, fenced: x.fenced }),
            },
        }
    }
    pub fn has_room(&self, segments: usize) -> bool {
        match self {
            Device::Virgl(d) => d.has_room(segments),
            Device::Svga(d) => d.has_room(segments),
            #[cfg(target_arch = "x86_64")]
            Device::Gk208(d) => d.has_room(segments),
        }
    }
    pub fn outstanding(&self) -> usize {
        match self {
            Device::Virgl(d) => d.outstanding(),
            Device::Svga(d) => d.outstanding(),
            #[cfg(target_arch = "x86_64")]
            Device::Gk208(d) => d.outstanding(),
        }
    }
    /// Whether a flip that the head accepted has yet to latch. A virtual flush has no latch.
    pub fn flipping(&self) -> bool {
        match self {
            Device::Virgl(_) | Device::Svga(_) => false,
            #[cfg(target_arch = "x86_64")]
            Device::Gk208(d) => d.flipping(),
        }
    }
    pub fn queue_size(&self) -> usize {
        match self {
            Device::Virgl(d) => d.queue_size(),
            Device::Svga(d) => d.queue_size(),
            #[cfg(target_arch = "x86_64")]
            Device::Gk208(d) => d.queue_size(),
        }
    }
    /// The VirGL device signals a fault through its status; the SVGA device's faults are
    /// command-buffer statuses, seen when reaped.
    pub fn needs_reset(&self) -> bool {
        match self {
            Device::Virgl(d) => d.needs_reset(),
            Device::Svga(_) => false,
            #[cfg(target_arch = "x86_64")]
            Device::Gk208(d) => d.needs_reset(),
        }
    }
    pub fn begin_reset(&mut self) {
        match self {
            Device::Virgl(d) => d.begin_reset(),
            Device::Svga(d) => d.begin_reset(),
            #[cfg(target_arch = "x86_64")]
            Device::Gk208(d) => d.begin_reset(),
        }
    }
    pub fn reset_done(&mut self) -> bool {
        match self {
            Device::Virgl(d) => d.reset_done(),
            Device::Svga(d) => d.reset_done(),
            #[cfg(target_arch = "x86_64")]
            Device::Gk208(d) => d.reset_done(),
        }
    }
    pub(super) fn retire_reset_requests(&mut self, mut retire: impl FnMut(Request)) {
        match self {
            Device::Virgl(d) => d.retire_reset_requests(|req| retire(Request::Virgl(req))),
            Device::Svga(d) => d.retire_reset_requests(|req| retire(Request::Svga(req))),
            #[cfg(target_arch = "x86_64")]
            Device::Gk208(_) => {}
        }
    }
    /// The VirGL control queue's notification address; 0 on SVGA3, whose submission is the
    /// register write itself.
    pub fn doorbell(&self) -> u64 {
        match self {
            Device::Virgl(d) => d.doorbell(),
            Device::Svga(_) => 0,
            #[cfg(target_arch = "x86_64")]
            Device::Gk208(_) => 0,
        }
    }
}

// Builders. Each makes one device operation the core names, and fails when the backend
// could not reserve the ids or memory the request needs.

pub fn ctx_create(tag: Tag, ctx: u32) -> Option<Request> {
    match backend() {
        #[cfg(target_arch = "x86_64")]
        backend::GK208 => crate::gk208::resource::ctx_create(tag, ctx).map(Request::Gk208),
        backend::SVGA3D_DX => svga::ctx_create(tag, ctx).map(Request::Svga),
        _ => None,
    }
}

pub fn ctx_destroy(tag: Tag, ctx: u32) -> Option<Request> {
    #[cfg(not(target_arch = "x86_64"))]
    let _ = (tag, ctx);
    match backend() {
        #[cfg(target_arch = "x86_64")]
        backend::GK208 => crate::gk208::resource::ctx_destroy(tag, ctx).map(Request::Gk208),

        _ => None,
    }
}

pub fn ctx_attach(tag: Tag, ctx: u32, resource: u32) -> Option<Request> {
    match backend() {
        #[cfg(target_arch = "x86_64")]
        backend::GK208 => crate::gk208::resource::ctx_attach(tag, ctx, resource).map(Request::Gk208),
        backend::SVGA3D_DX => Some(Request::Svga(svga::ctx_attach(tag))), backend::VIRGL => virgl::ctx_attach(tag, ctx, resource).map(Request::Virgl), _ => None }
}

/// A resource of BGL kind `k` and format `f`: VirGL's target, format and bind for it, or
/// an SVGA surface (a buffer gets no surface).
pub fn resource_create(tag: Tag, id: u32, k: u32, f: u32, width: u32, height: u32, scanout: bool) -> Option<Request> {
    match backend() {
        #[cfg(target_arch = "x86_64")]
        backend::GK208 => return crate::gk208::resource::resource_create(tag, id, k, f, width, height, scanout).map(Request::Gk208),
        backend::SVGA3D_DX => return svga::resource_create(tag, id, k, f, width, height, scanout).map(Request::Svga),
        backend::VIRGL => {},
        _ => return None,
    }
    use virgl::wire::{bind, format, target};
    let vformat = match (k, f) {
        (kind::BUFFER, _) => format::R8_UNORM,
        (_, gpu_abi::format::R8G8B8A8) => format::R8G8B8A8_UNORM,
        (_, gpu_abi::format::R8) => format::R8_UNORM,
        _ => format::B8G8R8A8_UNORM,
    };
    let (t, b) = match k {
        kind::BUFFER => (target::BUFFER, bind::VERTEX_BUFFER),
        kind::TARGET => (target::TEXTURE_2D, bind::RENDER_TARGET | bind::SAMPLER_VIEW | if scanout { bind::SCANOUT } else { 0 }),
        _ => (target::TEXTURE_2D, bind::SAMPLER_VIEW),
    };
    virgl::resource_create(tag, id, t, vformat, b, width, height).map(Request::Virgl)
}

pub fn attach_backing(tag: Tag, id: u32, backing: Arc<Pages>) -> Option<Request> {
    match backend() {
        #[cfg(target_arch = "x86_64")]
        backend::GK208 => crate::gk208::resource::attach_backing(tag, id, backing).map(Request::Gk208),
        backend::SVGA3D_DX => svga::attach_backing(tag, id, backing).map(Request::Svga), backend::VIRGL => virgl::attach_backing(tag, id, backing).map(Request::Virgl), _ => None }
}

pub fn resource_unref(tag: Tag, id: u32, backing: Option<Arc<Pages>>) -> Option<Request> {
    #[cfg(not(target_arch = "x86_64"))]
    let _ = (tag, id, backing);
    match backend() {
        #[cfg(target_arch = "x86_64")]
        backend::GK208 => crate::gk208::resource::resource_unref(tag, id, backing).map(Request::Gk208),
        _ => None }
}

/// An upload of the box `(x, y, w, h)` of resource `id`'s backing (at `offset`, `stride`
/// bytes per row) to the device, fenced in context `ctx`. SVGA3 uploads the whole surface
/// from its MOB, which the backing is.
#[allow(clippy::too_many_arguments)]
pub fn transfer_to_host(tag: Tag, ctx: u32, fence: u64, id: u32, backing: Arc<Pages>, x: u32, y: u32, w: u32, h: u32, offset: u64, stride: u32) -> Option<Request> {
    match backend() {
        #[cfg(target_arch = "x86_64")]
        backend::GK208 => crate::gk208::transfer(tag,fence,id,backing,[x,y,w,h],offset,stride,true).map(Request::Gk208),
        backend::SVGA3D_DX => svga::upload(tag, ctx, fence, id, backing).map(Request::Svga), backend::VIRGL => virgl::transfer_to_host(tag, ctx, fence, id, backing, x, y, w, h, offset, stride).map(Request::Virgl), _ => None }
}

/// Initialize a fresh image before its handle is visible. Native CE fills a
/// constant; ARM VirGL uses the zeroed attached backing through its upload path.
#[allow(clippy::too_many_arguments)]
pub fn initialize_image(tag: Tag, ctx: u32, fence: u64, id: u32, backing: Arc<Pages>,
    x: u32, y: u32, w: u32, h: u32, offset: u64, stride: u32,
) -> Option<Request> {
    #[cfg(target_arch = "x86_64")]
    if backend() == backend::GK208 {
        return crate::gk208::initialize_image(tag, fence, id, backing).map(Request::Gk208);
    }
    transfer_to_host(tag, ctx, fence, id, backing, x, y, w, h, offset, stride)
}

pub fn undefined_command(tag: Tag, ctx: u32, fence: u64) -> Option<Request> {
    match backend() {
        #[cfg(target_arch = "x86_64")]
        backend::GK208 => crate::gk208::encode::undefined_command(tag, ctx, fence).map(Request::Gk208),
        backend::SVGA3D_DX => svga::undefined_command(tag, ctx, fence).map(Request::Svga),
        backend::VIRGL => virgl::undefined_command(tag, ctx, fence).map(Request::Virgl), _ => None }
}

pub fn submit_virgl(tag: Tag, ctx: u32, fence: Option<u64>, words: WordBuf) -> Option<Request> {
    virgl::submit(tag, ctx, fence, words).map(Request::Virgl)
}

pub fn submit_svga(tag: Tag, ctx: u32, fence: Option<u64>, chunk: svga::encode::Chunk) -> Option<Request> {
    svga::submit(tag, ctx, fence, chunk).map(Request::Svga)
}

pub fn set_scanout(tag: Tag, ctx: u32, resource: u32, width: u32, height: u32) -> Option<Request> {
    match backend() {
        #[cfg(target_arch = "x86_64")]
        backend::GK208 => crate::gk208::set_scanout(tag,ctx,resource,width,height).map(Request::Gk208),
        backend::SVGA3D_DX => svga::set_scanout(tag, resource, width, height).map(Request::Svga), backend::VIRGL => virgl::set_scanout(tag, ctx, resource, width, height).map(Request::Virgl), _ => None }
}

pub fn flush_resource(tag: Tag, ctx: u32, fence: u64, resource: u32, width: u32, height: u32) -> Option<Request> {
    match backend() {
        #[cfg(target_arch = "x86_64")]
        backend::GK208 => crate::gk208::flush_resource(tag,ctx,fence,resource,width,height).map(Request::Gk208),
        backend::SVGA3D_DX => svga::flush_resource(tag, ctx, fence, width, height).map(Request::Svga), backend::VIRGL => virgl::flush_resource(tag, ctx, fence, resource, width, height).map(Request::Virgl), _ => None }
}

/// Read a BGRA kernel screen rectangle. VirGL transfers into its attached backing;
/// SVGA copies into a dedicated surface over the caller's separate, tightly packed band,
/// so it refuses any other offset or stride.
#[allow(clippy::too_many_arguments)]
pub fn transfer_from_host(tag: Tag, ctx: u32, fence: u64, id: u32, backing: Arc<Pages>, x: u32, y: u32, w: u32, h: u32, offset: u64, stride: u32) -> Option<Request> {
    match backend() {
        #[cfg(target_arch = "x86_64")]
        backend::GK208 => crate::gk208::transfer(tag,fence,id,backing,[x,y,w,h],offset,stride,false).map(Request::Gk208),
        backend::SVGA3D_DX => {
        if offset != 0 || u64::from(stride) != u64::from(w) * 4 {
            return None;
        }
        svga::readback(tag, ctx, fence, id, None, gpu_abi::format::B8G8R8A8, x, y, w, h, backing)
            .map(|(request, _, _)| Request::Svga(request))
        },
        backend::VIRGL => virgl::transfer_from_host(tag, ctx, fence, id, backing, x, y, w, h, offset, stride).map(Request::Virgl),
        _ => None,
    }
}

#[allow(clippy::too_many_arguments)]
pub fn flush_rect(tag: Tag, ctx: u32, fence: u64, id: u32, x: u32, y: u32, w: u32, h: u32) -> Option<Request> {
    match backend() {
        #[cfg(target_arch = "x86_64")]
        backend::GK208 => crate::gk208::flush_rect(tag, ctx, fence, id, x, y, w, h).map(Request::Gk208),
        backend::SVGA3D_DX => svga::flush_rect(tag, ctx, fence, x, y, w, h).map(Request::Svga), backend::VIRGL => virgl::flush_rect(tag, ctx, fence, id, x, y, w, h).map(Request::Virgl), _ => None }
}

/// A native byte-preserving region copy, including overlap staging. The fixed
/// pipeline encoder uses this after the common stream validator resolves IDs.
#[cfg(target_arch = "x86_64")]
pub fn copy_region(tag: Tag, fence: u64, source: u32, destination: u32, rectangle: [u32;6]) -> Option<Request> {
    (backend()==backend::GK208).then(|| crate::gk208::copy_region(tag,fence,source,destination,rectangle))?
        .map(Request::Gk208)
}

/// Native chunks retain their own uploaded program/instance storage; the shared
/// core still owns their admission, resource holds and publication order.
#[cfg(target_arch = "x86_64")]
pub fn submit_gk208(tag: Tag, fence: u64, chunk: crate::gk208::adapter::EncodedDraw) -> Request {
    Request::Gk208(crate::gk208::adapter::Request::draw(tag,fence,u64::from(chunk.target),1,chunk))
}
