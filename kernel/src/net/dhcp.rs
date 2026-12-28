//! DHCP configuration and lease maintenance (RFC 2131, RFC 2132).
//! Network maintenance workers maintain leases; readers independently enforce
//! expiry even when maintenance is delayed.

use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};
use spin::Mutex;

use super::counters::{self, Mib};
use super::interface::{self, LeaseRoute, LEASE_EXTRA_ROUTES};
use super::{ethernet, ipv4, udp};

pub(crate) const CLIENT_PORT: u16 = 68;
pub(crate) const SERVER_PORT: u16 = 67;

/// RFC 2131 section 3: the options field starts with this cookie.
const MAGIC_COOKIE: [u8; 4] = [99, 130, 83, 99];
/// op through file: the fixed BOOTP header in front of the cookie.
const FIXED_LEN: usize = 236;
/// RFC 1542 section 2.1: relay agents may drop BOOTP messages shorter than this.
const MIN_MESSAGE_LEN: usize = 300;
/// RFC 2131 section 2: ask servers and relays to broadcast their replies.
const FLAG_BROADCAST: u16 = 0x8000;

const OPT_PAD: u8 = 0;
const OPT_SUBNET_MASK: u8 = 1;
const OPT_ROUTER: u8 = 3;
const OPT_DNS: u8 = 6;
const OPT_MTU: u8 = 26;
const OPT_NTP: u8 = 42;
const OPT_REQUESTED_IP: u8 = 50;
const OPT_LEASE_TIME: u8 = 51;
const OPT_OVERLOAD: u8 = 52;
const OPT_RENEWAL: u8 = 58;
const OPT_REBINDING: u8 = 59;
const OPT_MESSAGE_TYPE: u8 = 53;
const OPT_SERVER_ID: u8 = 54;
const OPT_PARAMETER_LIST: u8 = 55;
/// RFC 3442: routes with their netmasks.
const OPT_CLASSLESS_ROUTES: u8 = 121;
const OPT_END: u8 = 255;

/// The parameter request list, and the end of the options. RFC 3442 wants the
/// classless routes asked for ahead of the router.
const PARAMETERS: [u8; 12] = [
    OPT_PARAMETER_LIST,
    9,
    OPT_SUBNET_MASK,
    OPT_CLASSLESS_ROUTES,
    OPT_ROUTER,
    OPT_DNS,
    OPT_MTU,
    OPT_NTP,
    OPT_LEASE_TIME,
    OPT_RENEWAL,
    OPT_REBINDING,
    OPT_END,
];

const DHCPDISCOVER: u8 = 1;
const DHCPOFFER: u8 = 2;
const DHCPREQUEST: u8 = 3;
const DHCPDECLINE: u8 = 4;
const DHCPACK: u8 = 5;
const DHCPNAK: u8 = 6;
const DHCPRELEASE: u8 = 7;

/// How long each attempt waits for the OFFER, and then for the ACK. Three
/// attempts bound a network with no server to 10 s waiting for offers. Attempts
/// retransmit the DISCOVER in one transaction, so an OFFER that answers an
/// earlier copy after that copy's wait still counts.
const ATTEMPT_TIMEOUTS_MS: [u64; 3] = [4_000, 4_000, 2_000];

/// The reply the running exchange waits for; zero while none runs, so the
/// receive hook costs one atomic load on every other boot.
static AWAITED: AtomicU8 = AtomicU8::new(0);
static XID: AtomicU32 = AtomicU32::new(0);
static REQUEST_SENT: AtomicU64 = AtomicU64::new(0);
/// The interface's hardware address, in the low 48 bits.
static CLIENT_MAC: AtomicU64 = AtomicU64::new(0);
static REPLY: Mutex<Option<Reply>> = Mutex::new(None);
static LEASE: Mutex<Option<Lease>> = Mutex::new(None);
static NEXT_ATTEMPT: AtomicU64 = AtomicU64::new(0);
static CARRIER: AtomicBool = AtomicBool::new(true);
// Seven requests allow the 4, 8, 16, 32, 64, 64 second backoff to reach its cap.
const REBOOT_REQUEST_LIMIT: u8 = 7;
static REBOOT_REQUESTS: AtomicU8 = AtomicU8::new(0);
static RETRY_RANDOM: AtomicU32 = AtomicU32::new(0);
// 0 = bound, 1 = INIT-REBOOT, 2 = renewing, 3 = rebinding.
static MAINTENANCE_STATE: AtomicU8 = AtomicU8::new(0);
static REVALIDATE: AtomicBool = AtomicBool::new(false);
static PROBING: AtomicBool = AtomicBool::new(false);
static PROBE_IP: AtomicU32 = AtomicU32::new(0);
static CONFLICT: AtomicBool = AtomicBool::new(false);

/// Why the client is stopped (`HELD`), and the request the worker has not
/// finished (`REQUESTED`). They share a word so that an address set by hand
/// cancels the requests made before it, the one being worked on included.
static CONTROL: AtomicU8 = AtomicU8::new(0);
// 0 = the client runs, then the two below.
const HELD: u8 = 0b0011;
/// The lease was released; a renew request starts the client again.
const HELD_RELEASED: u8 = 1;
/// The administrator set or removed the address; so does a renew request here.
const HELD_STATIC: u8 = 2;
// 0 = no request, then `Request`.
const REQUESTED: u8 = 0b1100;

/// What an administrator can ask of the client (`netdevice`'s private ioctls).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Request {
    Release = 1 << 2,
    Renew = 2 << 2,
}

/// How the last request ended, as an `Outcome`.
static LAST_OUTCOME: AtomicU8 = AtomicU8::new(0);

/// How one turn of the client ended.
#[derive(Clone, Copy)]
#[repr(u8)]
enum Outcome {
    Idle,
    Released,
    Acquired,
    Renewed,
    NoCarrier,
    Unanswered,
    Refused,
    Expired,
}

/// `Outcome`'s names in /proc/breenix/dhcp.
const OUTCOMES: [&str; 8] = [
    "none", "released", "acquired", "renewed", "no-carrier", "unanswered", "refused", "expired",
];

/// Queue `request` for the network worker, which runs the client.
pub fn request(request: Request) {
    let _ = CONTROL.fetch_update(Ordering::AcqRel, Ordering::Acquire, |control| {
        Some(control & HELD | request as u8)
    });
    super::wake_dhcp_worker();
}

/// True while the client may not configure the interface.
pub(crate) fn held() -> bool {
    CONTROL.load(Ordering::Acquire) & HELD != 0
}

/// Stop the client: the administrator has set the interface's address. A
/// request made before this no longer stands.
pub(crate) fn hold_static() {
    CONTROL.store(HELD_STATIC, Ordering::Release);
}

/// Forget the lease after `hold_static`, without telling the server: its
/// address may still be in use by connections on other aliases' networks.
pub(crate) fn forget_lease() {
    let _ = set_lease(None, false);
}

/// The link state the network worker last reported.
pub fn carrier() -> bool {
    CARRIER.load(Ordering::Acquire)
}

/// Record the lease and configure the interface with it. Returns the lease in
/// force, if any: a client stopped while the exchange ran does not get one.
/// Connections and IPv6 follow an MTU that this changes, as they do one that
/// the administrator sets (`control::interface`).
fn set_lease(lease: Option<Lease>, link_returned: bool) -> Option<Lease> {
    let before = super::config().mtu;
    let lease = lease.filter(|lease| super::configure_lease(Some(lease), link_returned));
    if lease.is_none() {
        super::configure_lease(None, false);
    }
    {
        let _guard = super::net_lock_guard();
        *LEASE.lock() = lease;
    }
    let mtu = super::config().mtu;
    if mtu != before {
        super::tcp::limit_mss(mtu);
        super::inet6::refresh();
    }
    lease
}

pub(crate) fn now() -> u64 {
    let (seconds, nanos) = crate::time::get_monotonic_time_ns();
    seconds.saturating_mul(1_000_000_000).saturating_add(nanos)
}

/// The configuration a server's ACK assigned.
#[derive(Clone, Copy, Debug)]
pub struct Lease {
    pub ip_addr: [u8; 4],
    pub subnet_mask: [u8; 4],
    pub gateway: [u8; 4],
    pub routes: [Option<LeaseRoute>; LEASE_EXTRA_ROUTES],
    pub mtu: Option<u16>,
    pub nameservers: [Option<[u8; 4]>; 3],
    pub ntp_servers: [Option<[u8; 4]>; 3],
    pub server: [u8; 4],
    pub expires_at: u64,
    pub renew_at: u64,
    pub rebind_at: u64,
}

impl Lease {
    /// What the lease sets on the interface.
    pub(crate) fn configuration(&self) -> interface::Lease {
        interface::Lease {
            ip: self.ip_addr,
            mask: self.subnet_mask,
            gateway: self.gateway,
            routes: self.routes,
            mtu: self.mtu,
            expires_at: self.expires_at,
        }
    }
}

/// The classless routes of a message, read as they come: their option may be in
/// parts, which can end within a route (RFC 3396), and may be of any length.
#[derive(Clone, Copy)]
struct ClasslessRoutes {
    /// The message has the option.
    given: bool,
    /// The first `len` bytes of the next route: the length of its prefix, as
    /// many bytes of the destination as that covers, and the router, 0.0.0.0 for
    /// a destination on the wire.
    entry: [u8; 9],
    len: usize,
    /// The router of the default route, 0.0.0.0 without one.
    gateway: [u8; 4],
    /// The first of the other routes. There is room for no more.
    routes: [Option<LeaseRoute>; LEASE_EXTRA_ROUTES],
}

impl ClasslessRoutes {
    const NONE: Self =
        Self { given: false, entry: [0; 9], len: 0, gateway: [0; 4], routes: [None; LEASE_EXTRA_ROUTES] };

    fn add(&mut self, part: &[u8]) {
        self.given |= !part.is_empty();
        for &byte in part {
            // After a prefix that is none, nothing says where a route begins.
            if self.len > 0 && self.entry[0] > 32 {
                return;
            }
            self.entry[self.len] = byte;
            self.len += 1;
            let covered = usize::from(self.entry[0]).div_ceil(8);
            if self.len == 1 + covered + 4 {
                self.len = 0;
                self.take(covered);
            }
        }
    }

    /// Take the route in `entry`, with `covered` bytes of its destination.
    fn take(&mut self, covered: usize) {
        let prefix = self.entry[0];
        let (mut dst, mut router) = ([0; 4], [0; 4]);
        dst[..covered].copy_from_slice(&self.entry[1..1 + covered]);
        router.copy_from_slice(&self.entry[1 + covered..5 + covered]);
        if prefix == 0 {
            self.gateway = router;
            return;
        }
        let mask = u32::MAX << (32 - prefix);
        // RFC 3442: the bits of the destination outside its prefix count as zero.
        let dst = (u32::from_be_bytes(dst) & mask).to_be_bytes();
        if let Some(route) = LeaseRoute::new(dst, mask.to_be_bytes(), router) {
            if let Some(free) = self.routes.iter_mut().find(|slot| slot.is_none()) {
                *free = Some(route);
            }
        }
    }
}

#[derive(Clone, Copy)]
struct Reply {
    kind: u8,
    yiaddr: [u8; 4],
    subnet_mask: Option<[u8; 4]>,
    router: Option<[u8; 4]>,
    classless: ClasslessRoutes,
    mtu: Option<u16>,
    nameservers: [Option<[u8; 4]>; 3],
    ntp_servers: [Option<[u8; 4]>; 3],
    server: Option<[u8; 4]>,
    lease_secs: Option<u32>,
    renewal: Option<u32>,
    rebinding: Option<u32>,
}

/// Whether the interface's address is to come from DHCP: also before carrier and
/// the first exchange, and after a lease expires.
pub fn configuration_required() -> bool {
    super::uses_dhcp() && CONTROL.load(Ordering::Acquire) & HELD != HELD_STATIC
}

/// Obtain a lease for the interface whose hardware address is `mac`.
/// Returns `None` when no server completed the exchange.
pub fn acquire(mac: [u8; 6]) -> Option<Lease> {
    CLIENT_MAC.store(mac_to_u64(mac), Ordering::Relaxed);
    let seed = crate::time::tsc::nanoseconds_since_base().unwrap_or(0) as u32;
    XID.store(
        u32::from_be_bytes([mac[2], mac[3], mac[4], mac[5]]) ^ seed,
        Ordering::Relaxed,
    );

    RETRY_RANDOM.store(seed, Ordering::Relaxed);
    MAINTENANCE_STATE.store(0, Ordering::Release);
    let lease = ATTEMPT_TIMEOUTS_MS
        .iter()
        .find_map(|&timeout_ms| attempt(mac, timeout_ms));
    AWAITED.store(0, Ordering::Release);
    let lease = set_lease(lease, false);
    if let Some(lease) = lease {
        lease_event("lease acquired", lease);
    } else {
        log::warn!("[dhcp] acquisition unanswered or refused; address=0.0.0.0");
    }
    lease
}

fn lease_event(event: &str, lease: Lease) {
    let [a, b, c, d] = lease.ip_addr;
    log::info!(
        "[dhcp] {event}: address={a}.{b}.{c}.{d} t1={} t2={} expires={} now={} ns",
        lease.renew_at,
        lease.rebind_at,
        lease.expires_at,
        now()
    );
}

/// The current unexpired lease, including renewed or revalidated leases.
pub fn lease() -> Option<Lease> {
    let _guard = super::net_lock_guard();
    let lease = *LEASE.lock();
    lease.filter(|l| now() < l.expires_at)
}

fn mac_to_u64(mac: [u8; 6]) -> u64 {
    let mut bytes = [0u8; 8];
    bytes[2..].copy_from_slice(&mac);
    u64::from_be_bytes(bytes)
}

fn attempt(mac: [u8; 6], timeout_ms: u64) -> Option<Lease> {
    let offer = exchange(mac, DHCPDISCOVER, None, DHCPOFFER, timeout_ms)?;
    let server = offer.server?;
    if !valid_address(server) || !valid_address(offer.yiaddr) {
        log::warn!(
            "[dhcp] offer refused: invalid server or address={:?}",
            offer.yiaddr
        );
        return None;
    }
    let ack = exchange(
        mac,
        DHCPREQUEST,
        Some((offer.yiaddr, server)),
        DHCPACK,
        timeout_ms,
    );
    let Some(lease) = ack.and_then(|ack| lease_from_ack(ack, offer.yiaddr, Some(server))) else {
        let [a, b, c, d] = offer.yiaddr;
        log::warn!(
            "[dhcp] acquisition request unanswered or refused: address={a}.{b}.{c}.{d} reply={:?}",
            ack.map(|r| r.kind)
        );
        // A new transaction cannot accept a delayed ACK from this one.
        XID.fetch_add(1, Ordering::Relaxed);
        return None;
    };
    // With a netmask of 32 bits no other host is on this wire, and a gateway that
    // answers for every address would look like one that has ours.
    if lease.subnet_mask != [255; 4] && !probe(mac, lease.ip_addr) {
        lease_event("lease refused: address probe failed; DECLINE", lease);
        let message = build_message(
            DHCPDECLINE,
            XID.load(Ordering::Relaxed),
            mac,
            Some((lease.ip_addr, server)),
        );
        let _ = send_message(&message, [0; 4], [255; 4]);
        XID.fetch_add(1, Ordering::Relaxed);
        // RFC 2131: wait at least ten seconds after DECLINE before restarting.
        wait_until(now().saturating_add(10_000_000_000));
        return None;
    }
    if now() >= lease.expires_at {
        lease_event("lease dropped: expired during probe", lease);
        None
    } else {
        Some(lease)
    }
}

fn valid_address(ip: [u8; 4]) -> bool {
    ip[0] != 0 && ip[0] != 127 && ip[0] < 224 && ip != [255; 4]
}

fn lease_from_ack(ack: Reply, requested: [u8; 4], server: Option<[u8; 4]>) -> Option<Lease> {
    let selected = ack.server?;
    if ack.kind != DHCPACK
        || !valid_address(ack.yiaddr)
        || ack.yiaddr != requested
        || !valid_address(selected)
        || server.is_some_and(|s| s != selected)
    {
        return None;
    }
    let seconds = ack.lease_secs?;
    if seconds == 0 {
        return None;
    }
    // RFC 2131: ACK transit time must not extend the server's lease.
    let start = REQUEST_SENT.load(Ordering::Relaxed);
    let infinite = seconds == u32::MAX;
    let duration = u64::from(seconds) * 1_000_000_000;
    let t1 = ack
        .renewal
        .map(|s| u64::from(s) * 1_000_000_000)
        .unwrap_or(duration / 2);
    let t2 = ack
        .rebinding
        .map(|s| u64::from(s) * 1_000_000_000)
        .unwrap_or(duration - duration / 8);
    if !infinite && (t1 == 0 || t1 >= t2 || t2 >= duration) {
        return None;
    }
    // RFC 3442: with classless routes, the router option says nothing.
    let gateway = if ack.classless.given { ack.classless.gateway } else { ack.router.unwrap_or([0; 4]) };
    Some(Lease {
        ip_addr: ack.yiaddr,
        subnet_mask: ack.subnet_mask?,
        gateway,
        routes: ack.classless.routes,
        mtu: ack.mtu.filter(|&mtu| (interface::MIN_MTU..=interface::MAX_MTU).contains(&u32::from(mtu))),
        nameservers: ack.nameservers,
        ntp_servers: ack.ntp_servers,
        server: selected,
        expires_at: if infinite {
            u64::MAX
        } else {
            start.saturating_add(duration)
        },
        renew_at: if infinite {
            u64::MAX
        } else {
            start.saturating_add(t1)
        },
        rebind_at: if infinite {
            u64::MAX
        } else {
            start.saturating_add(t2)
        },
    })
}

fn send_message(message: &[u8], src: [u8; 4], dst: [u8; 4]) -> Option<()> {
    let datagram = udp::try_build_udp_packet(src, dst, CLIENT_PORT, SERVER_PORT, message).ok()?;
    if dst == [255; 4] {
        // This goes past `ip_output`, which counts what it is given.
        counters::count(Mib::IpOutRequests);
        let sent =
            ipv4::Ipv4Packet::try_build(src, dst, ipv4::PROTOCOL_UDP, ipv4::DEFAULT_TTL, &datagram)
                .ok()
                .and_then(|packet| {
                    let to = &ethernet::BROADCAST_MAC;
                    super::send_ethernet(to, ethernet::ETHERTYPE_IPV4, &packet).ok()
                });
        if sent.is_none() {
            counters::count(Mib::IpOutDiscards);
        }
        sent?;
    } else {
        super::ip_output(src, dst, ipv4::PROTOCOL_UDP, ipv4::DEFAULT_TTL, &datagram).ok()?;
    }
    counters::count(Mib::UdpOutDatagrams);
    Some(())
}

/// Called by network maintenance workers in thread context.
/// RFC 2131 sections 3.7, 4.4.2 and 4.4.5: carrier loss keeps an unexpired
/// lease; return requests the cached address in INIT-REBOOT. T1 renews unicast,
/// T2 rebinds broadcast. Only NAK or expiry invalidates a held address.
pub fn maintain(mac: [u8; 6], carrier: bool) {
    // An interface taken down is handled as one whose cable is out.
    let carrier = carrier && super::ethernet_up();
    let control = CONTROL.load(Ordering::Acquire);
    let request = control & REQUESTED;
    if request == 0 {
        take_turn(mac, carrier, 0);
        return;
    }
    let held = if request == Request::Release as u8 {
        HELD_RELEASED
    } else if carrier {
        0
    } else {
        control & HELD
    };
    let change = |from, to| {
        CONTROL.compare_exchange(from, to, Ordering::AcqRel, Ordering::Relaxed).is_ok()
    };
    // Take the request up unless another has replaced it since it was read.
    if !change(control, held | request) {
        return;
    }
    let outcome = take_turn(mac, carrier, request);
    LAST_OUTCOME.store(outcome as u8, Ordering::Release);
    // What was asked or set meanwhile stands.
    change(held | request, held);
}

/// When `maintain` next has something to do without a request or a change of
/// the link: monotonic nanoseconds, and none when no time brings it work.
pub fn next_turn() -> Option<u64> {
    if CONTROL.load(Ordering::Acquire) & REQUESTED != 0 {
        return Some(0);
    }
    let lease = {
        let _guard = super::net_lock_guard();
        let lease = *LEASE.lock();
        lease
    };
    let expiry = lease.map(|lease| lease.expires_at);
    // With no carrier, or stopped, the client sends nothing.
    let attempt = (!held() && carrier()).then(|| {
        let next = NEXT_ATTEMPT.load(Ordering::Acquire);
        match lease {
            Some(lease) if !REVALIDATE.load(Ordering::Acquire) => next.max(lease.renew_at),
            _ => next,
        }
    });
    [expiry, attempt].into_iter().flatten().min().filter(|&at| at != u64::MAX)
}

fn take_turn(mac: [u8; 6], carrier: bool, request: u8) -> Outcome {
    let changed = CARRIER.swap(carrier, Ordering::AcqRel) != carrier;
    // The device this worker drives may have come up after IPv6 looked for it.
    if changed || !super::inet6::on() {
        super::inet6::refresh();
    }
    let mut current = {
        let _guard = super::net_lock_guard();
        let saved = *LEASE.lock();
        saved
    };
    if changed {
        if let Some(lease) = current {
            lease_event(
                if carrier {
                    "carrier up; lease retained"
                } else {
                    "carrier down; lease retained"
                },
                lease,
            );
        } else {
            log::info!(
                "[dhcp] carrier {}; address=0.0.0.0",
                if carrier { "up" } else { "down" }
            );
        }
        if carrier && request != Request::Release as u8 {
            // The lease is still ours to use, so use it while it is checked.
            current = current.and_then(|lease| set_lease(Some(lease), true));
            REBOOT_REQUESTS.store(0, Ordering::Release);
            REVALIDATE.store(current.is_some(), Ordering::Release);
            NEXT_ATTEMPT.store(0, Ordering::Release);
        }
    }
    // Expiry is checked before carrier and retry deadlines, including while down.
    if let Some(lease) = current.filter(|l| now() >= l.expires_at) {
        drop_lease("lease dropped: expired", lease);
        current = None;
    }
    if request == Request::Release as u8 {
        release(mac, carrier, current);
        return Outcome::Released;
    }
    let forced = request == Request::Renew as u8;
    if forced {
        if !carrier {
            return Outcome::NoCarrier;
        }
        NEXT_ATTEMPT.store(0, Ordering::Release);
    }
    if held() || !carrier || now() < NEXT_ATTEMPT.load(Ordering::Acquire) {
        return Outcome::Idle;
    }
    let Some(current) = current else {
        let lease = acquire(mac);
        let next = lease
            .map(|l| l.renew_at)
            .unwrap_or_else(|| now().saturating_add(10_000_000_000));
        NEXT_ATTEMPT.store(next, Ordering::Release);
        return if lease.is_some() { Outcome::Acquired } else { Outcome::Unanswered };
    };
    let reboot = REVALIDATE.load(Ordering::Acquire) && (changed || now() < current.renew_at);
    if !reboot {
        REVALIDATE.store(false, Ordering::Release);
    }
    let early = now() < current.renew_at;
    if !reboot && early && !forced {
        return Outcome::Idle;
    }
    let rebind = !reboot && now() >= current.rebind_at;
    let event = if reboot {
        "INIT-REBOOT request"
    } else if rebind {
        "rebind request"
    } else {
        "renew request"
    };
    let state = if reboot {
        1
    } else if rebind {
        3
    } else {
        2
    };
    if MAINTENANCE_STATE.swap(state, Ordering::AcqRel) != state {
        lease_event(event, current);
    }
    XID.fetch_add(1, Ordering::Relaxed);
    let _ = take_reply();
    let request_at = now();
    REQUEST_SENT.store(request_at, Ordering::Relaxed);
    AWAITED.store(DHCPACK, Ordering::Release);
    let mut message = build_message(DHCPREQUEST, XID.load(Ordering::Relaxed), mac, None);
    if reboot {
        // RFC 2131 Table 4: option 50, omit server identifier, ciaddr/source=0.
        message[243..249].copy_from_slice(&[
            OPT_REQUESTED_IP,
            4,
            current.ip_addr[0],
            current.ip_addr[1],
            current.ip_addr[2],
            current.ip_addr[3],
        ]);
        message[249..249 + PARAMETERS.len()].copy_from_slice(&PARAMETERS);
    } else {
        message[12..16].copy_from_slice(&current.ip_addr);
        // RFC 2131 4.1: a configured client can receive unicast replies,
        // including while its request is broadcast in REBINDING.
        message[10..12].fill(0);
    }
    let src = if reboot { [0; 4] } else { current.ip_addr };
    let dst = if reboot || rebind {
        [255; 4]
    } else {
        current.server
    };
    let reply = send_message(&message, src, dst).and_then(|()| wait_reply(1_000));
    AWAITED.store(0, Ordering::Release);
    if now() >= current.expires_at {
        drop_lease("lease dropped: expired during request", current);
        return Outcome::Expired;
    }
    let server = if reboot || rebind {
        None
    } else {
        Some(current.server)
    };
    if let Some(reply) = reply {
        if reply.kind == DHCPNAK
            && reply
                .server
                .is_some_and(|s| valid_address(s) && server.is_none_or(|wanted| wanted == s))
        {
            drop_lease("lease dropped: NAK", current);
            return Outcome::Refused;
        }
        if let Some(renewed) =
            lease_from_ack(reply, current.ip_addr, server).filter(|l| now() < l.expires_at)
        {
            if set_lease(Some(renewed), false).is_none() {
                return Outcome::Idle;
            }
            MAINTENANCE_STATE.store(0, Ordering::Release);
            REVALIDATE.store(false, Ordering::Release);
            NEXT_ATTEMPT.store(renewed.renew_at, Ordering::Release);
            lease_event(
                if reboot {
                    "lease revalidated"
                } else {
                    "lease renewed"
                },
                renewed,
            );
            return Outcome::Renewed;
        }
    }
    let at = now();
    if reboot {
        let requests = REBOOT_REQUESTS.fetch_add(1, Ordering::Relaxed) + 1;
        if requests >= REBOOT_REQUEST_LIMIT {
            REVALIDATE.store(false, Ordering::Release);
            MAINTENANCE_STATE.store(0, Ordering::Release);
            NEXT_ATTEMPT.store(current.renew_at, Ordering::Release);
            lease_event(
                "INIT-REBOOT unanswered; normal renewal scheduled; lease retained",
                current,
            );
        } else {
            // Measure spacing from transmission, including time spent waiting.
            let delay = reboot_retry_delay(requests);
            NEXT_ATTEMPT.store(
                request_at.saturating_add(delay).min(current.renew_at),
                Ordering::Release,
            );
        }
        return Outcome::Unanswered;
    }
    if early {
        // Asked for ahead of T1, which still stands.
        MAINTENANCE_STATE.store(0, Ordering::Release);
        NEXT_ATTEMPT.store(current.renew_at, Ordering::Release);
        return Outcome::Unanswered;
    }
    // RFC 2131 4.4.5: half the time to T2/expiry, minimum 60 s, but
    // enter the next state as soon as its deadline arrives.
    let boundary = if rebind {
        current.expires_at
    } else {
        current.rebind_at
    };
    let delay = (boundary.saturating_sub(at) / 2).max(60_000_000_000);
    NEXT_ATTEMPT.store(at.saturating_add(delay).min(boundary), Ordering::Release);
    Outcome::Unanswered
}

/// Give the lease back; `maintain` has stopped the client. The server
/// does not answer a DHCPRELEASE (RFC 2131 4.4.6), so one that is lost only
/// leaves the address reserved until the lease would have expired.
fn release(mac: [u8; 6], carrier: bool, lease: Option<Lease>) {
    let Some(lease) = lease else {
        return;
    };
    if carrier {
        let _ = send_message(&release_message(mac, &lease), lease.ip_addr, lease.server);
        // The message may wait for the server's hardware address, and cannot be
        // sent once the address is gone.
        let deadline = now().saturating_add(1_000_000_000);
        while !super::resolved(lease.server) && now() < deadline {
            let _ = super::process_rx_budgeted(64);
            super::between_rx_polls();
        }
    }
    drop_lease("lease released", lease);
}

/// RFC 2131 table 5: ciaddr and the server identifier, and no request options.
fn release_message(mac: [u8; 6], lease: &Lease) -> [u8; MIN_MESSAGE_LEN] {
    XID.fetch_add(1, Ordering::Relaxed);
    let mut message = build_message(DHCPRELEASE, XID.load(Ordering::Relaxed), mac, None);
    message[10..12].fill(0);
    message[12..16].copy_from_slice(&lease.ip_addr);
    message[243..].fill(0);
    message[243..245].copy_from_slice(&[OPT_SERVER_ID, 4]);
    message[245..249].copy_from_slice(&lease.server);
    message[249] = OPT_END;
    message
}

/// /proc/breenix/dhcp: whether `eth0` has a client for IPv4, its state (RFC 2131
/// figure 5, or why it does not run), its lease, and the last release or renew
/// request. An interface given a fixed address at boot has no client. One whose
/// address was set later is `static` too, and has a client that a renewal starts,
/// also when that client has never asked for a lease because the cable was out.
pub fn proc_dhcp() -> Result<alloc::string::String, i32> {
    use core::fmt::Write;
    let mut text = alloc::string::String::new();
    // Twelve short lines, the longest an address or a 20-digit time.
    text.try_reserve_exact(512).map_err(|_| 12)?;
    let lease = lease();
    let control = CONTROL.load(Ordering::Acquire);
    let uses_dhcp = super::uses_dhcp();
    let state = match (control & HELD, &lease) {
        _ if !uses_dhcp => "static",
        (HELD_STATIC, _) => "static",
        (HELD_RELEASED, _) => "released",
        (_, Some(_)) => match MAINTENANCE_STATE.load(Ordering::Acquire) {
            1 => "REBOOTING",
            2 => "RENEWING",
            3 => "REBINDING",
            _ => "BOUND",
        },
        (_, None) => match AWAITED.load(Ordering::Acquire) {
            DHCPOFFER => "SELECTING",
            DHCPACK => "REQUESTING",
            _ => "INIT",
        },
    };
    let client = if uses_dhcp { "yes" } else { "no" };
    let _ = writeln!(text, "interface: eth0\nclient: {client}\nstate: {state}");
    if let Some(lease) = lease {
        for (name, [a, b, c, d]) in [
            ("address", lease.ip_addr),
            ("netmask", lease.subnet_mask),
            ("gateway", lease.gateway),
            ("server", lease.server),
        ] {
            let _ = writeln!(text, "{name}: {a}.{b}.{c}.{d}");
        }
        for (name, at) in [
            ("renew_in", lease.renew_at),
            ("rebind_in", lease.rebind_at),
            ("expires_in", lease.expires_at),
        ] {
            let _ = match at {
                u64::MAX => writeln!(text, "{name}: never"),
                at => writeln!(text, "{name}: {}", at.saturating_sub(now()) / 1_000_000_000),
            };
        }
    }
    let pending = match control & REQUESTED {
        0 => "none",
        request if request == Request::Release as u8 => "release",
        _ => "renew",
    };
    let last = OUTCOMES[usize::from(LAST_OUTCOME.load(Ordering::Acquire))];
    let _ = writeln!(text, "pending_request: {pending}\nlast_result: {last}");
    Ok(text)
}

// RFC 2131 4.1: double from 4 s with +/-1 s jitter, capped at 64 s.
fn reboot_retry_delay(requests: u8) -> u64 {
    let random = RETRY_RANDOM
        .load(Ordering::Relaxed)
        .wrapping_mul(1664525)
        .wrapping_add(1013904223);
    RETRY_RANDOM.store(random, Ordering::Relaxed);
    let base = (4_000_000_000u64 << (requests - 1).min(4)).min(64_000_000_000);
    (base - 1_000_000_000 + u64::from(random) % 2_000_000_001).min(64_000_000_000)
}

fn drop_lease(reason: &str, lease: Lease) {
    let _ = set_lease(None, false);
    super::arp::clear();
    MAINTENANCE_STATE.store(0, Ordering::Release);
    REVALIDATE.store(false, Ordering::Release);
    NEXT_ATTEMPT.store(0, Ordering::Release);
    lease_event(reason, lease);
}

/// Observe ARP conflicts, including another host's simultaneous probe.
pub fn observe_arp(sender_mac: [u8; 6], sender_ip: [u8; 4], target_ip: [u8; 4]) {
    if !PROBING.load(Ordering::Acquire)
        || mac_to_u64(sender_mac) == CLIENT_MAC.load(Ordering::Relaxed)
    {
        return;
    }
    let ip = PROBE_IP.load(Ordering::Relaxed).to_be_bytes();
    if sender_ip == ip || (sender_ip == [0; 4] && target_ip == ip) {
        CONFLICT.store(true, Ordering::Release);
    }
}

fn wait_until(deadline: u64) {
    while now() < deadline {
        let _ = super::process_rx_budgeted(64);
        super::between_rx_polls();
    }
}

fn probe(mac: [u8; 6], ip: [u8; 4]) -> bool {
    PROBE_IP.store(u32::from_be_bytes(ip), Ordering::Relaxed);
    CONFLICT.store(false, Ordering::Relaxed);
    PROBING.store(true, Ordering::Release);
    // RFC 5227: random initial delay, three probes 1-2 seconds apart, then
    // two seconds before using the address. No source address is claimed yet.
    let mut random = XID.load(Ordering::Relaxed);
    wait_until(now().saturating_add(u64::from(random % 1_000_000_000)));
    let mut sent = true;
    for _ in 0..3 {
        if CONFLICT.load(Ordering::Acquire) {
            break;
        }
        let packet =
            super::arp::ArpPacket::build(super::arp::ARP_OP_REQUEST, &mac, &[0; 4], &[0; 6], &ip);
        if super::send_ethernet(&ethernet::BROADCAST_MAC, ethernet::ETHERTYPE_ARP, &packet).is_err()
        {
            sent = false;
            break;
        }
        random = random.wrapping_mul(1664525).wrapping_add(1013904223);
        wait_until(now().saturating_add(1_000_000_000 + u64::from(random % 1_000_000_000)));
    }
    wait_until(now().saturating_add(2_000_000_000));
    PROBING.store(false, Ordering::Release);
    sent && !CONFLICT.load(Ordering::Acquire)
}

/// Broadcast one message and poll the receive ring until the awaited reply
/// (or, for a REQUEST, a NAK) arrives or `timeout_ms` passes. A retransmission
/// keeps a reply that arrived for an earlier copy after that copy's wait.
fn exchange(
    mac: [u8; 6],
    kind: u8,
    request: Option<([u8; 4], [u8; 4])>,
    awaited: u8,
    timeout_ms: u64,
) -> Option<Reply> {
    if AWAITED.swap(awaited, Ordering::AcqRel) != awaited {
        let _ = take_reply();
    }
    REQUEST_SENT.store(now(), Ordering::Relaxed);
    let message = if kind == DHCPDISCOVER {
        discover_message(XID.load(Ordering::Relaxed), mac)
    } else {
        build_message(kind, XID.load(Ordering::Relaxed), mac, request)
    };
    send_message(&message, [0; 4], [255; 4])?;
    wait_reply(timeout_ms)
}

fn wait_reply(timeout_ms: u64) -> Option<Reply> {
    let deadline = now().saturating_add(timeout_ms * 1_000_000);
    loop {
        let _ = super::process_rx_budgeted(64);
        if now() >= deadline {
            return None;
        }
        if let Some(reply) = take_reply() {
            return Some(reply);
        }
        super::between_rx_polls();
    }
}

fn take_reply() -> Option<Reply> {
    let _guard = super::net_lock_guard();
    let reply = REPLY.lock().take();
    reply
}

/// A DHCPDISCOVER from `mac` in transaction `xid`, for a driver that checks
/// its first frame reaches the network and is answered. It is the client's
/// own message; the exchange that would take a lease is not run.
#[cfg_attr(target_arch = "aarch64", allow(dead_code))] // The BCM5720 driver is x86-only.
pub(crate) fn discover_message(xid: u32, mac: [u8; 6]) -> [u8; MIN_MESSAGE_LEN] {
    build_message(DHCPDISCOVER, xid, mac, None)
}

/// Whether `message`, a UDP payload from the server port to the client port,
/// is an OFFER answering transaction `xid` for `mac`.
#[cfg_attr(target_arch = "aarch64", allow(dead_code))] // The BCM5720 driver is x86-only.
pub(crate) fn is_offer(message: &[u8], xid: u32, mac: [u8; 6]) -> bool {
    parse_reply(message, xid, mac).is_some_and(|reply| reply.kind == DHCPOFFER)
}

fn build_message(
    kind: u8,
    xid: u32,
    mac: [u8; 6],
    request: Option<([u8; 4], [u8; 4])>,
) -> [u8; MIN_MESSAGE_LEN] {
    let mut message = [0; MIN_MESSAGE_LEN];
    message[0] = 1;
    message[1] = 1;
    message[2] = 6;
    message[4..8].copy_from_slice(&xid.to_be_bytes());
    message[10..12].copy_from_slice(&FLAG_BROADCAST.to_be_bytes());
    message[28..34].copy_from_slice(&mac);
    message[236..240].copy_from_slice(&MAGIC_COOKIE);
    message[240..243].copy_from_slice(&[OPT_MESSAGE_TYPE, 1, kind]);
    let mut offset = 243;
    if let Some((requested_ip, server)) = request {
        message[offset..offset + 2].copy_from_slice(&[OPT_REQUESTED_IP, 4]);
        message[offset + 2..offset + 6].copy_from_slice(&requested_ip);
        message[offset + 6..offset + 8].copy_from_slice(&[OPT_SERVER_ID, 4]);
        message[offset + 8..offset + 12].copy_from_slice(&server);
        offset += 12;
    }
    message[offset..offset + PARAMETERS.len()].copy_from_slice(&PARAMETERS);
    message
}

/// Receive hook for IPv4 UDP payloads, ahead of the destination-address check
/// (the reply is addressed to the broadcast address or to the offered address,
/// neither of which is configured yet). Returns true when it consumed a reply
/// to the running exchange.
pub fn receive(ip: &ipv4::Ipv4Packet) -> bool {
    let awaited = AWAITED.load(Ordering::Acquire);
    if awaited == 0 {
        return false;
    }
    let Some((header, message)) = udp::UdpHeader::parse(ip.payload) else {
        return false;
    };
    if header.dst_port != CLIENT_PORT || header.src_port != SERVER_PORT {
        return false;
    }
    if header.checksum != 0
        && udp::udp_checksum(ip.src_ip, ip.dst_ip, &ip.payload[..header.length as usize]) != 0
    {
        return true;
    }
    let mac = CLIENT_MAC.load(Ordering::Relaxed).to_be_bytes();
    let mac = [mac[2], mac[3], mac[4], mac[5], mac[6], mac[7]];
    if awaited == DHCPOFFER && !is_offer(message, XID.load(Ordering::Relaxed), mac) {
        return true;
    }
    let Some(reply) = parse_reply(message, XID.load(Ordering::Relaxed), mac) else {
        return true;
    };
    if reply.kind == awaited || (awaited == DHCPACK && reply.kind == DHCPNAK) {
        let _guard = super::net_lock_guard();
        let mut slot = REPLY.lock();
        if slot.is_none() {
            *slot = Some(reply);
        }
    }
    true
}

fn parse_reply(message: &[u8], xid: u32, mac: [u8; 6]) -> Option<Reply> {
    if message.len() < FIXED_LEN + MAGIC_COOKIE.len()
        || message[0] != 2
        || message[1] != 1
        || message[2] != 6
        || message[4..8] != xid.to_be_bytes()
        || message[28..34] != mac
        || message[FIXED_LEN..FIXED_LEN + 4] != MAGIC_COOKIE
    {
        return None;
    }
    let mut reply = Reply {
        kind: 0,
        yiaddr: [message[16], message[17], message[18], message[19]],
        subnet_mask: None,
        router: None,
        classless: ClasslessRoutes::NONE,
        mtu: None,
        nameservers: [None; 3],
        ntp_servers: [None; 3],
        server: None,
        lease_secs: None,
        renewal: None,
        rebinding: None,
    };
    let mut overload = 0;
    parse_options(&message[FIXED_LEN + 4..], &mut reply, Some(&mut overload))?;
    if overload & 1 != 0 {
        parse_options(&message[108..236], &mut reply, None)?;
    }
    if overload & 2 != 0 {
        parse_options(&message[44..108], &mut reply, None)?;
    }
    (reply.kind != 0).then_some(reply)
}

fn parse_options(
    mut options: &[u8],
    reply: &mut Reply,
    mut overload: Option<&mut u8>,
) -> Option<()> {
    while let Some((&code, rest)) = options.split_first() {
        match code {
            OPT_PAD => {
                options = rest;
                continue;
            }
            OPT_END => return Some(()),
            _ => {}
        }
        let (&len, rest) = rest.split_first()?;
        let value = rest.get(..len as usize)?;
        options = &rest[len as usize..];
        let address = || (value.len() == 4).then(|| [value[0], value[1], value[2], value[3]]);
        match code {
            OPT_MESSAGE_TYPE => {
                if value.len() != 1 || reply.kind != 0 {
                    return None;
                }
                reply.kind = value[0];
            }
            OPT_OVERLOAD => {
                if value.len() != 1 || !(1..=3).contains(&value[0]) {
                    return None;
                }
                if let Some(field) = overload.as_deref_mut() {
                    *field = value[0];
                } else {
                    return None;
                }
            }
            OPT_SUBNET_MASK => reply.subnet_mask = Some(address()?),
            OPT_ROUTER => {
                if value.is_empty() || value.len() % 4 != 0 {
                    return None;
                }
                if reply.router.is_none() {
                    reply.router = Some([value[0], value[1], value[2], value[3]]);
                }
            }
            OPT_DNS | OPT_NTP => {
                if value.is_empty() || value.len() % 4 != 0 {
                    return None;
                }
                let servers = if code == OPT_NTP { &mut reply.ntp_servers } else { &mut reply.nameservers };
                for chunk in value.chunks_exact(4) {
                    if let Some(slot) = servers.iter_mut().find(|s| s.is_none()) {
                        *slot = Some([chunk[0], chunk[1], chunk[2], chunk[3]]);
                    }
                }
            }
            OPT_CLASSLESS_ROUTES => reply.classless.add(value),
            OPT_MTU if value.len() == 2 => reply.mtu = Some(u16::from_be_bytes([value[0], value[1]])),
            OPT_SERVER_ID => reply.server = Some(address()?),
            OPT_LEASE_TIME => reply.lease_secs = Some(u32::from_be_bytes(address()?)),
            OPT_RENEWAL => reply.renewal = Some(u32::from_be_bytes(address()?)),
            OPT_REBINDING => reply.rebinding = Some(u32::from_be_bytes(address()?)),
            _ => {}
        }
    }
    Some(())
}
