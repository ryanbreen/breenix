//! Host exercises of the same writers and accounting used by procfs and wait4.
#[path = "../kernel/src/task/accounting.rs"]
mod accounting;
#[path = "../kernel/src/task/cpu_time.rs"]
mod cpu_time;
#[path = "../kernel/src/process/namespace.rs"]
pub mod namespace;
mod process {
    pub use crate::namespace;
}
#[path = "../kernel/src/fs/procfs/pid_path.rs"]
mod pid_path;
use accounting::*;

#[test]
fn system_reports() {
    let mut s = String::new();
    cpu_line(&mut s, "cpu2", [21, 3, 0, 12, 4]).unwrap();
    assert_eq!(s, "cpu2 21 3 0 12 0 0 0 4 0 0\n");
    let loads = decay([0; 3], 10);
    assert_eq!(hundredths(loads[0]), 80);
    assert_eq!(hundredths(loads[1]), 17);
    assert_eq!(hundredths(loads[2]), 6);
    assert!(decay(loads, 0)[0] < loads[0]);
    s.clear();
    load_line(&mut s, loads, 2, 17, 91).unwrap();
    assert_eq!(s, "0.80 0.17 0.06 2/17 91\n");
    s.clear();
    uptime(&mut s, 11, 24_000_000, 3505).unwrap();
    assert_eq!(s, "11.02 3.50\n");
    s.clear();
    let vm = Vm {
        input: 4096,
        output: 8192,
        minor: 11,
        major: 3,
        free: 102,
        dirty: 7,
        writing: 2,
        swapped_in: 5,
        swapped_out: 6,
        oom_kills: 1,
        shmem: 9,
        anon: 32,
        mapped: 17,
        slab: 44,
    };
    vm.vmstat(&mut s).unwrap();
    assert_eq!(s,"pgpgin 4\npgpgout 8\npswpin 5\npswpout 6\npgfault 14\npgmajfault 3\nnr_free_pages 102\nnr_dirty 7\nnr_writeback 2\noom_kill 1\n");
    s.clear();
    vm.meminfo(&mut s).unwrap();
    assert_eq!(s,"Shmem: 36 kB\nSReclaimable: 0 kB\nSUnreclaim: 44 kB\nDirty: 28 kB\nWriteback: 8 kB\nAnonPages: 128 kB\nMapped: 68 kB\n");
}

/// A thread that a timer wakes each second, or each five seconds, for a fifth of that time is
/// a load of 0.2, whatever the moment it wakes at.
#[test]
fn load_samples_keep_step_with_no_timer() {
    let times: Vec<u64> = (1..=1000).map(sample_at).collect();
    for (n, pair) in times.windows(2).enumerate() {
        assert!(pair[1] > pair[0], "sample {n}");
        assert_eq!(pair[0] / 5_000_000_000, n as u64 + 1, "one in each five seconds");
    }
    for period in [5_000_000u64, 10_000_000, 1_000_000_000, 5_000_000_000, 10_000_000_000] {
        for start in 0..5 {
            let place = |at: u64| (at + period / 5 * start) % period;
            let running = times.iter().filter(|&&at| place(at) < period / 5).count();
            assert!((180..=220).contains(&running), "period {period}: {running} of 1000");
        }
    }
}

#[test]
fn tasks_and_status() {
    for leaf in ["stat", "status", "cmdline", "comm"] {
        assert!(pid_path::parse(&format!("/proc/8/task/42/{leaf}")).is_some());
    }
    assert_eq!(state_text(b'S'), "S (sleeping)");
    assert_eq!(state_text(b'D'), "D (disk sleep)");
    let mut s = String::new();
    cpu_list(&mut s, 0b101101).unwrap();
    assert_eq!(s, "0,2-3,5");
}

#[test]
fn rss_and_reaped_usage() {
    let mut rss = Resident::default();
    rss.add(0);
    rss.add(0);
    rss.remove(0);
    assert_eq!((rss.pages, rss.peak), (1, 2));
    let mut u = Usage {
        io: [0; 6],
        maxrss: rss.peak * 4,
        minor: 4,
        major: 2,
        input: 1,
        output: 3,
        voluntary: 3,
        forced: 5,
        delays: [[1, 10], [0, 0], [2, 20], [0, 0]],
    };
    u.merge(Usage {
        delays: [[1, 1], [1, 5], [0, 0], [0, 0]],
        maxrss: 4,
        minor: 7,
        ..Usage::default()
    });
    assert_eq!(u.delays, [[2, 11], [1, 5], [2, 20], [0, 0]]);
    assert_eq!(
        u.abi((1_234_567_890, 5000)),
        [1, 234567, 0, 5, 8, 0, 0, 0, 11, 2, 0, 1, 3, 0, 0, 0, 3, 5]
    );
}

#[test]
fn switches_and_short_idle_conserve_cpu_time() {
    // Milliseconds from dispatch. Repeated switches take 2 ms in system
    // mode, then idle runs from 6 to 9 ms between the 5 ms x86 samples.
    use cpu_time::{Clock, Mode::*};
    let cpu = Clock::new();
    let enter = |mode, ms: u64| cpu.enter(mode, || ms * 1_000_000);
    for start in (0..1000).step_by(10) {
        enter(User, start);
        enter(System, start + 4);
        enter(Idle, start + 6);
        enter(Nice, start + 9);
    }
    let mut out = String::new();
    let ns = cpu.sample(|| 1_000_000_000);
    cpu_line(&mut out, "cpu", CpuReport::new().read(ns, 0)).unwrap();
    let columns: Vec<u64> = out.split_whitespace().skip(1).map(|s| s.parse().unwrap()).collect();
    assert_eq!(columns.iter().sum::<u64>(), 100, "{out}");
    assert_eq!(columns, [40, 10, 20, 30, 0, 0, 0, 0, 0, 0]);
}

#[test]
fn stolen_time_comes_out_of_the_columns_whose_clock_ran_on() {
    const TICK: u64 = 10_000_000;
    let mut report = CpuReport::new();
    let mut read = |ticks: [u64; 4], stolen_ns| report.read(ticks.map(|n| n * TICK), stolen_ns);
    // Seven eighths of the busy time was stolen, and none of the idle time.
    assert_eq!(read([80, 0, 20, 100], 87 * TICK + 5), [10, 0, 3, 100, 87]);
    // Nothing more was: what the first reading took stays taken.
    assert_eq!(read([90, 0, 20, 100], 87 * TICK + 5), [20, 0, 3, 100, 87]);
    // The host can count a wait before this clock leaves idle. What exceeds
    // the busy time comes out of the idle time, and what exceeds that is
    // left for the next reading, so no column ever falls.
    assert_eq!(read([92, 0, 20, 103], 95 * TICK), [20, 0, 3, 100, 92]);
    assert_eq!(read([92, 0, 20, 113], 95 * TICK), [20, 0, 3, 107, 95]);
}

#[test]
fn blocked_halts_without_an_idle_dispatch_count_as_idle() {
    use cpu_time::{Clock, Mode::*};
    use std::cell::Cell;
    let cpu = Clock::new();
    let now = Cell::new(0u64);
    let enter = |mode| cpu.enter(mode, || now.get());
    // Each tick wakes the pinned sleeper itself. It runs for 50 us in
    // user space and 10 us in the kernel before halting until the tick.
    for tick in 1..=2000 {
        enter(User);
        now.set(now.get() + 50_000);
        enter(System);
        now.set(now.get() + 10_000);
        let halt = || now.set(tick * 5_000_000);
        cpu_time::account_halt(true, enter, halt);
    }
    // The final interrupt returns directly to kernel work.
    let ns = cpu.sample(|| now.get() + 20_000_000);
    assert_eq!(ns.map(|n| n / 10_000_000), [10, 0, 4, 988]);
}

#[test]
fn a_reading_during_a_switch_gives_the_old_mode_none_of_the_new_ones_time() {
    use cpu_time::{Clock, Mode::*};
    let cpu = &Clock::new();
    cpu.enter(User, || 0);
    let (tell, told) = std::sync::mpsc::channel();
    let (during, after) = std::thread::scope(|scope| {
        cpu.enter(System, || {
            // The other processor reads the time after this one has.
            scope.spawn(move || tell.send(cpu.sample(|| 30_100_000)).unwrap());
            std::thread::sleep(std::time::Duration::from_millis(50));
            9_900_000
        });
        (told.recv().unwrap(), cpu.sample(|| 30_100_000))
    });
    assert_eq!(during, after);
}

/// The documentation of PSI: three averages in percent, and the whole time in microseconds.
#[test]
fn a_pressure_is_the_share_of_the_time() {
    let mut trend = Trend::new();
    let second = 1_000_000_000;
    let (mut now, mut total, mut exact) = (0, 0, [0f64; 3]);
    let mut last = Pressure::default();
    // A step of 5 seconds with nothing, some of 1 to 7 seconds with a share, and a day without a look.
    for (passed, came) in [(5 * second, 0), (second, second), (7 * second, 3 * second), (1_234_567_890, 7_654_321), (2 * second, 2 * second)] {
        (now, total) = (now + passed, total + came);
        last = trend.fold(now, total);
        for (old, seconds) in exact.iter_mut().zip([10., 60., 300.]) {
            let keep = (-(passed as f64) / 1e9 / seconds).exp();
            *old = *old * keep + came as f64 / passed as f64 * (1. - keep);
        }
        for (got, exact) in last.shares.iter().zip(exact) {
            assert!((*got as f64 / SHARE as f64 - exact).abs() < 1e-6);
        }
    }
    let soon = trend.fold(now + 1, total + 1);
    assert_eq!((soon.shares, soon.total), (last.shares, total + 1));
    let mut text = String::new();
    last.line(&mut text, "some").unwrap();
    let [a, b, c] = exact.map(|share| share * 100.);
    assert_eq!(text, format!("some avg10={a:.2} avg60={b:.2} avg300={c:.2} total={}\n", total / 1000));
    assert_eq!(trend.fold(now + 86_400 * second, total).shares, [0; 3]);
    let day = 86_400 * second;
    assert_eq!(trend.fold(now + 2 * day, total + day).shares, [SHARE; 3]);
}

#[test]
fn a_clock_that_was_a_tick_ahead_is_not_counted_twice() {
    let mut report = CpuReport::new();
    let mut read = |user: u64| report.read([user * 10_000_000, 0, 0, 0], 0)[0];
    assert_eq!([read(4), read(3), read(5)], [4, 4, 5]);
}

/// A reading gave user time the tick that the processor then gave system time.
#[test]
fn a_tick_that_went_to_another_column_is_not_counted_twice() {
    let mut report = CpuReport::new();
    let mut read = |ticks: [u64; 4]| report.read(ticks.map(|n| n * 10_000_000), 0);
    assert_eq!(read([1, 0, 0, 0]), [1, 0, 0, 0, 0]);
    assert_eq!(read([0, 0, 1, 0]), [1, 0, 0, 0, 0]);
    assert_eq!(read([0, 0, 1, 1]), [1, 0, 0, 1, 0]);
    // The columns are right again once the clock gives user time a tick.
    assert_eq!(read([1, 0, 1, 1]), [1, 0, 1, 1, 0]);
    assert_eq!(read([1, 0, 3, 1]), [1, 0, 3, 1, 0]);
}

#[test]
fn live_interval_and_switch_agree_across_tick_boundaries() {
    use cpu_time::{Clock, Mode::*};
    let cpu = Clock::new();
    let mut last = [0; 4];
    for (i, now) in (1..500).map(|n| n * 7_153_247).enumerate() {
        let sample = cpu.sample(|| now);
        assert_eq!(sample.iter().sum::<u64>(), now / 10_000_000 * 10_000_000);
        assert!(sample.iter().zip(last).all(|(new, old)| *new >= old));
        cpu.enter([Idle, User, Nice, System][i % 4], || now);
        assert_eq!(cpu.sample(|| now), sample);
        last = sample;
    }
}
