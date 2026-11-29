//! Procfs generator for /proc/xhci/trace
//!
//! Exposes xHCI runtime state through procfs so userspace
//! programs (like btrace) can read it.

use alloc::string::String;
use super::text::{render, Text};

/// Generate the content of /proc/xhci/trace by reading the clean-room controller.
pub fn generate_xhci_trace() -> Result<String, i32> {
    render(format_args!(
        "xhci state={} initialized={} interrupts={}\n",
        crate::drivers::xhci::state(),
        crate::drivers::xhci::is_initialized(),
        crate::drivers::xhci::interrupt_count()
    ))
}

/// Generate the content of /proc/xhci/counters.
pub fn generate_xhci_counters() -> Result<String, i32> {
    use crate::drivers::hid_boot::NONZERO_KBD_COUNT;
    use crate::tracing::providers::xhci::{
        XHCI_IRQ_ENTRY_TOTAL, XHCI_LOCK_CONTENDED_TOTAL, XHCI_MSI_EVENT_TOTAL,
    };
    use core::sync::atomic::Ordering;

    // The heartbeat reads the nonempty report count from hid_boot::note_report.
    // It observes reports received, not characters consumed by a terminal.
    let mut result = Text::default();
    result.append_fmt(format_args!(
        "XHCI_MSI_EVENT_TOTAL={}\nXHCI_IRQ_ENTRY_TOTAL={}\nXHCI_LOCK_CONTENDED_TOTAL={}\nKBD_NONZERO_TOTAL={}\n",
        XHCI_MSI_EVENT_TOTAL.aggregate(),
        XHCI_IRQ_ENTRY_TOTAL.aggregate(),
        XHCI_LOCK_CONTENDED_TOTAL.aggregate(),
        NONZERO_KBD_COUNT.load(Ordering::Relaxed)
    ))?;
    #[cfg(target_arch = "x86_64")]
    {
        use crate::drivers::xhci::host_keys;
        result.append_fmt(format_args!("HOSTKEY_QUEUED={} HOSTKEY_REPLAYED={} HOSTKEY_DISPATCHED={} HOSTKEY_CHANGED={} HOSTKEY_REPLAY_MAX_NS={}\n",
            host_keys::QUEUED.load(Ordering::Relaxed), host_keys::REPLAYED.load(Ordering::Relaxed),
            host_keys::DISPATCHED.load(Ordering::Relaxed), host_keys::CHANGED.load(Ordering::Relaxed),
            host_keys::REPLAY_MAX_NS.load(Ordering::Relaxed)))?;
    }
    Ok(result.finish())
}

/// Generate the pointer snapshot on the procfs-owned fallible writer.
pub fn generate_xhci_pointers() -> Result<String, i32> {
    let mut output = Text::default();
    crate::drivers::xhci::describe_pointers(&mut output).map_err(super::oom)?;
    Ok(output.finish())
}
