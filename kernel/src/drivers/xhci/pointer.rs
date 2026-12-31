//! HID interrupt-IN pipes other than the boot keyboard's, configured from published
//! USB/HID/xHCI formats: those of pointers, and of the interfaces whose reports go to
//! programs (`drivers::hidraw`), or both. `raw` has the way out of the latter.
use super::{spec, Controller, Dma, Ring, Trb, NO_ROOM};
use crate::syscall::errno::ENOMEM;
use crate::drivers::hid_boot::{interface::PointerInterface, pointer::Layout, raw::Shape};
use crate::drivers::hidraw;
use alloc::sync::Arc;
use alloc::vec::Vec;
use spin::Mutex;

/// One attached pointer interface, as `/proc/xhci/pointers` lists it.
struct Attached {
    port: u8,
    slot: u8,
    interface: u8,
    endpoint: u8,
    axes: &'static str,
    descriptor: Vec<u8>,
    /// The interface's last reports from the device, oldest first, kept by
    /// measurement kernels for the replay control (`replay`).
    #[cfg(all(target_arch = "aarch64", feature = "usb_pointer_replay"))]
    recorded: alloc::collections::VecDeque<Vec<u8>>,
    #[cfg(all(target_arch = "aarch64", feature = "usb_pointer_replay"))]
    received: u64,
}

/// Reports kept per interface for replay.
#[cfg(all(target_arch = "aarch64", feature = "usb_pointer_replay"))]
const RECORDED: usize = 16;

/// Written by the xHCI worker at attach and detach; read by procfs.
static ATTACHED: Mutex<Vec<Attached>> = Mutex::new(Vec::new());

/// `/proc/xhci/pointers`: one line per attached pointer interface, with the
/// axis kinds its report descriptor declares and the descriptor in hex; in a
/// measurement kernel also `recorded=`, the device's last reports in hex,
/// oldest first, comma-separated.
pub fn describe(text: &mut impl core::fmt::Write) -> core::fmt::Result {
    for p in ATTACHED.lock().iter() {
        write!(
            text,
            "pointer port={} slot={} interface={} endpoint={:#x} axes={} descriptor=",
            p.port, p.slot, p.interface, p.endpoint, p.axes
        )?;
        for byte in &p.descriptor {
            write!(text, "{byte:02x}")?;
        }
        #[cfg(all(target_arch = "aarch64", feature = "usb_pointer_replay"))]
        {
            write!(text, " received={} recorded=", p.received)?;
            for (i, report) in p.recorded.iter().enumerate() {
                if i != 0 {
                    text.write_char(',')?;
                }
                for byte in report {
                    write!(text, "{byte:02x}")?;
                }
            }
        }
        text.write_char('\n')?;
    }
    Ok(())
}

/// What keeps an interface from being used.
enum Refused {
    /// The others of its device can be.
    Interface(&'static str),
    /// The device, or the controller with it, did not answer.
    Device(&'static str),
}

impl From<&'static str> for Refused {
    fn from(error: &'static str) -> Self {
        Self::Interface(error)
    }
}

/// The device on `port` is gone: its interfaces leave the list.
pub(super) fn detached(port: u8) {
    ATTACHED.lock().retain(|p| p.port != port);
}

pub(super) struct Pipe {
    pub(super) interface: Option<u8>,
    pub dci: u8,
    endpoint: u8,
    ring: Ring,
    buffer: Dma,
    request: u32,
    /// Bytes between the buffer's report slots (`spec::posted_stride`).
    stride: usize,
    posted: spec::Posted,
    layout: Option<Layout>,
    /// The programs' end of the interface, and the endpoint for what they send.
    pub(super) raw: Option<Arc<hidraw::Device>>,
    pub(super) out: Option<super::raw::Out>,
    input: Option<crate::input::hardware::Device>,
    buttons: u8,
    errors: u8,
}

impl Controller {
    pub(super) fn attach_pointers(&mut self, index: usize) -> Result<(), &'static str> {
        let (mut interfaces, mut full) = (Vec::new(), false);
        let read = crate::drivers::hid_boot::interface::pointers(&self.devices[index].config, &mut |p| {
            match interfaces.try_reserve(1) {
                Ok(()) => interfaces.push(p),
                Err(_) => full = true,
            }
        });
        if full {
            return Err(NO_ROOM);
        }
        let port = self.devices[index].port;
        if let Err(error) = read {
            log::warn!("[usb] port {port}: an interface is not used: {error}");
        }
        if self.devices[index].keyboard.is_none() {
            // Without an interface for us the device is there for programs.
            let own = interfaces.first().map(|interface| interface.configuration);
            let value = own.or(self.devices[index].config.get(5).copied()).filter(|value| *value != 0);
            if let Some(value) = value {
                if self.control(index, spec::set_configuration(value), &[])? != 1 {
                    return Err("SET_CONFIGURATION refused");
                }
                if let Some(info) = &mut self.devices[index].inventory {
                    info.active = value;
                }
            }
        }
        for interface in interfaces {
            let number = interface.interface;
            match self.configure_pointer(index, interface) {
                Ok(()) => {}
                Err(Refused::Interface(error)) if error != NO_ROOM => {
                    log::warn!("[usb] port {port}: interface {number} is not used: {error}");
                }
                // A command without an answer can leave the controller owning device.input.
                // Do not rewrite that shared DMA context for another interface.
                Err(Refused::Interface(error) | Refused::Device(error)) => return Err(error),
            }
        }
        Ok(())
    }

    fn configure_pointer(
        &mut self,
        index: usize,
        hid: PointerInterface,
    ) -> Result<(), Refused> {
        let dci = (hid.endpoint & 15) * 2 + 1;
        if self.devices[index].pointers.iter().any(|p| p.dci == dci) {
            return Ok(());
        }
        // Classify the report before configuring an interrupt endpoint. An
        // auxiliary HID interface must not leave an unpolled endpoint behind.
        let mut device = self.devices.remove(index);
        let setup = spec::setup(0x81, 6, 0x2200, hid.interface as u16, hid.report_length);
        let descriptor = self.read_descriptor(
            &mut device,
            &|_| setup,
            hid.report_length,
            hid.report_length,
        );
        self.devices.insert(index, device);
        // A STALL is an answer: the device's other interfaces go on.
        let descriptor = descriptor.map_err(|error| match error {
            super::REFUSED => Refused::Interface(error),
            error => Refused::Device(error),
        })?;
        let shape = Shape::of(&descriptor);
        let layout = match Layout::parse(&descriptor) {
            Ok(layout) => Some(layout),
            Err("HID descriptor has no pointer fields") => None,
            Err(_) if shape.is_for_programs(None) => None,
            Err(error) => return Err(error.into()),
        };
        let raw = shape.is_for_programs(layout.as_ref().map(Layout::axes));
        if layout.is_none() && !raw {
            return Ok(());
        }
        self.devices[index].pointers.try_reserve(1).map_err(|_| NO_ROOM)?;
        ATTACHED.lock().try_reserve(1).map_err(|_| NO_ROOM)?;
        let interval = spec::interrupt_interval(self.devices[index].speed, hid.interval)?;
        // A report longer than a packet comes in several, and ends its TD.
        let packet = usize::from(hid.max_packet);
        let request = if raw { shape.input.max(1).next_multiple_of(packet) } else { packet } as u32;
        let stride = spec::posted_stride(request, 4096)?;
        let ring = Ring::new(self.address64)?;
        let buffer = match Dma::new(4096, self.address64) {
            Ok(buffer) => buffer,
            Err(error) => {
                ring.memory.release();
                return Err(error.into());
            }
        };
        let burst = if self.devices[index].speed >= 480_000_000 {
            hid.extra_transactions
        } else {
            0
        };
        let out = if raw { self.out_endpoint(index, hid.interface) } else { None };
        let device = &self.devices[index];
        for at in (0..33 * self.contexts.stride).step_by(4) {
            device.input.put32(at, 0);
        }
        let out_dci = out.as_ref().map_or(0, |out| out.dci);
        // Bit 0 is the slot's, and without an endpoint for output it is set once more.
        device.input.put32(4, 1 | 1 << dci | 1 << out_dci);
        let slot_at = self.contexts.input(0);
        for i in 0..3 {
            device.input.put32(
                slot_at + i * 4,
                device.output.get32(self.contexts.output(0) + i * 4),
            );
        }
        let entries = (device.input.get32(slot_at) >> 27).max(dci as u32).max(out_dci as u32);
        device.input.put32(
            slot_at,
            (device.input.get32(slot_at) & !(31 << 27)) | entries << 27,
        );
        let ep_at = self.contexts.input(dci as usize);
        for (i, word) in
            spec::interrupt_in_context(interval, hid.max_packet, burst, ring.memory.phys)
                .iter()
                .enumerate()
        {
            device.input.put32(ep_at + i * 4, *word);
        }
        if let Some(out) = &out {
            let at = self.contexts.input(out.dci as usize);
            for (i, word) in out.context.iter().enumerate() {
                device.input.put32(at + i * 4, *word);
            }
        }
        let slot = device.slot;
        let port = device.port;
        let input = device.input.phys;
        self.devices[index].pointers.push(Pipe {
            interface: None,
            dci,
            endpoint: hid.endpoint,
            ring,
            buffer,
            request,
            stride,
            posted: spec::Posted::new(),
            layout,
            raw: None,
            out,
            input: None,
            buttons: 0,
            errors: 0,
        });
        // A timed-out command may still own the rings. They stay in the device
        // until teardown disables the slot before freeing DMA.
        if self.command_code(spec::configure_endpoint(input, slot)).map_err(Refused::Device)? != 1 {
            if let Some(pipe) = self.devices[index].pointers.pop() {
                pipe.release();
            }
            return Err("pointer Configure Endpoint refused".into());
        }
        let at = self.devices[index].pointers.len() - 1;
        if self.devices[index].pointers[at].layout.is_none() {
            if self.plug_pipe(index, at, &hid, &descriptor) == Err(ENOMEM) {
                return Err(NO_ROOM.into());
            }
            // Without a node nobody is to have its reports.
            if self.devices[index].pointers[at].raw.is_some() {
                self.queue_pointer(index, at);
            }
            return Ok(());
        }
        let pipe = &mut self.devices[index].pointers[at];
        let (mut capabilities, mut full) = (Vec::new(), false);
        pipe.layout
            .as_ref()
            .unwrap()
            .capabilities(&mut |kind, code, minimum, maximum| {
                if let Some(c) = capabilities
                    .iter_mut()
                    .find(|c: &&mut input_abi::Capability| c.kind == kind && c.code == code)
                {
                    c.minimum = c.minimum.min(minimum);
                    c.maximum = c.maximum.max(maximum);
                } else if capabilities.try_reserve(1).is_err() {
                    full = true;
                } else {
                    capabilities.push(input_abi::Capability {
                        kind,
                        code,
                        minimum,
                        maximum,
                    });
                }
            });
        if full {
            return Err(NO_ROOM.into());
        }
        // Without it nobody would hear of what the endpoint sends.
        pipe.input = Some(crate::input::stream::register_hardware(
            crate::input::hardware::Description {
                capabilities,
                keyboard: None,
            },
        ).map_err(|_| NO_ROOM)?);
        pipe.interface = Some(hid.interface);
        super::keyboard::register_pointer_replay();
        if raw && self.plug_pipe(index, at, &hid, &descriptor) == Err(ENOMEM) {
            return Err(NO_ROOM.into());
        }
        // Stay in Report protocol, including wheel/absolute axes and report IDs.
        // Boot mouse protocol's fixed three bytes cannot describe a tablet.
        self.queue_pointer(index, at);
        let axes = self.devices[index]
            .pointers
            .last()
            .and_then(|p| p.layout.as_ref())
            .map_or("none", Layout::axes);
        log::info!("[usb] HID pointer attached: port={port} slot={slot} interface={} endpoint={:#x} axes={axes} report-descriptor={} bytes", hid.interface, hid.endpoint, hid.report_length);
        ATTACHED.lock().push(Attached {
            port,
            slot,
            interface: hid.interface,
            endpoint: hid.endpoint,
            axes,
            descriptor,
            #[cfg(all(target_arch = "aarch64", feature = "usb_pointer_replay"))]
            recorded: alloc::collections::VecDeque::new(),
            #[cfg(all(target_arch = "aarch64", feature = "usb_pointer_replay"))]
            received: 0,
        });
        Ok(())
    }

    /// Give programs the interface of a pipe that is set up. Without a number for one more
    /// it has no node, and a pointer is one all the same.
    fn plug_pipe(
        &mut self, index: usize, at: usize, hid: &PointerInterface, descriptor: &[u8],
    ) -> Result<(), i32> {
        let raw = self.plug(index, hid, descriptor).inspect_err(|errno| log::warn!(
            "[usb] port {}: no /dev/hidraw node for interface {}: errno {errno}",
            self.devices[index].port, hid.interface
        ))?;
        self.devices[index].pointers[at].raw = Some(raw);
        Ok(())
    }

    /// An endpoint gives errors again and again. That of an interface that programs have
    /// is not used any more, and the device's others go on. Without another's the device
    /// is given up.
    fn give_up_pipe(&mut self, index: usize, pipe_index: usize, why: &str) {
        let device = &mut self.devices[index];
        let (slot, port) = (device.slot, device.port);
        let pipe = &mut device.pointers[pipe_index];
        if pipe.raw.is_none() {
            self.teardown(index, why);
            return;
        }
        log::warn!("[usb] port {port}: endpoint {:#x} is not used any more: {why}", pipe.endpoint);
        pipe.unregister();
        pipe.posted.abandon();
        let (dci, out_dci, endpoint) = (pipe.dci, pipe.out_dci(), pipe.endpoint);
        if pipe.layout.take().is_some() {
            pipe.buttons = 0;
            crate::input::pointer::release(port);
            ATTACHED.lock().retain(|p| p.port != port || p.endpoint != endpoint);
        }
        for dci in core::iter::once(dci).chain(out_dci) {
            // One that is halted already refuses.
            if let Err(error) = self.command_code(spec::stop_endpoint(slot, dci)) {
                log::warn!("[usb] slot {slot}: Stop Endpoint {dci}: {error}");
            }
        }
    }

    /// Post an interrupt-IN TD in each free report slot (`spec::POSTED_TDS`).
    fn queue_pointer(&mut self, index: usize, pipe_index: usize) {
        let device = &mut self.devices[index];
        let pipe = &mut device.pointers[pipe_index];
        if pipe.posted.first_free().is_none() {
            return;
        }
        while let Some(buffer_slot) = pipe.posted.first_free() {
            let at = pipe.buffer.phys + (buffer_slot * pipe.stride) as u64;
            let pointer = pipe.ring.push(spec::normal_in(at, pipe.request));
            pipe.posted.post(buffer_slot, pointer);
        }
        let (slot, dci) = (device.slot, pipe.dci);
        self.ring_doorbell(slot, dci as u32);
    }

    pub(super) fn dispatch_pointer(&mut self, event: Trb) -> bool {
        let dci = ((event.control >> 16) & 31) as u8;
        let Some((index, pipe_index)) = self.devices.iter().enumerate().find_map(|(i, d)| {
            if d.slot != event.slot() {
                return None;
            }
            d.pointers
                .iter()
                .position(|p| p.dci == dci && p.posted.slot(event.parameter & !15).is_some())
                .map(|p| (i, p))
        }) else {
            return false;
        };
        let pipe = &mut self.devices[index].pointers[pipe_index];
        let Some(buffer_slot) = pipe.posted.complete(event.parameter & !15) else {
            return true;
        };
        if matches!(event.code(), 1 | 13) && (event.status & 0xff_ffff) <= pipe.request {
            pipe.errors = 0;
            // Each pipe's page is divided among its posted report slots.
            let mut storage = [0; 4096 / spec::POSTED_TDS];
            let data = &mut storage[..(pipe.request - (event.status & 0xff_ffff)) as usize];
            pipe.buffer.read(buffer_slot * pipe.stride, data);
            #[cfg(all(target_arch = "aarch64", feature = "usb_pointer_replay"))]
            let replayed = self
                .replay_at
                .take_if(|(_, at)| *at == event.parameter & !15);
            #[cfg(all(target_arch = "aarch64", feature = "usb_pointer_replay"))]
            if replayed.is_none() {
                record(
                    self.devices[index].port,
                    self.devices[index].pointers[pipe_index].endpoint,
                    data,
                );
            }
            let pipe = &self.devices[index].pointers[pipe_index];
            if let Some(raw) = &pipe.raw {
                raw.received(data);
            }
            let delivered =
                if pipe.layout.is_some() { self.deliver_pointer(index, pipe_index, data) } else { Ok(false) };
            if let Err(error) = delivered {
                log::warn!("[hid] pointer report refused: {error}");
            }
            self.queue_pointer(index, pipe_index);
            #[cfg(all(target_arch = "aarch64", feature = "usb_pointer_replay"))]
            if let Some((seq, _)) = replayed {
                let armed = self.devices[index].pointers[pipe_index].posted.full();
                replay::answer(
                    seq,
                    delivered.map(|delivered| delivered as u64 | (armed as u64) << 1),
                );
            }
        } else if !matches!(event.code(), 26..=28) {
            pipe.errors += 1;
            if pipe.errors > 3 {
                self.give_up_pipe(index, pipe_index, "pointer interrupt-IN errors");
                return true;
            }
            let (slot, endpoint) = (
                self.devices[index].slot,
                self.devices[index].pointers[pipe_index].endpoint,
            );
            let recovered = self.reset_endpoint(slot, dci).and_then(|()| {
                if self.control(index, spec::clear_endpoint_halt(endpoint), &[])? != 1 {
                    return Err("pointer CLEAR_FEATURE refused");
                }
                let pipe = &mut self.devices[index].pointers[pipe_index];
                // The dequeue moves past the posted TDs, not only the failed one.
                pipe.posted.abandon();
                let next = pipe.ring.enqueue();
                self.set_dequeue(slot, dci, next)
            });
            if recovered.is_ok() {
                self.queue_pointer(index, pipe_index);
            } else {
                self.give_up_pipe(index, pipe_index, "pointer interrupt-IN recovery failed");
            }
        }
        true
    }

    /// A completed report's path to the input core: decode it with the
    /// interface's layout, merge the device's buttons across its interfaces,
    /// and report the motion. Returns whether the report carried pointer data.
    fn deliver_pointer(
        &mut self,
        index: usize,
        pipe_index: usize,
        data: &[u8],
    ) -> Result<bool, &'static str> {
        let pipe = &self.devices[index].pointers[pipe_index];
        let Some(mut motion) = pipe
            .layout
            .as_ref()
            .ok_or("pointer has no report layout")?
            .decode(data)?
        else {
            return Ok(false);
        };
        // Stream the interface's own buttons; merge interfaces only for the legacy snapshot.
        use crate::input::hardware::Event;
        let mut events = [Event::default(); 2 + 8 + 1 + 1];
        let mut count = 0;
        let mut push = |event| {
            events[count] = event;
            count += 1;
        };
        for (code, axis) in [
            (input_abi::axis::X, motion.x),
            (input_abi::axis::Y, motion.y),
        ] {
            if let Some(axis) = axis {
                push(Event {
                    kind: if axis.relative {
                        input_abi::kind::REL
                    } else {
                        input_abi::kind::ABS
                    },
                    code,
                    value: axis.value,
                });
            }
        }
        if let Some(buttons) = motion.buttons {
            let changed = buttons ^ pipe.buttons as u32;
            for bit in 0..8 {
                if changed & (1 << bit) != 0 {
                    push(Event {
                        kind: input_abi::kind::KEY,
                        code: 0x110 + bit,
                        value: i32::from(buttons & (1 << bit) != 0),
                    });
                }
            }
        }
        if motion.wheel != 0 {
            push(Event {
                kind: input_abi::kind::REL,
                code: input_abi::axis::WHEEL,
                value: motion.wheel,
            });
        }
        if let Some(input) = pipe.input {
            crate::input::stream::publish_hardware(input, &events[..count + 1], false);
        }
        if let Some(buttons) = motion.buttons {
            self.devices[index].pointers[pipe_index].buttons = buttons as u8;
            motion.buttons = Some(
                self.devices[index]
                    .pointers
                    .iter()
                    .fold(0u32, |held, pipe| held | pipe.buttons as u32),
            );
        }
        crate::input::pointer::report(self.devices[index].port, motion);
        Ok(true)
    }

    /// Replay one report on the pointer interface whose interrupt-IN endpoint
    /// is `endpoint` on root port `port`, through the path a device's report
    /// takes: a Transfer Event for a posted TD, the report read from that TD's
    /// buffer, decoded, and the pipe's TDs posted again. The endpoint is stopped
    /// first (4.6.9), so the controller has given its TDs back; the oldest TD it
    /// did not complete takes the report, and the endpoint's dequeue moves past
    /// it (4.6.10). Return the Transfer Event for the production dispatcher;
    /// the suite consumes it synchronously and the measurement ioctl queues it.
    pub(super) fn replay_pointer_report(
        &mut self,
        port: u8,
        endpoint: u8,
        data: &[u8],
    ) -> Result<(usize, usize, Trb), &'static str> {
        let (index, pipe_index) = self
            .devices
            .iter()
            .enumerate()
            .find_map(|(index, device)| {
                (device.port == port)
                    .then(|| device.pointers.iter().position(|p| p.endpoint == endpoint))
                    .flatten()
                    .map(|pipe_index| (index, pipe_index))
            })
            .ok_or("no attached pointer interface on that port and endpoint")?;
        let (slot, dci, request) = {
            let pipe = &self.devices[index].pointers[pipe_index];
            (self.devices[index].slot, pipe.dci, pipe.request)
        };
        if data.is_empty() || data.len() > request as usize {
            return Err("replayed report does not fit the endpoint's request");
        }
        match self.command_code(spec::stop_endpoint(slot, dci))? {
            1 | 19 => {}
            _ => return Err("Stop Endpoint refused"),
        }
        // The TD the controller was working on reports Stopped (26-28); it
        // goes back to software with the others. Completions it posted before
        // stopping stay queued for `dispatch`.
        self.completions.retain(|e| {
            !(e.kind() == 32
                && e.slot() == slot
                && (e.control >> 16) & 31 == dci as u32
                && matches!(e.code(), 26..=28))
        });
        let pipe = &mut self.devices[index].pointers[pipe_index];
        let events = self.completions.iter()
            .filter(|e| e.kind() == 32 && e.slot() == slot && (e.control >> 16) & 31 == dci as u32);
        let completed = spec::completed_slots(&pipe.posted, events);
        let ring = pipe.ring.memory.phys;
        // The oldest TD still posted and uncompleted is at the dequeue pointer;
        // moving the dequeue past it keeps the TDs behind it posted.
        let (buffer_slot, at) = pipe
            .posted
            .oldest_uncompleted(&completed, ring, pipe.ring.enqueue())
            .ok_or("no posted TD to replay into")?;
        for (i, byte) in data.iter().enumerate() {
            pipe.buffer.put8(buffer_slot * pipe.stride + i, *byte);
        }
        let index_of = ((at - ring) / 16) as usize;
        let cycle = pipe.ring.memory.get32(index_of * 16 + 12) & 1 != 0;
        let next = spec::ring_next(ring, index_of, cycle);
        self.set_dequeue(slot, dci, next)?;
        let residual = request - data.len() as u32;
        let code = if residual == 0 { 1u32 } else { 13 };
        Ok((index, pipe_index, Trb::new(
            32, at, code << 24 | residual,
            (slot as u32) << 24 | (dci as u32) << 16,
        )))
    }
    /// Encode the bound absolute layout, then consume its own posted TDs.
    pub(super) fn replay_pointer(&mut self, x: i32, y: i32, suppress: bool) -> Result<crate::input::control::Receipt, u64> {
        use crate::syscall::errno::{ENODEV, EINVAL, EIO};
        let (width, height) = crate::input::pointer::screen().ok_or(ENODEV as u64)?;
        let (index, pipe_index, reports) = self.devices.iter().enumerate().find_map(|(i, d)| {
            d.pointers.iter().enumerate().find_map(|(p, pipe)| {
                pipe.layout.as_ref()?.replay_reports(x, y, width, height).ok().map(|r| (i, p, r))
            })
        }).ok_or(ENODEV as u64)?;
        let port = self.devices[index].port;
        let pipe = &self.devices[index].pointers[pipe_index];
        let endpoint = pipe.endpoint;
        let input = pipe.input.ok_or(ENODEV as u64)?;
        if reports.iter().any(|r| r.len() > pipe.request as usize) { return Err(EINVAL as u64); }
        let scope = crate::test_control::InputReplay::begin(input.id, suppress)?;
        for report in reports {
            let (_, _, event) = self.replay_pointer_report(port, endpoint, &report).map_err(|_| EIO as u64)?;
            if !self.dispatch_pointer(event) { return Err(EIO as u64); }
        }
        let pipe = &self.devices[index].pointers[pipe_index];
        Ok(crate::input::control::Receipt {
            calls: scope.calls(),
            posted: (spec::POSTED_TDS - pipe.posted.free().count()) as u32,
            ring: spec::POSTED_TDS as u32,
        })
    }

}

/// Keep a report the device sent, for replay (measurement kernels only).
#[cfg(all(target_arch = "aarch64", feature = "usb_pointer_replay"))]
fn record(port: u8, endpoint: u8, data: &[u8]) {
    if let Some(p) = ATTACHED
        .lock()
        .iter_mut()
        .find(|p| p.port == port && p.endpoint == endpoint)
    {
        p.received += 1;
        let mut report = Vec::new();
        if report.try_reserve_exact(data.len()).is_err() {
            return;
        }
        if p.recorded.len() == RECORDED {
            p.recorded.pop_front();
        } else if p.recorded.try_reserve(1).is_err() {
            return;
        }
        report.extend_from_slice(data);
        p.recorded.push_back(report);
    }
}

impl Pipe {
    /// What drives its interface, and which that is.
    pub(super) fn driver(&self) -> Option<(u8, &'static str)> {
        let pointer = self.interface.map(|interface| (interface, "pointer"));
        pointer.or(self.raw.as_ref().map(|raw| (raw.about.interface, "hidraw")))
    }

    /// Whether the event is a report that `dispatch_pointer` takes without an error.
    pub(super) fn takes(&self, dci: u8, event: &Trb) -> bool {
        self.dci == dci
            && self.posted.slot(event.parameter & !15).is_some()
            && (event.status & 0xff_ffff) <= self.request
    }

    pub(super) fn out_dci(&self) -> Option<u8> {
        self.out.as_ref().map(|out| out.dci)
    }

    pub(super) fn unregister(&mut self) {
        if let Some(raw) = self.raw.take() {
            raw.pull_out();
        }
        let line = self.out.as_mut().map(|out| &mut out.line);
        if let Some((_, sent)) = line.and_then(|line| line.ended(line.trbs()?[0])) {
            sent.finish(Err(crate::syscall::errno::ENODEV));
        }
        if let Some(input) = self.input.take() {
            crate::input::hardware::unregister(input);
        }
    }

    pub(super) fn release(self) -> usize {
        self.ring.memory.release() + self.buffer.release() + self.out.map_or(0, super::raw::Out::release)
    }
}

/// The pointer measurement's test control for an axis kind the target's host
/// cannot send (Parallels' absolute interface, VMware's relative one):
/// `ioctl(fd, POINTER_REPLAY, &ReplayRequest)` hands one report, normally one
/// the device sent earlier (`recorded=` in `/proc/xhci/pointers`), to the xHCI
/// worker, which completes a posted TD with it (`Controller::replay_pointer`).
/// Built only with the `usb_pointer_replay` feature (kernel/Cargo.toml), which
/// release builds leave off.
/// One caller at a time: a second request replaces an unanswered first.
#[cfg(all(target_arch = "aarch64", feature = "usb_pointer_replay"))]
pub mod replay {
    use super::super::{request, REPLAY};
    use crate::syscall::{errno, userptr, SyscallResult};
    use alloc::vec::Vec;
    use core::sync::atomic::{AtomicU64, Ordering};
    use spin::Mutex;

    pub const POINTER_REPLAY: u64 = 0xB813_0006;
    const REPORT_MAX: usize = 64;

    /// The ioctl argument: the interface's root port and interrupt-IN endpoint
    /// address (as `/proc/xhci/pointers` lists them) and one report.
    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct ReplayRequest {
        port: u32,
        endpoint: u32,
        len: u32,
        report: [u8; REPORT_MAX],
    }

    /// The pending request, taken by the worker: sequence, port, endpoint, report.
    pub(in super::super) static PENDING: Mutex<Option<(u64, u8, u8, Vec<u8>)>> = Mutex::new(None);
    static ASKED: AtomicU64 = AtomicU64::new(0);
    static DONE: AtomicU64 = AtomicU64::new(0);
    /// The last answer: bits 0-1 the worker's result, bit 2 refused.
    static ANSWER: AtomicU64 = AtomicU64::new(0);

    pub fn ioctl(arg: u64) -> SyscallResult {
        let asked = match userptr::copy_from_user(arg as *const ReplayRequest) {
            Ok(asked) => asked,
            Err(error) => return SyscallResult::Err(error),
        };
        if asked.len == 0
            || asked.len as usize > REPORT_MAX
            || asked.port > 255
            || asked.endpoint > 255
        {
            return SyscallResult::Err(errno::EINVAL as u64);
        }
        let mut report = Vec::new();
        if report.try_reserve_exact(asked.len as usize).is_err() {
            return SyscallResult::Err(errno::ENOMEM as u64);
        }
        report.extend_from_slice(&asked.report[..asked.len as usize]);
        let seq = ASKED.fetch_add(1, Ordering::AcqRel) + 1;
        *PENDING.lock() = Some((seq, asked.port as u8, asked.endpoint as u8, report));
        request(&REPLAY);
        let (s, ns) = crate::time::get_monotonic_time_ns();
        let end = s * 1_000_000_000 + ns + 1_000_000_000;
        while DONE.load(Ordering::Acquire) < seq {
            let (s, ns) = crate::time::get_monotonic_time_ns();
            if s * 1_000_000_000 + ns >= end {
                return SyscallResult::Err(errno::ETIMEDOUT as u64);
            }
            crate::task::scheduler::yield_current();
        }
        match ANSWER.load(Ordering::Acquire) {
            answer if answer & 4 != 0 => SyscallResult::Err(errno::ENODEV as u64),
            answer => SyscallResult::Ok(answer),
        }
    }

    /// The worker's answer to request `seq`.
    pub(in super::super) fn answer(seq: u64, result: Result<u64, &'static str>) {
        if let Err(error) = result {
            log::warn!("[usb] pointer replay refused: {error}");
        }
        ANSWER.store(result.unwrap_or(4), Ordering::Release);
        DONE.store(seq, Ordering::Release);
    }
}
