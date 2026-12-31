//! USB 2.0 hubs, and the devices behind them.
//!
//! Source authority: USB 2.0, chapter 11 (11.12.3 and 11.12.4 for the Status Change endpoint,
//! 11.23.2 for the hub descriptor, and 11.24.2 for the requests) and 9.1.2 (what a new
//! connection needs); xHCI 1.2, 4.3.3 and 6.2.2 (the Slot Context of a hub and of a device
//! behind one), 4.6.6 (a hub's fields are taken with the command that configures its slot), and
//! 4.6.8 (the transaction translator after an error).
//!
//! `ports` says what is done at a port and when, and this does it. A port of a hub gets a
//! number of the driver's own, after those of the root ports, when a device is first seen
//! there. The rest of the driver uses that number as it does a root port's. The worker does
//! one thing at one port at a time, so a device that comes and goes behind a hub holds up no
//! other for long. A hub for SuperSpeed is two devices, and only the one for USB 2.0 is used,
//! which every hub has.
use super::ports::{self, Ask, Attached, Ports, HIGH_SPEED, LOW_SPEED};
use super::programs::{is_its, sent, Pipe};
use super::recovery::Attach;
use super::{now, spec, Controller, Device, Trb, PATIENCE, SECOND};
use crate::drivers::usb_config::{self, Kind, Path, HUB};
use alloc::vec::Vec;

/// Errors in a row of the Status Change endpoint after which the hub is given up.
const ERRORS: u8 = 3;
const REFUSED: &str = "the hub refuses a request";

/// A hub that is in use.
pub(super) struct Hub {
    pub(super) pipe: Pipe,
    ports: Ports,
    errors: u8,
    /// It is on its way out, and nothing is asked of it any more.
    gone: bool,
}

/// A port of a hub that has had a device.
pub(super) struct Branch {
    /// Its number for the driver.
    id: u8,
    /// The hub's slot, and the port's number there.
    slot: u8,
    port: u8,
}

/// Where a device is.
pub(super) struct Place {
    pub(super) path: Path,
    /// The address of its hub, and 0 at a root port.
    pub(super) parent: u8,
    /// For a slow device behind a fast hub: the slot of the hub that has the transaction
    /// translator, and the port there.
    pub(super) tt: Option<(u8, u8)>,
}

/// The hub in `slot`, as `ports` uses it.
struct At<'a> {
    controller: &'a mut Controller,
    slot: u8,
}

impl ports::Hub for At<'_> {
    fn now(&self) -> u64 {
        now()
    }

    fn ports(&mut self) -> Option<&mut Ports> {
        let index = self.controller.at_slot(self.slot)?;
        let hub = self.controller.devices[index].hub.as_mut().filter(|hub| !hub.gone)?;
        Some(&mut hub.ports)
    }

    fn request(&mut self, ask: Ask) -> Result<u32, &'static str> {
        let slot = self.slot;
        // Of a port, and of the hub itself.
        let kind = |port: u8| if port == 0 { 0x20 } else { 0x23 };
        self.controller.within(PATIENCE, |controller| match ask {
            Ask::Status(port) => {
                let status = controller.hub_reads(slot, spec::setup(kind(port) | 0x80, 0, 0, port.into(), 4), 4)?;
                <[u8; 4]>::try_from(status).map(u32::from_le_bytes).map_err(|_| "no port status")
            }
            Ask::Set(port, feature) => {
                controller.hub_does(slot, spec::setup(kind(port), 3, feature, port.into(), 0)).map(|()| 0)
            }
            Ask::Clear(port, feature) => {
                controller.hub_does(slot, spec::setup(kind(port), 1, feature, port.into(), 0)).map(|()| 0)
            }
        })
    }

    fn attach(&mut self, port: u8, limit: u64) -> Attached {
        let id = match self.controller.branch_at(self.slot, port) {
            Ok(id) => id,
            Err(error) => {
                self.note(port, error);
                return Attached::Never;
            }
        };
        // 10 ms for the device to recover (7.1.7.5).
        if self.controller.pause(SECOND / 100).is_err() {
            return Attached::Never;
        }
        self.controller.by(limit, |controller| controller.attach_behind(id))
    }

    fn detach(&mut self, port: u8, why: &str) {
        let controller = &mut *self.controller;
        let is_it = |branch: &&Branch| (branch.slot, branch.port) == (self.slot, port);
        let Some(id) = controller.branches.iter().find(is_it).map(|branch| branch.id) else { return };
        if let Some(index) = controller.devices.iter().position(|device| device.port == id) {
            controller.teardown(index, why);
        }
    }

    fn note(&mut self, port: u8, what: &str) {
        log::warn!("[usb] slot {}: port {port} of the hub: {what}", self.slot);
    }
}

impl Controller {
    /// The hub, by its slot, and the port there that `port` stands for. None for a root port.
    fn branch(&self, port: u8) -> Option<(u8, u8)> {
        self.branches.iter().find(|branch| branch.id == port).map(|branch| (branch.slot, branch.port))
    }

    /// The number that stands for a hub's port.
    fn branch_at(&mut self, slot: u8, port: u8) -> Result<u8, &'static str> {
        if let Some(branch) = self.branches.iter().find(|branch| (branch.slot, branch.port) == (slot, port)) {
            return Ok(branch.id);
        }
        let free = |id: &u8| self.branches.iter().all(|branch| branch.id != *id);
        // The numbers of the root ports come first.
        let first = self.ports.checked_add(1).ok_or("no number for the port")?;
        let id = (first..=u8::MAX).find(free).ok_or("no number for the port")?;
        self.branches.try_reserve(1).map_err(|_| "USB hub allocation")?;
        self.branches.push(Branch { id, slot, port });
        Ok(id)
    }

    fn at_slot(&self, slot: u8) -> Option<usize> {
        self.devices.iter().position(|device| device.slot == slot)
    }

    fn hubs(&self) -> impl Iterator<Item = (u8, &Ports)> + Clone {
        self.devices.iter().filter_map(|device| Some((device.slot, &device.hub.as_ref()?.ports)))
    }

    /// Whether each port of each hub was looked at, and what is there was attached or given up.
    pub(super) fn hubs_settled(&self) -> bool {
        self.hubs().all(|(_, ports)| ports.is_settled())
    }

    /// When `serve_hubs` has something to do.
    pub(super) fn hubs_due(&self) -> Option<u64> {
        if self.hubs().any(|(_, ports)| ports.is_lost()) { Some(0) } else { ports::due(self.hubs()) }
    }

    /// Where a device of `speed` is that is plugged in at `port`.
    pub(super) fn place(&self, port: u8, speed: u64) -> Result<Place, &'static str> {
        let Some((slot, port)) = self.branch(port) else {
            return Ok(Place { path: Path::root(port), parent: 0, tt: None });
        };
        let hub = &self.devices[self.at_slot(slot).ok_or("its hub is gone")?];
        let path = hub.path.under(port).ok_or("behind too many hubs")?;
        let tt = match (speed, hub.speed) {
            (480_000_000.., _) => None,
            (_, 480_000_000) => Some((slot, port)),
            _ => hub.tt,
        };
        Ok(Place { path, parent: hub.address, tt })
    }

    /// Ask a hub for `length` bytes.
    fn hub_reads(&mut self, slot: u8, setup: u64, length: u16) -> Result<Vec<u8>, &'static str> {
        let index = self.at_slot(slot).ok_or("the hub is gone")?;
        self.settle_report(index);
        let began = now();
        let mut device = self.devices.remove(index);
        let read = self.read_descriptor(&mut device, &|_| setup, length, length);
        self.devices.insert(index, device);
        self.others(began);
        read
    }

    /// Ask a hub to do something.
    fn hub_does(&mut self, slot: u8, setup: u64) -> Result<(), &'static str> {
        let index = self.at_slot(slot).ok_or("the hub is gone")?;
        match self.control(index, setup, &[])? {
            1 => Ok(()),
            _ => Err(REFUSED),
        }
    }

    /// Have the device at `port` in the state Default, enabled and with address 0. Returns
    /// the ID of its speed for the controller, and the speed. `ports` has reset one behind a
    /// hub already.
    pub(super) fn reach(&mut self, port: u8) -> Result<(u8, u64), &'static str> {
        let Some((slot, port)) = self.branch(port) else { return self.reset_port(port) };
        let hub = &self.devices[self.at_slot(slot).ok_or("the hub is gone")?];
        let status = hub.hub.as_ref().ok_or("the hub is gone")?.ports.status(port);
        // The IDs that a controller without its own list has (xHCI 1.2, 7.2.2.1.1).
        let (id, speed) = match status & (LOW_SPEED | HIGH_SPEED) {
            LOW_SPEED => (2, 1_500_000),
            HIGH_SPEED => (3, 480_000_000),
            _ => (1, 12_000_000),
        };
        let root = hub.path.ports()[0];
        let own = self.protocols[usize::from(root)].speeds.iter().position(|own| *own == speed);
        Ok((own.map_or(id, |id| id as u8), speed))
    }

    /// Enumerate and configure the device at a hub's port, once.
    fn attach_behind(&mut self, port: u8) -> Attached {
        let outcome = self.attach_once(port, 0);
        let Some(index) = self.devices.iter().position(|device| device.port == port) else {
            return if outcome == Attach::Refused { Attached::Fails } else { Attached::Never };
        };
        self.attach_others(index);
        if let Err(error) = self.publish_device(index) {
            log::error!("[usb] port {port}: {error}");
        }
        Attached::Works
    }

    /// A device behind a hub hears nothing any more, before its address can be another's.
    /// Nothing for one at a root port, which has its wires for itself.
    pub(super) fn silence(&mut self, port: u8) {
        if let Some((slot, port)) = self.branch(port) {
            ports::silence(&mut At { controller: self, slot }, port);
        }
    }

    /// The device at `port` is not used any more, whatever its port says.
    pub(super) fn gave_up(&mut self, port: u8) {
        let Some((slot, port)) = self.branch(port) else { return };
        if let Some(ports) = ports::Hub::ports(&mut At { controller: self, slot }) {
            ports.gave_up(port);
        }
    }

    /// Set up a hub, so that its ports are looked at. Does nothing for another device.
    pub(super) fn attach_hub(&mut self, index: usize) -> Result<(), &'static str> {
        let device = &self.devices[index];
        let (slot, port, speed) = (device.slot, device.port, device.speed);
        let Some(info) = &device.inventory else { return Ok(()) };
        let Some(interface) = usb_config::interfaces(info.configuration()).find(|own| own[5] == HUB) else {
            return Ok(());
        };
        if speed > 480_000_000 || device.path.under(1).is_none() {
            log::info!("[usb] port {port}: a hub for SuperSpeed, or the sixth in a row, is not used");
            return Ok(());
        }
        let number = interface[2];
        let endpoints = usb_config::endpoints(info.configuration(), speed).map_err(|_| "USB hub allocation")?;
        let changes = |own: &&usb_config::Endpoint| own.interface == number && own.kind == Kind::Interrupt && own.is_in();
        let endpoint = *endpoints.iter().find(changes).ok_or("a hub without its endpoint")?;
        let own = self.hub_reads(slot, spec::setup(0xa0, 6, 0x2900, 0, 8), 8)?;
        let &[_, 0x29, count, low, _, power, ..] = own.as_slice() else { return Err("invalid hub descriptor") };
        let pipe = Pipe::new(endpoint, self.address64)?;
        // Hub, Number of Ports, and for a fast one how long its translator thinks. It is used
        // with one translator for all ports, as it is without another setting of its interface.
        let think = if speed == 480_000_000 { u32::from(low >> 5 & 3) << 16 } else { 0 };
        match self.configure_pipes(index, core::slice::from_ref(&pipe), 0, [1 << 26, u32::from(count) << 24, think]) {
            Ok(1) => {}
            Ok(_) => {
                pipe.release();
                return Err("Configure Endpoint refused the hub");
            }
            Err(error) => {
                // It stays with the controller until the slot is given back.
                self.devices[index].programs.keep(pipe);
                return Err(error);
            }
        }
        // All ports have one switch if the lowest two bits are 0.
        let ports = Ports::new(count, low & 3 == 0, u64::from(power) * SECOND / 500, now());
        let device = &mut self.devices[index];
        device.hub = Some(Hub { pipe, ports, errors: 0, gone: false });
        if let Some(info) = &mut device.inventory {
            info.ports = count;
        }
        log::info!("[usb] hub attached: port={port} path={} slot={slot} speed={speed} bit/s ports={count}", device.path);
        self.listen_to_hub(index);
        Ok(())
    }

    /// Do one thing at the port that has waited longest, if one is due.
    pub(super) fn serve_hubs(&mut self) {
        let lost = |device: &Device| device.hub.as_ref().is_some_and(|hub| hub.ports.is_lost());
        while let Some(index) = self.devices.iter().position(lost) {
            log::warn!("[usb] port {}: the hub is not used until it is plugged in again", self.devices[index].port);
            self.teardown(index, "the hub does not answer");
        }
        let Some(turn) = ports::next(self.hubs(), now()) else { return };
        let slot = turn.hub;
        if let Err(error) = ports::step(&mut At { controller: self, slot }, turn.port, turn.free) {
            log::warn!("[usb] slot {slot}: port {} of the hub: {error}", turn.port);
        }
        // It says what changes from now on.
        if let Some(index) = self.at_slot(slot) {
            self.listen_to_hub(index);
        }
    }

    /// Wait for the next change of a hub, once all that it said was looked at. Until then it
    /// would say the same again.
    fn listen_to_hub(&mut self, index: usize) {
        let device = &mut self.devices[index];
        let Some(hub) = device.hub.as_mut().filter(|hub| !hub.ports.has_news() && !hub.pipe.is_busy()) else { return };
        let length = usize::from(hub.pipe.endpoint.packet);
        let mut room = Vec::new();
        if room.try_reserve_exact(length).is_err() {
            return log::warn!("[usb] slot {}: no memory for the hub's changes", device.slot);
        }
        hub.pipe.begin(room, length, false);
        let (slot, dci) = (device.slot, hub.pipe.endpoint.dci());
        self.ring_doorbell(slot, u32::from(dci));
    }

    /// A Transfer Event of a hub's Status Change endpoint. False when it is another's.
    pub(super) fn hub_event(&mut self, event: Trb) -> bool {
        let is_it = |device: &Device| {
            device.hub.as_ref().is_some_and(|hub| {
                is_its(&event, device.slot, hub.pipe.endpoint.dci()) && hub.pipe.has(event.parameter & !15)
            })
        };
        let Some(index) = self.devices.iter().position(is_it) else { return false };
        let slot = self.devices[index].slot;
        let Some(hub) = self.devices[index].hub.as_mut() else { return true };
        let (bits, _) = hub.pipe.take(|td| sent(td, &event));
        match event.code() {
            1 | 13 => {
                hub.errors = 0;
                hub.ports.tell(bits.iter().take(2).rev().fold(0, |all, byte| all << 8 | u16::from(*byte)), now());
            }
            26..=28 => return true,
            code => {
                hub.errors += 1;
                log::warn!("[usb] slot {slot}: the hub's endpoint failed: code={code}");
                if hub.errors > ERRORS || self.within(PATIENCE, |own| own.restart_hub(index)).is_err() {
                    self.teardown(index, "the hub's endpoint failed");
                    return true;
                }
            }
        }
        self.listen_to_hub(index);
        true
    }

    /// Clear the halt of a hub's endpoint, in the hub and in the controller.
    fn restart_hub(&mut self, index: usize) -> Result<(), &'static str> {
        let Some(hub) = self.devices[index].hub.take() else { return Ok(()) };
        let cleared = self.control(index, spec::clear_endpoint_halt(hub.pipe.endpoint.address), &[]);
        let renewed = cleared.and_then(|code| if code == 1 { self.renew(index, &hub.pipe) } else { Err(REFUSED) });
        self.devices[index].hub = Some(hub);
        renewed
    }

    /// The devices behind a hub go before it does, and with its own port disabled, or its plug
    /// out, they hear nothing any more. Returns the hub's place in the list then.
    pub(super) fn teardown_behind(&mut self, index: usize) -> usize {
        let (path, slot, port) = (self.devices[index].path, self.devices[index].slot, self.devices[index].port);
        self.silence(port);
        let is_hub = |device: &&mut Device| device.path == path || device.path.is_behind(&path);
        self.devices.iter_mut().filter(is_hub).filter_map(|device| device.hub.as_mut()).for_each(|hub| hub.gone = true);
        while let Some(child) = self.devices.iter().position(|device| device.path.is_behind(&path)) {
            self.teardown(child, "its hub is gone");
        }
        self.branches.retain(|branch| branch.slot != slot);
        self.at_slot(slot).unwrap_or(index)
    }

    /// After an error the hub's translator can still hold a packet of a slow device's control
    /// or bulk endpoint, of `dci`, and would take no other (11.24.2.3).
    pub(super) fn clear_translator(&mut self, tt: Option<(u8, u8)>, address: u8, dci: u8) {
        let Some((slot, _)) = tt else { return };
        let (kind, reads) = if dci == 1 { (0, 0) } else { (2, u16::from(dci & 1)) };
        let value = u16::from(dci / 2) | u16::from(address) << 4 | kind << 11 | reads << 15;
        let done = self.within(PATIENCE, |own| own.hub_does(slot, spec::setup(0x23, 8, value, 1, 0)));
        if let Err(error) = done {
            log::warn!("[usb] slot {slot}: the hub's translator was not cleared: {error}");
        }
        if let Some(ports) = ports::Hub::ports(&mut At { controller: self, slot }) {
            ports.answered(done.is_ok() || done == Err(REFUSED));
        }
    }
}
