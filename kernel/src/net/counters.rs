//! What the interfaces and protocols have carried since boot, counted where it
//! happens. The protocol counters are the MIB objects of RFC 2011 (IP and
//! ICMP), RFC 2012 (TCP), and RFC 2013 (UDP), with the further names Linux
//! prints in /proc/net/snmp. IPv6 has its own count of IP's, ICMP's, and UDP's
//! (RFC 4293), which are in /proc/net/snmp6.

use alloc::string::String;
use core::fmt::Write;
use core::sync::atomic::{AtomicU64, Ordering};

/// One interface's frames and bytes, Ethernet headers included.
pub struct Interface {
    pub rx_packets: AtomicU64,
    pub rx_bytes: AtomicU64,
    pub rx_multicast: AtomicU64,
    pub tx_packets: AtomicU64,
    pub tx_bytes: AtomicU64,
    /// Frames there was no memory for between the device and the stack.
    pub rx_dropped: AtomicU64,
    /// Frames the device did not take.
    pub tx_dropped: AtomicU64,
}

pub static LOOPBACK: Interface = Interface::new();

impl Interface {
    pub const fn new() -> Self {
        Self {
            rx_packets: AtomicU64::new(0),
            rx_bytes: AtomicU64::new(0),
            rx_multicast: AtomicU64::new(0),
            tx_packets: AtomicU64::new(0),
            tx_bytes: AtomicU64::new(0),
            rx_dropped: AtomicU64::new(0),
            tx_dropped: AtomicU64::new(0),
        }
    }

    /// Count a received frame; `to` is its destination hardware address.
    pub fn received(&self, bytes: usize, to: &[u8; 6]) {
        self.rx_packets.fetch_add(1, Ordering::Relaxed);
        self.rx_bytes.fetch_add(bytes as u64, Ordering::Relaxed);
        if to[0] & 1 != 0 && *to != [0xff; 6] {
            self.rx_multicast.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Count a frame handed to the device, or one it refused.
    pub fn sent(&self, bytes: usize, taken: bool) {
        if taken {
            self.tx_packets.fetch_add(1, Ordering::Relaxed);
            self.tx_bytes.fetch_add(bytes as u64, Ordering::Relaxed);
        } else {
            self.tx_dropped.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// A protocol event this stack counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub enum Mib {
    IpInReceives,
    IpInHdrErrors,
    IpInAddrErrors,
    IpInUnknownProtos,
    IpInDiscards,
    IpInDelivers,
    /// Sent on their way to another host.
    IpForwDatagrams,
    IpOutRequests,
    IpOutDiscards,
    IpOutNoRoutes,
    IpOutTransmits,
    IpReasmReqds,
    IpReasmFails,
    /// The two that only IPv6 has events for: this stack puts no IPv4
    /// fragments together.
    IpReasmOKs,
    IpReasmTimeout,
    /// RFC 2011 ipFragOKs: datagrams this host fragmented.
    IpFragOKs,
    /// RFC 2011 ipFragFails: datagrams discarded because they needed
    /// fragmenting and could not be, Don't Fragment set among them.
    IpFragFails,
    /// RFC 2011 ipFragCreates: the fragments those made.
    IpFragCreates,
    /// RFC 4293's packets and bytes, which IPv6 alone counts here.
    IpInMcastPkts,
    IpOutMcastPkts,
    IpInOctets,
    IpOutOctets,
    IcmpInMsgs,
    IcmpInErrors,
    IcmpInCsumErrors,
    IcmpInDestUnreachs,
    IcmpInTimeExcds,
    IcmpInParmProbs,
    IcmpInSrcQuenchs,
    IcmpInRedirects,
    IcmpInEchos,
    IcmpInEchoReps,
    IcmpInTimestamps,
    IcmpInTimestampReps,
    IcmpInAddrMasks,
    IcmpInAddrMaskReps,
    IcmpOutMsgs,
    IcmpOutErrors,
    IcmpOutDestUnreachs,
    IcmpOutEchos,
    IcmpOutEchoReps,
    IcmpOutRedirects,
    IcmpOutTimeExcds,
    TcpActiveOpens,
    TcpPassiveOpens,
    TcpAttemptFails,
    TcpEstabResets,
    TcpInSegs,
    /// Segments sent, retransmissions included.
    TcpSegmentsSent,
    TcpInErrs,
    TcpOutRsts,
    TcpInCsumErrors,
    UdpInDatagrams,
    UdpNoPorts,
    UdpInErrors,
    UdpOutDatagrams,
    UdpRcvbufErrors,
    UdpSndbufErrors,
    UdpInCsumErrors,
    UdpMemErrors,
}

const EVENTS: usize = Mib::UdpMemErrors as usize + 1;
static MIB: [AtomicU64; EVENTS] = [const { AtomicU64::new(0) }; EVENTS];
static MIB6: [AtomicU64; EVENTS] = [const { AtomicU64::new(0) }; EVENTS];
/// ICMPv6's messages by type, received and sent.
static ICMP6_IN: [AtomicU64; 256] = [const { AtomicU64::new(0) }; 256];
static ICMP6_OUT: [AtomicU64; 256] = [const { AtomicU64::new(0) }; 256];

pub fn count(event: Mib) {
    add(event, 1);
}

pub fn add(event: Mib, events: u64) {
    MIB[event as usize].fetch_add(events, Ordering::Relaxed);
}

pub fn value(event: Mib) -> u64 {
    MIB[event as usize].load(Ordering::Relaxed)
}

/// Count `event` of IPv6's.
pub fn count6(event: Mib) {
    add6(event, 1);
}

pub fn add6(event: Mib, events: u64) {
    MIB6[event as usize].fetch_add(events, Ordering::Relaxed);
}

/// Count an IPv6 packet of `bytes` received, or one given to a link; `group`
/// says whether it goes to a multicast group.
pub fn ip6_received(bytes: usize, group: bool) {
    count6(Mib::IpInReceives);
    add6(Mib::IpInOctets, bytes as u64);
    if group {
        count6(Mib::IpInMcastPkts);
    }
}

pub fn ip6_sent(bytes: usize, group: bool) {
    add6(Mib::IpOutOctets, bytes as u64);
    if group {
        count6(Mib::IpOutMcastPkts);
    }
}

/// Count an ICMPv6 message received, or one given to IP output, by its type.
pub fn icmp6_received(kind: u8) {
    count6(Mib::IcmpInMsgs);
    ICMP6_IN[usize::from(kind)].fetch_add(1, Ordering::Relaxed);
}

pub fn icmp6_sent(kind: u8) {
    count6(Mib::IcmpOutMsgs);
    ICMP6_OUT[usize::from(kind)].fetch_add(1, Ordering::Relaxed);
}

/// Count an ICMP message received, by its type (RFC 792, RFC 950).
pub fn icmp_received(kind: u8) {
    count(Mib::IcmpInMsgs);
    count(match kind {
        0 => Mib::IcmpInEchoReps,
        3 => Mib::IcmpInDestUnreachs,
        4 => Mib::IcmpInSrcQuenchs,
        5 => Mib::IcmpInRedirects,
        8 => Mib::IcmpInEchos,
        11 => Mib::IcmpInTimeExcds,
        12 => Mib::IcmpInParmProbs,
        13 => Mib::IcmpInTimestamps,
        14 => Mib::IcmpInTimestampReps,
        17 => Mib::IcmpInAddrMasks,
        18 => Mib::IcmpInAddrMaskReps,
        _ => Mib::IcmpInErrors,
    });
}

/// Count an ICMP message given to IP output, by its type. RFC 2011 has
/// icmpOutMsgs count each attempt, whatever IP makes of it.
pub fn icmp_sent(kind: u8) {
    count(Mib::IcmpOutMsgs);
    match kind {
        0 => count(Mib::IcmpOutEchoReps),
        3 => count(Mib::IcmpOutDestUnreachs),
        5 => count(Mib::IcmpOutRedirects),
        8 => count(Mib::IcmpOutEchos),
        11 => count(Mib::IcmpOutTimeExcds),
        _ => {}
    }
}

/// Count an ICMP message this host had no memory to build: an attempt, and a
/// failure within ICMP, the kind RFC 2011's icmpOutErrors counts.
pub fn icmp_unbuilt() {
    count(Mib::IcmpOutMsgs);
    count(Mib::IcmpOutErrors);
}

/// What TCP keeps itself and /proc/net/snmp shows.
pub struct Tcp {
    pub rto_min_ms: u64,
    pub rto_max_ms: u64,
    /// Connections in ESTABLISHED or CLOSE_WAIT.
    pub established: u64,
    pub retransmitted: u64,
}

enum Field {
    Is(i64),
    Counted(Mib),
}
use Field::{Counted, Is};

fn group(out: &mut String, name: &str, fields: &[(&str, Field)]) -> Result<(), i32> {
    const ENOMEM: i32 = 12;
    // Both lines, with values of at most 20 digits.
    let size: usize = fields.iter().map(|(field, _)| field.len() + 22).sum();
    out.try_reserve(size + 2 * name.len() + 4).map_err(|_| ENOMEM)?;
    out.push_str(name);
    out.push(':');
    for (field, _) in fields {
        out.push(' ');
        out.push_str(field);
    }
    out.push('\n');
    out.push_str(name);
    out.push(':');
    for (_, field) in fields {
        match *field {
            Is(number) => write!(out, " {number}"),
            Counted(event) => write!(out, " {}", value(event)),
        }
        .map_err(|_| ENOMEM)?;
    }
    out.push('\n');
    Ok(())
}

enum Field6 {
    Counted6(Mib),
    /// ICMPv6 messages of a type.
    Received(u8),
    Sent(u8),
    Never,
}

/// The names Linux printed for IPv6. UDP-Lite's are left out, which this stack
/// does not have.
const SNMP6: &[(&str, Field6)] = {
    use Field6::*;
    use Mib::*;
    &[
        ("Ip6InReceives", Counted6(IpInReceives)),
        ("Ip6InHdrErrors", Counted6(IpInHdrErrors)),
        ("Ip6InTooBigErrors", Never),
        ("Ip6InNoRoutes", Never),
        ("Ip6InAddrErrors", Counted6(IpInAddrErrors)),
        ("Ip6InUnknownProtos", Counted6(IpInUnknownProtos)),
        ("Ip6InTruncatedPkts", Never),
        ("Ip6InDiscards", Counted6(IpInDiscards)),
        ("Ip6InDelivers", Counted6(IpInDelivers)),
        ("Ip6OutForwDatagrams", Counted6(IpForwDatagrams)),
        ("Ip6OutRequests", Counted6(IpOutRequests)),
        ("Ip6OutDiscards", Counted6(IpOutDiscards)),
        ("Ip6OutNoRoutes", Counted6(IpOutNoRoutes)),
        ("Ip6ReasmTimeout", Counted6(IpReasmTimeout)),
        ("Ip6ReasmReqds", Counted6(IpReasmReqds)),
        ("Ip6ReasmOKs", Counted6(IpReasmOKs)),
        ("Ip6ReasmFails", Counted6(IpReasmFails)),
        ("Ip6FragOKs", Counted6(IpFragOKs)),
        ("Ip6FragFails", Counted6(IpFragFails)),
        ("Ip6FragCreates", Counted6(IpFragCreates)),
        ("Ip6InMcastPkts", Counted6(IpInMcastPkts)),
        ("Ip6OutMcastPkts", Counted6(IpOutMcastPkts)),
        ("Ip6InOctets", Counted6(IpInOctets)),
        ("Ip6OutOctets", Counted6(IpOutOctets)),
        ("Icmp6InMsgs", Counted6(IcmpInMsgs)),
        ("Icmp6InErrors", Counted6(IcmpInErrors)),
        ("Icmp6OutMsgs", Counted6(IcmpOutMsgs)),
        ("Icmp6OutErrors", Counted6(IcmpOutErrors)),
        ("Icmp6InCsumErrors", Counted6(IcmpInCsumErrors)),
        ("Icmp6InDestUnreachs", Received(1)),
        ("Icmp6InPktTooBigs", Received(2)),
        ("Icmp6InTimeExcds", Received(3)),
        ("Icmp6InParmProblems", Received(4)),
        ("Icmp6InEchos", Received(128)),
        ("Icmp6InEchoReplies", Received(129)),
        ("Icmp6InGroupMembQueries", Received(130)),
        ("Icmp6InGroupMembResponses", Received(131)),
        ("Icmp6InGroupMembReductions", Received(132)),
        ("Icmp6InRouterSolicits", Received(133)),
        ("Icmp6InRouterAdvertisements", Received(134)),
        ("Icmp6InNeighborSolicits", Received(135)),
        ("Icmp6InNeighborAdvertisements", Received(136)),
        ("Icmp6InRedirects", Received(137)),
        ("Icmp6InMLDv2Reports", Received(143)),
        ("Icmp6OutDestUnreachs", Sent(1)),
        ("Icmp6OutPktTooBigs", Sent(2)),
        ("Icmp6OutTimeExcds", Sent(3)),
        ("Icmp6OutParmProblems", Sent(4)),
        ("Icmp6OutEchos", Sent(128)),
        ("Icmp6OutEchoReplies", Sent(129)),
        ("Icmp6OutGroupMembQueries", Sent(130)),
        ("Icmp6OutGroupMembResponses", Sent(131)),
        ("Icmp6OutGroupMembReductions", Sent(132)),
        ("Icmp6OutRouterSolicits", Sent(133)),
        ("Icmp6OutRouterAdvertisements", Sent(134)),
        ("Icmp6OutNeighborSolicits", Sent(135)),
        ("Icmp6OutNeighborAdvertisements", Sent(136)),
        ("Icmp6OutRedirects", Sent(137)),
        ("Icmp6OutMLDv2Reports", Sent(143)),
        ("Udp6InDatagrams", Counted6(UdpInDatagrams)),
        ("Udp6NoPorts", Counted6(UdpNoPorts)),
        ("Udp6InErrors", Counted6(UdpInErrors)),
        ("Udp6OutDatagrams", Counted6(UdpOutDatagrams)),
        ("Udp6RcvbufErrors", Counted6(UdpRcvbufErrors)),
        ("Udp6SndbufErrors", Counted6(UdpSndbufErrors)),
        ("Udp6InCsumErrors", Counted6(UdpInCsumErrors)),
        ("Udp6IgnoredMulti", Never),
        ("Udp6MemErrors", Counted6(UdpMemErrors)),
    ]
};

/// /proc/net/snmp6: a line for each counter, its name in 32 columns. One whose
/// event this stack has no code for reads 0.
pub fn snmp6(out: &mut String) -> Result<(), i32> {
    const ENOMEM: i32 = 12;
    // The name, a tab, a value of at most 20 digits, and the end of the line.
    out.try_reserve(SNMP6.len() * 54).map_err(|_| ENOMEM)?;
    for (name, field) in SNMP6 {
        let value = match field {
            Field6::Counted6(event) => MIB6[*event as usize].load(Ordering::Relaxed),
            Field6::Received(kind) => ICMP6_IN[usize::from(*kind)].load(Ordering::Relaxed),
            Field6::Sent(kind) => ICMP6_OUT[usize::from(*kind)].load(Ordering::Relaxed),
            Field6::Never => 0,
        };
        writeln!(out, "{name:<32}\t{value}").map_err(|_| ENOMEM)?;
    }
    Ok(())
}

/// /proc/net/snmp (proc_pid_net(5)): a line of names, then one of values, for
/// each protocol. A name whose event this stack has no code for reads 0.
pub fn snmp(out: &mut String, default_ttl: u8, forwards: bool, tcp: &Tcp) -> Result<(), i32> {
    use Mib::*;
    const NEVER: Field = Is(0);
    group(
        out,
        "Ip",
        &[
            // RFC 2011 ipForwarding: 1 is forwarding, and 2 is notForwarding.
            ("Forwarding", Is(if forwards { 1 } else { 2 })),
            ("DefaultTTL", Is(i64::from(default_ttl))),
            ("InReceives", Counted(IpInReceives)),
            ("InHdrErrors", Counted(IpInHdrErrors)),
            ("InAddrErrors", Counted(IpInAddrErrors)),
            ("ForwDatagrams", Counted(IpForwDatagrams)),
            ("InUnknownProtos", Counted(IpInUnknownProtos)),
            ("InDiscards", Counted(IpInDiscards)),
            ("InDelivers", Counted(IpInDelivers)),
            ("OutRequests", Counted(IpOutRequests)),
            ("OutDiscards", Counted(IpOutDiscards)),
            ("OutNoRoutes", Counted(IpOutNoRoutes)),
            ("ReasmTimeout", Counted(IpReasmTimeout)),
            ("ReasmReqds", Counted(IpReasmReqds)),
            ("ReasmOKs", Counted(IpReasmOKs)),
            ("ReasmFails", Counted(IpReasmFails)),
            ("FragOKs", Counted(IpFragOKs)),
            ("FragFails", Counted(IpFragFails)),
            ("FragCreates", Counted(IpFragCreates)),
            ("OutTransmits", Counted(IpOutTransmits)),
        ],
    )?;
    group(
        out,
        "Icmp",
        &[
            ("InMsgs", Counted(IcmpInMsgs)),
            ("InErrors", Counted(IcmpInErrors)),
            ("InCsumErrors", Counted(IcmpInCsumErrors)),
            ("InDestUnreachs", Counted(IcmpInDestUnreachs)),
            ("InTimeExcds", Counted(IcmpInTimeExcds)),
            ("InParmProbs", Counted(IcmpInParmProbs)),
            ("InSrcQuenchs", Counted(IcmpInSrcQuenchs)),
            ("InRedirects", Counted(IcmpInRedirects)),
            ("InEchos", Counted(IcmpInEchos)),
            ("InEchoReps", Counted(IcmpInEchoReps)),
            ("InTimestamps", Counted(IcmpInTimestamps)),
            ("InTimestampReps", Counted(IcmpInTimestampReps)),
            ("InAddrMasks", Counted(IcmpInAddrMasks)),
            ("InAddrMaskReps", Counted(IcmpInAddrMaskReps)),
            ("OutMsgs", Counted(IcmpOutMsgs)),
            ("OutErrors", Counted(IcmpOutErrors)),
            ("OutRateLimitGlobal", NEVER),
            ("OutRateLimitHost", NEVER),
            ("OutDestUnreachs", Counted(IcmpOutDestUnreachs)),
            ("OutTimeExcds", Counted(IcmpOutTimeExcds)),
            ("OutParmProbs", NEVER),
            ("OutSrcQuenchs", NEVER),
            ("OutRedirects", Counted(IcmpOutRedirects)),
            ("OutEchos", Counted(IcmpOutEchos)),
            ("OutEchoReps", Counted(IcmpOutEchoReps)),
            ("OutTimestamps", NEVER),
            ("OutTimestampReps", NEVER),
            ("OutAddrMasks", NEVER),
            ("OutAddrMaskReps", NEVER),
        ],
    )?;
    // RFC 2012: tcpOutSegs leaves out segments that only retransmit.
    let sent = value(TcpSegmentsSent).saturating_sub(tcp.retransmitted);
    group(
        out,
        "Tcp",
        &[
            // RFC 2012 tcpRtoAlgorithm: 1 is other; -1 is no connection limit.
            ("RtoAlgorithm", Is(1)),
            ("RtoMin", Is(tcp.rto_min_ms as i64)),
            ("RtoMax", Is(tcp.rto_max_ms as i64)),
            ("MaxConn", Is(-1)),
            ("ActiveOpens", Counted(TcpActiveOpens)),
            ("PassiveOpens", Counted(TcpPassiveOpens)),
            ("AttemptFails", Counted(TcpAttemptFails)),
            ("EstabResets", Counted(TcpEstabResets)),
            ("CurrEstab", Is(tcp.established as i64)),
            ("InSegs", Counted(TcpInSegs)),
            ("OutSegs", Is(sent as i64)),
            ("RetransSegs", Is(tcp.retransmitted as i64)),
            ("InErrs", Counted(TcpInErrs)),
            ("OutRsts", Counted(TcpOutRsts)),
            ("InCsumErrors", Counted(TcpInCsumErrors)),
        ],
    )?;
    group(
        out,
        "Udp",
        &[
            ("InDatagrams", Counted(UdpInDatagrams)),
            ("NoPorts", Counted(UdpNoPorts)),
            ("InErrors", Counted(UdpInErrors)),
            ("OutDatagrams", Counted(UdpOutDatagrams)),
            ("RcvbufErrors", Counted(UdpRcvbufErrors)),
            ("SndbufErrors", Counted(UdpSndbufErrors)),
            ("InCsumErrors", Counted(UdpInCsumErrors)),
            ("IgnoredMulti", NEVER),
            ("MemErrors", Counted(UdpMemErrors)),
        ],
    )?;
    // This stack has no UDP-Lite (RFC 3828), so its counts are 0.
    group(
        out,
        "UdpLite",
        &[
            ("InDatagrams", NEVER),
            ("NoPorts", NEVER),
            ("InErrors", NEVER),
            ("OutDatagrams", NEVER),
            ("RcvbufErrors", NEVER),
            ("SndbufErrors", NEVER),
            ("InCsumErrors", NEVER),
            ("IgnoredMulti", NEVER),
            ("MemErrors", NEVER),
        ],
    )
}
