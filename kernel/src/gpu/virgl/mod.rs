//! The VirGL backend's device: virtio-gpu over the modern PCI transport.
//!
//! Written from VirtIO 1.3 CSD01: device initialisation (section 3.1), the PCI transport
//! (section 4.1), split virtqueues (section 2.7) and the GPU device (section 5.7). The
//! control queue carries the commands; a fenced command's response arrives only after
//! the device has finished it and echoes its fence (section 5.7.6.7). Completion is
//! signalled by the transport's interrupt. On QEMU the device uses its PCI INTx pin and
//! the ISR status byte, whose read acknowledges it (section 4.1.4.5). On Parallels it uses
//! MSI-X (section 4.1.4.8, PCI Local Bus 3.0 section 6.8.2) through the GICv2m doorbell:
//! vector 0 for the control queue and vector 1 for configuration changes, each its own
//! edge-triggered SPI, and the driver does not read the ISR byte for a queue vector.
//!
//! A request owns every buffer the device may touch for it, including any resource
//! backing it reads or writes, until the device returns it or a confirmed reset ends the
//! device's use of it (sections 2.4 and 2.7.13); a device whose reset is not confirmed
//! keeps them. The device object lives under the GPU core's lock; nothing here blocks.

pub mod encode;
pub mod queue;
pub mod wire;
pub(crate) mod emergency;

use alloc::sync::Arc;
use alloc::vec::Vec;

#[cfg(target_arch = "aarch64")]
use crate::drivers::pci;
use crate::drivers::virtio::pci_transport::VirtioPciDevice;
use crate::gpu::dma::{DmaBox, Pages, WordBuf};
use queue::{Queue, Segment};
use wire::{cmd, resp};

// Retain the latest refused wire command until the reset worker can report it.
static ERROR_COMMAND: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
static ERROR_DETAIL: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
static ERROR_SERIAL: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
pub(super) fn take_error() -> [u64; 3] {
    use core::sync::atomic::Ordering;
    [ERROR_COMMAND.swap(0, Ordering::AcqRel), ERROR_DETAIL.load(Ordering::Relaxed), ERROR_SERIAL.load(Ordering::Relaxed)]
}

/// What a request is for, so its completion goes to the right place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tag {
    /// A thread waits for this serial's answer.
    Sync(u64),
    /// One SUBMIT_3D of submission `serial` in device context `ctx`; `last` carries the
    /// submission's fence.
    Submit { ctx: u32, serial: u64, last: bool },
    /// Nobody waits; the answer is only counted.
    Background,
}

enum Payload {
    None,
    Words(WordBuf),
    Pages(Pages, usize),
}

/// A command in the device's hands, with every buffer it uses.
pub struct Request {
    pub tag: Tag,
    /// Admission identity of a fenced command. The native number is assigned at send.
    pub fence: Option<u64>,
    hdr: DmaBox,
    payload: Payload,
    resp: DmaBox,
    /// Resource backing the device reads or writes for this command.
    keep: Option<Arc<Pages>>,
}

/// A request the device has returned.
pub struct Done {
    pub tag: Tag,
    pub fence: Option<u64>,
    /// The native fence written into this request when it entered the queue.
    pub native_fence: Option<u64>,
    /// The response type and the fence it echoes.
    pub answer: u32,
    pub echoed: u64,
    pub resp: DmaBox,
}

impl Request {
    /// The wire command type, used to retain upload completion accounting.
    pub(super) fn command_type(&self) -> u32 {
        self.hdr.u32_at(wire::HDR_TYPE)
    }

    /// A command of `len` header bytes (the control header and the command's fields)
    /// with a response of `resp_len` bytes.
    fn try_new(tag: Tag, ty: u32, ctx: u32, fence: Option<u64>, len: usize, resp_len: usize) -> Option<Request> {
        let mut hdr = DmaBox::try_new(len)?;
        hdr.put_u32(wire::HDR_TYPE, ty);
        if let Some(f) = fence {
            hdr.put_u32(wire::HDR_FLAGS, wire::FLAG_FENCE);
            hdr.put_u64(wire::HDR_FENCE, f);
        }
        hdr.put_u32(wire::HDR_CTX, ctx);
        Some(Request { tag, fence, hdr, payload: Payload::None, resp: DmaBox::try_new(resp_len)?, keep: None })
    }

    fn field(mut self, at: usize, v: u32) -> Request {
        self.hdr.put_u32(wire::HDR + at, v);
        self
    }

    fn field64(mut self, at: usize, v: u64) -> Request {
        self.hdr.put_u64(wire::HDR + at, v);
        self
    }

    /// The descriptor chain: header, payload pages, response.
    fn segments(&self) -> impl ExactSizeIterator<Item = Segment> + '_ {
        use crate::gpu::dma::PAGE;

        let count = self.segment_count();
        (0..count).map(move |i| {
            if i == 0 {
                return Segment { addr: self.hdr.addr(), len: self.hdr.len() as u32, write: false };
            }
            if i == count - 1 {
                return Segment { addr: self.resp.addr(), len: self.resp.len() as u32, write: true };
            }
            let page = i - 1;
            let (addr, bytes) = match &self.payload {
                Payload::None => unreachable!("request has no payload descriptors"),
                Payload::Words(words) => (words.page(page).page_addr(0), words.len() * 4),
                Payload::Pages(pages, len) => (pages.page_addr(page), *len),
            };
            Segment { addr, len: (bytes - page * PAGE).min(PAGE) as u32, write: false }
        })
    }

    /// How many descriptors the request's chain uses.
    pub fn segment_count(&self) -> usize {
        use crate::gpu::dma::PAGE;

        let payload = match &self.payload {
            Payload::None => 0,
            Payload::Words(words) => (words.len() * 4).div_ceil(PAGE).min(words.page_count()),
            Payload::Pages(pages, len) => len.div_ceil(PAGE).min(pages.count()),
        };
        2 + payload
    }

    fn publish(&self) {
        self.hdr.publish();
        match &self.payload {
            Payload::None => {}
            Payload::Words(w) => {
                for i in 0..w.page_count() {
                    w.page(i).maintain(0, crate::gpu::dma::PAGE, false);
                }
            }
            Payload::Pages(p, len) => p.maintain(0, *len, false),
        }
        self.resp.publish();
    }
}

/// A scanout as GET_DISPLAY_INFO reports it.
#[derive(Clone, Copy, Default)]
pub struct Scanout {
    pub enabled: bool,
    pub width: u32,
    pub height: u32,
}

/// The control queue as the watchdog's attribution reports it (`gpu::Hung`). Requests
/// are numbered from 1 in the order they were made available.
#[derive(Clone, Copy, Default)]
pub struct QueueView {
    /// Requests made available so far, and the latest-made one the device returned.
    pub made: u64,
    // Highest numbered returned request, not a contiguous completion frontier.
    // IN_ORDER and context timelines are not negotiated; earlier requests may
    // still complete; this is an overdue request, with its cause undetermined.
    pub answered: u64,
    /// The used ring's index as the device last wrote it, and as far as the driver took it.
    pub used: u16,
    pub taken: u16,
    /// Requests the device holds.
    pub outstanding: u32,
    /// The request asked about: its number (0 when the device does not hold it), its
    /// descriptor head and its command.
    pub entry: u64,
    pub head: u16,
    pub cmd: u32,
    /// The oldest request the device holds: its number, tag and command.
    pub oldest: u64,
    pub oldest_tag: Option<Tag>,
    pub oldest_cmd: u32,
}

/// What [`Device::reap`] found in the used ring.
pub enum Reap {
    Empty,
    Done(Done),
    /// An entry naming no chain the driver made available, or claiming more bytes than
    /// its writable buffer: a device fault (`docs/gui/gpu.md` section 1.4.1).
    Fault,
}

/// The device as initialisation found it.
pub struct Info {
    pub features: u64,
    /// Distinct capability set ids, ascending.
    pub capset_ids: Vec<u32>,
    /// The capability set read: id, version and bytes.
    pub capset: Option<(u32, u32, Vec<u8>)>,
    pub scanouts: Vec<Scanout>,
    pub num_scanouts: u32,
}

/// How the device interrupts.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Irq {
    /// One level-triggered INTx line for both causes, told apart by the ISR byte.
    Intx(u32),
    /// MSI-X: the control queue's SPI and the configuration-change SPI.
    Msix { queue: u32, config: u32 },
}

pub struct Device {
    pci: VirtioPciDevice,
    queue: Queue,
    inflight: Vec<Option<Request>>,
    /// Each in-flight head's place among the requests made available, counted from 1.
    made_at: Vec<u64>,
    /// Requests made available since the device was found, across resets.
    made: u64,
    /// The latest-made request the device has returned.
    answered: u64,
    pub info: Info,
    pub irq: Irq,
    /// The ISR status byte's address.
    pub isr: u64,
}

/// MSI-X vector numbers the driver assigns (VirtIO 1.3 section 4.1.4.3).
const QUEUE_VECTOR: u16 = 0;
const CONFIG_VECTOR: u16 = 1;

/// Features the backend asks for: VirGL, and the modern interface (section 6).
const WANTED: u64 = wire::F_VIRGL | wire::F_VERSION_1;

/// The modern virtio-gpu PCI device id (0x1040 + device type 16).
#[cfg(target_arch = "aarch64")]
const GPU_PCI_ID: u16 = 0x1050;


impl Device {
    /// Find, reset and initialise the device; read its display information and
    /// capability sets with polled commands. Interrupts are not enabled yet.
    #[cfg(target_arch = "aarch64")]
    pub fn probe() -> Result<Device, &'static str> {
        let pci_dev = pci::find_device(pci::VIRTIO_VENDOR_ID, GPU_PCI_ID).ok_or("no virtio-gpu PCI device")?;
        let irq = super::arch::route(&pci_dev)?;
        let mut pci = VirtioPciDevice::probe(pci_dev).ok_or("virtio-gpu PCI capabilities missing")?;
        let isr = pci.isr_address().ok_or("virtio-gpu PCI ISR capability missing")?;
        let size = Self::start(&mut pci)?;
        let queue = Queue::new(size).ok_or("no memory for the control queue")?;
        let mut dev = Device {
            pci,
            queue,
            inflight: Vec::new(),
            made_at: Vec::new(),
            made: 0,
            answered: 0,
            info: Info { features: 0, capset_ids: Vec::new(), capset: None, scanouts: Vec::new(), num_scanouts: 0 },
            irq,
            isr,
        };
        let entries = dev.queue.size() as usize;
        dev.inflight.try_reserve_exact(entries).map_err(|_| "GPU inflight queue allocation")?;
        dev.made_at.try_reserve_exact(entries).map_err(|_| "GPU queue timestamp allocation")?;
        dev.inflight.resize_with(entries, || None);
        dev.made_at.resize(entries, 0);
        let up = dev.enable_queue();
        dev.info.features = dev.pci.device_features() & WANTED;
        if let Err(error) = up.and_then(|()| dev.read_info()) {
            // DRIVER_OK made the ring and request buffers DMA-visible. Only a
            // confirmed status-zero reset ends that ownership (VirtIO 2.4.2).
            dev.begin_reset();
            let start = crate::signal::monotonic_nanos();
            while !dev.reset_done() && crate::signal::monotonic_nanos().saturating_sub(start) < 100_000_000 {
                core::hint::spin_loop();
            }
            if !dev.reset_done() {
                core::mem::forget(dev);
            }
            return Err(error);
        }
        dev.pci.pci_device().claim("virtio-gpu");
        Ok(dev)
    }

    /// Reset and negotiate (section 3.1.1); returns the control queue's size.
    fn start(pci: &mut VirtioPciDevice) -> Result<u16, &'static str> {
        pci.init(WANTED)?;
        pci.select_queue(0);
        let max = pci.get_queue_num_max();
        if max == 0 {
            return Err("virtio-gpu control queue unavailable");
        }
        let mut size = 1u16;
        while (size as u32) * 2 <= max && size < queue::MAX_SIZE {
            size *= 2;
        }
        Ok(size)
    }

    /// Set up the control queue and, with MSI-X, its vectors (section 4.1.4.3: a vector
    /// the device cannot use reads back as NO_VECTOR), then set DRIVER_OK.
    fn enable_queue(&mut self) -> Result<(), &'static str> {
        let msix = matches!(self.irq, Irq::Msix { .. });
        if msix && self.pci.set_config_msix_vector(CONFIG_VECTOR) != CONFIG_VECTOR {
            return Err("virtio-gpu refused its configuration MSI-X vector");
        }
        self.pci.select_queue(0);
        self.pci.set_queue_num(self.queue.size() as u32);
        self.pci.set_queue_desc(self.queue.desc_addr());
        self.pci.set_queue_avail(self.queue.avail_addr());
        self.pci.set_queue_used(self.queue.used_addr());
        if msix && self.pci.set_queue_msix_vector(QUEUE_VECTOR) != QUEUE_VECTOR {
            return Err("virtio-gpu refused its control queue MSI-X vector");
        }
        self.pci.set_queue_ready(true);
        self.pci.cache_queue_notify_addr(0);
        self.pci.driver_ok();
        Ok(())
    }

    /// Display information and capability sets, polled.
    #[cfg(target_arch = "aarch64")]
    fn read_info(&mut self) -> Result<(), &'static str> {
        self.info.num_scanouts = self.pci.read_config_u32(wire::CFG_NUM_SCANOUTS);
        let num_capsets = self.pci.read_config_u32(wire::CFG_NUM_CAPSETS);
        let display = Request::try_new(Tag::Background, cmd::GET_DISPLAY_INFO, 0, None, wire::HDR, wire::HDR + wire::MAX_SCANOUTS * wire::DISPLAY_ONE)
            .ok_or("GET_DISPLAY_INFO allocation")?;
        let d = self.exec_polled(display)?;
        if d.answer != resp::OK_DISPLAY_INFO {
            return Err("GET_DISPLAY_INFO refused");
        }
        self.info.scanouts.try_reserve_exact(wire::MAX_SCANOUTS).map_err(|_| "scanout list allocation")?;
        self.info.scanouts.extend((0..wire::MAX_SCANOUTS).map(|i| {
            let at = wire::HDR + i * wire::DISPLAY_ONE;
            Scanout { width: d.resp.u32_at(at + 8), height: d.resp.u32_at(at + 12), enabled: d.resp.u32_at(at + 16) != 0 }
        }));
        let mut sets: Vec<(u32, u32, u32)> = Vec::new();
        sets.try_reserve_exact(num_capsets.min(16) as usize).map_err(|_| "capset list allocation")?;
        for index in 0..num_capsets.min(16) {
            let q = Request::try_new(Tag::Background, cmd::GET_CAPSET_INFO, 0, None, wire::HDR + 8, wire::HDR + 16)
                .ok_or("GET_CAPSET_INFO allocation")?.field(0, index);
            let d = self.exec_polled(q)?;
            if d.answer != resp::OK_CAPSET_INFO {
                return Err("GET_CAPSET_INFO refused");
            }
            let (id, ver, size) = (d.resp.u32_at(wire::HDR), d.resp.u32_at(wire::HDR + 4), d.resp.u32_at(wire::HDR + 8));
            // A device may list one set at several indices: keep each id once.
            if !sets.iter().any(|s| s.0 == id) {
                sets.push((id, ver, size));
            }
        }
        sets.sort_unstable_by_key(|s| s.0);
        self.info.capset_ids.try_reserve_exact(sets.len()).map_err(|_| "capset ID allocation")?;
        self.info.capset_ids.extend(sets.iter().map(|s| s.0));
        let chosen = sets
            .iter()
            .find(|s| s.0 == wire::CAPSET_VIRGL2)
            .or_else(|| sets.iter().find(|s| s.0 == wire::CAPSET_VIRGL))
            .copied();
        if let Some((id, ver, size)) = chosen {
            let size = (size as usize).min(crate::gpu::dma::PAGE - wire::HDR);
            let q = Request::try_new(Tag::Background, cmd::GET_CAPSET, 0, None, wire::HDR + 8, wire::HDR + size)
                .ok_or("GET_CAPSET allocation")?.field(0, id).field(4, ver);
            let d = self.exec_polled(q)?;
            if d.answer != resp::OK_CAPSET {
                return Err("GET_CAPSET refused");
            }
            let mut bytes = Vec::new();
            let payload = &d.resp.as_ref()[wire::HDR..];
            bytes.try_reserve_exact(payload.len()).map_err(|_| "capset payload allocation")?;
            bytes.extend_from_slice(payload);
            self.info.capset = Some((id, ver, bytes));
        }
        Ok(())
    }

    /// Send one request and spin until the device returns it (initialisation only).
    #[cfg(target_arch = "aarch64")]
    fn exec_polled(&mut self, req: Request) -> Result<Done, &'static str> {
        self.send(req).map_err(|_| "control queue full")?;
        self.pci.notify_queue_fast(0);
        for _ in 0..50_000_000u64 {
            match self.reap() {
                Reap::Done(d) => return Ok(d),
                Reap::Fault => return Err("virtio-gpu returned a buffer it was not given"),
                Reap::Empty => core::hint::spin_loop(),
            }
        }
        Err("virtio-gpu did not answer")
    }

    /// Make `req` available to the device, or give it back when the queue has no room.
    /// The caller notifies the device (section 4.1.4.4), through [`Device::doorbell`].
    pub fn send(&mut self, mut req: Request) -> Result<(), Request> {
        if req.segment_count() > self.queue.free_count() {
            return Err(req);
        }
        // Preparation can finish in a different order from admission. The renderer
        // timeline must follow the queue, including across contexts: a later, lower
        // fence can otherwise strand an earlier request after its callback.
        if req.fence.is_some() {
            req.hdr.put_u64(wire::HDR_FENCE, self.made + 1);
        }
        req.publish();
        let Some(head) = self.queue.add(req.segments()) else { return Err(req) };
        self.inflight[head as usize] = Some(req);
        self.made += 1;
        self.made_at[head as usize] = self.made;
        Ok(())
    }

    /// Requests made available so far.
    pub fn made(&self) -> u64 {
        self.made
    }

    /// The control queue as the watchdog's attribution reports it, with the oldest request
    /// the device holds that `wanted` matches.
    pub fn view(&self, wanted: impl Fn(&Tag) -> bool) -> QueueView {
        let (used, taken) = self.queue.used_indices();
        let mut v = QueueView { made: self.made, answered: self.answered, used, taken, ..QueueView::default() };
        for (head, req) in self.inflight.iter().enumerate() {
            let Some(req) = req else { continue };
            let at = self.made_at[head];
            v.outstanding += 1;
            if v.oldest == 0 || at < v.oldest {
                v.oldest = at;
                v.oldest_tag = Some(req.tag);
                v.oldest_cmd = req.command_type();
            }
            if wanted(&req.tag) && (v.entry == 0 || at < v.entry) {
                v.entry = at;
                v.head = head as u16;
                v.cmd = req.command_type();
            }
        }
        v
    }

    /// The control queue's notification address: a 16-bit write of the queue index there
    /// tells the device buffers are available (VirtIO 1.3 section 4.1.4.4).
    pub fn doorbell(&self) -> u64 {
        self.pci.cached_notify_address(0).unwrap_or(0)
    }

    /// The control queue's size in descriptors.
    pub fn queue_size(&self) -> usize {
        self.queue.normal_capacity() as usize
    }

    pub(crate) fn terminal_queue(&self) -> emergency::Queue {
        self.queue.terminal(self.doorbell())
    }

    /// Whether a request of `segments` descriptors fits now.
    pub fn has_room(&self, segments: usize) -> bool {
        segments <= self.queue.free_count()
    }

    /// The next request the device returned. A faulty entry leaves the request it names,
    /// if any, in the device's hands, so only a confirmed reset releases its buffers.
    pub fn reap(&mut self) -> Reap {
        let (head, len) = match self.queue.pop_used() {
            Ok(Some(entry)) => entry,
            Ok(None) => return Reap::Empty,
            Err(()) => return Reap::Fault,
        };
        let Some(req) = self.inflight.get_mut(head as usize).and_then(Option::take) else {
            return Reap::Fault;
        };
        if len as usize > req.resp.len() {
            self.inflight[head as usize] = Some(req);
            return Reap::Fault;
        }
        req.resp.observe();
        self.answered = self.answered.max(self.made_at[head as usize]);
        let answer = req.resp.u32_at(wire::HDR_TYPE);
        if !ok(answer) {
            use core::sync::atomic::Ordering;
            let field = if req.hdr.len() >= wire::HDR + 4 { req.hdr.u32_at(wire::HDR) } else { 0 };
            ERROR_DETAIL.store((u64::from(req.hdr.u32_at(wire::HDR_CTX)) << 32) | u64::from(field), Ordering::Relaxed);
            let serial = match req.tag { Tag::Sync(s) | Tag::Submit { serial: s, .. } => s, Tag::Background => 0 };
            ERROR_SERIAL.store(serial, Ordering::Relaxed);
            ERROR_COMMAND.store((u64::from(req.command_type()) << 32) | u64::from(answer), Ordering::Release);
        }
        let echoed = req.resp.u64_at(wire::HDR_FENCE);
        let native_fence = req.fence.map(|_| req.hdr.u64_at(wire::HDR_FENCE));
        let Request { tag, fence, resp, .. } = req;
        Reap::Done(Done { tag, fence, native_fence, answer, echoed, resp })
    }

    /// Whether the device has set DEVICE_NEEDS_RESET (section 2.1): a device fault.
    pub fn needs_reset(&self) -> bool {
        self.pci.read_status() & wire::STATUS_NEEDS_RESET != 0
    }

    /// Requests the device holds.
    pub fn outstanding(&self) -> usize {
        self.inflight.iter().filter(|r| r.is_some()).count()
    }

    /// Start a reset (section 2.4): write 0 to the device status.
    pub fn begin_reset(&mut self) {
        let _access = crate::gpu::panic::Access::enter();
        self.pci.reset();
    }

    /// Whether the device has completed the reset: it reads its status back as 0, which
    /// ends its use of every buffer it was given (section 2.4.2).
    pub fn reset_done(&self) -> bool {
        let _access = crate::gpu::panic::Access::enter();
        self.pci.read_status() == 0
    }

    /// After a confirmed reset, bring the queue back with its existing backing.
    pub fn restart(&mut self) -> Result<(), &'static str> {
        let _access = crate::gpu::panic::Access::enter();
        self.queue.reset();
        match Self::start(&mut self.pci) {
            Ok(size) if size >= self.queue.size() => self.enable_queue(),
            Ok(_) => Err("virtio-gpu control queue shrank across the reset"),
            Err(e) => Err(e),
        }
    }

    pub(super) fn retire_reset_requests(&mut self, mut retire: impl FnMut(Request)) {
        for req in self.inflight.iter_mut().filter_map(Option::take) {
            retire(req);
        }
    }
}

/// The interrupt handler's view: read the ISR byte at `isr` (acknowledging the level
/// interrupt) and return it.
#[inline]
pub fn read_isr(isr: u64) -> u8 {
    // SAFETY: the ISR capability's mapped byte, valid for the life of the boot.
    unsafe { core::ptr::read_volatile(isr as *const u8) }
}

// Command builders. Every request starts with the control header (section 5.7.6.7); `ctx`
// is the header's context, 0 for none. Each builder names where its request data comes
// from: a section of the specification, or, for the four layouts section 5.7.6.9 names
// without defining, the virtio-gpu interface header (`docs/gui/gpu.md` section 1.9).

/// CTX_CREATE (section 5.7.6.9): nlen, context_init (0: the device chooses the context
/// type, here VirGL), debug_name[64].
pub(super) fn ctx_create(tag: Tag, ctx: u32) -> Option<Request> {
    let name = b"breenix";
    let mut r = Request::try_new(tag, cmd::CTX_CREATE, ctx, None, wire::HDR + 72, wire::HDR)?
        .field(0, name.len() as u32);
    r.hdr.as_mut()[wire::HDR + 8..wire::HDR + 8 + name.len()].copy_from_slice(name);
    Some(r)
}

/// Reserve CTX_DESTROY (section 5.7.6.9) before sending CTX_CREATE.
pub(super) fn reserve_ctx_destroy(tag: Tag, ctx: u32) -> Option<Request> {
    Request::try_new(tag, cmd::CTX_DESTROY, ctx, None, wire::HDR, wire::HDR)
}

/// CTX_ATTACH_RESOURCE: resource_id, padding (the interface header's
/// `virtio_gpu_ctx_resource`).
pub fn ctx_attach(tag: Tag, ctx: u32, resource: u32) -> Option<Request> {
    Request::try_new(tag, cmd::CTX_ATTACH_RESOURCE, ctx, None, wire::HDR + 8, wire::HDR).map(|req| req.field(0, resource))
}

/// RESOURCE_CREATE_3D: resource_id, target, format, bind, width, height, depth,
/// array_size, last_level, nr_samples, flags, padding (the interface header's
/// `virtio_gpu_resource_create_3d`): one single-sample level of a 2D texture or buffer.
pub fn resource_create(tag: Tag, id: u32, target: u32, format: u32, bind: u32, width: u32, height: u32) -> Option<Request> {
    Some(Request::try_new(tag, cmd::RESOURCE_CREATE_3D, 0, None, wire::HDR + 48, wire::HDR)?
        .field(0, id)
        .field(4, target)
        .field(8, format)
        .field(12, bind)
        .field(16, width)
        .field(20, height)
        .field(24, 1)
        .field(28, 1)
        .field(32, 0)
        .field(36, 0)
        .field(40, 0))
}

/// Reserve RESOURCE_UNREF (section 5.7.6.8) before creating the device resource.
pub(super) fn reserve_resource_unref() -> Option<Request> {
    Request::try_new(Tag::Background, cmd::RESOURCE_UNREF, 0, None, wire::HDR + 8, wire::HDR)
}

pub(super) fn resource_unref(mut req: Request, serial: u64, id: u32, backing: Arc<Pages>) -> Request {
    req.tag = Tag::Sync(serial);
    req.keep = Some(backing);
    req.field(0, id)
}

/// RESOURCE_ATTACH_BACKING (section 5.7.6.8): resource_id, nr_entries, then one
/// `virtio_gpu_mem_entry` (addr, length, padding) per run of adjacent frames of `backing`.
///
/// None, for ENOMEM, when the frames lie in more runs than one command may carry: the device
/// would answer with an error, which resets it for everyone. The section has no command that
/// adds pages to a backing, so the rest cannot follow in a second one.
pub fn attach_backing(tag: Tag, id: u32, backing: Arc<Pages>) -> Option<Request> {
    let runs = backing.try_runs()?;
    if runs.len() > wire::MAX_BACKING_ENTRIES {
        return None;
    }
    let bytes = runs.len() * 16;
    let entries = Pages::new(bytes.div_ceil(crate::gpu::dma::PAGE))?;
    for (i, (addr, len)) in runs.iter().enumerate() {
        let mut e = [0u8; 16];
        e[..8].copy_from_slice(&addr.to_le_bytes());
        e[8..12].copy_from_slice(&len.to_le_bytes());
        entries.write(i * 16, &e);
    }
    let mut r = Request::try_new(tag, cmd::RESOURCE_ATTACH_BACKING, 0, None, wire::HDR + 8, wire::HDR)?
        .field(0, id)
        .field(4, runs.len() as u32);
    r.payload = Payload::Pages(entries, bytes);
    r.keep = Some(backing);
    Some(r)
}

/// TRANSFER_FROM_HOST_3D of a box into the attached `backing` at `offset`, with `stride`
/// bytes per row; fenced. Layout: box (x, y, z, w, h, d), offset (u64), resource_id,
/// level, stride, layer_stride (the interface header's `virtio_gpu_transfer_host_3d`).
#[allow(clippy::too_many_arguments)]
pub fn transfer_from_host(
    tag: Tag,
    ctx: u32,
    fence: u64,
    id: u32,
    backing: Arc<Pages>,
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    offset: u64,
    stride: u32,
) -> Option<Request> {
    let mut r = Request::try_new(tag, cmd::TRANSFER_FROM_HOST_3D, ctx, Some(fence), wire::HDR + 48, wire::HDR)?
        .field(0, x)
        .field(4, y)
        .field(8, 0)
        .field(12, w)
        .field(16, h)
        .field(20, 1)
        .field64(24, offset)
        .field(32, id)
        .field(36, 0)
        .field(40, stride)
        .field(44, 0);
    r.keep = Some(backing);
    Some(r)
}

/// TRANSFER_TO_HOST_3D of a box from the attached `backing` at `offset`, with `stride` bytes
/// per row; fenced. The same layout as [`transfer_from_host`] (the interface header's
/// `virtio_gpu_transfer_host_3d`, used by both directions).
#[allow(clippy::too_many_arguments)]
pub fn transfer_to_host(
    tag: Tag,
    ctx: u32,
    fence: u64,
    id: u32,
    backing: Arc<Pages>,
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    offset: u64,
    stride: u32,
) -> Option<Request> {
    let mut r = transfer_from_host(tag, ctx, fence, id, backing, x, y, w, h, offset, stride)?;
    r.hdr.put_u32(wire::HDR_TYPE, cmd::TRANSFER_TO_HOST_3D);
    Some(r)
}

/// A fenced command of a type section 5.7.6.7 does not define (the last of the 3D range's
/// unassigned numbers): test point 27's way to make the device answer with an error.
pub fn undefined_command(tag: Tag, ctx: u32, fence: u64) -> Option<Request> {
    Request::try_new(tag, 0x02FF, ctx, Some(fence), wire::HDR, wire::HDR)
}

/// SUBMIT_3D of a VirGL command buffer: size in bytes, padding, then the buffer (the
/// interface header's `virtio_gpu_cmd_submit`).
pub fn submit(tag: Tag, ctx: u32, fence: Option<u64>, words: WordBuf) -> Option<Request> {
    let size = (words.len() * 4) as u32;
    let mut r = Request::try_new(tag, cmd::SUBMIT_3D, ctx, fence, wire::HDR + 8, wire::HDR)?.field(0, size);
    r.payload = Payload::Words(words);
    Some(r)
}

/// Whether `answer` is a success.
pub fn ok(answer: u32) -> bool {
    (resp::OK_NODATA..resp::ERR_UNSPEC).contains(&answer)
}

/// SET_SCANOUT (VirtIO 1.3 section 5.7.6.8): r (x, y, width, height), scanout_id,
/// resource_id: the whole resource on scanout 0, unfenced; the flush after it carries the
/// fence.
pub fn set_scanout(tag: Tag, ctx: u32, resource: u32, width: u32, height: u32) -> Option<Request> {
    Some(Request::try_new(tag, cmd::SET_SCANOUT, ctx, None, wire::HDR + 24, wire::HDR)?
        .field(0, 0).field(4, 0).field(8, width).field(12, height)
        .field(16, 0).field(20, resource))
}

/// RESOURCE_FLUSH (VirtIO 1.3 section 5.7.6.8): r (x, y, width, height), resource_id,
/// padding: the resource's whole rectangle, fenced.
pub fn flush_resource(tag: Tag, ctx: u32, fence: u64, resource: u32, width: u32, height: u32) -> Option<Request> {
    flush_rect(tag, ctx, fence, resource, 0, 0, width, height)
}

/// RESOURCE_FLUSH of the rectangle at (`x`, `y`), `width` by `height`, fenced.
#[allow(clippy::too_many_arguments)]
pub fn flush_rect(tag: Tag, ctx: u32, fence: u64, resource: u32, x: u32, y: u32, width: u32, height: u32) -> Option<Request> {
    Some(Request::try_new(tag, cmd::RESOURCE_FLUSH, ctx, Some(fence), wire::HDR + 24, wire::HDR)?
        .field(0, x).field(4, y).field(8, width).field(12, height)
        .field(16, resource).field(20, 0))
}

#[cfg(test)]
#[path = "../../../../tools/gpu-host-tests/tests/resource_unref/check.rs"]
mod resource_unref_check;
