//! USB 2.0 hubs, and the devices behind them.
//!
//! Source authority: USB 2.0, chapter 11 (11.12.3 and 11.12.4 for the Status Change endpoint,
//! 11.23.2 for the hub descriptor, and 11.24.2 for the requests), 7.1.7.3 and 9.1.2 (what a new
//! connection needs); xHCI 1.2, 4.3.3 and 6.2.2 (the Slot Context of a hub and of a device behind
//! one), 4.6.6 (a hub's fields are taken with the command that configures its slot), and 4.6.8
//! (the transaction translator after an error).
//!
//! A port of a hub gets a number of the driver's own, after those of the root ports, when a
//! device is first seen there. The rest of the driver uses that number as it does a root
//! port's. The worker looks at one port at a time, so a device that comes and goes behind a hub
//! holds up no other for long. A hub for SuperSpeed is two devices, and only the one for USB
//! 2.0 is used, which every hub has.
use super::programs::{is_its, sent, Pipe};
use super::{delay, now, spec, Controller, Device, Trb, SECOND};
use crate::drivers::usb_config::{self, Kind, Path, HUB};
use alloc::vec::Vec;

/// The ports that a route string can name (xHCI 1.2, 6.2.2).
const PORTS: u8 = 15;
/// Errors in a row of the Status Change endpoint after which the hub is given up.
const ERRORS: u8 = 3;

/// A port's status, and from bit 16 on what of it has changed (tables 11-21 and 11-22).
const CONNECTED: u32 = 1;
const ENABLED: u32 = 1 << 1;
const LOW_SPEED: u32 = 1 << 9;
const HIGH_SPEED: u32 = 1 << 10;
const CONNECTION_CHANGED: u32 = 1 << 16;
const OVER_CURRENT_CHANGED: u32 = 1 << 19;
const RESET_CHANGED: u32 = 1 << 20;
/// Feature selectors (table 11-17).
const PORT_RESET: u16 = 4;
const PORT_POWER: u16 = 8;
const C_PORT_CONNECTION: u16 = 16;
const C_PORT_RESET: u16 = 20;

/// A hub that is in use.
pub(super) struct Hub {
    pub(super) pipe: Pipe,
    /// The ports that it has, and with bit 0 the hub itself.
    ports: u16,
    /// Those to look at.
    changed: u16,
    /// The ports that were not looked at yet.
    new: u16,
    /// Those that had a device when they were looked at last.
    connected: u16,
    errors: u8,
}

impl Hub {
    pub(super) fn waits(&self) -> bool {
        self.changed != 0
    }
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

fn status_of(port: u8) -> u64 {
    spec::setup(0xa3, 0, 0, port.into(), 4)
}
fn set_feature(port: u8, feature: u16) -> u64 {
    spec::setup(0x23, 3, feature, port.into(), 0)
}
fn clear_feature(port: u8, feature: u16) -> u64 {
    spec::setup(0x23, 1, feature, port.into(), 0)
}

impl Controller {
    /// The hub, by its slot, and the port there that `port` stands for. None for a root port.
    fn branch(&self, port: u8) -> Option<(u8, u8)> {
        self.branches.iter().find(|branch| branch.id == port).map(|branch| (branch.slot, branch.port))
    }

    fn at_slot(&self, slot: u8) -> Option<usize> {
        self.devices.iter().position(|device| device.slot == slot)
    }

    /// Whether a device is plugged in at `port`.
    pub(super) fn is_connected(&self, port: u8) -> bool {
        let Some((slot, port)) = self.branch(port) else { return self.portsc(port) & CONNECTED != 0 };
        let hub = self.at_slot(slot).and_then(|index| self.devices[index].hub.as_ref());
        hub.is_some_and(|hub| hub.connected & 1 << port != 0)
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
        let mut device = self.devices.remove(index);
        let read = self.read_descriptor(&mut device, &|_| setup, length, length);
        self.devices.insert(index, device);
        read
    }

    /// Ask a hub to do something.
    fn hub_does(&mut self, slot: u8, setup: u64) -> Result<(), &'static str> {
        let index = self.at_slot(slot).ok_or("the hub is gone")?;
        match self.control(index, setup, &[])? {
            1 => Ok(()),
            _ => Err("the hub refuses a request"),
        }
    }

    fn hub_port(&mut self, slot: u8, port: u8) -> Result<u32, &'static str> {
        let status = self.hub_reads(slot, status_of(port), 4)?;
        let status = <[u8; 4]>::try_from(status).map(u32::from_le_bytes).map_err(|_| "no port status")?;
        if let Some(hub) = self.at_slot(slot).and_then(|index| self.devices[index].hub.as_mut()) {
            hub.connected = hub.connected & !(1 << port) | ((status & CONNECTED) as u16) << port;
        }
        Ok(status)
    }

    /// Reset the port that `port` stands for, and its device. Returns the ID of its speed for
    /// the controller, and the speed.
    pub(super) fn reset_any_port(&mut self, port: u8) -> Result<(u8, u64), &'static str> {
        let Some((slot, port)) = self.branch(port) else { return self.reset_port(port) };
        // 100 ms of a connection that stays (7.1.7.3).
        let end = now() + 2 * SECOND;
        let mut since = now();
        while now() < since + SECOND / 10 {
            let status = self.hub_port(slot, port)?;
            if status & CONNECTED == 0 {
                return Err("device disconnected during debounce");
            }
            if status & CONNECTION_CHANGED != 0 {
                self.hub_does(slot, clear_feature(port, C_PORT_CONNECTION))?;
                since = now();
            }
            if now() >= end {
                return Err("port debounce did not stabilize");
            }
            delay(SECOND / 50);
        }
        self.hub_does(slot, set_feature(port, PORT_RESET))?;
        let end = now() + SECOND;
        loop {
            delay(SECOND / 100);
            let status = self.hub_port(slot, port)?;
            if status & CONNECTED == 0 {
                return Err("device disconnected during reset");
            }
            if status & RESET_CHANGED != 0 {
                self.hub_does(slot, clear_feature(port, C_PORT_RESET))?;
                break;
            }
            if now() >= end {
                return Err("port reset timed out");
            }
        }
        // 10 ms for the device to recover (7.1.7.5).
        delay(SECOND / 100);
        let status = self.hub_port(slot, port)?;
        if status & (CONNECTED | ENABLED) != CONNECTED | ENABLED {
            return Err("port lost enable during reset recovery");
        }
        // The IDs that a controller without its own list has (xHCI 1.2, 7.2.2.1.1).
        let (id, speed) = match status & (LOW_SPEED | HIGH_SPEED) {
            LOW_SPEED => (2, 1_500_000),
            HIGH_SPEED => (3, 480_000_000),
            _ => (1, 12_000_000),
        };
        let root = self.devices[self.at_slot(slot).ok_or("the hub is gone")?].path.ports()[0];
        let own = self.protocols[usize::from(root)].speeds.iter().position(|own| *own == speed);
        Ok((own.map_or(id, |id| id as u8), speed))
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
        let ports = count.min(PORTS);
        for port in 1..=ports {
            self.hub_does(slot, set_feature(port, PORT_POWER))?;
        }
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
        delay(u64::from(power) * SECOND / 500);
        let own = (2u32 << ports).wrapping_sub(1) as u16;
        let device = &mut self.devices[index];
        device.hub = Some(Hub { pipe, ports: own, changed: own & !1, new: own & !1, connected: 0, errors: 0 });
        if let Some(info) = &mut device.inventory {
            info.ports = count;
        }
        log::info!("[usb] hub attached: port={port} path={} slot={slot} speed={speed} bit/s ports={count}", device.path);
        Ok(())
    }

    /// Look at one port of a hub that has news. False when there is none.
    pub(super) fn serve_hubs(&mut self) -> bool {
        let news = |device: &mut Device| {
            let hub = device.hub.as_mut().filter(|hub| hub.waits())?;
            let port = hub.changed.trailing_zeros() as u8;
            hub.changed &= !(1 << port);
            let new = hub.new & 1 << port != 0;
            hub.new &= !(1 << port);
            Some((device.slot, port, new))
        };
        let Some((slot, port, new)) = self.devices.iter_mut().find_map(news) else { return false };
        let looked = if port == 0 { self.hub_changed(slot) } else { self.hub_port_changed(slot, port, new) };
        if let Err(error) = looked {
            log::warn!("[usb] slot {slot}: port {port} of the hub: {error}");
        }
        // It says what changes from now on.
        if let Some(index) = self.at_slot(slot) {
            self.listen_to_hub(index);
        }
        true
    }

    /// Wait for the next change of a hub, once all that it said was looked at. Until then it
    /// would say the same again.
    fn listen_to_hub(&mut self, index: usize) {
        let device = &mut self.devices[index];
        let Some(hub) = device.hub.as_mut().filter(|hub| !hub.waits() && !hub.pipe.is_busy()) else { return };
        let length = usize::from(hub.pipe.endpoint.packet);
        let mut room = Vec::new();
        if room.try_reserve_exact(length).is_err() {
            return log::warn!("[usb] slot {}: no memory for the hub's changes", device.slot);
        }
        hub.pipe.begin(room, length, false);
        let (slot, dci) = (device.slot, hub.pipe.endpoint.dci());
        self.ring_doorbell(slot, u32::from(dci));
    }

    /// The hub's own state: its power supply, or too much current for all of it.
    fn hub_changed(&mut self, slot: u8) -> Result<(), &'static str> {
        let status = self.hub_reads(slot, spec::setup(0xa0, 0, 0, 0, 4), 4)?;
        for (feature, what) in [(0, "power supply"), (1, "over-current")] {
            if status[2] >> feature & 1 != 0 {
                log::warn!("[usb] slot {slot}: the hub's {what} changed: {}", status[0] >> feature & 1);
                self.hub_does(slot, spec::setup(0x20, 1, feature, 0, 0))?;
            }
        }
        Ok(())
    }

    /// As `port_changed` does for a root port. `new` when nobody has looked at it before.
    fn hub_port_changed(&mut self, slot: u8, port: u8, new: bool) -> Result<(), &'static str> {
        let status = self.hub_port(slot, port)?;
        for feature in C_PORT_CONNECTION..=C_PORT_RESET {
            if status >> feature & 1 != 0 {
                self.hub_does(slot, clear_feature(port, feature))?;
            }
        }
        if status & OVER_CURRENT_CHANGED != 0 {
            log::warn!("[usb] slot {slot}: too much current at port {port} of the hub");
        }
        let is_it = |branch: &&Branch| (branch.slot, branch.port) == (slot, port);
        let mut id = self.branches.iter().find(is_it).map(|branch| branch.id);
        let there = id.and_then(|id| self.devices.iter().position(|device| device.port == id));
        let why = if status & CONNECTED == 0 {
            Some("disconnected")
        } else if status & ENABLED == 0 {
            Some("port disabled")
        } else if status & CONNECTION_CHANGED != 0 {
            Some("reconnected")
        } else {
            None
        };
        if let (Some(index), Some(why)) = (there, why) {
            self.teardown(index, why);
        }
        if status & CONNECTED == 0 || !new && status & CONNECTION_CHANGED == 0 {
            return Ok(());
        }
        if id.is_none() {
            let free = |id: &u8| self.branches.iter().all(|branch| branch.id != *id);
            // The numbers of the root ports come first.
            id = (self.ports.checked_add(1).ok_or("no number for the port")?..=u8::MAX).find(free);
            let id = id.ok_or("no number for the port")?;
            self.branches.try_reserve(1).map_err(|_| "USB hub allocation")?;
            self.branches.push(Branch { id, slot, port });
        }
        if let Some(id) = id {
            self.attach(id);
        }
        Ok(())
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
                let all = bits.iter().take(2).rev().fold(0, |all, byte| all << 8 | u16::from(*byte));
                hub.changed |= all & hub.ports;
            }
            26..=28 => return true,
            code => {
                hub.errors += 1;
                log::warn!("[usb] slot {slot}: the hub's endpoint failed: code={code}");
                if hub.errors > ERRORS || self.restart_hub(index).is_err() {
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
        let renewed = cleared.and_then(|code| {
            if code == 1 { self.renew(index, &hub.pipe) } else { Err("the hub refuses a request") }
        });
        self.devices[index].hub = Some(hub);
        renewed
    }

    /// The devices behind a hub go before it does. Returns the hub's place in the list then.
    pub(super) fn teardown_behind(&mut self, index: usize) -> usize {
        let (path, slot) = (self.devices[index].path, self.devices[index].slot);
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
        if let Err(error) = self.hub_does(slot, spec::setup(0x23, 8, value, 1, 0)) {
            log::warn!("[usb] slot {slot}: the hub's translator was not cleared: {error}");
        }
    }
}
