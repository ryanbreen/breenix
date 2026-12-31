//! The reports that programs send to a HID interface (`drivers::hidraw`): by its
//! interrupt-OUT endpoint if it has one, and else by Set_Report on EP0 (HID 1.11 4.4
//! and 7.2.2). What comes from it goes through `pointer`'s pipe.
use super::{now, spec, Controller, Dma, Ring, Trb, SECOND};
use crate::drivers::hid_boot::interface::{self, PointerInterface};
use crate::drivers::hidraw::{self, About, Transfer};
use crate::syscall::errno::{EIO, ENOMEM, ETIMEDOUT};
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

/// How long a device may take a report before it is taken back.
const PATIENCE_NS: u64 = 5 * SECOND;

/// An interrupt-OUT endpoint, which has one report at a time.
pub(super) struct Out {
    pub(super) dci: u8,
    endpoint: u8,
    ring: Ring,
    buffer: Dma,
    pub(super) context: [u32; 5],
    sending: Option<Sending>,
}

struct Sending {
    transfer: Arc<Transfer>,
    /// Its TD, and when it is taken back.
    pointer: u64,
    due: u64,
}

impl Out {
    /// The report that it has.
    pub(super) fn take(&mut self) -> Option<Arc<Transfer>> {
        self.sending.take().map(|sending| sending.transfer)
    }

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
        Some(Out { dci, endpoint: found.endpoint, ring, buffer, context, sending: None })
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

    /// Send what waits for each interface, and take back what its device did not take
    /// in time.
    pub(super) fn send_reports(&mut self) {
        for index in 0..self.devices.len() {
            for at in 0..self.devices[index].pointers.len() {
                self.take_back(index, at);
                self.send_next(index, at);
            }
        }
    }

    /// When the first of the reports on their way is to be taken back.
    pub(super) fn reports_due(&self) -> Option<u64> {
        let pipes = self.devices.iter().flat_map(|device| &device.pointers);
        pipes.filter_map(|pipe| Some(pipe.out.as_ref()?.sending.as_ref()?.due)).min()
    }

    fn send_next(&mut self, index: usize, at: usize) {
        while let Some(raw) = self.devices[index].pointers[at].raw.clone() {
            let slot = self.devices[index].slot;
            if let Some(out) = &mut self.devices[index].pointers[at].out {
                if out.sending.is_some() {
                    return;
                }
                let Some(transfer) = raw.next_to_send() else { return };
                out.buffer.write(0, &transfer.data);
                let pointer = out.ring.push(spec::normal_out(out.buffer.phys, transfer.data.len() as u32));
                out.sending = Some(Sending { transfer, pointer, due: now().saturating_add(PATIENCE_NS) });
                let dci = out.dci;
                return self.ring_doorbell(slot, dci as u32);
            }
            let Some(transfer) = raw.next_to_send() else { return };
            let length = transfer.data.len() as u16;
            let setup = interface::set_output_report(raw.about.interface, transfer.number, length);
            let sent = self.control(index, setup, &transfer.data);
            transfer.finish(if sent == Ok(1) { Ok(()) } else { Err(EIO) });
        }
    }

    /// A Transfer Event of an interrupt-OUT endpoint. False when it is another's.
    pub(super) fn report_sent(&mut self, event: Trb) -> bool {
        let dci = ((event.control >> 16) & 31) as u8;
        let Some(index) = self.devices.iter().position(|device| device.slot == event.slot()) else { return false };
        let of = |pipe: &super::pointer::Pipe| pipe.out_dci() == Some(dci);
        let Some(at) = self.devices[index].pointers.iter().position(of) else { return false };
        let Some(out) = self.devices[index].pointers[at].out.as_mut() else { return false };
        let ours = |sending: &mut Sending| sending.pointer == event.parameter & !15;
        let Some(sending) = out.sending.take_if(ours) else { return true };
        if event.code() == 1 {
            sending.transfer.finish(Ok(()));
        } else {
            let end = self.reset_out(index, at, spec::halts_endpoint(event.code()));
            log::warn!("[usb] a report was refused: code={} recovered={}", event.code(), end.is_ok());
            sending.transfer.finish(Err(EIO));
        }
        self.send_next(index, at);
        true
    }

    fn take_back(&mut self, index: usize, at: usize) {
        let Some(out) = self.devices[index].pointers[at].out.as_mut() else { return };
        let Some(sending) = out.sending.take_if(|sending| sending.due <= now()) else { return };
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
            is_its(e) && e.parameter & !15 == sending.pointer && e.code() == 1
        });
        self.completions.retain(|e| !is_its(e));
        if let Err(error) = self.reset_out(index, at, halted) {
            log::warn!("[usb] slot {slot}: endpoint {dci} did not recover: {error}");
        }
        sending.transfer.finish(if gone { Ok(()) } else { Err(ETIMEDOUT) });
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
