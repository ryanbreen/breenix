//! Network receive counters shared by the trace aggregate and its wheel-readable leaf, and
//! who may read the files of counters that are not everybody's.
use crate::fs::attrs::InodeAttrs;
use alloc::string::String;
use core::fmt::Write;

pub(super) const RECEIVE_COUNTERS_PATH: &str = "/proc/trace/rx_counters";
pub(super) const TTY_SERIAL_PATH: &str = "/proc/tty/driver/serial";

pub fn receive_counters_attrs(path: &str) -> Option<InodeAttrs> {
    const WHEEL_GID: u32 = 10;
    match path {
        RECEIVE_COUNTERS_PATH => Some(InodeAttrs::new(0o100440, 0, WHEEL_GID)),
        // What a line sends and receives tells when somebody types there.
        TTY_SERIAL_PATH => Some(InodeAttrs::new(0o100400, 0, 0)),
        _ => None,
    }
}

pub(super) fn generate_receive_counters() -> Result<String, i32> {
    let mut text = String::new();
    // Ten rows at most, each with one decimal u64.
    text.try_reserve_exact(512).map_err(|_| -12)?;
    append_receive_counters(&mut text).map_err(super::oom)?;
    Ok(text)
}

pub(super) fn append_receive_counters(output: &mut impl Write) -> core::fmt::Result {
    let stats = crate::net::tcp::receive_counters();
    writeln!(output, "tcp_rx_checksum_rejected: {}", stats.checksum_rejected)?;
    writeln!(output, "tcp_rx_outside_window: {}", stats.outside_window)?;
    writeln!(output, "tcp_rx_gap_segments: {}", stats.gap_segments)?;
    writeln!(output, "tcp_rx_ack_output_failed: {}", stats.ack_output_failed)?;

    #[cfg(target_arch = "x86_64")]
    if let Some(stats) = crate::drivers::bcm5720::all_receive_counters() {
        writeln!(output, "bcm5720_msi: {}", stats.msi)?;
        writeln!(output, "bcm5720_rx_no_bd: {}", stats.no_rx_bd)?;
        writeln!(output, "bcm5720_rx_discards: {}", stats.in_discards)?;
        writeln!(output, "bcm5720_rx_errors: {}", stats.in_errors)?;
        writeln!(output, "bcm5720_rx_bad_completions: {}", stats.bad_completions)?;
        writeln!(output, "bcm5720_tx_ring_full: {}", stats.tx_ring_full)?;
    }
    Ok(())
}
