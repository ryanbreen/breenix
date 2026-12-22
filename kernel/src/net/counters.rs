//! What the interfaces and protocols have carried since boot, counted where it
//! happens. The protocol counters are the MIB objects of RFC 2011 (IP and
//! ICMP), RFC 2012 (TCP), and RFC 2013 (UDP), with the further names Linux
//! prints in /proc/net/snmp.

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
    /// Frames the device did not take.
    pub tx_dropped: AtomicU64,
}

pub static LOOPBACK: Interface = Interface::new();
pub static ETHERNET: Interface = Interface::new();

impl Interface {
    const fn new() -> Self {
        Self {
            rx_packets: AtomicU64::new(0),
            rx_bytes: AtomicU64::new(0),
            rx_multicast: AtomicU64::new(0),
            tx_packets: AtomicU64::new(0),
            tx_bytes: AtomicU64::new(0),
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
    IpOutRequests,
    IpOutDiscards,
    IpOutNoRoutes,
    IpOutTransmits,
    IpReasmReqds,
    IpReasmFails,
    /// RFC 2011 ipFragOKs: datagrams this host fragmented.
    IpFragOKs,
    /// RFC 2011 ipFragFails: datagrams discarded because they needed
    /// fragmenting and could not be, Don't Fragment set among them.
    IpFragFails,
    /// RFC 2011 ipFragCreates: the fragments those made.
    IpFragCreates,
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

static MIB: [AtomicU64; Mib::UdpMemErrors as usize + 1] =
    [const { AtomicU64::new(0) }; Mib::UdpMemErrors as usize + 1];

pub fn count(event: Mib) {
    add(event, 1);
}

pub fn add(event: Mib, events: u64) {
    MIB[event as usize].fetch_add(events, Ordering::Relaxed);
}

pub fn value(event: Mib) -> u64 {
    MIB[event as usize].load(Ordering::Relaxed)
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
        8 => count(Mib::IcmpOutEchos),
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

/// /proc/net/snmp (proc_pid_net(5)): a line of names, then one of values, for
/// each protocol. A name whose event this stack has no code for reads 0.
pub fn snmp(out: &mut String, default_ttl: u8, tcp: &Tcp) -> Result<(), i32> {
    use Mib::*;
    const NEVER: Field = Is(0);
    group(
        out,
        "Ip",
        &[
            // RFC 2011 ipForwarding: 2 is notForwarding.
            ("Forwarding", Is(2)),
            ("DefaultTTL", Is(i64::from(default_ttl))),
            ("InReceives", Counted(IpInReceives)),
            ("InHdrErrors", Counted(IpInHdrErrors)),
            ("InAddrErrors", Counted(IpInAddrErrors)),
            ("ForwDatagrams", NEVER),
            ("InUnknownProtos", Counted(IpInUnknownProtos)),
            ("InDiscards", Counted(IpInDiscards)),
            ("InDelivers", Counted(IpInDelivers)),
            ("OutRequests", Counted(IpOutRequests)),
            ("OutDiscards", Counted(IpOutDiscards)),
            ("OutNoRoutes", Counted(IpOutNoRoutes)),
            ("ReasmTimeout", NEVER),
            ("ReasmReqds", Counted(IpReasmReqds)),
            ("ReasmOKs", NEVER),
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
            ("OutTimeExcds", NEVER),
            ("OutParmProbs", NEVER),
            ("OutSrcQuenchs", NEVER),
            ("OutRedirects", NEVER),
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
