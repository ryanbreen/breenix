//! Round-trip times, their totals, and the names of ICMPv6 errors.
use bu_sys::icmp6::Trouble;
use std::fmt::{self, Display};

/// Microseconds shown in milliseconds.
pub struct Millis(pub u64);
impl Display for Millis {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{:03}", self.0 / 1000, self.0 % 1000)
    }
}

/// The time of one reply: three significant digits, or always to the
/// microsecond when `precise`.
pub fn reply_time(micros: u64, precise: bool) -> String {
    let (unit, places) = match micros {
        _ if precise => return Millis(micros).to_string(),
        0..1000 => return Millis(micros).to_string(),
        1000..10_000 => (10, 2),
        10_000..100_000 => (100, 1),
        _ => return ((micros + 500) / 1000).to_string(),
    };
    let rounded = (micros + unit / 2) / unit;
    let scale = 1000 / unit;
    format!("{}.{:0places$}", rounded / scale, rounded % scale)
}

/// The round-trip times of a run, in microseconds.
#[derive(Default)]
pub struct Times {
    count: u64,
    min: u64,
    pub max: u64,
    sum: u128,
    squares: u128,
    /// Eight times the moving average, which gives each new time a weight of
    /// one eighth.
    smooth: u64,
}

impl Times {
    pub fn add(&mut self, micros: u64) {
        self.min = if self.count == 0 { micros } else { self.min.min(micros) };
        self.max = self.max.max(micros);
        self.smooth =
            if self.count == 0 { micros * 8 } else { self.smooth.saturating_add(micros) - self.smooth / 8 };
        self.count += 1;
        self.sum += u128::from(micros);
        self.squares += u128::from(micros) * u128::from(micros);
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    pub fn smooth(&self) -> Millis {
        Millis(self.smooth / 8)
    }

    fn mean(&self) -> Millis {
        Millis((self.sum / u128::from(self.count.max(1))) as u64)
    }

    /// min/avg/max/mdev, where mdev is the population standard deviation.
    pub fn summary(&self) -> String {
        let count = u128::from(self.count.max(1));
        let variance = self.squares.saturating_sub(self.sum * self.sum / count) / count;
        format!("{}/{}/{}/{}", Millis(self.min), self.mean(), Millis(self.max), Millis(variance.isqrt() as u64))
    }

    /// The figures of the status line: min/avg/ewma/max.
    pub fn status(&self) -> String {
        format!("{}/{}/{}/{}", Millis(self.min), self.mean(), self.smooth(), Millis(self.max))
    }
}

/// The percentage of requests without a reply, to six significant digits.
pub fn loss(sent: u64, received: u64) -> String {
    let lost = sent.saturating_sub(received) as f64 * 100.0 / sent.max(1) as f64;
    let whole = lost.log10().floor().clamp(-4.0, 5.0) as i32;
    let text = format!("{lost:.*}", (5 - whole) as usize);
    match text.contains('.') {
        true => text.trim_end_matches('0').trim_end_matches('.').to_owned(),
        false => text,
    }
}

/// What an ICMPv6 error says (RFC 4443, section 3).
pub fn trouble(trouble: Trouble) -> String {
    let Trouble { kind, code, info, .. } = trouble;
    let named = |what: &str, names: &[&str]| match names.get(usize::from(code)) {
        Some(name) => format!("{what}: {name}"),
        None => format!("{what}: Unknown code {code}"),
    };
    match kind {
        1 => named(
            "Destination unreachable",
            &[
                "No route",
                "Administratively prohibited",
                "Beyond scope of source address",
                "Address unreachable",
                "Port unreachable",
                "Source address failed ingress/egress policy",
                "Reject route to destination",
            ],
        ),
        2 => format!("Packet too big: mtu={info}"),
        3 => named("Time exceeded", &["Hop limit", "Fragment reassembly time exceeded"]),
        4 => {
            let what = named(
                "Parameter problem",
                &["Erroneous header field", "Unrecognized next header", "Unrecognized IPv6 option"],
            );
            format!("{what} at byte {info}")
        }
        _ => format!("Unknown ICMPv6 type {kind} code {code}"),
    }
}
