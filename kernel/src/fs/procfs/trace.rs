//! Trace-related procfs entries
//!
//! This module provides content generators for /proc/trace/* entries,
//! exposing the kernel tracing subsystem via procfs.
//!
//! # Entries
//!
//! - `/proc/trace/enable` - Shows tracing enable state (0 or 1)
//! - `/proc/trace/events` - Lists all available trace points
//! - `/proc/trace/buffer` - Dumps trace buffer contents
//! - `/proc/trace/counters` - Shows trace counter values
//! - `/proc/trace/providers` - Lists registered trace providers

use alloc::string::String;
use super::text::{oom, Text};
use core::sync::atomic::Ordering;

use crate::tracing::counter::{list_counters, TRACE_COUNTER_COUNT};
use crate::tracing::provider::{TRACE_PROVIDERS, TRACE_PROVIDER_COUNT};
use crate::tracing::providers::virtgpu;
use crate::tracing::{
    event_type_name, TraceEventType, MAX_CPUS, TRACE_BUFFERS, TRACE_BUFFER_SIZE, TRACE_ENABLED,
};

/// Generate content for /proc/trace/enable
///
/// Returns "1\n" if tracing is enabled, "0\n" otherwise.
pub fn generate_enable() -> Result<String, i32> {
    let enabled = TRACE_ENABLED.load(Ordering::Relaxed);
    if enabled != 0 {
        super::copy_text("1\n")
    } else {
        super::copy_text("0\n")
    }
}

/// Generate content for /proc/trace/events
///
/// Lists all available trace event types with their names.
/// Format: `event_type_hex event_name`
pub fn generate_events() -> Result<String, i32> {
    #[cfg(target_arch = "x86_64")]
    crate::arch_impl::x86_64::sampler::start();
    let mut output = Text::default();

    // List all known event types
    let event_types: &[(u16, &str)] = &[
        // Context switch events (0x00xx)
        (TraceEventType::CTX_SWITCH_ENTRY, "context switch entry"),
        (TraceEventType::CTX_SWITCH_EXIT, "context switch exit"),
        (TraceEventType::CTX_SWITCH_TO_USER, "switch to user mode"),
        (
            TraceEventType::CTX_SWITCH_TO_KERNEL,
            "switch to kernel mode",
        ),
        (TraceEventType::CTX_SWITCH_TO_IDLE, "switch to idle"),
        // Interrupt events (0x01xx)
        (TraceEventType::IRQ_ENTRY, "interrupt entry"),
        (TraceEventType::IRQ_EXIT, "interrupt exit"),
        (TraceEventType::TIMER_TICK, "timer tick"),
        // Scheduler events (0x02xx)
        (TraceEventType::SCHED_PICK, "scheduler pick"),
        (TraceEventType::SCHED_RESCHED, "reschedule"),
        (TraceEventType::SCHED_PREEMPT, "preemption"),
        (
            TraceEventType::SCHED_WAKE_CURRENT,
            "wake thread current on another CPU",
        ),
        (
            TraceEventType::SCHED_RESCHED_IPI_SEND,
            "reschedule IPI send",
        ),
        (
            TraceEventType::SCHED_RESCHED_IPI_RECV,
            "reschedule IPI receive",
        ),
        // Syscall events (0x03xx)
        (TraceEventType::SYSCALL_ENTRY, "syscall entry"),
        (TraceEventType::SYSCALL_EXIT, "syscall exit"),
        // Memory events (0x04xx)
        (TraceEventType::PAGE_FAULT, "page fault"),
        (TraceEventType::TLB_FLUSH, "TLB flush"),
        (TraceEventType::CR3_SWITCH, "CR3/page table switch"),
        // Lock events (0x05xx)
        (TraceEventType::LOCK_ACQUIRE, "lock acquire"),
        (TraceEventType::LOCK_RELEASE, "lock release"),
        (TraceEventType::LOCK_CONTEND, "lock contention"),
        // VirtIO GPU PCI events (0x07xx)
        (virtgpu::VIRTGPU_CMD_SUBMIT, "GPU command submit"),
        (virtgpu::VIRTGPU_CMD_RESOURCE, "GPU command resource id"),
        (virtgpu::VIRTGPU_Q_NOTIFY, "GPU virtqueue notify"),
        (virtgpu::VIRTGPU_Q_COMPLETE, "GPU virtqueue completion"),
        (virtgpu::VIRTGPU_RESPONSE, "GPU command response"),
        (virtgpu::VIRTGPU_STALE_DRAIN, "GPU stale completion drain"),
        (
            virtgpu::VIRTGPU_FLUSH_CONSTRUCT,
            "GPU RESOURCE_FLUSH command construction",
        ),
        (
            virtgpu::VIRTGPU_FLUSH_BUFFER_PRE_NOTIFY,
            "GPU RESOURCE_FLUSH wire resource id",
        ),
        (
            virtgpu::VIRTGPU_FLUSH_READBACK_MISMATCH,
            "GPU RESOURCE_FLUSH readback mismatch",
        ),
        (virtgpu::VIRTGPU_WAIT_TIMEOUT, "GPU used-ring wait timeout"),
        (
            virtgpu::BWM_COMPOSITE_FRAME_ENTER,
            "BWM op10 composite frame entry",
        ),
        (
            virtgpu::BWM_COMPOSITE_FRAME_EXIT,
            "BWM op10 composite frame exit",
        ),
        (virtgpu::VIRTGPU_FLUSH_ENTER, "GPU RESOURCE_FLUSH entry"),
        (virtgpu::VIRTGPU_FLUSH_EXIT, "GPU RESOURCE_FLUSH exit"),
        (virtgpu::VIRTGPU_SUBMIT_3D_ENTER, "GPU SUBMIT_3D entry"),
        (virtgpu::VIRTGPU_SUBMIT_3D_EXIT, "GPU SUBMIT_3D exit"),
        (
            virtgpu::VIRTGPU_WAIT_COMPLETION_ENTER,
            "GPU used-ring wait entry",
        ),
        (
            virtgpu::VIRTGPU_WAIT_COMPLETION_EXIT,
            "GPU used-ring wait exit",
        ),
        // Debug markers (0xFFxx)
        (TraceEventType::MARKER_A, "debug marker A"),
        (TraceEventType::MARKER_B, "debug marker B"),
        (TraceEventType::MARKER_C, "debug marker C"),
        (TraceEventType::MARKER_D, "debug marker D"),
    ];

    for (event_type, description) in event_types {
        let name = event_type_name(*event_type);
        output.append_fmt(format_args!(
            "0x{:04x} {} - {}\n",
            event_type, name, description
        ))?;
    }

    Ok(output.finish())
}

/// Generate content for /proc/trace/buffer
///
/// Dumps the trace buffer contents in a parseable format.
/// Format: `CPU idx ts type name payload`
pub fn generate_buffer() -> Result<String, i32> {
    let mut output = Text::default();

    // Header
    let enabled = TRACE_ENABLED.load(Ordering::Relaxed) != 0;
    output.append_fmt(format_args!(
        "# Trace buffer dump (tracing {})\n",
        if enabled { "enabled" } else { "disabled" }
    ))?;
    output.append("# Format: cpu index timestamp type name payload\n\n")?;

    // Dump each CPU's buffer
    for cpu in 0..MAX_CPUS {
        let buffer = unsafe {
            let buffers_ptr = core::ptr::addr_of!(TRACE_BUFFERS);
            &(*buffers_ptr)[cpu]
        };

        let write_idx = buffer.write_index();
        if write_idx == 0 {
            continue; // Skip empty buffers
        }

        let count = core::cmp::min(write_idx, TRACE_BUFFER_SIZE);
        let start = if write_idx > TRACE_BUFFER_SIZE {
            write_idx & (TRACE_BUFFER_SIZE - 1)
        } else {
            0
        };

        output.append_fmt(format_args!("# CPU {} ({} events)\n", cpu, count))?;

        // Dump events in chronological order
        for i in 0..count {
            let idx = (start + i) & (TRACE_BUFFER_SIZE - 1);
            if let Some(event) = buffer.get_event(idx) {
                let name = event_type_name(event.event_type);
                output.append_fmt(format_args!(
                    "{} {} {} 0x{:04x} {} {}\n",
                    cpu, idx, event.timestamp, event.event_type, name, event.payload
                ))?;
            }
        }

        output.append("\n")?;
    }

    if output.as_str().lines().count() <= 3 {
        output.append("# (no trace events recorded)\n")?;
    }

    Ok(output.finish())
}

/// Observe ARM64 timer progress on the cold procfs sampling path. Periodic
/// diagnostics stay in /proc/kmsg, off serial and the foreground terminal (#2140).
#[cfg(target_arch = "aarch64")]
fn report_cpu_ticks_if_due() {
    const INTERVAL_NS: u64 = 30_000_000_000;
    static LAST_REPORT_NS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

    let (seconds, nanos) = crate::time::get_monotonic_time_ns();
    let now = seconds.saturating_mul(1_000_000_000).saturating_add(nanos);
    let last = LAST_REPORT_NS.load(Ordering::Relaxed);
    if now.saturating_sub(last) < INTERVAL_NS {
        return;
    }
    if LAST_REPORT_NS
        .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
        .is_err()
    {
        return;
    }

    struct CpuTicks;
    impl core::fmt::Display for CpuTicks {
        fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
            let ticks = &crate::tracing::providers::counters::TIMER_TICK_TOTAL;
            for cpu in 0..crate::tracing::MAX_CPUS {
                if crate::arch_impl::aarch64::smp::is_cpu_online(cpu) {
                    write!(f, " cpu{}={}", cpu, ticks.get_cpu(cpu))?;
                }
            }
            Ok(())
        }
    }
    crate::serial_line::capture_fmt(format_args!(
        "[cpu-ticks] uptime_ms={} TIMER_TICK_TOTAL:{}\n",
        now / 1_000_000,
        CpuTicks
    ));
}

/// Generate content for /proc/trace/counters
///
/// Lists all counter values in a parseable format.
/// Format: `counter_name: total_value (cpu0=v0, cpu1=v1, ...)`
pub fn generate_counters() -> Result<String, i32> {
    let mut output = Text::default();

    #[cfg(target_arch = "aarch64")]
    let mut masked_maximum = 0;
    let count = TRACE_COUNTER_COUNT.load(Ordering::Relaxed);
    output.append_fmt(format_args!("# {} registered counters\n\n", count))?;

    for counter in list_counters() {
        let composite = core::ptr::eq(counter,
            &crate::tracing::providers::window::WINDOW_COMPOSITES)
            .then(crate::tracing::providers::window::composite_clock);
        let total = composite.map_or_else(|| counter.aggregate(), |(count, _)| count);
        #[cfg(target_arch = "aarch64")]
        if core::ptr::eq(counter, &crate::tracing::providers::gpu::GPU_IRQ_MASKED_MAX_US) {
            masked_maximum = total;
        }
        output.append_fmt(format_args!("{}: {}", counter.name, total))?;

        // Add per-CPU breakdown for non-zero values
        let mut has_percpu = false;
        let mut percpu_str = Text::default();

        for cpu in 0..MAX_CPUS {
            let val = counter.get_cpu(cpu);
            if val > 0 {
                if has_percpu {
                    percpu_str.append(", ")?;
                }
                percpu_str.append_fmt(format_args!("cpu{}={}", cpu, val))?;
                has_percpu = true;
            }
        }

        if has_percpu {
            output.append_fmt(format_args!(" ({})", percpu_str.as_str()))?;
        }

        if let Some((count, at)) = composite {
            // Repeating the count lets a reader reject a row split across
            // separately generated procfs reads while a composite completes.
            output.append_fmt(format_args!(" last_ns={} snapshot_count={}", at, count))?;
        }

        output.append("\n")?;
    }

    #[cfg(target_arch = "aarch64")]
    append_gicv2m_diag(&mut output)?;
    #[cfg(target_arch = "aarch64")]
    append_net_pci_diag(&mut output)?;

    #[cfg(target_arch = "x86_64")]
    output.append_fmt(format_args!("{}\n", crate::task::dispatch_strand_census::Record))?;

    super::receive_counters::append_receive_counters(&mut output).map_err(oom)?;

    if count == 0 {
        output.append("# (no counters registered)\n")?;
    }

    #[cfg(target_arch = "aarch64")]
    report_cpu_ticks_if_due();
    // The production heartbeat reads this cold procfs endpoint periodically,
    // making late root-custody changes visible without logging in a hot path.
    crate::tracing::providers::teardown::emit_root_custody_summary();
    crate::tracing::providers::teardown::emit_tombstone_census();
    // #786 follow-on: the TTBR0 ASID census rides the same cold path, so the
    // count of process-root publishes carrying a foreign ASID is re-read as the
    // run progresses rather than only once before userspace.
    #[cfg(target_arch = "aarch64")]
    crate::arch_impl::aarch64::ttbr0::emit_asid_census();
    #[cfg(target_arch = "aarch64")]
    crate::arch_impl::aarch64::ttbr0::emit_asid_state();

    #[cfg(target_arch = "aarch64")]
    crate::tracing::providers::gpu::report_irq_masked_sites(masked_maximum);

    Ok(output.finish())
}

/// Generate the test-scoped, per-PID teardown evidence used by the P2 gate.
/// Reading the file before a kill registers that PID in the provider's fixed,
/// lock-free tally table; a later read returns only that PID's deltas.
pub fn generate_teardown_pid(pid: u64) -> Result<String, i32> {
    #[cfg(any(feature = "boot_tests", feature = "testing"))]
    {
        // The field keys are fixed and values use at most 20 digits. Reserve before
        // the tally table registers this PID.
        let mut output = Text::with_capacity(2048)?;
        let Some(evidence) = crate::tracing::providers::teardown::teardown_pid_evidence(pid) else {
            output.append("capacity_exhausted: 1\n")?;
            return Ok(output.finish());
        };
        #[cfg(target_arch = "aarch64")]
        let tick_period = crate::arch_impl::aarch64::timer_interrupt::TICKS_PER_INTERRUPT
            .load(Ordering::Acquire);
        #[cfg(target_arch = "x86_64")]
        let tick_period = crate::time::tsc::frequency_hz() * crate::time::timer::MS_PER_TICK / 1000;
        // The hypervisor's number for a CPU, so a host record can be matched
        // to it: the local APIC id on x86-64 (QEMU's KVM vCPU id), the CPU
        // index on ARM64.
        #[cfg(target_arch = "x86_64")]
        let vcpu = |cpu: u64| {
            crate::arch_impl::x86_64::smp::cpu_apic_id(cpu as usize).map_or(u64::MAX, u64::from)
        };
        #[cfg(target_arch = "aarch64")]
        let vcpu = |cpu: u64| cpu;
        output.append_fmt(format_args!(
            "online_cpus: {}\npid: {}\ndefer: {}\nreclaim: {}\nquarantine: {}\nsgi_sent: {}\nkick_observed: {}\nkick_interval: {}\nkick_at: {}\nkick_ticks: {}\nkick_all_ticks: {}\nmasked_accounting: {}\nkick_masked_cpus: {}\nkick_held: {}\nkick_held_cpu: {}\nkick_cpu: {}\nkick_sender_cpu: {}\nkick_vcpu: {}\nkick_sender_vcpu: {}\ncounter_ticks_per_ms: {}\ntick_period: {}\nmasked_frames_walked: {}\nreport: {}\nbucket_published: {}\nbucket_observed: {}\nbucket_collision: {}\n",
            crate::task::scheduler::online_cpus(),
            pid,
            evidence.defer_count,
            evidence.reclaim_count,
            evidence.quarantine_count,
            evidence.sgi_sent_count,
            evidence.kick_observed_count,
            evidence.kick_observed_interval,
            evidence.kick_observed_at,
            evidence.kick_observed_ticks,
            evidence.kick_observed_all_ticks,
            u64::from(crate::tracing::providers::teardown::MASKED_ACCOUNTING),
            evidence.kick_observed_masked_cpus,
            evidence.kick_observed_held,
            evidence.kick_observed_held_cpu,
            evidence.kick_observed_cpu,
            evidence.kick_sender_cpu,
            vcpu(evidence.kick_observed_cpu),
            vcpu(evidence.kick_sender_cpu),
            tick_period / crate::time::timer::MS_PER_TICK,
            tick_period,
            evidence.masked_frames_walked,
            evidence.report_count,
            evidence.bucket_published_count,
            evidence.bucket_observed_count,
            evidence.bucket_collision_count,
        ))?;
        Ok(output.finish())
    }

    #[cfg(not(any(feature = "boot_tests", feature = "testing")))]
    {
        let _ = pid;
        super::copy_text("unavailable: 1\n")
    }
}

#[cfg(target_arch = "aarch64")]
fn append_gicv2m_diag(output: &mut Text) -> Result<(), i32> {
    let Some(irq) = crate::drivers::virtio::net_pci::get_irq() else {
        return Ok(());
    };

    if let Some(frame) = crate::platform_config::gicv2m_diag_snapshot() {
        output.append_fmt(format_args!("GICV2M_BASE_PHYS: {:#x}\n", frame.base_phys))?;
        output.append_fmt(format_args!(
            "GICV2M_DOORBELL_PHYS: {:#x}\n",
            frame.doorbell_phys
        ))?;
        output.append_fmt(format_args!("GICV2M_MSI_TYPER: {:#x}\n", frame.msi_typer))?;
        output.append_fmt(format_args!("GICV2M_SPI_BASE: {}\n", frame.spi_base))?;
        output.append_fmt(format_args!("GICV2M_SPI_COUNT: {}\n", frame.spi_count))?;
        output.append_fmt(format_args!("GICV2M_NEXT_INDEX: {}\n", frame.next_index))?;
    }

    append_spi_diag(output, "GIC_SPI54", 54)?;
    append_spi_diag(output, "GIC_SPI55", irq)?;

    let manual = crate::drivers::virtio::net_pci::manual_gicv2m_diag_snapshot();
    output.append_fmt(format_args!("MANUAL_GICV2M_TEST_DONE: {}\n", manual.done as u8))?;
    output.append_fmt(format_args!("MANUAL_GICV2M_TEST_IRQ: {}\n", manual.irq))?;
    output.append_fmt(format_args!(
        "MANUAL_GICV2M_TEST_DOORBELL: {:#x}\n",
        manual.doorbell_phys
    ))?;
    output.append_fmt(format_args!(
        "MANUAL_GICV2M_TEST_BEFORE_PEND: {:#x}\n",
        manual.before_pend
    ))?;
    output.append_fmt(format_args!(
        "MANUAL_GICV2M_TEST_AFTER_WRITE_PEND: {:#x}\n",
        manual.after_write_pend
    ))?;
    output.append_fmt(format_args!(
        "MANUAL_GICV2M_TEST_AFTER_WAIT_PEND: {:#x}\n",
        manual.after_wait_pend
    ))?;
    output.append_fmt(format_args!(
        "MANUAL_GICV2M_TEST_ACK_BEFORE: {}\n",
        manual.ack_before
    ))?;
    output.append_fmt(format_args!(
        "MANUAL_GICV2M_TEST_ACK_AFTER: {}\n",
        manual.ack_after
    ))?;
    output.append_fmt(format_args!(
        "MANUAL_GICV2M_TEST_MSI_BEFORE: {}\n",
        manual.msi_before
    ))?;
    output.append_fmt(format_args!(
        "MANUAL_GICV2M_TEST_MSI_AFTER: {}\n",
        manual.msi_after
    ))?;
    Ok(())
}

#[cfg(target_arch = "aarch64")]
fn append_spi_diag(output: &mut Text, prefix: &str, irq: u32) -> Result<(), i32> {
    if let Some(spi) = crate::arch_impl::aarch64::gic::spi_diag_snapshot(irq) {
        output.append_fmt(format_args!("{}_IRQ: {}\n", prefix, spi.irq))?;
        output.append_fmt(format_args!("{}_VERSION: {}\n", prefix, spi.version))?;
        output.append_fmt(format_args!(
            "{}_ISENABLER_BIT: {:#x}\n",
            prefix, spi.isenabler_bit
        ))?;
        output.append_fmt(format_args!("{}_ISPENDR_BIT: {:#x}\n", prefix, spi.ispendr_bit))?;
        output.append_fmt(format_args!(
            "{}_ISACTIVER_BIT: {:#x}\n",
            prefix, spi.isactiver_bit
        ))?;
        output.append_fmt(format_args!("{}_IGROUPR_BIT: {:#x}\n", prefix, spi.igroupr_bit))?;
        output.append_fmt(format_args!("{}_PRIORITY: {:#x}\n", prefix, spi.priority))?;
        output.append_fmt(format_args!("{}_ICFGR_REG: {:#x}\n", prefix, spi.icfgr_reg))?;
        output.append_fmt(format_args!("{}_IROUTER: {:#x}\n", prefix, spi.irouter))?;
        output.append_fmt(format_args!(
            "{}_ITARGETSR_BYTE: {:#x}\n",
            prefix, spi.itargetsr_byte
        ))?;
        output.append_fmt(format_args!("{}_GICD_CTLR: {:#x}\n", prefix, spi.gicd_ctlr))?;
    }
    Ok(())
}

#[cfg(target_arch = "aarch64")]
fn append_net_pci_diag(output: &mut Text) -> Result<(), i32> {
    let Some(net) = crate::drivers::virtio::net_pci::diag_snapshot() else {
        return Ok(());
    };

    output.append_fmt(format_args!(
        "NET_PCI_DEVICE_STATUS: {:#x}\n",
        net.device_status
    ))?;
    output.append_fmt(format_args!("NET_PCI_ISR_STATUS: {:#x}\n", net.isr_status))?;
    output.append_fmt(format_args!(
        "NET_PCI_DEVICE_FEATURES: {:#x}\n",
        net.device_features
    ))?;
    output.append_fmt(format_args!(
        "NET_PCI_GUEST_FEATURES: {:#x}\n",
        net.guest_features
    ))?;
    output.append_fmt(format_args!("NET_PCI_RX_QUEUE_PFN: {:#x}\n", net.rx_queue_pfn))?;
    output.append_fmt(format_args!("NET_PCI_TX_QUEUE_PFN: {:#x}\n", net.tx_queue_pfn))?;
    output.append_fmt(format_args!("NET_PCI_RX_QUEUE_SIZE: {}\n", net.rx_queue_size))?;
    output.append_fmt(format_args!("NET_PCI_TX_QUEUE_SIZE: {}\n", net.tx_queue_size))?;
    output.append_fmt(format_args!("NET_PCI_RX_QUEUE_ALIGN: {}\n", net.rx_queue_align))?;
    output.append_fmt(format_args!(
        "NET_PCI_RX_QUEUE_VECTOR: {:#x}\n",
        net.rx_queue_vector
    ))?;
    output.append_fmt(format_args!(
        "NET_PCI_TX_QUEUE_VECTOR: {:#x}\n",
        net.tx_queue_vector
    ))?;
    output.append_fmt(format_args!(
        "NET_PCI_RX_AVAIL_FLAGS: {:#x}\n",
        net.rx_avail_flags
    ))?;
    output.append_fmt(format_args!("NET_PCI_RX_AVAIL_IDX: {}\n", net.rx_avail_idx))?;
    output.append_fmt(format_args!(
        "NET_PCI_RX_USED_FLAGS: {:#x}\n",
        net.rx_used_flags
    ))?;
    output.append_fmt(format_args!("NET_PCI_RX_USED_IDX: {}\n", net.rx_used_idx))?;
    output.append_fmt(format_args!(
        "NET_PCI_RX_LAST_USED_IDX: {}\n",
        net.rx_last_used_idx
    ))?;
    output.append_fmt(format_args!("NET_PCI_RX_POSTED_GAP: {}\n", net.rx_posted_gap))?;
    output.append_fmt(format_args!(
        "NET_PCI_RX_DESC0: addr={:#x} len={} flags={:#x}\n",
        net.rx_desc0_addr, net.rx_desc0_len, net.rx_desc0_flags
    ))?;
    output.append_fmt(format_args!(
        "NET_PCI_RX_DESC1: addr={:#x} len={} flags={:#x}\n",
        net.rx_desc1_addr, net.rx_desc1_len, net.rx_desc1_flags
    ))?;
    output.append_fmt(format_args!(
        "NET_PCI_RX_DESC2: addr={:#x} len={} flags={:#x}\n",
        net.rx_desc2_addr, net.rx_desc2_len, net.rx_desc2_flags
    ))?;
    output.append_fmt(format_args!(
        "NET_PCI_RX_DESC3: addr={:#x} len={} flags={:#x}\n",
        net.rx_desc3_addr, net.rx_desc3_len, net.rx_desc3_flags
    ))?;
    output.append_fmt(format_args!(
        "NET_PCI_RX_RING_HEADS: {},{},{},{}\n",
        net.rx_ring0, net.rx_ring1, net.rx_ring2, net.rx_ring3
    ))?;
    output.append_fmt(format_args!(
        "NET_RX_PROCESSING_HELD: {}\n",
        crate::net::rx_processing_held() as u8
    ))?;
    output.append_fmt(format_args!(
        "NET_RX_PENDING_WHILE_PROCESSING: {}\n",
        crate::net::rx_pending_while_processing() as u8
    ))?;
    output.append_fmt(format_args!(
        "NET_PCI_RX_REARM_SAMPLE_SEQ: {}\n",
        net.rx_rearm_sample_seq
    ))?;
    for (idx, sample) in net.rx_rearm_samples.iter().enumerate() {
        append_rx_sample(output, format_args!("NET_PCI_RX_REARM_SAMPLE{idx}"), *sample)?;
    }
    append_rx_sample(
        output,
        "NET_PCI_RX_SOFTIRQ_ENTRY_SAMPLE",
        net.rx_softirq_entry_sample,
    )?;
    append_rx_sample(
        output,
        "NET_PCI_RX_SOFTIRQ_EXIT_SAMPLE",
        net.rx_softirq_exit_sample,
    )?;
    Ok(())
}

#[cfg(target_arch = "aarch64")]
fn append_rx_sample(output: &mut Text, name: impl core::fmt::Display, sample: u64) -> Result<(), i32> {
    let used_idx = sample & 0xffff;
    let last_used = (sample >> 16) & 0xffff;
    let avail_flags = (sample >> 32) & 0xffff;
    let raced = (sample >> 48) & 1;
    output.append_fmt(format_args!(
        "{}: used_idx={} last_used_idx={} avail_flags={:#x} raced={}\n",
        name, used_idx, last_used, avail_flags, raced
    ))?;
    Ok(())
}

/// Generate content for /proc/trace/providers
///
/// Lists all registered trace providers.
/// Format: `provider_name id=0xNN enabled=0xNNNN`
pub fn generate_providers() -> Result<String, i32> {
    #[cfg(target_arch = "x86_64")]
    if crate::arch_impl::x86_64::sampler::used() {
        return crate::arch_impl::x86_64::sampler::dump().ok_or(-12);
    }
    let mut output = Text::default();

    let count = TRACE_PROVIDER_COUNT.load(Ordering::Relaxed);
    output.append_fmt(format_args!("# {} registered providers\n\n", count))?;

    unsafe {
        let providers_ptr = core::ptr::addr_of!(TRACE_PROVIDERS);
        for i in 0..crate::tracing::provider::MAX_PROVIDERS {
            if let Some(provider) = (*providers_ptr)[i] {
                let enabled = provider.enabled.load(Ordering::Relaxed);
                output.append_fmt(format_args!(
                    "{}: id=0x{:02x} enabled=0x{:016x}\n",
                    provider.name, provider.id, enabled
                ))?;
            }
        }
    }

    if count == 0 {
        output.append("# (no providers registered)\n")?;
    }

    Ok(output.finish())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_case]
    fn test_generate_enable() {
        let result = generate_enable().unwrap();
        assert!(result == "0\n" || result == "1\n");
    }

    #[test_case]
    fn test_generate_events_not_empty() {
        let result = generate_events().unwrap();
        assert!(!result.is_empty());
        assert!(result.contains("SYSCALL_ENTRY"));
    }

    #[test_case]
    fn test_generate_providers_has_header() {
        let result = generate_providers().unwrap();
        assert!(result.contains("# "));
        assert!(result.contains("registered providers"));
    }
}
