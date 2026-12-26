//! Shared task-context input transport, reader custody and virtual devices.
//! Driver ingress adapters keep allocation outside IRQ context.
use crate::{
    ipc::object::{Deliver, IpcFile},
    syscall::{errno::*, userptr},
    task::waitqueue::WaitQueue,
};
use alloc::{
    boxed::Box,
    collections::VecDeque,
    sync::Arc,
    vec::Vec,
};
use core::sync::atomic::{AtomicU64, Ordering};
use input_abi::{axis, disposition, ioctl, key, kind, reason, syn, Capability, Disposition, Event};

const MAX_CAPABILITIES: usize = 512;
include!("stream_state.rs");

static STATE: spin::Mutex<State> = spin::Mutex::new(State::new());

// Allocate with the open description, then transfer ownership at final close.
// Descriptor teardown can run under PM; it must neither wait on STATE nor
// allocate storage for the deferred work.
struct Retirement {
    reader: Option<u64>,
    device: Option<u32>,
    next: Option<Box<Retirement>>,
}
static RETIRED_INPUT: crate::irq_safe_mutex::IrqSafeMutex<Option<Box<Retirement>>> =
    crate::irq_safe_mutex::IrqSafeMutex::new(None);

fn retire_descriptors() {
    loop {
        let next = {
            let mut pending = RETIRED_INPUT.lock();
            pending.take().map(|mut entry| {
                *pending = entry.next.take();
                entry
            })
        };
        let Some(entry) = next else { break };
        let mut s = STATE.lock();
        if let Some(id) = entry.reader {
            s.readers.remove(&id);
            s.release_grab(id, disposition::LOST, reason::COMPOSITOR_DIED);
        }
        if let Some(id) = entry.device {
            s.removals.push_back(id);
        }
    }
}

include!("stream_batch.rs");

fn decode(b: &[u8]) -> Event {
    Event {
        serial: u64::from_le_bytes(b[0..8].try_into().unwrap()),
        time_ns: u64::from_le_bytes(b[8..16].try_into().unwrap()),
        device: u32::from_le_bytes(b[16..20].try_into().unwrap()),
        kind: u16::from_le_bytes(b[20..22].try_into().unwrap()),
        code: u16::from_le_bytes(b[22..24].try_into().unwrap()),
        value: i32::from_le_bytes(b[24..28].try_into().unwrap()),
        flags: u32::from_le_bytes(b[28..32].try_into().unwrap()),
    }
}
fn wake_readers() {
    let mut after = 0;
    loop {
        let next = {
            let state = STATE.lock();
            let readers = &state.readers.0;
            readers.get(readers.partition_point(|(id, _)| *id <= after))
                .map(|(id, reader)| (*id, reader.wake.clone()))
        };
        let Some((id, wake)) = next else { break };
        after = id;
        wake.notify_all_deferred();
    }
}

/// The seat changed hands (`fs::devfs::seat`): each reader opened before now
/// reads end of file from now on and is sent no further events, and a grab it
/// holds is released. Root, which may still open the stream, opens a new reader.
pub fn seat_revoked() {
    retire_descriptors();
    {
        let mut s = STATE.lock();
        for (_, reader) in &mut s.readers.0 {
            reader.revoked = true;
            reader.batches.clear();
            reader.events = 0;
            reader.dropped = None;
        }
        if let Some(grab) = s.grab.as_ref().map(|g| g.reader) {
            if s.readers.get(&grab).is_some_and(|r| r.revoked) {
                s.release_grab(grab, disposition::LOST, reason::SEAT_REVOKED);
            }
        }
    }
    // A reader blocked in read or poll wakes to its end of file.
    wake_readers();
    wake_service();
}

/// An open description shared by dup and fork. Descriptor and active-I/O
/// references own its lifetime; final Drop releases reader custody.
pub struct InputFile {
    reader: Option<u64>,
    device: spin::Mutex<Option<u32>>,
    read_gate: spin::Mutex<()>,
    wake: Arc<WaitQueue>,
    retirement: Option<Box<Retirement>>,
}
impl core::fmt::Debug for InputFile {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("InputFile")
            .field("reader", &self.reader)
            .finish()
    }
}
include!("stream_ioctl.rs");

impl InputFile {
    pub fn open(injector: bool) -> Result<Arc<dyn IpcFile>, u64> {
        retire_descriptors();
        let wake = Arc::try_new(WaitQueue::new()).map_err(|_| ENOMEM as u64)?;
        let mut batches = VecDeque::new();
        if !injector {
            batches.try_reserve_exact(input_abi::READER_EVENTS).map_err(|_| ENOMEM as u64)?;
        }
        let mut s = STATE.lock();
        let reader = (!injector).then_some(s.next_reader);
        let following = if let Some(id) = reader {
            let next = id.checked_add(1).ok_or(ENOSPC as u64)?;
            s.readers.0.try_reserve(1).map_err(|_| ENOMEM as u64)?;
            Some(next)
        } else { None };
        let retirement = Box::try_new(Retirement { reader, device: None, next: None })
            .map_err(|_| ENOMEM as u64)?;
        let mut file = Arc::try_new(Self {
            reader,
            device: spin::Mutex::new(None),
            read_gate: spin::Mutex::new(()),
            wake: wake.clone(),
            retirement: None,
        }).map_err(|_| ENOMEM as u64)?;
        Arc::get_mut(&mut file).unwrap().retirement = Some(retirement);
        if let (Some(id), Some(next)) = (reader, following) {
            s.next_reader = next;
            s.readers.insert_reserved(id, Reader { batches, events: 0, dropped: None, wake, revoked: false });
        }
        Ok(file)
    }
    fn create(&self, bytes: &[u8]) -> Result<u32, u64> {
        if bytes.len() < 16 || bytes[..8] != input_abi::CREATE_MAGIC {
            return Err(EINVAL as u64);
        }
        let flags = u32::from_le_bytes(bytes[8..12].try_into().unwrap());
        let n = u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize;
        if flags & !input_abi::TIME_INJECTOR != 0
            || n > MAX_CAPABILITIES
            || bytes.len() != 16 + n * 12
        {
            return Err(EINVAL as u64);
        }
        let mut capabilities: Vec<Capability> = Vec::new();
        capabilities.try_reserve_exact(n).map_err(|_| ENOMEM as u64)?;
        for b in bytes[16..].chunks_exact(12) {
            let c = Capability {
                kind: u16::from_le_bytes(b[..2].try_into().unwrap()),
                code: u16::from_le_bytes(b[2..4].try_into().unwrap()),
                minimum: i32::from_le_bytes(b[4..8].try_into().unwrap()),
                maximum: i32::from_le_bytes(b[8..12].try_into().unwrap()),
            };
            let valid = match c.kind {
                kind::KEY => {
                    (1..=255).contains(&c.code)
                        || (key::BUTTON_LEFT..=key::BUTTON_MIDDLE).contains(&c.code)
                }
                kind::ABS => c.code <= axis::Y && c.minimum < c.maximum,
                kind::REL => [axis::X, axis::Y, axis::HWHEEL, axis::WHEEL].contains(&c.code),
                kind::TEXT => {
                    c.code == 0 && c.minimum >= 1 && c.maximum <= input_abi::TEXT_LIMIT as i32
                }
                _ => false,
            };
            if !valid
                || c.minimum > c.maximum
                || capabilities
                    .iter()
                    .any(|v| (v.kind, v.code) == (c.kind, c.code))
            {
                return Err(EINVAL as u64);
            }
            capabilities.push(c);
        }
        let mut s = STATE.lock();
        let id = s.next_device;
        let next = id.checked_add(1).ok_or(ENOSPC as u64)?;
        // Each live synthetic device owns one eventual removal slot.
        let future = (s.devices.0.len() + 1).saturating_sub(s.removals.len());
        s.removals.try_reserve(future).map_err(|_| ENOMEM as u64)?;
        s.devices.0.try_reserve(1).map_err(|_| ENOMEM as u64)?;
        s.next_device = next;
        s.devices.insert_reserved(
            id,
            Device {
                capabilities,
                injector_time: flags != 0,
                last_time: 0,
                modifiers: 0,
                reserved: 0,
                held: Vec::new(),
            },
        );
        Ok(id)
    }
    fn inject(&self, id: u32, bytes: &[u8]) -> Result<(), u64> {
        let mut s = STATE.lock();
        let device = s.devices.get(&id).ok_or(ENODEV as u64)?;
        let mut at = 0;
        let mut records = Vec::new();
        let mut stamp = device.last_time;
        let now = crate::window::events::now_ns();
        while at < bytes.len() {
            if bytes.len() - at < 32 || records.len() == MAX_BATCH {
                return Err(EINVAL as u64);
            }
            let mut e = decode(&bytes[at..at + 32]);
            at += 32;
            if e.serial != 0
                || e.device != 0
                || e.flags != 0
                || (device.injector_time && e.time_ns < stamp)
            {
                return Err(EINVAL as u64);
            }
            if device.injector_time {
                stamp = e.time_ns;
            } else {
                e.time_ns = now;
            }
            let length = match (e.kind, e.code) {
                (kind::SYN, syn::REPORT) if e.value == 0 => 0,
                (kind::SYN, syn::SCENE) if e.value == 32 && records.is_empty() => 32,
                (kind::SYN, _) => return Err(EINVAL as u64),
                _ => {
                    let c = device
                        .capabilities
                        .iter()
                        .find(|c| c.kind == e.kind && c.code == e.code)
                        .ok_or(EINVAL as u64)?;
                    if e.kind == kind::KEY {
                        if !(0..=2).contains(&e.value) {
                            return Err(EINVAL as u64);
                        }
                    } else if e.value < c.minimum || e.value > c.maximum {
                        return Err(EINVAL as u64);
                    }
                    if e.kind == kind::TEXT {
                        if !(1..=256).contains(&e.value) {
                            return Err(EINVAL as u64);
                        }
                        e.value as usize
                    } else {
                        0
                    }
                }
            };
            if bytes.len() - at < length {
                return Err(EINVAL as u64);
            }
            let mut payload = Vec::new();
            payload.try_reserve_exact(length).map_err(|_| ENOMEM as u64)?;
            payload.extend_from_slice(&bytes[at..at + length]);
            at += length;
            if e.kind == kind::TEXT && core::str::from_utf8(&payload).is_err() {
                return Err(EINVAL as u64);
            }
            if e.kind == kind::SYN
                && e.code == syn::SCENE
                && u64::from_le_bytes(payload[24..32].try_into().unwrap()) == 0
            {
                return Err(EINVAL as u64);
            }
            let ended = e.kind == kind::SYN && e.code == syn::REPORT;
            if ended && at != bytes.len() {
                return Err(EINVAL as u64);
            }
            e.flags = input_abi::SYNTHETIC;
            records.try_reserve(1).map_err(|_| ENOMEM as u64)?;
            records.push(Record { event: e, payload });
        }
        if records.is_empty()
            || !records
                .last()
                .is_some_and(|r| r.event.kind == kind::SYN && r.event.code == syn::REPORT)
        {
            return Err(EINVAL as u64);
        }
        let console = s.publish(id, records)?;
        s.devices.get_mut(&id).unwrap().last_time = stamp;
        drop(s);
        wake_readers();
        for e in console {
            crate::console::keys::key(
                usize::MAX,
                e.code,
                e.value,
                e.modifiers,
                e.reserved,
                crate::tty::InputSource::Other,
            );
        }
        Ok(())
    }
}
impl IpcFile for InputFile {
    fn takes_offset(&self) -> bool {
        true
    }
    fn as_any(&self) -> &dyn core::any::Any {
        self
    }
    fn fill_stat(&self, st: &mut crate::syscall::fs::Stat) {
        let device = if self.reader.is_some() {
            crate::fs::devfs::DeviceType::InputEvents
        } else {
            crate::fs::devfs::DeviceType::Uinput
        };
        st.st_dev = 0xffff0002;
        st.st_ino = device.inode();
        st.st_rdev =
            crate::fs::devfs::lookup_by_inode(device.inode()).map_or(0, |node| node.rdev());
        st.st_mode = crate::syscall::fs::S_IFCHR | 0o600;
        st.st_nlink = 1;
        st.st_blksize = 32;
    }
    fn poll_events(&self) -> i16 {
        match self.reader {
            Some(id) => {
                if STATE
                    .lock()
                    .readers
                    .get(&id)
                    .is_some_and(|r| r.revoked || !r.batches.is_empty())
                {
                    1
                } else {
                    0
                }
            }
            None => 4 | if self.device.lock().is_some() { 1 } else { 0 },
        }
    }
    fn poll_queue(&self) -> Option<Arc<WaitQueue>> {
        Some(self.wake.clone())
    }
    fn changes(&self) -> Option<(u64, u64)> {
        // Each event published takes a serial, and a revoked reader gets no more.
        let Some(id) = self.reader else {
            return Some((self.device.lock().map_or(0, u64::from), 0));
        };
        let state = STATE.lock();
        let revoked = state.readers.get(&id).is_some_and(|r| r.revoked);
        Some((if revoked { 0 } else { state.next_serial }, 0))
    }
    fn read(&self, buf: u64, count: usize) -> Result<u64, u64> {
        self.read_with_status(buf, count, false)
    }
    fn read_with_status(&self, buf: u64, count: usize, nonblocking: bool) -> Result<u64, u64> {
        self.read_at(count, 0, nonblocking, &mut |bytes| userptr::write_user_bytes(buf, bytes.as_ptr(), bytes.len()))
    }
    fn read_at(&self, count: usize, _offset: u64, nonblocking: bool, deliver: &mut Deliver) -> Result<u64, u64> {
        let Some(id) = self.reader else {
            if count < 4 {
                return Err(EINVAL as u64);
            }
            let device = (*self.device.lock()).ok_or(EAGAIN as u64)?;
            deliver(&device.to_ne_bytes())?;
            return Ok(4);
        };
        if count < 32 {
            return Err(EINVAL as u64);
        }
        loop {
            let gate = self.read_gate.lock();
            let taken = {
                let mut s = STATE.lock();
                let r = s.readers.get_mut(&id).ok_or(EBADF as u64)?;
                // Taken back with the seat: end of file.
                if r.revoked {
                    return Ok(0);
                }
                if let Some(b) = r.batches.front() {
                    let prefix = usize::from(r.dropped.is_some()) * 32;
                    if count < prefix + b.bytes.len() {
                        return Err(EINVAL as u64);
                    }
                    let mut bytes = Vec::new();
                    let mut len = prefix;
                    let batch_count = r.batches.iter().take_while(|b| {
                        if b.bytes.len() > count - len { return false; }
                        len += b.bytes.len();
                        true
                    }).count();
                    bytes.try_reserve_exact(len).map_err(|_| ENOMEM as u64)?;
                    let mut batches = Vec::new();
                    batches.try_reserve_exact(batch_count).map_err(|_| ENOMEM as u64)?;
                    let dropped = r.dropped.take();
                    if let Some(e) = dropped {
                        encode(&e, &mut bytes);
                    }
                    for _ in 0..batch_count {
                        let b = r.batches.pop_front().unwrap();
                        bytes.extend_from_slice(&b.bytes);
                        batches.push(b);
                    }
                    Some((bytes, batches, dropped))
                } else {
                    None
                }
            };
            if let Some((bytes, batches, dropped)) = taken {
                let result = deliver(&bytes);
                let mut s = STATE.lock();
                let r = s.readers.get_mut(&id).ok_or(EBADF as u64)?;
                // A reader taken back during the copy has had its queue and count reset.
                if !r.revoked && result.is_ok() {
                    r.events -= batches.iter().map(|b| b.records.len()).sum::<usize>();
                    for batch in &batches {
                        for event in &batch.records {
                            crate::window::pipeline::record(2, event.device as u64, id, event.serial);
                        }
                    }
                } else if !r.revoked {
                    for b in batches.into_iter().rev() {
                        r.batches.push_front(b);
                    }
                    if dropped.is_some() {
                        r.dropped = dropped;
                    }
                }
                result?;
                crate::tty::times::SEAT.was_read();
                return Ok(bytes.len() as u64);
            }
            drop(gate);
            if nonblocking {
                return Err(EAGAIN as u64);
            }
            let Some(_) = self
                .wake
                .begin_wait(crate::task::thread::ThreadState::BlockedOnIO)
            else {
                return Err(ENOMEM as u64);
            };
            if let Some(error) = crate::syscall::check_signals_for_restartable_wait() {
                self.wake.leave();
                return Err(error as u64);
            }
            if self.poll_events() & 1 == 0 {
                crate::task::waitqueue::schedule_current_wait();
            }
            self.wake.leave();
        }
    }
    fn write(&self, bytes: &[u8], _append: bool) -> Result<u64, u64> {
        if self.reader.is_some() {
            return Err(EBADF as u64);
        }
        let caller = crate::window::Caller::current().map_err(|e| e as u64)?;
        if !caller.is_root() {
            return Err(EPERM as u64);
        }
        let mut slot = self.device.lock();
        match *slot {
            None => *slot = Some(self.create(bytes)?),
            Some(id) => self.inject(id, bytes)?,
        }
        self.wake.notify_all_deferred();
        Ok(bytes.len() as u64)
    }
}
impl Drop for InputFile {
    fn drop(&mut self) {
        if let Some(mut entry) = self.retirement.take() {
            entry.device = *self.device.get_mut();
            let mut pending = RETIRED_INPUT.lock();
            entry.next = pending.take();
            *pending = Some(entry);
        }
        wake_service();
    }
}

include!("stream_query.rs");

static RELEASE_WORK: WaitQueue = WaitQueue::new();
static SERVICE_GENERATION: AtomicU64 = AtomicU64::new(0);

/// Start before userspace memory accounting begins. The service is idle until
/// a descriptor's final close publishes releases, including closes under PM.
pub fn init() -> Result<(), &'static str> {
    crate::tracing::counter::register_counter(&super::hardware::INPUT_OOM_BATCHES)
        .ok_or("Failed to register input OOM batch counter")?;
    {
        let mut state = STATE.lock();
        state.ledger.try_reserve_exact(LEDGER_EVENTS)
            .map_err(|_| "Failed to reserve input ledger")?;
        // The release service can publish an outcome with a full ledger.
        state.derivations.0.try_reserve_exact(input_abi::READER_EVENTS + 1)
            .map_err(|_| "Failed to reserve input derivations")?;
    }
    crate::task::kthread::kthread_run(release_service, "input-releases")
        .map(|_| ())
        .map_err(|_| "Failed to start input release service")
}
fn release_service() {
    use crate::task::{thread::ThreadState, waitqueue::PrepareOutcome};
    use super::host::diagnostics::{INPUT, Site};
    #[cfg(target_arch = "x86_64")]
    super::host::diagnostics::INPUT_TID.store(
        crate::per_cpu::current_thread_id_lock_free().unwrap_or(0), Ordering::Relaxed);
    loop {
        let at = INPUT.enter(Site::Service);
        // A syscall-shaped pass that keeps its CPU except while it sleeps: a
        // `park::Braked` guard (E2.2, design §3.2).
        let braked = crate::task::park::Braked::new();
        let generation = SERVICE_GENERATION.load(Ordering::Acquire);
        retire_descriptors();
        at.at(Site::Hardware);
        while super::hardware::drain_one() {}
        at.at(Site::Service);
        while super::host::drain_one() {}
        loop {
            let console = {
                let mut s = STATE.lock();
                if !s.removal_ready() {
                    break;
                }
                let id = *s.removals.front().unwrap();
                let Ok(console) = s.remove_device(id) else { break };
                s.removals.pop_front();
                console
            };
            wake_readers();
            for e in console {
                crate::console::keys::key(
                    usize::MAX,
                    e.code,
                    e.value,
                    e.modifiers,
                    e.reserved,
                    crate::tty::InputSource::Other,
                );
            }
        }
        loop {
            let next = STATE.lock().releases.pop_front();
            let Some(release) = next else {
                break;
            };
            let (serial, index) = {
                let mut s = STATE.lock();
                let index = (1..=2 * input_abi::READER_EVENTS as u32 + 1)
                    .find(|index| s.derivations.get(&(release.source.serial, *index)).is_none())
                    .expect("bounded derived tables leave an unused index");
                let serial = s.next_derived;
                s.next_derived += 1;
                (serial, index)
            };
            let wake = {
                let mut reg = crate::window::REGISTRY.lock();
                reg.windows.get_mut(&release.window).map(|w| {
                    let mut event = crate::window::events::kernel_event(
                        if release.source.code >= key::BUTTON_LEFT {
                            breengel_abi::event_kind::POINTER_BUTTON
                        } else {
                            breengel_abi::event_kind::KEY_RELEASE
                        },
                    );
                    event.serial = serial;
                    if release.source.code >= key::BUTTON_LEFT {
                        event.button = release.source.code as u32;
                    } else {
                        event.keycode = release.source.code as u32;
                    }
                    let queued = w.ring.push(event);
                    (w.waits.events.clone(), queued)
                })
            };
            let delivered = wake.as_ref().is_some_and(|(_, queued)| *queued);
            {
                let mut s = STATE.lock();
                s.save_derivation(
                    (release.source.serial, index),
                    Disposition {
                        serial: release.source.serial,
                        window: release.window,
                        disposition: if delivered {
                            disposition::DELIVERED
                        } else {
                            disposition::LOST
                        },
                        reason: if delivered {
                            reason::NONE
                        } else if wake.is_some() {
                            reason::RING_FULL
                        } else {
                            reason::TARGET_GONE
                        },
                        derived: index,
                        reserved: 0,
                    },
                );
            }
            if let Some((queue, _)) = wake {
                queue.notify_all();
            }
        }
        // The serial IRQ only increments a generation. A bounded timed wait
        // services it even if its arrival races wait publication; no IRQ path
        // needs a waitqueue or scheduler lock. Ordinary boots remain event-driven.
        let host_deadline = super::host::armed().then(|| crate::window::events::now_ns().saturating_add(1_000_000));
        at.at(Site::ServiceWait);
        let outcome = RELEASE_WORK.begin_wait_if(ThreadState::BlockedOnIO, host_deadline, || {
            // IRQ wakes may interrupt a task holding STATE. Keep this predicate
            // lock-free; the generation detects work published since draining.
            SERVICE_GENERATION.load(Ordering::Acquire) == generation
        });
        match outcome {
            PrepareOutcome::Queued => {
                crate::task::waitqueue::schedule_current_wait();
                RELEASE_WORK.leave();
            }
            PrepareOutcome::Mismatch => {}
            PrepareOutcome::OutOfMemory => crate::task::scheduler::yield_current(),
            PrepareOutcome::PublishFailed => {
                panic!("Input release service could not publish its wait")
            }
        }
        drop(braked);
    }
}

/// The serial receive interrupt must not enter a waitqueue or scheduler lock.
pub(super) fn notify_host() {
    SERVICE_GENERATION.fetch_add(1, Ordering::Release);
}

pub fn wake_service() {
    SERVICE_GENERATION.fetch_add(1, Ordering::Release);
    RELEASE_WORK.notify_all_deferred();
}

/// IRQ-safe driver publication; the service drains the fixed-storage handoff.
pub use super::hardware::report as publish_hardware;

include!("stream_register.rs");

pub(super) fn drain_hardware(
    device: super::hardware::Device,
    events: &[super::hardware::Event],
    time_ns: u64,
    dropped: bool,
) -> Result<(), u64> {
    use super::host::diagnostics::{INPUT, Site};
    let at = INPUT.enter(Site::InputLock);
    let mut s = STATE.lock();
    let prefix = dropped.then_some(super::hardware::Event {
        kind: kind::SYN,
        code: syn::DROPPED,
        value: 0,
    });
    let mut records = Vec::new();
    records.try_reserve_exact(events.len() + usize::from(dropped)).map_err(|_| ENOMEM as u64)?;
    records.extend(prefix.iter().chain(events).map(|e| Record {
        event: Event {
            kind: e.kind,
            code: e.code,
            value: e.value,
            time_ns,
            ..Event::default()
        },
        payload: Vec::new(),
    }));
    at.at(Site::InputPublish);
    let console = s.publish(device.id, records)?;
    if let Some(keyboard) = device.keyboard {
        for e in prefix.iter().chain(events) {
            if e.kind == kind::SYN && e.code == syn::DROPPED {
                super::reset_keyboard(keyboard);
            }
            if e.kind == kind::KEY {
                super::observe_key(keyboard, e.code, e.value);
            }
        }
    }
    drop(s);
    at.at(Site::InputWake);
    wake_readers();
    deliver_hardware_console(device, console);
    Ok(())
}
fn deliver_hardware_console(device: super::hardware::Device, console: Vec<ConsoleKey>) {
    let Some(keyboard) = device.keyboard else {
        return;
    };
    for e in console {
        let sent = crate::console::keys::key(
            keyboard.index(),
            e.code,
            e.value,
            e.modifiers,
            e.reserved,
            keyboard.source(),
        );
        if matches!(keyboard, super::Device::UsbBootKeyboard(_)) {
            crate::drivers::hid_boot::console_delivery(sent);
        }
    }
}
pub(super) fn remove_hardware(device: super::hardware::Device) -> bool {
    let mut s = STATE.lock();
    let Ok(console) = s.remove_device(device.id) else { return false };
    drop(s);
    if let Some(keyboard) = device.keyboard {
        super::reset_keyboard(keyboard);
    }
    wake_readers();
    deliver_hardware_console(device, console);
    true
}
