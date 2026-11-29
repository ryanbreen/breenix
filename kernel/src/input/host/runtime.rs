//! Serial IRQs only admit into fixed storage. The existing input task owns
//! decoding, publication and acknowledgement output on both architectures.
use super::{Ack, Channel, Packet};
use crate::input::{
    hardware::{Description, Device, Event},
    stream,
};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};
use input_abi::{axis, key, kind, Capability};
use spin::{Mutex, Once};
use super::diagnostics::{self, Count, Site, COMMAND, INPUT, PROGRESS};

struct Devices {
    keyboard: Device,
    pointer: Device,
}
static DEVICES: Once<Devices> = Once::new();
static ARMED: AtomicBool = AtomicBool::new(false);
struct Receiver {
    channel: Channel,
    acks: [Option<Ack>; super::BACKLOG],
    ack_head: usize,
    ack_count: usize,
}
static RECEIVER: Mutex<Receiver> = Mutex::new(Receiver {
    channel: Channel::new(),
    acks: [None; super::BACKLOG],
    ack_head: 0,
    ack_count: 0,
});

pub fn armed() -> bool {
    ARMED.load(Ordering::Acquire)
}

/// Task-context initialization for a suite with a hostkeys declaration. x86's
/// serial task and ARM's PL011 receive path use the same devices and ingress.
pub fn init() -> Result<(), &'static str> {
    if armed() {
        return Ok(());
    }
    DEVICES.try_call_once(|| {
        let mut keys = Vec::new();
        keys.try_reserve_exact(256 + 8).map_err(|_| "host keyboard key allocation")?;
        keys.extend((0..=255).filter_map(crate::drivers::hid_boot::report::usage_code));
        keys.extend([29, 42, 56, 125, 97, 54, 100, 126]);
        keys.sort_unstable();
        keys.dedup();
        let mut capabilities = Vec::new();
        capabilities.try_reserve_exact(keys.len()).map_err(|_| "host keyboard capabilities allocation")?;
        capabilities.extend(keys.into_iter().map(|code| Capability {
            kind: kind::KEY,
            code,
            minimum: 0,
            maximum: 1,
        }));
        let keyboard_desc = Description {
            capabilities,
            keyboard: Some(crate::input::Device::HostKeyboard),
        };
        let known = [
            Capability {
                kind: kind::ABS,
                code: axis::X,
                minimum: 0,
                maximum: 32767
            },
            Capability {
                kind: kind::ABS,
                code: axis::Y,
                minimum: 0,
                maximum: 32767
            },
            Capability {
                kind: kind::KEY,
                code: key::BUTTON_LEFT,
                minimum: 0,
                maximum: 1
            },
            Capability {
                kind: kind::KEY,
                code: key::BUTTON_RIGHT,
                minimum: 0,
                maximum: 1
            },
            Capability {
                kind: kind::KEY,
                code: key::BUTTON_MIDDLE,
                minimum: 0,
                maximum: 1
            },
            Capability {
                kind: kind::REL,
                code: axis::WHEEL,
                minimum: i32::MIN,
                maximum: i32::MAX
            },
        ];
        let mut capabilities = Vec::new();
        capabilities.try_reserve_exact(known.len()).map_err(|_| "host pointer capabilities allocation")?;
        capabilities.extend_from_slice(&known);
        let pointer_desc = Description {
            capabilities,
            keyboard: None,
        };
        let [keyboard, pointer] = stream::register_hardware_devices([keyboard_desc, pointer_desc])?;
        Ok::<_, &'static str>(Devices { keyboard, pointer })
    })?;
    ARMED.store(true, Ordering::Release);
    stream::wake_service();
    Ok(())
}

/// The single driver-facing entry: no waiting, allocation, decode or serial
/// output. A busy/full queue leaves sequence unchanged and sends no ACK, so a
/// numbered sender retries. ACKs for accepted and duplicate packets are deferred.
pub fn serial_line(line: &[u8]) {
    let _call = diagnostics::call(Count::AcceptEnter, Count::AcceptReturn);
    let at = COMMAND.enter(Site::Receiver);
    if !armed() {
        return;
    }
    let Some(mut receiver) = RECEIVER.try_lock() else {
        PROGRESS.note(Count::AcceptBusy);
        return;
    };
    if receiver.ack_count == super::BACKLOG {
        PROGRESS.note(Count::AcceptFull);
        return;
    }
    at.at(Site::AcceptScreen);
    let screen = crate::input::pointer::screen().unwrap_or((0, 0));
    at.at(Site::Accept);
    let Ok(receipt) = receiver
        .channel
        .accept(line, screen)
    else {
        PROGRESS.note(Count::AcceptRejected);
        return;
    };
    if let Some(ack) = receipt.ack {
        let at = (receiver.ack_head + receiver.ack_count) % super::BACKLOG;
        receiver.acks[at] = Some(ack);
        receiver.ack_count += 1;
        diagnostics::LAST_ACCEPT.store(ack.sequence, Ordering::Relaxed);
    }
    super::QUEUED.fetch_add(receipt.added as u64, Ordering::Relaxed);
    PROGRESS.note(Count::Accepted);
    drop(receiver);
    at.at(Site::AcceptNotify);
    stream::notify_host();
}

struct Flight {
    device: Device,
    events: [Event; 32],
    len: usize,
    time_ns: u64,
    keyboard: bool,
}
struct Service {
    keyboard: crate::drivers::hid_boot::report::Keyboard,
    buttons: u8,
    flight: Option<Flight>,
    next_report_ns: u64,
}
static SERVICE: Mutex<Service> = Mutex::new(Service {
    keyboard: crate::drivers::hid_boot::report::Keyboard::new(),
    buttons: 0,
    flight: None,
    next_report_ns: 0,
});

pub(crate) fn drain_one() -> bool {
    let _call = diagnostics::call(Count::DrainEnter, Count::DrainReturn);
    let Some(devices) = DEVICES.get() else {
        return false;
    };
    let at = INPUT.enter(Site::Service);
    let mut service = SERVICE.lock();
    at.at(Site::Receiver);
    let Some(mut receiver) = RECEIVER.try_lock() else {
        return false;
    };
    let ack = if receiver.ack_count == 0 {
        None
    } else {
        let at = receiver.ack_head;
        let ack = receiver.acks[at].take();
        receiver.ack_head = (at + 1) % super::BACKLOG;
        receiver.ack_count -= 1;
        ack
    };
    let packet =
        if service.flight.is_none() && crate::window::events::now_ns() >= service.next_report_ns {
            receiver.channel.pop()
        } else {
            None
        };
    drop(receiver);
    // Serial output is deliberately task-only, after releasing the IRQ's lock.
    if let Some(ack) = ack {
        at.at(Site::Ack);
        let _ack = diagnostics::call(Count::AckEnter, Count::AckReturn);
        let acknowledged_ns = crate::window::events::now_ns();
        if ack.pointer {
            crate::serial_println!("\nBXPTR_ACK {:016x}", ack.sequence);
        } else {
            crate::serial_println!("\nBXKEY_ACK {:016x}", ack.sequence);
        }
        if let Some(ticket) = ack.ticket {
            // W14: the same task-only ACK is visible to the requesting case on
            // both arches. Keep the ordinary wire ACK byte-for-byte unchanged.
            crate::diag_println!("HOSTINPUT_ACK {} {:016x} ticket={} ns={}",
                if ack.pointer { "BXPTR_ACK" } else { "BXKEY_ACK" },
                ack.sequence, ticket, acknowledged_ns);
        }
        diagnostics::LAST_ACK.store(ack.sequence, Ordering::Relaxed);
    }
    if let Some(packet) = packet {
        at.at(Site::Decode);
        let mut flight = Flight {
            device: devices.keyboard,
            events: [Event::default(); 32],
            len: 0,
            time_ns: crate::window::events::now_ns(),
            keyboard: matches!(packet, Packet::Key(_)),
        };
        let mut emit = |kind, code, value| {
            flight.events[flight.len] = Event { kind, code, value };
            flight.len += 1;
        };
        match packet {
            Packet::Key(report) => {
                // Fixed-size reports cannot produce ReportError::Length.
                service
                    .keyboard
                    .report(&report, flight.time_ns, &mut |code, value| {
                        emit(kind::KEY, code, value)
                    })
                    .expect("host boot report length");
            }
            Packet::Pointer(pointer) => {
                flight.device = devices.pointer;
                emit(kind::ABS, axis::X, pointer.x);
                emit(kind::ABS, axis::Y, pointer.y);
                for (bit, code) in [key::BUTTON_LEFT, key::BUTTON_RIGHT, key::BUTTON_MIDDLE]
                    .into_iter()
                    .enumerate()
                {
                    if (service.buttons ^ pointer.buttons) & (1 << bit) != 0 {
                        emit(
                            kind::KEY,
                            code,
                            i32::from(pointer.buttons & (1 << bit) != 0),
                        );
                    }
                }
                service.buttons = pointer.buttons;
                if pointer.wheel != 0 {
                    emit(kind::REL, axis::WHEEL, pointer.wheel);
                }
            }
        }
        emit(kind::SYN, input_abi::syn::REPORT, 0);
        service.flight = Some(flight);
    }
    if let Some(flight) = &service.flight {
        at.at(Site::Publish);
        if stream::drain_hardware(
            flight.device,
            &flight.events[..flight.len],
            flight.time_ns,
            false,
        ).is_err() {
            return false;
        }
        if flight.keyboard {
            service.next_report_ns = crate::window::events::now_ns().saturating_add(10_000_000);
        }
        service.flight = None;
        return true;
    }
    ack.is_some()
}
