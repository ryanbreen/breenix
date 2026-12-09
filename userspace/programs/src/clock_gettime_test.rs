//! clock_gettime syscall test program
//!
//! Tests high-resolution monotonic and realtime clocks from userspace.

use libbreenix::auxv::AT_BREENIX_CLOCK;
use libbreenix::memory::munmap;
use libbreenix::syscall::{nr, raw};
use libbreenix::time::{
    clock_gettime, clock_settime, try_clock_gettime, CLOCK_MONOTONIC, CLOCK_REALTIME,
};
use libbreenix::Timespec;
use std::time::Instant;

unsafe extern "C" {
    fn getauxval(kind: u64) -> u64;
    fn sched_getaffinity(pid: i32, len: usize, mask: *mut u64) -> i32;
    fn sched_setaffinity(pid: i32, len: usize, mask: *const u64) -> i32;
    #[link_name = "clock_gettime"]
    fn libc_clock_gettime(id: i32, time: *mut Timespec) -> i32;
}

#[cfg(target_arch = "aarch64")]
const GETCPU: u64 = 168;
#[cfg(target_arch = "x86_64")]
const GETCPU: u64 = 309;

fn syscall_time(id: u32) -> Result<Timespec, String> {
    let mut time = Timespec::new();
    let rc = unsafe { raw::syscall2(nr::CLOCK_GETTIME, u64::from(id), &mut time as *mut _ as u64) };
    if rc != 0 {
        return Err(format!("clock_gettime syscall returned {}", rc as i64));
    }
    Ok(time)
}

fn compare_after_clock_set() -> Result<(), String> {
    const NS_PER_SEC: i128 = 1_000_000_000;
    let original = syscall_time(CLOCK_REALTIME)?;
    let start = Instant::now();
    let target = Timespec {
        tv_sec: original.tv_sec + 1000,
        tv_nsec: 500_000_000,
    };
    clock_settime(CLOCK_REALTIME, &target).map_err(|err| format!("set realtime: {err:?}"))?;

    let result = (|| {
        let before = syscall_time(CLOCK_REALTIME)?.as_nanos();
        let fast = try_clock_gettime(CLOCK_REALTIME).ok_or("realtime has no user path after set")?;
        let after = syscall_time(CLOCK_REALTIME)?.as_nanos();
        if before < target.as_nanos()
            || !(before..=after).contains(&fast.as_nanos())
            || !(0..1_000_000_000).contains(&fast.tv_nsec)
        {
            return Err(format!(
                "after set: syscall {before}, user {}, syscall {after}",
                fast.as_nanos()
            ));
        }
        Ok(())
    })();

    let restored = original.as_nanos() + start.elapsed().as_nanos() as i128;
    let restored = Timespec {
        tv_sec: (restored / NS_PER_SEC) as i64,
        tv_nsec: (restored % NS_PER_SEC) as i64,
    };
    clock_settime(CLOCK_REALTIME, &restored).map_err(|err| format!("restore realtime: {err:?}"))?;
    result?;
    println!("User and syscall realtime clocks agree after clock_settime");
    Ok(())
}

fn compare_clock_paths() -> Result<(), String> {
    #[cfg(target_arch = "x86_64")]
    {
        use core::arch::x86_64::__cpuid;
        let invariant = unsafe {
            __cpuid(0x8000_0000).eax >= 0x8000_0007
                && __cpuid(0x8000_0007).edx & (1 << 8) != 0
        };
        if !invariant {
            return if try_clock_gettime(CLOCK_MONOTONIC).is_none()
                && try_clock_gettime(CLOCK_REALTIME).is_none()
            {
                Ok(())
            } else {
                Err("user clock available without invariant TSC".into())
            };
        }
    }

    let mask_size = size_of::<u64>();
    let mut mask = 0u64;
    if unsafe { sched_getaffinity(0, mask_size, &mut mask) } != 0 || mask == 0 {
        return Err("cannot read the CPU affinity mask".into());
    }

    let mut previous_monotonic = 0;
    let mut previous_syscall = 0;
    for cpu in (0..64u32).filter(|cpu| (mask >> cpu) & 1 != 0) {
        let pin = 1u64 << cpu;
        if unsafe { sched_setaffinity(0, mask_size, &pin) } != 0 {
            return Err(format!("cannot pin to CPU {cpu}"));
        }
        let mut observed = u32::MAX;
        if unsafe { raw::syscall3(GETCPU, &mut observed as *mut _ as u64, 0, 0) } != 0
            || observed != cpu
        {
            return Err(format!("expected CPU {cpu}, ran on CPU {observed}"));
        }

        for id in [CLOCK_MONOTONIC, CLOCK_REALTIME] {
            let before = syscall_time(id)?.as_nanos();
            let fast = try_clock_gettime(id).ok_or_else(|| format!("clock {id} has no user path"))?;
            let after = syscall_time(id)?.as_nanos();
            let value = fast.as_nanos();
            if !(before..=after).contains(&value) || !(0..1_000_000_000).contains(&fast.tv_nsec) {
                return Err(format!("CPU {cpu}, clock {id}: syscall {before}, user {value}, syscall {after}"));
            }
            if id == CLOCK_MONOTONIC {
                if value < previous_monotonic || before < previous_syscall {
                    return Err(format!("monotonic user or syscall clock went backwards on CPU {cpu}"));
                }
                previous_monotonic = value;
                previous_syscall = after;
            }
        }
    }

    // Compare the two read costs on the same pinned CPU. The elapsed time is
    // informational here and is never a pass criterion.
    const READS: u128 = 1024;
    let mut time = Timespec::new();
    let mut status = 0;
    let start = Instant::now();
    for _ in 0..READS {
        status |= unsafe { libc_clock_gettime(CLOCK_MONOTONIC as i32, &mut time) } as u64;
        std::hint::black_box(time);
    }
    let libc_ns = start.elapsed().as_nanos() / READS;
    let start = Instant::now();
    for _ in 0..READS {
        status |= unsafe {
            raw::syscall2(nr::CLOCK_GETTIME, u64::from(CLOCK_MONOTONIC), &mut time as *mut _ as u64)
        };
        std::hint::black_box(time);
    }
    let syscall_ns = start.elapsed().as_nanos() / READS;
    if status != 0 {
        return Err("clock read failed during cost measurement".into());
    }
    println!("Clock read cost on one CPU: libc {libc_ns} ns, syscall {syscall_ns} ns");

    println!("User and syscall clocks agree across {} CPUs", mask.count_ones());

    let result = (|| {
        let page = unsafe { getauxval(AT_BREENIX_CLOCK) } as *mut u8;
        if page.is_null() {
            return Err("clock page missing from auxv".into());
        }
        // Include the unmapped page above the clock. Reading the updated clock
        // after munmap checks that the kernel kept the clock page accessible.
        munmap(page, 2 * 4096).map_err(|err| format!("munmap across clock page: {err:?}"))?;
        compare_after_clock_set()
    })();
    if unsafe { sched_setaffinity(0, mask_size, &mask) } != 0 {
        return Err("cannot restore the CPU affinity mask".into());
    }
    result
}

fn main() {
    println!("=== clock_gettime Userspace Test ===");

    let mut passed = 0;
    let mut failed = 0;

    // Test 1: Basic syscall functionality
    println!("\nTest 1: Basic syscall functionality");
    let mut ts = Timespec { tv_sec: -1, tv_nsec: -1 };
    let ret = clock_gettime(CLOCK_MONOTONIC, &mut ts);

    println!("  Return value: {}", if ret.is_ok() { 0 } else { -1 });
    println!("  tv_sec:  {}", ts.tv_sec);
    println!("  tv_nsec: {}", ts.tv_nsec);

    if ret.is_ok() && ts.tv_sec >= 0 && ts.tv_nsec >= 0 && ts.tv_nsec < 1_000_000_000 {
        println!("  PASS: Syscall returned valid time");
        passed += 1;
    } else {
        println!("  FAIL: Invalid return or out-of-range values");
        failed += 1;
    }

    // Test 2: Time advances between calls
    println!("\nTest 2: Time advances between calls");
    let mut t1 = Timespec::new();
    let mut t2 = Timespec::new();
    let _ = clock_gettime(CLOCK_MONOTONIC, &mut t1);
    let _ = clock_gettime(CLOCK_MONOTONIC, &mut t2);

    let t1_ns = t1.tv_sec * 1_000_000_000 + t1.tv_nsec;
    let t2_ns = t2.tv_sec * 1_000_000_000 + t2.tv_nsec;

    println!("  First call:  {} s, {} ns", t1.tv_sec, t1.tv_nsec);
    println!("  Second call: {} s, {} ns", t2.tv_sec, t2.tv_nsec);

    if t2_ns >= t1_ns {
        println!("  PASS: Time did not go backwards");
        passed += 1;
    } else {
        println!("  FAIL: Time went backwards!");
        failed += 1;
    }

    // Test 3: Sub-millisecond precision (TSC vs PIT)
    println!("\nTest 3: Sub-millisecond precision");
    let elapsed_ns = t2_ns - t1_ns;
    println!("  Elapsed: {} ns", elapsed_ns);

    if elapsed_ns < 1_000_000 {
        println!("  PASS: Sub-millisecond precision (TSC active)");
        passed += 1;
    } else {
        println!("  FAIL: Elapsed time >= 1ms (possible PIT fallback)");
        failed += 1;
    }

    // Test 4: Nanoseconds not suspiciously aligned
    println!("\nTest 4: Nanosecond precision (not millisecond-aligned)");
    let mut aligned_count = 0;
    for _ in 0..10 {
        let mut ts_sample = Timespec::new();
        let _ = clock_gettime(CLOCK_MONOTONIC, &mut ts_sample);
        if ts_sample.tv_nsec % 1_000_000 == 0 {
            aligned_count += 1;
        }
    }

    println!("  Millisecond-aligned samples: {}/10", aligned_count);
    if aligned_count < 8 {
        println!("  PASS: Nanosecond precision confirmed");
        passed += 1;
    } else {
        println!("  FAIL: Too many aligned values (possible PIT fallback)");
        failed += 1;
    }

    // Test 5: Multiple calls maintain monotonicity
    println!("\nTest 5: Monotonicity over multiple calls");
    let mut prev_ns = t2_ns;
    let mut monotonic = true;

    for _ in 0..10 {
        let mut ts_check = Timespec::new();
        let _ = clock_gettime(CLOCK_MONOTONIC, &mut ts_check);
        let now_ns = ts_check.tv_sec * 1_000_000_000 + ts_check.tv_nsec;
        if now_ns < prev_ns {
            monotonic = false;
            break;
        }
        prev_ns = now_ns;
    }

    if monotonic {
        println!("  PASS: 10 calls maintained monotonicity");
        passed += 1;
    } else {
        println!("  FAIL: Time went backwards during calls");
        failed += 1;
    }

    // Test 6: std::time::Instant works (bonus - validates std integration)
    let start = Instant::now();
    let _ = Instant::now(); // Force a second call
    let _elapsed = start.elapsed();

    match compare_clock_paths() {
        Ok(()) => passed += 1,
        Err(error) => {
            println!("  FAIL: {error}");
            failed += 1;
        }
    }

    // Summary
    println!("\n=== Test Summary ===");
    println!("Passed: {}/6", passed);
    println!("Failed: {}/6", failed);

    if failed == 0 {
        println!("\nUSERSPACE CLOCK_GETTIME: OK");
        println!("TSC-based high-resolution timing validated from userspace");
        std::process::exit(0);
    } else {
        println!("\nUSERSPACE CLOCK_GETTIME: FAIL");
        std::process::exit(1);
    }
}
