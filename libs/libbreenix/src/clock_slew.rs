//! A finite correction at 500 parts per million, independent of timer ticks.
//! Negative corrections slow realtime to 0.9995 of monotonic, retaining a positive rate.
pub fn applied(delta_ns: i64, elapsed_ns: u64) -> i64 {
    let magnitude = (elapsed_ns / 2000).min(delta_ns.unsigned_abs());
    if delta_ns < 0 {
        -(magnitude as i64)
    } else {
        magnitude as i64
    }
}

/// Rate in adjtimex(2) units (2^-16 ppm). The product needs more than 64 bits.
pub fn correction(delta_ns: i64, elapsed_ns: u64, rate: i64) -> i64 {
    let drift = if rate == 0 { 0 } else {
        (i128::from(elapsed_ns) * i128::from(rate) / 65_536_000_000) as i64
    };
    applied(delta_ns, elapsed_ns) + drift
}
