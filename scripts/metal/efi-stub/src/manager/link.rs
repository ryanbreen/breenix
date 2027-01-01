//! The raw frames of the manager's network port, for LACP (docs/metal/README.md, "A grouped port"): a child of the
//! firmware's Managed Network Protocol (UEFI 2.10 section 25.1) that takes the Slow Protocols' frames and shares the
//! port with the firmware's DHCP and HTTP. A timer keeps the partner told while those, or the image that the manager
//! started, hold the processor.
//!
//! The timer and the received frames have their notifications at `TPL_CALLBACK`, so neither interrupts the other, and
//! only they touch the member. The manager reads `state`.
use core::ffi::c_void;
use core::ptr::{self, addr_of, addr_of_mut, null, null_mut};

use metal_efi::group::{Member, State, PATIENCE};
use metal_efi::lacp::{ETHERTYPE_SLOW, FRAME, SLOW_GROUP};
use metal_efi::say;
use metal_efi::uefi::*;

use crate::clock::Clock;

const HEADER: usize = 14;
/// The timer's period, in units of 100 ns.
const TICK: u64 = 1_000_000;

struct Channel {
    boot: *const BootServices,
    network: *mut ManagedNetwork,
    clock: Clock,
    member: Member,
    state: State,
    timer: Event,
    receive: NetworkToken,
    transmit: NetworkToken,
    outgoing: NetworkTransmitData,
    frame: [u8; FRAME],
    sending: bool,
    /// How many frames left, how many came, and the last thing that went wrong.
    counts: [u32; 2],
    failed: Status,
}

impl Channel {
    fn note(&mut self, status: Status) {
        if status != SUCCESS && status != ABORTED {
            self.failed = status;
        }
    }
}

/// The port's membership. It lasts until `close`, or until the firmware ends its boot services.
pub struct Link {
    binding: *mut ServiceBinding,
    child: Handle,
    channel: *mut Channel,
}

/// Whether there is a link, as far as the firmware can tell, and the port's address.
unsafe fn port_mode(network: *mut ManagedNetwork) -> Result<(bool, [u8; 6]), Status> {
    let mut mode: NetworkMode = core::mem::zeroed();
    ok(((*network).get_mode_data)(network, null_mut(), &mut mode))?;
    Ok((mode.media_present_supported == 0 || mode.media_present != 0, mode.current_address[..6].try_into().unwrap()))
}

unsafe extern "efiapi" fn sent(_event: Event, context: *mut c_void) {
    let channel = &mut *context.cast::<Channel>();
    channel.sending = false;
    channel.note(channel.transmit.status);
    channel.counts[0] += u32::from(channel.transmit.status == SUCCESS);
}

unsafe extern "efiapi" fn received(_event: Event, context: *mut c_void) {
    let channel = &mut *context.cast::<Channel>();
    let status = channel.receive.status;
    if status == SUCCESS && !channel.receive.packet.is_null() {
        let data = &*channel.receive.packet.cast::<NetworkReceiveData>();
        let (header, length) = (data.header_length as usize, data.data_length as usize);
        if header == HEADER && length >= FRAME - HEADER {
            let mut frame = [0; FRAME];
            ptr::copy_nonoverlapping(data.media_header.cast::<u8>(), frame.as_mut_ptr(), HEADER);
            ptr::copy_nonoverlapping(data.packet_data.cast::<u8>(), frame[HEADER..].as_mut_ptr(), FRAME - HEADER);
            channel.member.received(&frame, channel.clock.ms());
            channel.counts[1] += 1;
        }
        ((*channel.boot).signal_event)(data.recycle_event);
    }
    channel.note(status);
    if status != ABORTED {
        channel.receive.status = NOT_READY;
        channel.receive.packet = null_mut();
        let status = ((*channel.network).receive)(channel.network, &mut channel.receive);
        channel.note(status);
    }
}

unsafe extern "efiapi" fn tick(_event: Event, context: *mut c_void) {
    let channel = &mut *context.cast::<Channel>();
    let now = channel.clock.ms();
    let link = port_mode(channel.network).is_ok_and(|(link, _)| link);
    if !channel.sending {
        if let Some(frame) = channel.member.tick(link, now) {
            channel.frame = frame;
            // The frame has its header: no addresses beside it.
            channel.outgoing = NetworkTransmitData {
                destination: null_mut(),
                source: null_mut(),
                protocol: 0,
                data_length: (FRAME - HEADER) as u32,
                header_length: HEADER as u16,
                fragment_count: 1,
                fragment: NetworkFragment { length: FRAME as u32, data: channel.frame.as_mut_ptr().cast() },
            };
            channel.transmit.status = NOT_READY;
            channel.transmit.packet = addr_of_mut!(channel.outgoing).cast();
            channel.sending = true;
            let status = ((*channel.network).transmit)(channel.network, &mut channel.transmit);
            channel.note(status);
            if status != SUCCESS {
                channel.sending = false;
            }
        }
    }
    channel.state = channel.member.state(now);
}

impl Link {
    /// Begin to speak LACP on `port`, a handle with the managed network's service binding.
    ///
    /// # Safety
    /// `port` must be a handle of this firmware, and `boot` its boot services.
    pub unsafe fn open(boot: &BootServices, port: Handle, clock: &Clock) -> Result<Self, Status> {
        let mut binding = null_mut();
        ok((boot.handle_protocol)(port, &MANAGED_NETWORK_SERVICE_BINDING, &mut binding))?;
        let binding = binding.cast::<ServiceBinding>();
        let mut child = null_mut();
        ok(((*binding).create_child)(binding, &mut child))?;
        // From here on `close` undoes what was done.
        let mut link = Self { binding, child, channel: null_mut() };
        match link.start(boot, clock) {
            Ok(()) => Ok(link),
            Err(status) => {
                link.close(boot);
                Err(status)
            }
        }
    }

    unsafe fn start(&mut self, boot: &BootServices, clock: &Clock) -> Result<(), Status> {
        let mut network = null_mut();
        ok((boot.handle_protocol)(self.child, &MANAGED_NETWORK, &mut network))?;
        let network = network.cast::<ManagedNetwork>();
        let config = NetworkConfig {
            received_queue_timeout: 0,
            transmit_queue_timeout: 0,
            protocol_type_filter: ETHERTYPE_SLOW,
            unicast: 0,
            multicast: 1,
            broadcast: 0,
            promiscuous: 0,
            flush_queues_on_reset: 1,
            receive_timestamps: 0,
            disable_background_polling: 0,
        };
        ok(((*network).configure)(network, &config))?;
        let mut group = [0; 32];
        group[..6].copy_from_slice(&SLOW_GROUP);
        ok(((*network).groups)(network, 1, &group))?;
        let (_, address) = port_mode(network)?;

        let mut memory = null_mut();
        ok((boot.allocate_pool)(LOADER_DATA, size_of::<Channel>(), &mut memory))?;
        self.channel = memory.cast();
        let token = NetworkToken { event: null_mut(), status: NOT_READY, packet: null_mut() };
        self.channel.write(Channel {
            boot,
            network,
            clock: *clock,
            member: Member::new(address, clock.ms()),
            state: State::Waiting,
            timer: null_mut(),
            receive: token,
            transmit: token,
            outgoing: core::mem::zeroed(),
            frame: [0; FRAME],
            sending: false,
            counts: [0; 2],
            failed: SUCCESS,
        });
        let context = self.channel.cast();
        let channel = self.channel;
        ok((boot.create_event)(EVT_NOTIFY_SIGNAL, TPL_CALLBACK, Some(sent), context, addr_of_mut!((*channel).transmit.event)))?;
        ok((boot.create_event)(EVT_NOTIFY_SIGNAL, TPL_CALLBACK, Some(received), context, addr_of_mut!((*channel).receive.event)))?;
        ok(((*network).receive)(network, addr_of_mut!((*channel).receive)))?;
        ok((boot.create_event)(EVT_TIMER | EVT_NOTIFY_SIGNAL, TPL_CALLBACK, Some(tick), context, addr_of_mut!((*channel).timer)))?;
        ok((boot.set_timer)((*channel).timer, TIMER_PERIODIC, TICK))
    }

    /// Wait until the port is in a group, or is a plain one.
    ///
    /// # Safety
    /// `boot` must be this firmware's boot services.
    pub unsafe fn settle(&self, boot: &BootServices, clock: &Clock) -> bool {
        // The member gives up by itself. This ends the wait if the firmware's timer does not run.
        let end = clock.ms() + 2 * PATIENCE;
        // The notifications write the state between two reads.
        while ptr::read_volatile(addr_of!((*self.channel).state)) == State::Waiting && clock.ms() < end {
            (boot.stall)(10_000);
        }
        let [sent, came] = ptr::read_volatile(addr_of!((*self.channel).counts));
        say!("lacp: {} messages left, {} came ({:#x})", sent, came, ptr::read_volatile(addr_of!((*self.channel).failed)));
        ptr::read_volatile(addr_of!((*self.channel).state)) == State::Grouped
    }

    /// Say no more, and give the port back.
    ///
    /// # Safety
    /// `boot` must be this firmware's boot services.
    pub unsafe fn close(self, boot: &BootServices) {
        let channel = self.channel;
        if !channel.is_null() {
            if !(*channel).timer.is_null() {
                (boot.close_event)((*channel).timer);
            }
            // This returns both tokens as aborted.
            ((*(*channel).network).configure)((*channel).network, null());
            for event in [(*channel).receive.event, (*channel).transmit.event] {
                if !event.is_null() {
                    (boot.close_event)(event);
                }
            }
        }
        let status = ((*self.binding).destroy_child)(self.binding, self.child);
        if status != SUCCESS {
            say!("lacp: the port's child stays ({:#x})", status);
        } else if !channel.is_null() {
            (boot.free_pool)(channel.cast());
        }
    }
}
