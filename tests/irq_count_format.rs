//! /proc/stat's `intr` line and /proc/interrupts, in the layouts proc(5)
//! gives them, from per-CPU, per-source interrupt counts (DEV-54(3b)), and the
//! soft interrupts of proc_softirqs(5) and of /proc/stat's last line.

#[path = "../kernel/src/irq_count.rs"]
mod irq_count;

use irq_count::{write_named_row, write_softirq_line, write_softirqs, IrqCounts};

fn rows(text: &str) -> Vec<Vec<&str>> {
    text.lines().map(|line| line.split_whitespace().collect()).collect()
}

#[test]
fn a_named_row_stands_under_the_numbered_ones() {
    let mut out = String::new();
    sample().write_table(&mut out, 2, |_| ("PCI-MSI", "ahci")).unwrap();
    write_named_row(&mut out, 2, "LOC", |cpu| 7 + cpu as u64, "Local timer interrupts").unwrap();
    assert_eq!(rows(&out)[3], ["LOC:", "7", "8", "Local", "timer", "interrupts"]);
    let colons: Vec<_> = out.lines().skip(1).map(|line| line.find(':')).collect();
    assert_eq!(colons, [Some(4); 3]);
    let ends: Vec<_> = out.lines().skip(1).map(|line| line[..27].trim_end().len()).collect();
    assert_eq!(ends, [27; 3], "{out}");
}

#[test]
fn soft_interrupts_have_a_row_each_and_a_number_each_in_the_stat_line() {
    let count = |cpu, name: &str| match name {
        "TIMER" => 10 + cpu as u64,
        "NET_RX" => 3,
        "TASKLET" => cpu as u64,
        _ => 0,
    };
    let mut out = String::new();
    write_softirqs(&mut out, 2, count).unwrap();
    let names = ["HI", "TIMER", "NET_TX", "NET_RX", "BLOCK", "IRQ_POLL", "TASKLET", "SCHED", "HRTIMER", "RCU"];
    let table = rows(&out);
    assert_eq!(table[0], ["CPU0", "CPU1"]);
    assert!(table[1..].iter().map(|row| row[0]).eq(names.map(|name| format!("{name}:"))));
    assert_eq!(table[2], ["TIMER:", "10", "11"]);
    assert_eq!(table[7], ["TASKLET:", "0", "1"]);

    let mut line = String::new();
    write_softirq_line(&mut line, 2, count).unwrap();
    assert_eq!(line, "softirq 28 0 21 0 6 0 0 1 0 0 0\n");
}

fn sample() -> IrqCounts<4, 64> {
    let counts = IrqCounts::new();
    for (cpu, source, times) in [(0, 27, 2), (1, 27, 1), (2, 0, 1), (3, 0, 2), (1, 40, 1)] {
        for _ in 0..times {
            counts.note(cpu, source);
        }
    }
    // Out of range on either axis is not a source this table can name.
    counts.note(4, 0);
    counts.note(0, 64);
    counts
}

#[test]
fn intr_line_gives_the_total_then_each_numbered_source_summed_over_cpus() {
    let mut out = String::new();
    // The total also counts interrupts with no number (spurious acknowledges).
    sample().write_intr_line(&mut out, 4, 9).unwrap();
    let expected = format!("intr 9 3{} 3{} 1\n", " 0".repeat(26), " 0".repeat(12));
    assert_eq!(out, expected);

    let mut none = String::new();
    IrqCounts::<4, 64>::new().write_intr_line(&mut none, 4, 0).unwrap();
    assert_eq!(none, "intr 0\n");
}

#[test]
fn interrupts_table_has_a_column_per_online_cpu_and_a_row_per_source_taken() {
    let mut out = String::new();
    sample()
        .write_table(&mut out, 4, |source| match source {
            0 => ("GIC-SGI", "reschedule"),
            27 => ("GIC-PPI", "timer"),
            _ => ("GIC-SPI", ""),
        })
        .unwrap();
    let rows: Vec<Vec<&str>> = out.lines().map(|line| line.split_whitespace().collect()).collect();
    assert_eq!(rows[0], ["CPU0", "CPU1", "CPU2", "CPU3"]);
    assert_eq!(rows[1], ["0:", "0", "0", "1", "2", "GIC-SGI", "reschedule"]);
    assert_eq!(rows[2], ["27:", "2", "1", "0", "0", "GIC-PPI", "timer"]);
    assert_eq!(rows[3], ["40:", "0", "1", "0", "0", "GIC-SPI"]);
    assert_eq!(rows.len(), 4);

    // Only the online CPUs are columns.
    let mut two = String::new();
    sample().write_table(&mut two, 2, |_| ("GIC", "")).unwrap();
    let rows: Vec<Vec<&str>> = two.lines().map(|line| line.split_whitespace().collect()).collect();
    assert_eq!(rows[0], ["CPU0", "CPU1"]);
    assert_eq!(rows[1], ["27:", "2", "1", "GIC"]);
    assert_eq!(rows[2], ["40:", "0", "1", "GIC"]);
    assert_eq!(rows.len(), 3);
}
