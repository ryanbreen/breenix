//! HID boot keyboards on the x86-metal xHCI: configuration, polling,
//! hot-plug, and reclaiming a detached device's slot, rings and memory.
//!
//! Source authority: xHCI 1.2 4.3.5 and 4.6.6 (Configure Endpoint, then
//! SET_CONFIGURATION), 6.2.2.2, 6.2.3.2 and 6.2.3.6 (input contexts and the
//! interval), 4.6.4 and 4.6.9 (Stop Endpoint, then Disable Slot, then free
//! the device's structures), 4.6.8, 4.6.10 and 4.10.2.1 (halt recovery),
//! 4.19 and 5.4.8 (port changes and port power); USB 2.0 9.4; HID 1.11 7.2
//! and Appendices B and F. A refused configuration is retried on a reset
//! device (4.10.2.1.2). `hub` has the devices behind hubs.
use super::ports::NO_ROOM;
use super::recovery::{self, Attach, DEVICE_RESETS};
use super::{
    delay, now, ports, spec, wr, Controller, Device, Dma, Ring, Trb, CONSOLE_READY, CONSOLE_START, HUBS_READY,
    LEDS, PATIENCE, PORT_CHANGES, PROGRAMS, REPLUG, REPORTS, SECOND, STATE, STATE_READY,
};
use crate::drivers::hid_boot::{interface, report};
use alloc::{collections::VecDeque, vec::Vec};
use core::sync::atomic::{fence, Ordering};

/// Interrupt-IN errors in a row after which the keyboard is torn down.
const ERRORS_BEFORE_TEARDOWN: u32 = 3;
/// Detach and reattach rounds in a console boot's replug exercise.
const REPLUG_ROUNDS: u32 = 10;
const CCS: u32 = 1;
const PED: u32 = 1 << 1;
const PP: u32 = 1 << 9;
const CSC: u32 = 1 << 17;

/// A configured boot keyboard's interrupt-IN pipe and key state.
pub(super) struct Pipe {
    pub(super) interface: u8,
    endpoint: u8,
    pub(super) dci: u8,
    ring: Ring,
    buffer: Dma,
    request: u32,
    /// Bytes between the buffer's report slots (`spec::posted_stride`).
    stride: usize,
    pub(super) posted: spec::Posted,
    state: report::Keyboard,
    input: Option<crate::input::hardware::Device>,
    errors: u32,
    bad_reports: u64,
    pub(super) reports: u64,
}

impl Controller {
    /// Configure the keyboards the census enumerated, then serve the
    /// controller: events, port changes, typematic and console delivery.
    pub(super) fn serve(&mut self) -> Result<(), &'static str> {
        // A refused configuration replaces its device, so go by port.
        for port in self.port_snapshot(false) {
            if let Some(index) = self.devices.iter().position(|d| d.port == port) {
                // The census's resets count against this attach's budget.
                let used = self.devices[index].census_resets;
                self.within(ports::BUDGET, |controller| {
                    let first = recovery::set_up(&mut Fresh { controller, index, resets: used });
                    recovery::reset_while_refused(&mut Reattach { controller, port }, first, used);
                });
            }
        }
        // The devices behind hubs come one after the other, and those here work meanwhile.
        self.ready_by = Some(now().saturating_add(HUBS_READY));
        loop {
            let deadline = self.next_deadline();
            if self.wait_work(deadline, true)? {
                self.service()?;
            }
            self.dispatch();
            self.serve_hubs();
            if self.ready_by.is_some_and(|by| now() >= by || self.hubs_settled()) {
                self.ready_by = None;
                STATE.store(STATE_READY, Ordering::Release);
            }
            self.tick_keyboards();
            if CONSOLE_START.swap(false, Ordering::SeqCst) {
                // A fault-test kernel's recovery exercise replaces the replug exercise.
                #[cfg(feature = "xhci_fault_inject")]
                let exercised = self.fault_exercise()?;
                #[cfg(not(feature = "xhci_fault_inject"))]
                let exercised = false;
                if REPLUG.swap(false, Ordering::Relaxed) && !exercised {
                    self.replug_exercise();
                }
                self.console.arm();
                CONSOLE_READY.complete(1);
            }
            if LEDS.swap(false, Ordering::SeqCst) {
                self.sync_leds();
            }
            REPORTS.store(false, Ordering::SeqCst);
            self.send_reports();
            PROGRAMS.store(false, Ordering::SeqCst);
            self.serve_programs();
            self.suite_replay();
            #[cfg(all(target_arch = "aarch64", feature = "usb_pointer_replay"))]
            if super::REPLAY.swap(false, Ordering::SeqCst) {
                let pending = super::pointer::replay::PENDING.lock().take();
                if let Some((seq, port, endpoint, report)) = pending {
                    // Answered from `dispatch`, with the event it queued.
                    match self.replay_pointer_report(port, endpoint, &report) {
                        Ok((_, _, event)) => {
                            self.replay_at = Some((seq, event.parameter & !15));
                            self.completions.push_back(event);
                        }
                        Err(error) => super::pointer::replay::answer(seq, Err(error)),
                    }
                }
            }
        }
    }

    /// Send attached keyboards the console's absolute lock state when it
    /// differs from what they were last sent.
    fn sync_leds(&mut self) {
        let leds = self.console.leds();
        if leds != self.keyboard_leds {
            self.keyboard_leds = leds;
            for keyboard in 0..self.devices.len() {
                if self.devices[keyboard].keyboard.is_some() {
                    self.send_leds(keyboard);
                }
            }
        }
    }

    /// Now, when events are already waiting; otherwise the next repeat, or a hub's port.
    fn next_deadline(&self) -> Option<u64> {
        if !self.completions.is_empty() || !self.port_events.is_empty() {
            return Some(now());
        }
        let repeat = self
            .devices
            .iter()
            .filter_map(|d| d.keyboard.as_ref()?.state.repeat_due());
        repeat.chain(self.reports_due()).chain(self.programs_due()).chain(self.hubs_due()).chain(self.ready_by).min()
    }

    /// Replay one boot report on the first attached boot keyboard, through the
    /// path a device's report takes: a Transfer Event for a posted TD, the
    /// report read from that TD's buffer by `keyboard_event`. The endpoint is
    /// stopped first (4.6.9), so the controller has given its TDs back; the
    /// oldest TD it did not complete takes the report, and the endpoint's
    /// dequeue moves past it (4.6.10). `keyboard_event` posts the freed TD
    /// again and rings the doorbell, which restarts the endpoint.
    fn replay_key(
        &mut self,
        report: &[u8; report::REPORT_LEN],
    ) -> Result<(usize, Trb), &'static str> {
        let index = self
            .devices
            .iter()
            .position(|d| d.keyboard.is_some())
            .ok_or("no boot keyboard attached")?;
        let (slot, dci, request) = {
            let device = &self.devices[index];
            let pipe = device
                .keyboard
                .as_ref()
                .ok_or("no boot keyboard attached")?;
            (device.slot, pipe.dci, pipe.request)
        };
        match self.command_code(spec::stop_endpoint(slot, dci))? {
            1 | 19 => {}
            _ => return Err("Stop Endpoint refused"),
        }
        // The TD the controller was working on reports Stopped (26-28); it
        // goes back to software with the others. Completions it posted before
        // stopping stay queued for `dispatch`.
        let ours =
            |e: &Trb| e.kind() == 32 && e.slot() == slot && (e.control >> 16) & 31 == dci as u32;
        self.completions
            .retain(|e| !(ours(e) && matches!(e.code(), 26..=28)));
        let pipe = self.devices[index].keyboard.as_mut().ok_or("no boot keyboard attached")?;
        let completed = spec::completed_slots(&pipe.posted, self.completions.iter().filter(|e| ours(e)));
        let ring = pipe.ring.memory.phys;
        let (buffer_slot, at) = pipe
            .posted
            .oldest_uncompleted(&completed, ring, pipe.ring.enqueue())
            .ok_or("no posted TD to replay into")?;
        for (i, byte) in report.iter().enumerate() {
            pipe.buffer.put8(buffer_slot * pipe.stride + i, *byte);
        }
        let at_index = ((at - ring) / 16) as usize;
        let cycle = pipe.ring.memory.get32(at_index * 16 + 12) & 1 != 0;
        self.set_dequeue(slot, dci, spec::ring_next(ring, at_index, cycle))?;
        // `request` is at least a boot report's length (`configure_keyboard`).
        let residual = request - report.len() as u32;
        let code = if residual == 0 { 1u32 } else { 13 };
        Ok((index, Trb::new(
            32, at, code << 24 | residual,
            (slot as u32) << 24 | (dci as u32) << 16,
        )))
    }

    /// One port's change, the devices that left, and the waiting input.
    /// `next_deadline` brings the worker back at once for the ports that wait.
    pub(super) fn dispatch(&mut self) {
        recovery::dispatch(self);
    }

    fn deliver_input(&mut self) {
        let ready = self.completions.len();
        for _ in 0..ready {
            let Some(event) = self.completions.pop_front() else { break };
            // Commands and control transfers wait for their own completions;
            // anything else here is a keyboard's or a stale event.
            if event.kind() != 32 {
                continue;
            }
            if self.dispatch_pointer(event) || self.report_sent(event) || self.program_event(event) || self.hub_event(event) {
                continue;
            }
            self.dispatch_key(event);
        }
    }

    fn dispatch_key(&mut self, event: Trb) {
        let dci = ((event.control >> 16) & 31) as u8;
        let pointer = event.parameter & !15;
        if let Some(index) = self.devices.iter().position(|d| {
            d.slot == event.slot()
                && d.keyboard
                    .as_ref()
                    .is_some_and(|p| p.dci == dci && p.posted.slot(pointer).is_some())
        }) {
            self.keyboard_event(index, event);
        }
    }

    /// Deliver what keyboards, pointers, and the endpoints of programs have sent, while the
    /// worker waits for another device. Only what came without an error, which asks nothing
    /// of a device or of the controller, and leaves the list of devices as it is. The rest
    /// is for `dispatch`.
    pub(super) fn deliver_reports(&mut self) {
        let is_report = |event: &Trb, devices: &[Device]| {
            let dci = ((event.control >> 16) & 31) as u8;
            let trb = event.parameter & !15;
            let is_its = |d: &Device| {
                d.keyboard.as_ref().is_some_and(|p| p.dci == dci && p.posted.slot(trb).is_some())
                    || d.pointers.iter().any(|p| p.takes(dci, event))
                    || d.programs.has(dci, trb)
            };
            event.kind() == 32
                && matches!(event.code(), 1 | 13)
                && devices.iter().any(|d| d.slot == event.slot() && is_its(d))
        };
        let mut at = 0;
        while let Some(event) = self.completions.get(at).copied() {
            if is_report(&event, &self.devices) {
                self.completions.remove(at);
                if !self.dispatch_pointer(event) && !self.program_event(event) {
                    self.dispatch_key(event);
                }
            } else {
                at += 1;
            }
        }
    }

    /// Configure an enumerated device's boot keyboard, if it has one. A
    /// device that still refuses after EP0 recovery has a control endpoint
    /// the next SETUP did not clear, so its slot is given back and the
    /// result is `Refused`: the caller resets and enumerates it again
    /// (4.10.2.1.2, `recovery::reset_while_refused`). `resets` counts the
    /// resets this attach has used.
    fn attach_keyboard(&mut self, index: usize, resets: u32) -> Result<(), Attach> {
        let port = self.devices[index].port;
        let boot = match interface::find(&self.devices[index].config) {
            Ok(Some(boot)) => boot,
            Ok(None) => return Ok(()),
            Err(error) => {
                log::error!("[usb] port {port}: configuration descriptor unusable: {error}");
                return Ok(());
            }
        };
        let Err(error) = self.configure_keyboard(index, boot, resets) else {
            return Ok(());
        };
        log::error!("[usb] port {port}: boot keyboard configuration FAILED: {error}");
        // Give the slot back; the device is not driven in this state.
        let device = self.devices.remove(index);
        let slot = device.slot;
        match self.reclaim(device) {
            Some(pages) => {
                log::info!("[usb] port {port}: unconfigured keyboard's slot {slot} disabled, {pages} pages returned");
                Err(Attach::Refused)
            }
            None => {
                log::error!("[usb] port {port}: slot {slot} not reclaimed; its memory stays with the controller");
                Err(Attach::Settled)
            }
        }
    }

    fn configure_keyboard(
        &mut self,
        index: usize,
        boot: interface::BootKeyboard,
        resets: u32,
    ) -> Result<(), &'static str> {
        let (slot, port, speed) = {
            let d = &self.devices[index];
            (d.slot, d.port, d.speed)
        };
        let interval = spec::interrupt_interval(speed, boot.interval)?;
        let dci = boot.dci();
        let burst = if speed >= 480_000_000 {
            boot.extra_transactions
        } else {
            0
        };
        let ring = Ring::new(self.address64)?;
        let buffer = match Dma::new(4096, self.address64) {
            Ok(buffer) => buffer,
            Err(error) => {
                ring.memory.release();
                return Err(error);
            }
        };
        let request = (boot.max_packet as u32).max(report::REPORT_LEN as u32);
        let stride = match spec::posted_stride(request, 4096) {
            Ok(stride) => stride,
            Err(error) => {
                ring.memory.release();
                buffer.release();
                return Err(error);
            }
        };
        // Input Control (A0 and the endpoint), Slot (Context Entries) and the
        // endpoint's context; the rest of the input context zeroed (4.6.6, 6.2.2.2, 6.2.3.2).
        let d = &self.devices[index];
        for offset in (0..33 * self.contexts.stride).step_by(4) {
            d.input.put32(offset, 0);
        }
        d.input.put32(4, 1 | 1 << dci);
        let slot_at = self.contexts.input(0);
        for dword in 0..3 {
            d.input.put32(
                slot_at + dword * 4,
                d.output.get32(self.contexts.output(0) + dword * 4),
            );
        }
        let dw0 = d.input.get32(slot_at);
        d.input
            .put32(slot_at, (dw0 & !(31 << 27)) | (dci as u32) << 27);
        let ep_at = self.contexts.input(dci as usize);
        for (i, value) in
            spec::interrupt_in_context(interval, boot.max_packet, burst, ring.memory.phys)
                .iter()
                .enumerate()
        {
            d.input.put32(ep_at + i * 4, *value);
        }
        fence(Ordering::Release);
        let input = d.input.phys;
        // 4.3.5: SET_CONFIGURATION only after Configure Endpoint succeeded.
        match self.command_code(spec::configure_endpoint(input, slot)) {
            Ok(1) => {}
            Ok(code) => {
                // An unsuccessful command leaves the contexts unchanged (4.6.6).
                ring.memory.release();
                buffer.release();
                log::error!("[usb] port {port}: Configure Endpoint code={code}");
                return Err("Configure Endpoint refused the interrupt-IN endpoint");
            }
            // Unanswered: the ring and buffer stay with the controller.
            Err(error) => return Err(error),
        }
        self.devices[index].keyboard = Some(Pipe {
            interface: boot.interface,
            endpoint: boot.endpoint,
            dci,
            ring,
            buffer,
            request,
            stride,
            posted: spec::Posted::new(),
            state: report::Keyboard::new(),
            input: None,
            errors: 0,
            bad_reports: 0,
            reports: 0,
        });
        // USB 2.0 9.4.7, then HID 1.11 F.5: boot protocol after configuration;
        // Set_Idle(0) so reports come only on change (7.2.4, F.4).
        for (setup, what) in [
            (
                spec::set_configuration(boot.configuration),
                "SET_CONFIGURATION",
            ),
            (
                interface::set_boot_protocol(boot.interface),
                "Set_Protocol(Boot)",
            ),
            (interface::set_idle_indefinite(boot.interface), "Set_Idle"),
        ] {
            let code = self.control(index, setup, &[])?;
            if code != 1 {
                log::error!("[usb] port {port}: {what} completion code={code}");
                return Err("boot keyboard request refused");
            }
        }
        // A deterministic driver fault: some keyboards accept even invalid
        // configuration values. Fail at the configuration boundary after the
        // real requests completed, then use the ordinary reclaim/reset path.
        #[cfg(feature = "xhci_fault_inject")]
        if self.fault.refuse_configuration(port) {
            log::info!("[xhci-fault] configuration refusal injected: reset-attempt={resets}");
            return Err("fault-test configuration refusal");
        }
        let leds = self.send_leds(index);
        self.queue_report(index)?;
        if let Some(info) = &mut self.devices[index].inventory {
            info.active = boot.configuration;
        }
        let mut codes = Vec::new();
        codes.try_reserve_exact(256 + 8).map_err(|_| NO_ROOM)?;
        codes.extend((0..=255).filter_map(report::usage_code));
        codes.extend([29, 42, 56, 125, 97, 54, 100, 126]);
        codes.sort_unstable();
        codes.dedup();
        let mut capabilities = Vec::new();
        capabilities.try_reserve_exact(codes.len()).map_err(|_| NO_ROOM)?;
        capabilities.extend(codes.into_iter().map(|code| input_abi::Capability {
            kind: input_abi::kind::KEY,
            code,
            minimum: 0,
            maximum: 2,
        }));
        let input = crate::input::stream::register_hardware(crate::input::hardware::Description {
            capabilities,
            keyboard: Some(crate::input::Device::UsbBootKeyboard(port)),
        })?;
        self.devices[index].keyboard.as_mut().unwrap().input = Some(input);
        crate::input::control::register(&SUITE_REPLAY, false);
        log::info!(
            "[usb] boot keyboard attached: port={port} path={} speed={speed} bit/s slot={slot} \
             interface={} endpoint={:#04x} max-packet={} bInterval={} interval={interval} leds={leds} \
             ep0-retries={} device-resets={resets}",
            self.devices[index].path,
            boot.interface,
            boot.endpoint,
            boot.max_packet,
            boot.interval,
            self.devices[index].ep0_retries
        );
        Ok(())
    }

    /// A control transfer on EP0 with the data `out`, at most 4 KiB, or without
    /// a data stage. Returns its completion code; a request that halted EP0 is recovered and resent
    /// (`Controller::ep0_transfer`).
    pub(super) fn control(
        &mut self,
        index: usize,
        setup: u64,
        out: &[u8],
    ) -> Result<u8, &'static str> {
        self.settle_report(index);
        let began = now();
        // The device leaves the list for the transfer so the controller can
        // wait for it.
        let mut device = self.devices.remove(index);
        let result = self.ep0_transfer(&mut device, setup, &|device: &mut Device| {
            let mut pointers = Vec::new();
            pointers.try_reserve_exact(3).map_err(|_| NO_ROOM)?;
            if out.is_empty() {
                pointers.push(device.ep0.push(spec::setup_no_data(setup)));
            } else {
                device.data.write(0, out);
                pointers.push(device.ep0.push(spec::setup_data_out(setup)));
                pointers.push(device.ep0.push(spec::data_out(device.data.phys, out.len() as u32)));
            }
            pointers.push(device.ep0.push(spec::status_in()));
            Ok(pointers)
        });
        self.devices.insert(index, device);
        self.others(began);
        Ok(result?.code())
    }

    /// Recover a halted interrupt-IN endpoint: Reset Endpoint (TSP 0),
    /// CLEAR_FEATURE(ENDPOINT_HALT), then point its dequeue at the next free
    /// TRB, past the failed TD (4.6.8, 4.6.10, 4.10.2.1.1).
    fn reset_pipe(&mut self, index: usize, dci: u8, endpoint: u8) -> Result<(), &'static str> {
        let slot = self.devices[index].slot;
        self.reset_endpoint(slot, dci)?;
        if self.within(PATIENCE, |own| own.control(index, spec::clear_endpoint_halt(endpoint), &[]))? != 1 {
            return Err("CLEAR_FEATURE(ENDPOINT_HALT) refused");
        }
        let pipe = self.devices[index]
            .keyboard
            .as_mut()
            .ok_or("device has no keyboard pipe")?;
        // The dequeue moves past the posted TDs, not only the failed one.
        pipe.posted.abandon();
        let next = pipe.ring.enqueue();
        self.set_dequeue(slot, dci, next)
    }

    /// Send the absolute LED state with Set_Report(Output) (HID 1.11 7.2.2,
    /// B.1). The request is optional for a boot keyboard, so a refusal is
    /// reported, not fatal.
    fn send_leds(&mut self, index: usize) -> &'static str {
        let Some(pipe) = self.devices[index].keyboard.as_ref() else {
            return "none";
        };
        let (setup, leds) = (
            interface::set_led_report(pipe.interface),
            self.keyboard_leds,
        );
        // Its keys wait behind this.
        let limit = self.bound(now().saturating_add(PATIENCE));
        match self.by(limit, |own| own.control(index, setup, &[leds])) {
            Ok(1) => "accepted",
            Ok(_) => "refused",
            Err(_) => "failed",
        }
    }

    /// Post an interrupt-IN TD in each free report slot, so the reports that
    /// follow one another find TDs waiting (`spec::POSTED_TDS`).
    fn queue_report(&mut self, index: usize) -> Result<(), &'static str> {
        let device = &mut self.devices[index];
        let slot = device.slot;
        let pipe = device
            .keyboard
            .as_mut()
            .ok_or("device has no keyboard pipe")?;
        if pipe.posted.first_free().is_none() {
            return Ok(());
        }
        while let Some(buffer_slot) = pipe.posted.first_free() {
            let at = pipe.buffer.phys + (buffer_slot * pipe.stride) as u64;
            let pointer = pipe.ring.push(spec::normal_in(at, pipe.request));
            pipe.posted.post(buffer_slot, pointer);
        }
        let dci = pipe.dci;
        self.ring_doorbell(slot, dci as u32);
        Ok(())
    }

    fn keyboard_event(&mut self, index: usize, event: Trb) {
        let port = self.devices[index].port;
        let Some(pipe) = self.devices[index].keyboard.as_mut() else {
            return;
        };
        let Some(buffer_slot) = pipe.posted.complete(event.parameter & !15) else {
            return;
        };
        let (dci, endpoint) = (pipe.dci, pipe.endpoint);
        match event.code() {
            // Success or Short Packet: the TD's length less the residual.
            1 | 13 => {
                pipe.errors = 0;
                let residual = event.status & 0x00ff_ffff;
                let length = pipe.request.checked_sub(residual).unwrap_or(0) as usize;
                let mut report = [0; report::REPORT_LEN];
                if length == report.len() {
                    pipe.buffer.read(buffer_slot * pipe.stride, &mut report);
                }
                let now = now();
                let Controller { devices, console, .. } = self;
                let Some(pipe) = devices[index].keyboard.as_mut() else { return };
                // Eight changed modifiers, six released and six pressed keys,
                // then SYN_REPORT. The default last record is SYN_REPORT.
                use crate::input::hardware::Event;
                let mut events = [Event::default(); 8 + 6 + 6 + 1];
                let mut count = 0;
                pipe.state.set_typematic(crate::drivers::hid_boot::typematic());
                let decoded = if length == report.len() {
                    pipe.state.report(&report, now, &mut |code, value| {
                        events[count] = Event { kind: input_abi::kind::KEY, code, value };
                        count += 1;
                    })
                } else {
                    Err(report::ReportError::Length(length))
                };
                if decoded.is_ok() {
                    if let Some(input) = pipe.input {
                        crate::input::stream::publish_hardware(input, &events[..count + 1], false);
                    }
                }
                match decoded {
                    Ok(summary) => {
                        pipe.reports += 1;
                        console.note_report(&summary);
                    }
                    Err(report::ReportError::Length(length)) => {
                        pipe.bad_reports += 1;
                        if pipe.bad_reports == 1 {
                            log::warn!("[hid] port {port}: {length}-byte report ignored; a boot report is 8 bytes");
                        }
                    }
                }
                // Rearm at once: the console can ask the host for another key as
                // soon as this report is delivered. The worker's loop sends the
                // LEDs, for this can be in the middle of another transfer.
                if let Err(error) = self.queue_report(index) {
                    log::error!("[usb] port {port}: cannot post the next report: {error}");
                }
                if self.console.leds() != self.keyboard_leds {
                    LEDS.store(true, Ordering::SeqCst);
                }
            }
            // Stopped by a teardown in progress.
            26..=28 => {}
            code => {
                pipe.errors += 1;
                if pipe.errors > ERRORS_BEFORE_TEARDOWN {
                    log::error!(
                        "[usb] port {port}: interrupt-IN failed {} times, last code={code}",
                        pipe.errors
                    );
                    self.teardown(index, "interrupt-IN errors");
                    return;
                }
                let recovered = self
                    .reset_pipe(index, dci, endpoint)
                    .and_then(|()| self.queue_report(index));
                if let Err(error) = recovered {
                    log::error!("[usb] port {port}: interrupt-IN recovery after code={code} FAILED: {error}");
                    self.teardown(index, "interrupt-IN recovery failed");
                }
            }
        }
    }

    fn tick_keyboards(&mut self) {
        let now = now();
        let typematic = crate::drivers::hid_boot::typematic();
        for device in &mut self.devices {
            if let Some(pipe) = device.keyboard.as_mut() {
                pipe.state.set_typematic(typematic);
                let mut event = None;
                pipe.state.tick(now, &mut |code, value| {
                    event = Some(crate::input::hardware::Event {
                        kind: input_abi::kind::KEY, code, value,
                    });
                });
                if let (Some(event), Some(input)) = (event, pipe.input) {
                    crate::input::stream::publish_hardware(input, &[event, Default::default()], false);
                }
            }
        }
    }

    /// One Port Status Change Event: acknowledge the port's change bits, tear
    /// down a device that left (or was replaced), and attach a new connection.
    fn port_changed(&mut self, port: u8) {
        if port == 0 || port > self.ports {
            return;
        }
        let status = self.portsc(port);
        self.port_action(port, status & PORT_CHANGES);
        self.detach_departed(port, status);
        // Only a connect change attaches: our own port resets also post
        // events, and a device whose attach used its resets is not retried.
        if status & CCS != 0 && status & CSC != 0 {
            self.attach(port);
        }
    }

    /// Tear down the device on `port` when the port's `status` says that it
    /// left or was replaced.
    fn detach_departed(&mut self, port: u8, status: u32) {
        if let (Some(why), Some(index)) = (departure(status), self.devices.iter().position(|d| d.port == port)) {
            self.teardown(index, why);
        }
    }

    /// Enumerate and configure the device on `port`, resetting it while
    /// it is refused and resets are left.
    pub(super) fn attach(&mut self, port: u8) {
        self.within(ports::BUDGET, |controller| {
            let first = controller.attach_once(port, 0);
            recovery::reset_while_refused(&mut Reattach { controller, port }, first, 0);
        });
    }

    /// Configure what a device has besides a boot keyboard. One without a configuration, a hub
    /// that cannot be used, and one that there is no room for have failed. The others go on
    /// without an interface that did not answer.
    fn attach_others(&mut self, index: usize) -> Result<(), &'static str> {
        if let Err(error) = self.attach_pointers(index) {
            let device = &self.devices[index];
            log::error!("[usb] port {}: pointer attach FAILED: {error}", device.port);
            if error == NO_ROOM || device.inventory.as_ref().is_some_and(|info| info.active == 0) {
                return Err(error);
            }
        }
        self.attach_hub(index)
    }

    pub(super) fn attach_once(&mut self, port: u8, resets: u32) -> Attach {
        match self.enumerate(port) {
            Ok(()) => {
                let index = self.devices.len() - 1;
                recovery::set_up(&mut Fresh { controller: self, index, resets })
            }
            Err(error) => {
                // Do not retry if enumeration could not return the slot.
                log::error!("[usb] port {port}: attach FAILED: {}", error.reason());
                error.outcome()
            }
        }
    }

    /// The device goes, with all that is behind it. False if the controller did not give its
    /// slot back.
    pub(super) fn teardown(&mut self, mut index: usize, why: &str) -> bool {
        if self.devices[index].hub.is_some() {
            index = self.teardown_behind(index);
        }
        let mut device = self.devices.remove(index);
        super::USB.lock()[device.address as usize] = None;
        device.programs.pull_out();
        for pipe in &mut device.pointers {
            pipe.unregister();
        }
        if let Some((_, sent)) = device.line.trbs().and_then(|[trb, ..]| device.line.ended(trb)) {
            sent.finish(Err(crate::syscall::errno::ENODEV));
        }
        if !device.pointers.is_empty() {
            crate::input::pointer::release(device.port);
            super::pointer::detached(device.port);
        }
        if let Some(pipe) = device.keyboard.as_mut() {
            pipe.state.release_all(&mut |_, _| {});
            if let Some(input) = pipe.input.take() {
                crate::input::hardware::unregister(input);
            }
        }
        let (port, slot, keyboard) = (device.port, device.slot, device.keyboard.is_some());
        let reclaimed = self.reclaim(device);
        self.gave_up(port);
        match (keyboard, reclaimed) {
            (true, Some(pages)) => log::info!(
                "[usb] boot keyboard detached: port={port} slot={slot} {why}; endpoints stopped, \
                 slot disabled, {pages} pages returned, keys and repeat released"
            ),
            (false, Some(pages)) => log::info!(
                "[usb] port {port}: device detached ({why}); slot {slot} disabled, {pages} pages returned"
            ),
            (_, None) => log::error!(
                "[usb] port {port}: slot {slot} ({why}) not reclaimed; its memory stays with the controller"
            ),
        }
        reclaimed.is_some()
    }

    /// Stop each endpoint, take its events, disable the slot, clear its DCBAA
    /// entry and return the device's memory (4.6.4, 4.6.9). Returns the pages
    /// freed; an empty result when the controller did not give the slot back,
    /// in which case the memory stays pinned for it. One that is still plugged
    /// in behind a hub is cut off before its address can be another's.
    pub(super) fn reclaim(&mut self, device: Device) -> Option<usize> {
        let slot = device.slot;
        self.silence(device.port);
        let dcis = core::iter::once(1)
            .chain(device.keyboard.as_ref().map(|p| p.dci))
            .chain(device.pointers.iter().map(|p| p.dci))
            .chain(device.pointers.iter().filter_map(super::pointer::Pipe::out_dci))
            .chain(device.programs.dcis())
            .chain(device.hub.as_ref().map(|hub| hub.pipe.endpoint.dci()));
        for dci in dcis {
            match self.command_code(spec::stop_endpoint(slot, dci)) {
                // Stopped, or not running (halted, stopped or not yet enabled).
                Ok(1) | Ok(19) => {}
                Ok(code) => log::warn!("[usb] slot {slot}: Stop Endpoint {dci} code={code}"),
                Err(error) => {
                    log::error!("[usb] slot {slot}: Stop Endpoint {dci}: {error}");
                    return None;
                }
            }
        }
        // Each Stopped Transfer Event precedes its command's completion (4.6.9).
        self.completions
            .retain(|e| !(e.kind() == 32 && e.slot() == slot));
        match self.command_code(spec::disable_slot(slot)) {
            Ok(1) => {}
            Ok(code) => {
                log::error!("[usb] slot {slot}: Disable Slot code={code}");
                return None;
            }
            Err(error) => {
                log::error!("[usb] slot {slot}: Disable Slot: {error}");
                return None;
            }
        }
        self.dcbaa.put64(slot as usize * 8, 0);
        let mut pages = device.output.release()
            + device.input.release()
            + device.ep0.memory.release()
            + device.data.release();
        if let Some(pipe) = device.keyboard {
            pages += pipe.ring.memory.release() + pipe.buffer.release();
        }
        for pipe in device.pointers {
            pages += pipe.release();
        }
        if let Some(hub) = device.hub {
            pages += hub.pipe.release();
        }
        Some(pages + device.programs.release())
    }

    /// Once per console boot: detach and reattach each boot keyboard
    /// `REPLUG_ROUNDS` times so the teardown and attach paths run on the
    /// machine, repeatedly. With port power control (HCCPARAMS1.PPC, 5.3.6)
    /// the port is powered off and on; a powered-off port reports no detach
    /// (5.4.8), so the teardown is taken here, and the attach follows the
    /// connection the port reports once powered (4.19.3). Without it, the
    /// port is disabled (PED written 1), torn down and attached again.
    fn replug_exercise(&mut self) {
        // Only a root port can be switched off and on here.
        let own = self.ports;
        let mut ports = self.port_snapshot(true).filter(|port| *port <= own).peekable();
        if ports.peek().is_none() {
            log::info!("[usb] replug exercise: no boot keyboard attached");
            return;
        }
        let power = self.hcc & (1 << 3) != 0;
        for port in ports {
            let mut reattached = 0;
            for round in 1..=REPLUG_ROUNDS {
                if !self
                    .devices
                    .iter()
                    .any(|d| d.port == port && d.keyboard.is_some())
                {
                    break;
                }
                self.replug(port, power, round);
                if self
                    .devices
                    .iter()
                    .any(|d| d.port == port && d.keyboard.is_some())
                {
                    reattached += 1;
                }
            }
            log::info!("[usb] replug exercise: port {port}: reattached {reattached} of {REPLUG_ROUNDS} rounds");
        }
    }

    fn port_snapshot(&self, keyboards: bool) -> impl Iterator<Item = u8> + use<> {
        let mut ports = [0; u8::MAX as usize];
        let mut count = 0;
        for device in self.devices.iter().filter(|d| !keyboards || d.keyboard.is_some()) {
            ports[count] = device.port;
            count += 1;
        }
        ports.into_iter().take(count)
    }

    fn replug(&mut self, port: u8, power: bool, round: u32) {
        let register = 0x400 + (port as usize - 1) * 16;
        if power {
            log::info!(
                "[usb] replug exercise: port {port}: round {round}: port power off, then on"
            );
            wr(self.op, register, spec::port_power_off(self.portsc(port)));
            // 5.4.8: confirm PP before writing it again.
            if super::until(self.op, register, PP, 0, SECOND).is_err() {
                log::error!("[usb] replug exercise: port {port}: PP did not clear");
                return;
            }
            self.port_changed(port);
            delay(100_000_000);
            self.port_action(port, PP);
            if super::until(self.op, register, PP, PP, SECOND).is_err() {
                log::error!("[usb] replug exercise: port {port}: PP did not set");
                return;
            }
            // The device connects once powered; attach it now (CSC), so the
            // next round finds it. Its queued event then reports no change.
            if super::until(self.op, register, CCS, CCS, SECOND).is_err() {
                log::error!("[usb] replug exercise: port {port}: no connection after power on");
                return;
            }
            self.port_changed(port);
        } else {
            log::info!("[usb] replug exercise: port {port}: round {round}: port disable, then reset and attach");
            self.port_action(port, PED);
            if super::until(self.op, register, PED, 0, SECOND).is_err() {
                log::error!("[usb] replug exercise: port {port}: PED did not clear");
                return;
            }
            self.port_changed(port);
            if self.portsc(port) & CCS != 0 {
                self.attach(port);
            }
        }
    }
}

/// Why the device that was attached on a port is not there any more, by the
/// port's PORTSC. None while it is.
fn departure(status: u32) -> Option<&'static str> {
    if status & CCS == 0 {
        Some("disconnected")
    } else if status & PED == 0 {
        Some("port disabled")
    } else if status & CSC != 0 {
        Some("reconnected")
    } else {
        None
    }
}

impl recovery::Events for Controller {
    fn next_port(&mut self) -> Option<u8> {
        self.port_events.pop_front()
    }
    fn waiting(&self) -> &VecDeque<u8> {
        &self.port_events
    }
    fn departed(&self, port: u8) -> bool {
        self.devices.iter().any(|d| d.port == port) && departure(self.portsc(port)).is_some()
    }
    /// The change bits stay latched for `port_changed`, which attaches by them.
    fn detach(&mut self, port: u8) {
        self.detach_departed(port, self.portsc(port));
    }
    fn port_changed(&mut self, port: u8) {
        Controller::port_changed(self, port);
    }
    fn deliver_input(&mut self) {
        Controller::deliver_input(self);
    }
}

/// The hardware side of `recovery::reset_while_refused` for one root port.
struct Reattach<'a> {
    controller: &'a mut Controller,
    port: u8,
}
impl recovery::Port for Reattach<'_> {
    fn connected(&self) -> bool {
        self.controller.portsc(self.port) & CCS != 0 && !self.controller.is_late()
    }
    fn reset(&mut self, reset: u32) -> Attach {
        log::warn!(
            "[usb] port {}: resetting the device ({reset} of {DEVICE_RESETS})",
            self.port
        );
        self.controller.attach_once(self.port, reset)
    }
}

/// A device that was enumerated, and whose port's attach has used `resets` resets.
struct Fresh<'a> {
    controller: &'a mut Controller,
    index: usize,
    resets: u32,
}
impl recovery::Setup for Fresh<'_> {
    fn keyboard(&mut self) -> Result<(), Attach> {
        self.controller.attach_keyboard(self.index, self.resets)
    }
    fn others(&mut self) -> Result<(), &'static str> {
        self.controller.attach_others(self.index)
    }
    fn publish(&mut self) -> Result<(), &'static str> {
        self.controller.publish_device(self.index)
    }
    fn give_back(&mut self, why: &'static str) -> Attach {
        if self.controller.teardown(self.index, why) { Attach::Refused } else { Attach::Settled }
    }
}

/// USB HID on both architectures; the ARM MMIO input driver implements the same trait.
struct SuiteReplay;
static SUITE_REPLAY: SuiteReplay = SuiteReplay;
impl crate::input::control::Replay for SuiteReplay {
    fn replay_keyboard(&self, suppress: bool) -> Result<crate::input::control::Receipt, u64> {
        super::suite_replay::submit(super::suite_replay::Request::Keyboard, suppress)
    }
    fn replay_pointer(&self, x: i32, y: i32, suppress: bool) -> Result<crate::input::control::Receipt, u64> {
        super::suite_replay::submit(super::suite_replay::Request::Pointer(x, y), suppress)
    }
}
pub(super) fn register_pointer_replay() { crate::input::control::register(&SUITE_REPLAY, true); }
impl Controller {
    fn suite_replay(&mut self) {
        let Some((request, suppress)) = super::suite_replay::take() else { return; };
        let result = match request {
            super::suite_replay::Request::Keyboard => self.replay_keyboard_transaction(suppress),
            super::suite_replay::Request::Pointer(x, y) => self.replay_pointer(x, y, suppress),
        };
        super::suite_replay::answer(result);
    }
    fn replay_keyboard_transaction(&mut self, suppress: bool) -> Result<crate::input::control::Receipt, u64> {
        use crate::syscall::errno::{ENODEV, EIO};
        let input = self.devices.iter().find_map(|d| d.keyboard.as_ref()?.input).ok_or(ENODEV as u64)?;
        let scope = crate::test_control::InputReplay::begin(input.id, suppress)?;
        let (index, event) = self.replay_key(&[0, 0, 4, 0, 0, 0, 0, 0]).map_err(|error| {
            log::warn!("[usb] completion replay press refused: {error}");
            EIO as u64
        })?;
        self.keyboard_event(index, event);
        // keyboard_event posts a replacement TD and restarts the endpoint.
        // Preserve main's inter-report interval before stopping it again for
        // the release; a doorbell write alone is not a completed restart.
        delay(10_000_000);
        let (index, event) = self.replay_key(&[0; 8]).map_err(|error| {
            log::warn!("[usb] completion replay release refused: {error}");
            EIO as u64
        })?;
        self.keyboard_event(index, event);
        let pipe = self.devices[index].keyboard.as_ref().ok_or(ENODEV as u64)?;
        let posted = pipe.posted.free().count();
        Ok(crate::input::control::Receipt {
            calls: scope.calls(), posted: (spec::POSTED_TDS - posted) as u32, ring: spec::POSTED_TDS as u32,
        })
    }
}
