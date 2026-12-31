//! The transfers that programs ask of a USB device (`drivers::usbfs`): control transfers on
//! EP0, and bulk and interrupt transfers by the endpoints of the interfaces that the kernel
//! does not drive.
//!
//! Source authority: xHCI 1.2, 4.6.6 (Configure Endpoint), 4.6.8 to 4.6.10 (Reset Endpoint,
//! Stop Endpoint, and Set TR Dequeue Pointer), 4.10.1 and 4.10.2 (short packets and errors),
//! 4.11.2 (the stages of a control transfer), and 6.2.3 (the Endpoint Context); USB 2.0, 5.8.3
//! (a transfer that ends with a packet of no bytes) and 9.4.1 (Clear Feature).
//!
//! The worker starts a transfer and goes on with what else there is: its end is an event
//! like another. Each endpoint has one at a time. The data goes through a buffer of the
//! driver's, so a device that is late, or that the controller has not given up yet, never
//! writes to memory that a program has.
use super::{now, spec, Controller, Dma, Ring, Trb, PATIENCE, PROGRAMS, SLOW};
use crate::drivers::usb_config::{Endpoint, Kind};
use crate::drivers::usbfs::{self, cut_errno, Cut, End, Request, Work, LONGEST};
use crate::syscall::errno::{EIO, ENOMEM, ENOSPC, EOVERFLOW, EPIPE, EPROTO};
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{fence, Ordering};

/// What the worker begins for one device before it looks at the others again.
const MOST: usize = 64;

/// A device's programs' side.
#[derive(Default)]
pub(super) struct Programs {
    pub(super) desk: Option<Arc<usbfs::Device>>,
    pipes: Vec<Pipe>,
    asked: Option<Asked>,
    /// EP0 was not given back by the controller, and is no program's any more.
    lost: bool,
}

/// An endpoint that a program has used, or that of a hub (`hub`).
pub(super) struct Pipe {
    pub(super) endpoint: Endpoint,
    ring: Ring,
    buffer: Dma,
    /// Where in the buffer the data is, all of it on one side of a 64 KiB boundary (6.4.1).
    at: usize,
    td: Option<Td>,
    halt: Halt,
    /// The controller has not given it back.
    lost: bool,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Halt {
    #[default]
    No,
    /// The device has halted the endpoint, and refuses until a program clears that.
    Refused,
    /// After an error the device and the controller may not agree on what comes next, so
    /// the halt is cleared in both before the next transfer.
    Error,
}

pub(super) struct Td {
    /// The TRB that has the data, and the one whose end is the transfer's.
    trbs: [u64; 2],
    length: usize,
    data: Vec<u8>,
}

/// A control transfer.
struct Asked {
    /// What it is for: the endpoint whose halt it clears, or 0.
    endpoint: u8,
    trbs: [u64; 3],
    reads: bool,
    data: Vec<u8>,
    /// The bytes that go or come: fewer after a short packet.
    actual: usize,
}

impl Programs {
    pub(super) fn dcis(&self) -> impl Iterator<Item = u8> + '_ {
        self.pipes.iter().map(|pipe| pipe.endpoint.dci())
    }

    /// Whether the TRB is one of a transfer's, by another endpoint than EP0.
    pub(super) fn has(&self, dci: u8, trb: u64) -> bool {
        self.pipes.iter().any(|pipe| pipe.endpoint.dci() == dci && pipe.has(trb))
    }

    /// Whether EP0 has a program's transfer.
    pub(super) fn has_ep0(&self) -> bool {
        self.asked.is_some()
    }

    /// The device is gone, and all that was asked of it ends.
    pub(super) fn pull_out(&mut self) {
        if let Some(desk) = self.desk.take() {
            desk.pull_out();
        }
    }

    /// Have the memory of a pipe that the controller did not give back. Without room for
    /// it here it stays with the controller for good.
    pub(super) fn keep(&mut self, pipe: Pipe) {
        if self.pipes.try_reserve(1).is_ok() {
            self.pipes.push(Pipe { lost: true, ..pipe });
        }
    }

    /// Return the memory, once the controller has given the slot back.
    pub(super) fn release(self) -> usize {
        release(self.pipes)
    }
}

fn release(pipes: Vec<Pipe>) -> usize {
    pipes.into_iter().map(Pipe::release).sum()
}

impl Pipe {
    pub(super) fn new(endpoint: Endpoint, address64: bool) -> Result<Self, &'static str> {
        let ring = Ring::new(address64)?;
        let buffer = match Dma::new(2 * LONGEST, address64) {
            Ok(buffer) => buffer,
            Err(error) => {
                ring.memory.release();
                return Err(error);
            }
        };
        let before = 0x1_0000 - (buffer.phys & 0xffff) as usize;
        let at = if before >= LONGEST { 0 } else { before };
        Ok(Self { endpoint, ring, buffer, at, td: None, halt: Halt::No, lost: false })
    }

    pub(super) fn release(self) -> usize {
        self.ring.memory.release() + self.buffer.release()
    }

    fn context(&self, speed: u64) -> Result<[u32; 5], &'static str> {
        let Endpoint { packet, extra, interval, .. } = self.endpoint;
        let ring = self.ring.memory.phys;
        let mut context = match (self.endpoint.kind, self.endpoint.is_in()) {
            (Kind::Bulk, reads) => spec::bulk_context(reads, packet, ring),
            (Kind::Interrupt, true) => {
                spec::interrupt_in_context(spec::interrupt_interval(speed, interval)?, packet, extra, ring)
            }
            (Kind::Interrupt, false) => {
                spec::interrupt_out_context(spec::interrupt_interval(speed, interval)?, packet, extra, ring)
            }
        };
        // It begins where its next TRB goes.
        let (next, cycle) = self.ring.enqueue();
        (context[2], context[3]) = (next as u32 | u32::from(cycle), (next >> 32) as u32);
        Ok(context)
    }

    /// Whether the TRB is one of its transfer's.
    pub(super) fn has(&self, trb: u64) -> bool {
        self.td.as_ref().is_some_and(|td| td.trbs.contains(&trb))
    }

    pub(super) fn is_busy(&self) -> bool {
        self.td.is_some()
    }

    /// Queue `data`, which for an endpoint that receives is empty and has room for `length`
    /// bytes.
    pub(super) fn begin(&mut self, mut data: Vec<u8>, length: usize, zero: bool) {
        let at = self.buffer.phys + self.at as u64;
        let bytes = length as u32;
        let trbs = if self.endpoint.is_in() {
            [self.ring.push(spec::normal_in(at, bytes)); 2]
        } else {
            self.buffer.write(self.at, &data);
            data = Vec::new();
            if zero && length != 0 && length % usize::from(self.endpoint.packet) == 0 {
                // Only an error of the first TD says something.
                [self.ring.push(Trb::new(1, at, bytes, 0)), self.ring.push(spec::normal_out(at, 0))]
            } else {
                [self.ring.push(spec::normal_out(at, bytes)); 2]
            }
        };
        self.td = Some(Td { trbs, length, data });
    }

    /// The transfer is over, and `count` says how many bytes went or came. Returns those
    /// that came, and the count.
    pub(super) fn take(&mut self, count: impl FnOnce(&Td) -> usize) -> (Vec<u8>, usize) {
        let Some(td) = self.td.take() else { return (Vec::new(), 0) };
        let actual = count(&td).min(td.length);
        let mut data = td.data;
        if self.endpoint.is_in() {
            data.resize(actual, 0);
            self.buffer.read(self.at, &mut data);
        }
        (data, actual)
    }
}

pub(super) fn is_its(event: &Trb, slot: u8, dci: u8) -> bool {
    event.kind() == 32 && event.slot() == slot && (event.control >> 16) & 31 == u32::from(dci)
}

/// The errno of a transfer with this completion code (table 6-90).
fn errno_of(code: u8) -> i32 {
    match code {
        1 | 13 => 0,
        3 => EOVERFLOW,
        6 => EPIPE,
        4 | 36 => EPROTO,
        _ => EIO,
    }
}

impl Controller {
    /// End the programs' transfers that are done, before `dispatch` does.
    pub(super) fn end_programs(&mut self) {
        let mut at = 0;
        while let Some(event) = self.completions.remove(at) {
            if self.program_event(event) {
                // What it asked of the controller can have changed the list.
                at = 0;
            } else {
                self.completions.insert(at, event);
                at += 1;
            }
        }
    }

    /// Take back what programs do not wait for any more, and begin what waits.
    pub(super) fn serve_programs(&mut self) {
        // A request of this one's own does not begin it again.
        let nested = core::mem::replace(&mut self.looking, true);
        self.serve_all_programs(nested);
        self.looking = nested;
    }

    /// One device's turn is over after a request that took long, and `once` with it all.
    fn serve_all_programs(&mut self, once: bool) {
        for index in 0..self.devices.len() {
            let Some(desk) = self.devices[index].programs.desk.clone() else { continue };
            desk.cut_waiting(now());
            while let Some((address, cut)) = desk.cut_running(now()) {
                self.take_back_program(index, &desk, address, cut);
            }
            let mut begun = 0;
            loop {
                let device = &self.devices[index];
                let ep0 = !device.programs.has_ep0() && device.line.due().is_none();
                let Some(request) = desk.next(ep0) else { break };
                let began = now();
                if let Err(errno) = self.begin_program(index, &desk, &request) {
                    end(&desk, request.endpoint(), Vec::new(), End { errno, actual: 0 });
                    if matches!(request.work, Work::Pipe { .. }) {
                        // The endpoint cannot be used, so nothing waits for it one by one.
                        desk.end_waiting(request.endpoint(), errno);
                    }
                }
                let was_slow = now().saturating_sub(began) >= SLOW;
                begun += 1;
                if begun == MOST || was_slow {
                    PROGRAMS.store(true, Ordering::SeqCst);
                    if was_slow && once {
                        return;
                    }
                    break;
                }
            }
            desk.settle();
        }
    }

    /// When the first of the programs' transfers is to be taken back.
    pub(super) fn programs_due(&self) -> Option<u64> {
        self.devices.iter().filter_map(|device| device.programs.desk.as_ref()?.due()).min()
    }

    fn begin_program(&mut self, index: usize, desk: &usbfs::Device, request: &Request) -> Result<(), i32> {
        match request.work {
            Work::Control(setup) => self.ask(index, 0, u64::from_le_bytes(setup), request),
            Work::ClearHalt(endpoint) => {
                self.ask(index, endpoint.address, spec::clear_endpoint_halt(endpoint.address), request)
            }
            Work::Pipe { endpoint, zero } => {
                self.open_pipes(index, desk, endpoint.interface)?;
                self.restart(index, &endpoint)?;
                let device = &mut self.devices[index];
                let slot = device.slot;
                let mut pipes = device.programs.pipes.iter_mut();
                let pipe = pipes.find(|pipe| pipe.endpoint == endpoint).ok_or(EIO)?;
                if pipe.lost {
                    return Err(EIO);
                }
                pipe.begin(request.take_data(), request.length, zero);
                self.ring_doorbell(slot, u32::from(endpoint.dci()));
                Ok(())
            }
        }
    }

    /// Make an endpoint that had an error ready for the next transfer. One that the
    /// device has halted refuses that transfer again.
    fn restart(&mut self, index: usize, endpoint: &Endpoint) -> Result<(), i32> {
        let mut pipes = self.devices[index].programs.pipes.iter();
        match pipes.find(|pipe| pipe.endpoint == *endpoint).map_or(Halt::No, |pipe| pipe.halt) {
            Halt::No => Ok(()),
            Halt::Refused => self.unhalt(index, endpoint.address),
            Halt::Error => {
                if endpoint.kind == Kind::Bulk {
                    let device = &self.devices[index];
                    self.clear_translator(device.tt, device.address, endpoint.dci());
                }
                match self.within(PATIENCE, |own| own.control(index, spec::clear_endpoint_halt(endpoint.address), &[])) {
                    Ok(1) => self.unhalt(index, endpoint.address),
                    _ => Err(EPROTO),
                }
            }
        }
    }

    /// Take back what EP0 has. If the controller does not give it back, the programs'
    /// requests do not go there any more.
    fn programs_lose_ep0(&mut self, index: usize) {
        if let Err(error) = self.with_device(index, Self::cancel_ep0) {
            log::warn!("[usb] slot {}: EP0 was not taken back: {error}", self.devices[index].slot);
            self.devices[index].programs.lost = true;
        }
    }

    /// Begin a control transfer. Without a data stage the status comes from the device,
    /// and else from the side that the data goes to (USB 2.0, 8.5.3).
    fn ask(&mut self, index: usize, endpoint: u8, setup: u64, request: &Request) -> Result<(), i32> {
        let device = &mut self.devices[index];
        if device.programs.lost {
            return Err(EIO);
        }
        let (mut data, length) = (request.take_data(), request.length);
        let reads = request.is_in() && length != 0 && endpoint == 0;
        let (at, bytes) = (device.data.phys, length as u32);
        let ep0 = &mut device.ep0;
        let trbs = if length == 0 {
            [ep0.push(spec::setup_no_data(setup)), 0, ep0.push(spec::status_in())]
        } else if reads {
            [ep0.push(spec::setup_data_in(setup)), ep0.push(spec::data_in(at, bytes)), ep0.push(spec::status_out())]
        } else {
            device.data.write(0, &data);
            data = Vec::new();
            [ep0.push(spec::setup_data_out(setup)), ep0.push(spec::data_out(at, bytes)), ep0.push(spec::status_in())]
        };
        device.programs.asked = Some(Asked { endpoint, trbs, reads, data, actual: length });
        let slot = device.slot;
        self.ring_doorbell(slot, 1);
        Ok(())
    }

    /// Give the controller the endpoints of an interface that a program uses for the
    /// first time.
    fn open_pipes(&mut self, index: usize, desk: &usbfs::Device, interface: u8) -> Result<(), i32> {
        let device = &self.devices[index];
        // A device can name an endpoint twice, and the kernel's drivers have theirs.
        let kernels = |dci| {
            device.keyboard.as_ref().is_some_and(|pipe| pipe.dci == dci)
                || device.pointers.iter().any(|pipe| pipe.dci == dci || pipe.out_dci() == Some(dci))
                || device.hub.as_ref().is_some_and(|hub| hub.pipe.endpoint.dci() == dci)
        };
        let missing = |endpoint: &&Endpoint| {
            endpoint.interface == interface
                && !device.programs.pipes.iter().any(|pipe| pipe.endpoint == **endpoint)
                && !kernels(endpoint.dci())
        };
        let mut new: Vec<Pipe> = Vec::new();
        let mut made = Ok(());
        for endpoint in desk.endpoints().iter().filter(missing) {
            made = new.try_reserve(1).map_err(|_| ENOMEM).and_then(|()| {
                new.push(Pipe::new(*endpoint, self.address64).map_err(|_| ENOMEM)?);
                Ok(())
            });
            if made.is_err() {
                break;
            }
        }
        // The list has room for them before the controller has them.
        made = made.and_then(|()| self.devices[index].programs.pipes.try_reserve(new.len()).map_err(|_| ENOMEM));
        if made.is_err() || new.is_empty() {
            release(new);
            return made;
        }
        let configured = self.configure_pipes(index, &new, 0, [0; 3]);
        let refused = match configured {
            Ok(1) => None,
            // Not enough of something in the controller, or no room on the bus.
            Ok(7) => Some(ENOMEM),
            Ok(8) => Some(ENOSPC),
            Ok(_) => Some(EIO),
            // Unanswered: they stay with the controller.
            Err(_) => {
                new.iter_mut().for_each(|pipe| pipe.lost = true);
                None
            }
        };
        if let Some(errno) = refused {
            log::warn!("[usb] slot {}: Configure Endpoint code={configured:?}", self.devices[index].slot);
            release(new);
            return Err(errno);
        }
        self.devices[index].programs.pipes.append(&mut new);
        Ok(())
    }

    /// Configure Endpoint for `pipes`, after dropping the endpoints that `drop` has as
    /// flags. `slot` is what the Slot Context gets besides. Returns the completion code.
    pub(super) fn configure_pipes(
        &mut self, index: usize, pipes: &[Pipe], drop: u32, slot: [u32; 3],
    ) -> Result<u8, &'static str> {
        let device = &self.devices[index];
        let mut contexts = [[0; 5]; 30];
        for (pipe, context) in pipes.iter().zip(&mut contexts) {
            *context = pipe.context(device.speed)?;
        }
        let input = &device.input;
        for at in (0..33 * self.contexts.stride).step_by(4) {
            input.put32(at, 0);
        }
        input.put32(0, drop);
        input.put32(4, pipes.iter().fold(1, |flags, pipe| flags | 1 << pipe.endpoint.dci()));
        let slot_at = self.contexts.input(0);
        for (word, more) in slot.iter().enumerate() {
            input.put32(slot_at + word * 4, device.output.get32(self.contexts.output(0) + word * 4) | more);
        }
        let own = input.get32(slot_at);
        let entries = pipes.iter().fold(own >> 27, |most, pipe| most.max(u32::from(pipe.endpoint.dci())));
        input.put32(slot_at, own & !(31 << 27) | entries << 27);
        for (pipe, context) in pipes.iter().zip(&contexts) {
            let at = self.contexts.input(usize::from(pipe.endpoint.dci()));
            context.iter().enumerate().for_each(|(i, word)| input.put32(at + i * 4, *word));
        }
        fence(Ordering::Release);
        let command = spec::configure_endpoint(input.phys, device.slot);
        self.command_code(command)
    }

    /// A Transfer Event of a program's transfer. False when it is another's.
    pub(super) fn program_event(&mut self, event: Trb) -> bool {
        let trb = event.parameter & !15;
        let dci = ((event.control >> 16) & 31) as u8;
        let Some(index) = self.devices.iter().position(|device| device.slot == event.slot()) else { return false };
        let programs = &mut self.devices[index].programs;
        let Some(desk) = programs.desk.clone() else { return false };
        if dci == 1 {
            let Some(asked) = programs.asked.as_mut().filter(|asked| asked.trbs.contains(&trb)) else { return false };
            if event.code() == 13 && trb == asked.trbs[1] {
                // The status stage follows (4.10.1.1).
                asked.actual = asked.actual.saturating_sub((event.status & 0xff_ffff) as usize);
                return true;
            }
            self.control_ended(index, &desk, event.code());
            return true;
        }
        let Some(at) = programs.pipes.iter().position(|pipe| pipe.endpoint.dci() == dci && pipe.has(trb)) else {
            return false;
        };
        let pipe = &mut programs.pipes[at];
        let (data, actual) = pipe.take(|td| sent(td, &event));
        let errno = errno_of(event.code());
        pipe.halt = match event.code() {
            6 => Halt::Refused,
            code if spec::halts_endpoint(code) => Halt::Error,
            _ => Halt::No,
        };
        pipe.lost |= errno == EIO;
        end(&desk, pipe.endpoint.address, data, End { errno, actual });
        true
    }

    /// The control transfer on EP0 has ended with `code`.
    fn control_ended(&mut self, index: usize, desk: &usbfs::Device, code: u8) {
        let Some(Asked { endpoint, reads, mut data, actual, .. }) = self.devices[index].programs.asked.take() else {
            return;
        };
        let mut errno = errno_of(code);
        if spec::halts_endpoint(code) {
            if let Err(error) = self.with_device(index, Self::recover_ep0) {
                log::warn!("[usb] slot {}: EP0 did not recover: {error}", self.devices[index].slot);
                self.devices[index].programs.lost = true;
            }
        }
        if endpoint != 0 && errno == 0 {
            errno = self.unhalt(index, endpoint).err().unwrap_or(0);
        }
        let actual = if errno == 0 { actual } else { 0 };
        if reads {
            // It has room for the length of the data stage, which is no less.
            data.resize(actual, 0);
            self.devices[index].data.read(0, &mut data);
        }
        end(desk, endpoint, data, End { errno, actual });
    }

    /// The device has cleared the halt of an idle endpoint and begins with DATA0 again, and so
    /// does the controller: the endpoint is dropped and added in one command, which 4.6.8
    /// names for one that is not halted.
    pub(super) fn renew(&mut self, index: usize, pipe: &Pipe) -> Result<(), &'static str> {
        let dci = pipe.endpoint.dci();
        self.quiet(index, self.devices[index].slot, dci)?;
        match self.configure_pipes(index, core::slice::from_ref(pipe), 1 << dci, [0; 3])? {
            1 => Ok(()),
            _ => Err("Configure Endpoint refused"),
        }
    }

    /// The same for a program's endpoint, if it was used at all.
    fn unhalt(&mut self, index: usize, address: u8) -> Result<(), i32> {
        let device = &mut self.devices[index];
        let slot = device.slot;
        let Some(at) = device.programs.pipes.iter().position(|pipe| pipe.endpoint.address == address) else {
            return Ok(());
        };
        let pipe = device.programs.pipes.remove(at);
        let result = if pipe.lost { Err("the controller has it") } else { self.renew(index, &pipe) };
        if let Err(error) = result {
            log::warn!("[usb] slot {slot}: endpoint {address:#04x} did not recover: {error}");
        }
        // There is room: it was taken out.
        self.devices[index].programs.pipes.push(Pipe { halt: Halt::No, lost: result.is_err(), ..pipe });
        result.map_err(|_| EIO)
    }

    /// Bring an endpoint without a transfer to the state Stopped (4.8.3).
    fn quiet(&mut self, index: usize, slot: u8, dci: u8) -> Result<(), &'static str> {
        let state = |own: &Self| own.devices[index].output.get32(own.contexts.output(usize::from(dci))) & 7;
        if state(self) == 1 {
            self.command_code(spec::stop_endpoint(slot, dci))?;
            self.completions.retain(|event| !is_its(event, slot, dci));
        }
        if state(self) == 2 {
            self.reset_endpoint(slot, dci)?;
        }
        Ok(())
    }

    /// A transfer is not waited for any more. It has ended when this returns, and it may
    /// have ended by itself at the last moment.
    fn take_back_program(&mut self, index: usize, desk: &usbfs::Device, address: u8, cut: Cut) {
        let programs = &self.devices[index].programs;
        if programs.asked.as_ref().is_some_and(|asked| asked.endpoint == address) {
            return self.take_back_control(index, desk, cut);
        }
        let Some(at) = programs.pipes.iter().position(|pipe| pipe.endpoint.address == address && pipe.td.is_some())
        else {
            return end(desk, address, Vec::new(), End { errno: cut_errno(cut), actual: 0 });
        };
        let slot = self.devices[index].slot;
        let dci = programs.pipes[at].endpoint.dci();
        let stopped = self.command_code(spec::stop_endpoint(slot, dci));
        // What the controller says of the endpoint came before the command's own end.
        let own = |event: &Trb| is_its(event, slot, dci) && !matches!(event.code(), 26..=28);
        if let Some(last) = self.completions.iter().position(own).and_then(|i| self.completions.remove(i)) {
            self.completions.retain(|event| !is_its(event, slot, dci));
            self.program_event(last);
        }
        let halted = self.devices[index].output.get32(self.contexts.output(usize::from(dci))) & 7 == 2;
        let pipe = &mut self.devices[index].programs.pipes[at];
        if pipe.is_busy() {
            let event = self.completions.iter().find(|event| is_its(event, slot, dci));
            let (data, actual) = pipe.take(|td| event.map_or(0, |event| sent(td, event)));
            end(desk, address, data, End { errno: cut_errno(cut), actual });
        }
        self.completions.retain(|event| !is_its(event, slot, dci));
        let pipe = &mut self.devices[index].programs.pipes[at];
        if halted && pipe.halt == Halt::No {
            pipe.halt = Halt::Error;
        }
        if pipe.halt != Halt::No {
            // `restart` points it past this one.
            return;
        }
        let next = pipe.ring.enqueue();
        let taken = match stopped {
            Ok(1 | 19) => self.set_dequeue(slot, dci, next),
            Ok(_) => Err("Stop Endpoint refused"),
            Err(error) => Err(error),
        };
        if let Err(error) = taken {
            log::warn!("[usb] slot {slot}: endpoint {dci} was not taken back: {error}");
            self.devices[index].programs.pipes[at].lost = true;
        }
    }

    /// The same for the control transfer.
    fn take_back_control(&mut self, index: usize, desk: &usbfs::Device, cut: Cut) {
        let Some(asked) = &self.devices[index].programs.asked else { return };
        let trbs = asked.trbs;
        let own = |event: &Trb| event.kind() == 32 && trbs.contains(&(event.parameter & !15));
        while let Some(event) = self.completions.iter().position(own).and_then(|i| self.completions.remove(i)) {
            self.program_event(event);
        }
        let Some(Asked { endpoint, .. }) = self.devices[index].programs.asked.take() else { return };
        self.programs_lose_ep0(index);
        // The device may have cleared the halt, and the controller has not.
        let pipes = &mut self.devices[index].programs.pipes;
        pipes.iter_mut().filter(|pipe| pipe.endpoint.address == endpoint).for_each(|pipe| pipe.halt = Halt::Error);
        end(desk, endpoint, Vec::new(), End { errno: cut_errno(cut), actual: 0 });
    }

    /// The kernel wants EP0 for a request of its own: wait for the program's transfer
    /// here, or take it back.
    pub(super) fn settle_program(&mut self, index: usize) {
        while let Some(asked) = &self.devices[index].programs.asked {
            let trbs = asked.trbs;
            match self.event_any(&trbs, 32) {
                Ok(event) => {
                    self.program_event(event);
                }
                Err(_) => {
                    let Some(desk) = self.devices[index].programs.desk.clone() else { return };
                    return self.take_back_control(index, &desk, Cut::Late);
                }
            }
        }
    }
}

/// The bytes of `td` that went or came, by its event (6.4.2.1 and 4.6.9): what is left is in
/// it, or with Stopped - Short Packet what was done, or nothing with Stopped - Length Invalid.
pub(super) fn sent(td: &Td, event: &Trb) -> usize {
    let left = (event.status & 0xff_ffff) as usize;
    if td.trbs[0] != td.trbs[1] && event.parameter & !15 == td.trbs[1] {
        return td.length;
    }
    match event.code() {
        27 => 0,
        28 => left,
        _ => td.length.saturating_sub(left),
    }
}

/// The request that ran at `endpoint` is over.
fn end(desk: &usbfs::Device, endpoint: u8, data: Vec<u8>, how: End) {
    desk.ended(endpoint, data, how);
}
