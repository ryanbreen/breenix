//! What the detail options add to a socket's row. ss(8).
use crate::sock::Socket;
use bu_netcfg::kernel::word;

/// The time left on a timer: minutes and seconds, seconds alone, or
/// milliseconds below ten seconds.
fn left(ms: u32) -> String {
    let (seconds, part) = (ms / 1000, ms % 1000);
    match (seconds / 60, seconds % 60) {
        (m, _) if m > 9 => format!("{m}min"),
        (0, 0) => format!("{part}ms"),
        (0, s) if s > 9 || part == 0 => format!("{s}sec"),
        (0, s) => format!("{s}.{part:03}sec"),
        (m, 0) => format!("{m}min"),
        (m, s) => format!("{m}min{s}sec"),
    }
}
pub fn timer(s: &Socket) -> String {
    let (kind, ms, tries) = s.timer;
    let name = match kind {
        0 => return String::new(),
        1 => "on",
        2 => "keepalive",
        3 => "timewait",
        4 => "persist",
        _ => "unknown",
    };
    format!(" timer:({name},{},{tries})", left(ms))
}
/// The directions still open.
pub fn arrow(shutdown: u8) -> &'static str {
    match shutdown & 3 {
        0 => " <->",
        1 => " -->",
        2 => " <--",
        _ => " ---",
    }
}
/// A number in hexadecimal, or a bare zero.
pub fn hexadecimal(n: u32) -> String {
    match n {
        0 => "0".into(),
        n => format!("{n:#x}"),
    }
}
pub fn memory(data: &[u8]) -> String {
    const NAMES: [&str; 9] = ["r", "rb", "t", "tb", "f", "w", "o", "bl", "d"];
    let list: Vec<_> = NAMES
        .iter()
        .enumerate()
        .filter_map(|(i, name)| Some(format!("{name}{}", word(data, 4 * i)?)))
        .collect();
    format!(" skmem:({})", list.join(","))
}
pub fn options(data: &[u8]) -> String {
    const NAMES: [(usize, u8, &str); 10] = [
        (0, 0, "recverr"),
        (0, 1, "is_icsk"),
        (0, 2, "freebind"),
        (0, 3, "hdrincl"),
        (0, 4, "mc_loop"),
        (0, 5, "transparent"),
        (0, 6, "mc_all"),
        (0, 7, "nodefrag"),
        (1, 0, "bind_addr_no_port"),
        (1, 1, "recverr_rfc4884"),
    ];
    let set: String = NAMES
        .iter()
        .filter(|(i, bit, _)| data.get(*i).is_some_and(|b| b >> bit & 1 != 0))
        .map(|(_, _, name)| format!(" {name}"))
        .collect();
    format!("inet-sockopt: ({set})")
}

/// A number from a thousandth up to a million with so many significant digits
/// and no trailing zeros, as printf(3) formats `%g`.
fn short(n: f64, digits: i32) -> String {
    if n >= 1e6 {
        return format!("{n:.0}");
    }
    let first = if n > 0.0 { n.log10().floor() as i32 } else { 0 };
    let places = (digits - 1 - first).max(0) as usize;
    let text = format!("{n:.places$}");
    if !text.contains('.') {
        return text;
    }
    text.trim_end_matches('0').trim_end_matches('.').into()
}
/// A rate in bits each second, with a unit unless it is to be exact.
fn rate(n: f64, exact: bool) -> String {
    for (size, unit) in [(1e12, "T"), (1e9, "G"), (1e6, "M"), (1e3, "K")] {
        if n >= size && !exact {
            return format!("{}{unit}bps", short(n / size, 3));
        }
    }
    format!("{n:.0}bps")
}
/// struct tcp_info of the rust-lang libc crate, by the offset of each field.
/// An older kernel gives a shorter one.
struct Info<'a>(&'a [u8]);
impl Info<'_> {
    fn n(&self, at: usize) -> u32 {
        word(self.0, at).unwrap_or(0)
    }
    fn long(&self, at: usize) -> u64 {
        let bytes = self.0.get(at..at + 8).and_then(|b| b.try_into().ok());
        bytes.map_or(0, u64::from_ne_bytes)
    }
}
/// A connection's state, in the order ss(8) lists its fields. A field that is
/// zero is left out. `all` adds the options that the connection agreed on, and
/// `exact` leaves the units off rates.
pub fn tcp(data: &[u8], control: Option<&[u8]>, all: bool, exact: bool) -> Vec<u8> {
    const LISTEN: u8 = 10;
    let t = Info(data);
    let byte = |i: usize| data.get(i).copied().unwrap_or(0);
    let ms = |us: u32| short(f64::from(us) / 1000.0, 6);
    let mut out = vec![];
    let mut say = |text: String| {
        out.push(b' ');
        out.extend(text.into_bytes())
    };
    let agreed = byte(5);
    if all {
        for (bit, name) in [
            (1, "ts"),
            (2, "sack"),
            (8, "ecn"),
            (16, "ecnseen"),
            (32, "fastopen"),
        ] {
            if agreed & bit != 0 {
                say(name.into())
            }
        }
    }
    if let Some(name) = control {
        say(String::from_utf8_lossy(name).into())
    }
    if agreed & 4 != 0 {
        say(format!("wscale:{},{}", byte(6) & 15, byte(6) >> 4))
    }
    let (rtt, spread, segment, window) = (t.n(68), t.n(72), t.n(16), t.n(80));
    if t.n(8) != 0 {
        say(format!("rto:{}", ms(t.n(8))))
    }
    if byte(4) != 0 {
        say(format!("backoff:{}", byte(4)))
    }
    if rtt != 0 {
        say(format!("rtt:{}/{}", ms(rtt), ms(spread)))
    }
    if t.n(12) != 0 {
        say(format!("ato:{}", ms(t.n(12))))
    }
    for (name, n) in [
        ("mss", segment),
        ("pmtu", t.n(60)),
        ("rcvmss", t.n(20)),
        ("advmss", t.n(84)),
        ("cwnd", window),
        // The kernel's largest value stands for no threshold.
        (
            "ssthresh",
            Some(t.n(76)).filter(|&n| n < 0xffff).unwrap_or(0),
        ),
    ] {
        if n != 0 {
            say(format!("{name}:{n}"))
        }
    }
    for (name, n) in [
        ("bytes_sent", t.long(200)),
        ("bytes_retrans", t.long(208)),
        ("bytes_acked", t.long(120)),
        ("bytes_received", t.long(128)),
        ("segs_out", t.n(136).into()),
        ("segs_in", t.n(140).into()),
        ("data_segs_out", t.n(156).into()),
        ("data_segs_in", t.n(152).into()),
    ] {
        if n != 0 {
            say(format!("{name}:{n}"))
        }
    }
    if rtt != 0 && segment != 0 && window != 0 {
        let speed = f64::from(segment) * f64::from(window) * 8e6 / f64::from(rtt);
        say(format!("send {}", rate(speed, exact)))
    }
    for (name, n) in [
        ("lastsnd", t.n(44)),
        ("lastrcv", t.n(52)),
        ("lastack", t.n(56)),
    ] {
        if n != 0 {
            say(format!("{name}:{n}"))
        }
    }
    let speed = |bytes: u64| rate(bytes as f64 * 8.0, exact);
    let (pace, most) = (t.long(104), t.long(112));
    if pace != 0 && pace != u64::MAX {
        let limit = match most {
            0 | u64::MAX => String::new(),
            n => format!("/{}", speed(n)),
        };
        say(format!("pacing_rate {}{limit}", speed(pace)))
    }
    if t.long(160) != 0 {
        say(format!("delivery_rate {}", speed(t.long(160))))
    }
    for (name, n) in [("delivered", t.n(192)), ("delivered_ce", t.n(196))] {
        if n != 0 {
            say(format!("{name}:{n}"))
        }
    }
    if byte(7) & 1 != 0 {
        say("app_limited".into())
    }
    let busy = t.long(168);
    if busy != 0 {
        say(format!("busy:{}ms", busy / 1000));
        for (name, n) in [
            ("rwnd_limited", t.long(176)),
            ("sndbuf_limited", t.long(184)),
        ] {
            if n != 0 {
                let part = 100.0 * n as f64 / busy as f64;
                say(format!("{name}:{}ms({part:.1}%)", n / 1000))
            }
        }
    }
    // A listener keeps its queue where a connection counts segments.
    let listener = byte(0) == LISTEN;
    let count = |n: u32| if listener { 0 } else { n };
    if count(t.n(24)) != 0 {
        say(format!("unacked:{}", t.n(24)))
    }
    if t.n(36) != 0 || t.n(100) != 0 {
        say(format!("retrans:{}/{}", t.n(36), t.n(100)))
    }
    for (name, n) in [
        ("lost", t.n(32)),
        ("sacked", count(t.n(28))),
        ("dsack_dups", t.n(216)),
        ("fackets", t.n(40)),
        // Three is the order every connection starts with.
        ("reordering", Some(t.n(88)).filter(|&n| n != 3).unwrap_or(0)),
        ("reord_seen", t.n(220)),
    ] {
        if n != 0 {
            say(format!("{name}:{n}"))
        }
    }
    if t.n(92) != 0 {
        say(format!("rcv_rtt:{}", ms(t.n(92))))
    }
    for (name, n) in [
        ("rcv_space", t.n(96)),
        ("rcv_ssthresh", count(t.n(64))),
        ("notsent", t.n(144)),
    ] {
        if n != 0 {
            say(format!("{name}:{n}"))
        }
    }
    if !matches!(t.n(148), 0 | u32::MAX) {
        say(format!("minrtt:{}", ms(t.n(148))))
    }
    for (name, n) in [
        ("rcv_ooopack", t.n(224)),
        ("snd_wnd", t.n(228)),
        ("rcv_wnd", t.n(232)),
        ("rehash", t.n(236)),
    ] {
        if n != 0 {
            say(format!("{name}:{n}"))
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_and_ratios() {
        for (ms, text) in [
            (205, "205ms"),
            (4747, "4.747sec"),
            (4070, "4.070sec"),
            (5000, "5sec"),
            (59_100, "59sec"),
            (99_900, "1min39sec"),
            (120_000, "2min"),
            (7_199_000, "119min"),
        ] {
            assert_eq!(left(ms), text);
        }
        for (n, text) in [
            (0.004, "0.004"),
            (0.26, "0.26"),
            (4.502, "4.502"),
            (201.0, "201"),
            (1234.567, "1234.57"),
        ] {
            assert_eq!(short(n, 6), text);
        }
        for (n, text) in [
            (1.31e12, "1.31Tbps"),
            (873_093_333_333.0, "873Gbps"),
            (17_712_432_432.0, "17.7Gbps"),
            (640.0, "640bps"),
        ] {
            assert_eq!(rate(n, false), text);
        }
    }
}
