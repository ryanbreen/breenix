//! The reports that programs send to a HID interface (`drivers::hidraw`): by its
//! interrupt-OUT endpoint if it has one, and else by Set_Report on EP0 (HID 1.11 4.4
//! and 7.2.2). What comes from it goes through `pointer`'s pipe.
//!
//! The worker starts a report and goes on with what else there is: its end is an event
//! like another. Only another request on the same EP0 waits for it (`settle_report`).
use super::{now, spec, Controller, Device, Dma, Ring, Trb, SECOND};
use crate::drivers::hid_boot::interface::{self, PointerInterface};
use crate::drivers::hidraw::{self, About, Line, Transfer};
use crate::syscall::errno::{EIO, ENOMEM, ETIMEDOUT};
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

/// How long a device may take a report before it is taken back.
const PATIENCE_NS: u64 = 5 * SECOND;

/// A report on its way, and the interface that it is for.
pub(super) type Report = (Arc<hidraw::Device>, Arc<Transfer>);

/// An interrupt-OUT endpoint.
pub(super) struct Out {
    pub(super) dci: u8,
    endpoint: u8,
    ring: Ring,
    buffer: Dma,
    pub(super) context: [u32; 5],
    pub(super) line: Line<Report>,
}

impl Out {
    pub(super) fn release(self) -> usize {
        self.ring.memory.release() + self.buffer.release()
    }
}

impl Controller {
    /// The way out of `interface`, if it has an endpoint for it. Its context is still
    /// to be configured.
    pub(super) fn out_endpoint(&self, index: usize, interface: u8) -> Option<Out> {
        let device = &self.devices[index];
        let found = interface::output(&device.config, interface)?;
        let dci = found.endpoint * 2;
        if device.pointers.iter().any(|pipe| pipe.out_dci() == Some(dci)) {
            return None;
        }
        let interval = spec::interrupt_interval(device.speed, found.interval).ok()?;
        let burst = if device.speed >= 480_000_000 { found.extra_transactions } else { 0 };
        let ring = Ring::new(self.address64).ok()?;
        let Ok(buffer) = Dma::new(hidraw::LONGEST, self.address64) else {
            ring.memory.release();
            return None;
        };
        let context = spec::interrupt_out_context(interval, found.max_packet, burst, ring.memory.phys);
        Some(Out { dci, endpoint: found.endpoint, ring, buffer, context, line: Line::new() })
    }

    /// Give programs the interface.
    pub(super) fn plug(
        &self,
        index: usize,
        hid: &PointerInterface,
        descriptor: &[u8],
    ) -> Result<Arc<hidraw::Device>, i32> {
        let device = &self.devices[index];
        let mut about = About { port: device.port, interface: hid.interface, ..About::default() };
        about.descriptor = copy(descriptor)?;
        if let Some(info) = &device.inventory {
            // USB 2.0 table 9-8: idVendor and idProduct.
            if let Some(&[a, b, c, d]) = info.raw.get(8..12) {
                (about.vendor, about.product) = (u16::from_le_bytes([a, b]), u16::from_le_bytes([c, d]));
            }
            let [maker, product, serial] = &info.strings;
            let space = if maker.is_empty() || product.is_empty() { "" } else { " " };
            about.name = joined(&[maker, space, product])?;
            about.serial = joined(&[serial])?;
        }
        hidraw::plug(about)
    }

    /// Send the next report for each interface, and take back what its device did not take
    /// in time. What waits behind them is sent once they end.
    pub(super) fn send_reports(&mut self) {
        for index in 0..self.devices.len() {
            self.take_back_ep0(index);
            self.send_by_ep0(index);
            for at in 0..self.devices[index].pointers.len() {
                self.take_back(index, at);
                self.send_by_out(index, at);
            }
        }
    }

    /// When the first of the reports on their way is to be taken back.
    pub(super) fn reports_due(&self) -> Option<u64> {
        let outs = self.devices.iter().flat_map(|device| &device.pointers).filter_map(|pipe| pipe.out.as_ref());
        let lines = outs.map(|out| &out.line).chain(self.devices.iter().map(|device| &device.line));
        lines.filter_map(Line::due).min()
    }

    fn send_by_out(&mut self, index: usize, at: usize) {
        let device = &mut self.devices[index];
        let slot = device.slot;
        let pipe = &mut device.pointers[at];
        let (Some(raw), Some(out)) = (&pipe.raw, &mut pipe.out) else { return };
        if out.line.due().is_some() {
            return;
        }
        let Some(transfer) = raw.next_to_send() else { return };
        out.buffer.write(0, &transfer.data);
        let td = out.ring.push(spec::normal_out(out.buffer.phys, transfer.data.len() as u32));
        out.line.send(0, (raw.clone(), transfer), [td; 3], now().saturating_add(PATIENCE_NS));
        let dci = out.dci;
        self.ring_doorbell(slot, u32::from(dci));
    }

    fn send_by_ep0(&mut self, index: usize) {
        let device = &mut self.devices[index];
        // A program's transfer ends in its time, and the next look comes with its event.
        if device.programs.has_ep0() {
            return;
        }
        for at in device.line.turns(device.pointers.len()) {
            let pipe = &device.pointers[at];
            let Some(raw) = pipe.raw.as_ref().filter(|_| pipe.out.is_none()) else { continue };
            let Some(transfer) = raw.next_to_send() else { continue };
            let raw = raw.clone();
            let length = transfer.data.len() as u16;
            let setup = interface::set_output_report(raw.about.interface, transfer.number, length);
            device.data.write(0, &transfer.data);
            let trbs = [
                device.ep0.push(spec::setup_data_out(setup)),
                device.ep0.push(spec::data_out(device.data.phys, u32::from(length))),
                device.ep0.push(spec::status_in()),
            ];
            device.line.send(at, (raw, transfer), trbs, now().saturating_add(PATIENCE_NS));
            let slot = device.slot;
            return self.ring_doorbell(slot, 1);
        }
    }

    /// A Transfer Event of a report's endpoint. False when it is another's.
    pub(super) fn report_sent(&mut self, event: Trb) -> bool {
        let dci = ((event.control >> 16) & 31) as u8;
        let trb = event.parameter & !15;
        let Some(index) = self.devices.iter().position(|device| device.slot == event.slot()) else { return false };
        let halted = spec::halts_endpoint(event.code());
        let ((raw, transfer), recovered) = if dci == 1 {
            let Some(report) = self.devices[index].line.ended(trb) else { return false };
            let recovered = if halted { self.with_device(index, Self::recover_ep0) } else { Ok(()) };
            (report, recovered)
        } else {
            let of = |pipe: &super::pointer::Pipe| pipe.out_dci() == Some(dci);
            let Some(at) = self.devices[index].pointers.iter().position(of) else { return false };
            let ended = self.devices[index].pointers[at].out.as_mut().and_then(|out| out.line.ended(trb));
            let Some(report) = ended else { return true };
            let recovered = if event.code() == 1 { Ok(()) } else { self.reset_out(index, at, halted) };
            (report, recovered)
        };
        if event.code() == 1 {
            raw.took();
        }
        transfer.finish(if event.code() == 1 { Ok(()) } else { Err(EIO) });
        if let Err(error) = recovered {
            // Nothing more goes this way for now, and the device's other endpoints go on.
            log::warn!("[usb] slot {}: endpoint {dci} did not recover: {error}", event.slot());
            raw.unanswered();
        }
        true
    }

    /// EP0 is wanted for another request, which is not to wait behind a report, or a
    /// program's transfer, that the device does not answer: wait for it here, or take it back.
    pub(super) fn settle_report(&mut self, index: usize) {
        self.settle_program(index);
        let Some(trbs) = self.devices[index].line.trbs() else { return };
        match self.event_any(&trbs, 32) {
            Ok(event) => {
                self.report_sent(event);
            }
            Err(_) => {
                if let Some(report) = self.devices[index].line.ended(trbs[0]) {
                    self.give_up_ep0(index, report);
                }
            }
        }
    }

    /// Take back the report on EP0 if its time is over. Its end can be here already, when the
    /// worker had to wait for another device.
    fn take_back_ep0(&mut self, index: usize) {
        let line = &self.devices[index].line;
        let Some(trbs) = line.trbs().filter(|_| line.due().is_some_and(|due| due <= now())) else { return };
        let ended = |e: &Trb| e.kind() == 32 && trbs.contains(&(e.parameter & !15));
        let at = self.completions.iter().position(ended);
        if let Some(event) = at.and_then(|at| self.completions.remove(at)) {
            self.report_sent(event);
        } else if let Some(report) = self.devices[index].line.ended(trbs[0]) {
            self.give_up_ep0(index, report);
        }
    }

    /// The device did not answer the report.
    fn give_up_ep0(&mut self, index: usize, (raw, transfer): Report) {
        if let Err(error) = self.with_device(index, Self::cancel_ep0) {
            log::warn!("[usb] slot {}: a report on EP0 was not taken back: {error}", self.devices[index].slot);
        }
        transfer.finish(Err(ETIMEDOUT));
        raw.unanswered();
    }

    pub(super) fn with_device<R>(&mut self, index: usize, f: impl FnOnce(&mut Self, &Device) -> R) -> R {
        let device = self.devices.remove(index);
        let result = f(self, &device);
        self.devices.insert(index, device);
        result
    }

    fn take_back(&mut self, index: usize, at: usize) {
        let Some(out) = self.devices[index].pointers[at].out.as_mut() else { return };
        let Some(((raw, transfer), [td, ..])) = out.line.overdue(now()) else { return };
        let dci = out.dci;
        let slot = self.devices[index].slot;
        // 4.6.9: the endpoint gives the TD back. One that is not running gave it back.
        let halted = match self.command_code(spec::stop_endpoint(slot, dci)) {
            Ok(1) => false,
            Ok(_) => {
                let state = self.devices[index].output.get32(self.contexts.output(dci as usize)) & 7;
                state == 2
            }
            Err(_) => false,
        };
        let is_its = |e: &Trb| e.kind() == 32 && e.slot() == slot && (e.control >> 16) & 31 == u32::from(dci);
        // It may have gone out at the last moment.
        let gone = self.completions.iter().any(|e| {
            is_its(e) && e.parameter & !15 == td && e.code() == 1
        });
        self.completions.retain(|e| !is_its(e));
        let recovered = self.reset_out(index, at, halted);
        if let Err(error) = recovered {
            log::warn!("[usb] slot {slot}: endpoint {dci} did not recover: {error}");
        }
        transfer.finish(if gone { Ok(()) } else { Err(ETIMEDOUT) });
        if !gone || recovered.is_err() {
            raw.unanswered();
        } else {
            raw.took();
        }
    }

    /// Point the endpoint at its next TD, once it runs no more (4.6.8 and 4.6.10).
    fn reset_out(&mut self, index: usize, at: usize, halted: bool) -> Result<(), &'static str> {
        let slot = self.devices[index].slot;
        let Some(out) = &self.devices[index].pointers[at].out else { return Ok(()) };
        let (dci, endpoint, next) = (out.dci, out.endpoint, out.ring.enqueue());
        if halted {
            self.reset_endpoint(slot, dci)?;
            if self.control(index, spec::clear_endpoint_halt(endpoint), &[])? != 1 {
                return Err("CLEAR_FEATURE(ENDPOINT_HALT) refused");
            }
        }
        self.set_dequeue(slot, dci, next)
    }
}

fn copy(bytes: &[u8]) -> Result<Vec<u8>, i32> {
    let mut copy = Vec::new();
    copy.try_reserve_exact(bytes.len()).map_err(|_| ENOMEM)?;
    copy.extend_from_slice(bytes);
    Ok(copy)
}

fn joined(parts: &[&str]) -> Result<String, i32> {
    let mut text = String::new();
    text.try_reserve_exact(parts.iter().map(|part| part.len()).sum()).map_err(|_| ENOMEM)?;
    parts.iter().for_each(|part| text.push_str(part));
    Ok(text)
}
