//! adjtimex(2). Numbers, modes and 64-bit timex fields from rust-lang libc,
//! linux/gnu/{b64,mod.rs}. Each measurement restores the rate and wall time,
//! and what the kernel was told of the clock's error.
use super::*;

/// The usual tick, in microseconds: the page counts it in USER_HZ, 100 a second.
const TICK: i64 = 10_000;
const TIME_ERROR: i64 = 5;
const STA_UNSYNC: i64 = 0x40;

fn adj(tx: &mut [i64; 26]) -> i64 {
    #[cfg(target_arch = "x86_64")]
    const NR: u64 = 159;
    #[cfg(target_arch = "aarch64")]
    const NR: u64 = 171;
    sc(NR, &[tx.as_mut_ptr() as u64])
}

/// A call that sets or reads. It returns the clock's state, TIME_OK to
/// TIME_ERROR, which a clock that nothing synchronizes has.
fn call(what: &str, tx: &mut [i64; 26]) -> Checked {
    let state = adj(tx);
    let unsynchronized = tx[5] & STA_UNSYNC != 0;
    match state {
        0..=TIME_ERROR if (state == TIME_ERROR) == unsynchronized => Ok(()),
        0.. => Err(format!("{what} returned state {state} with status {:#x}", tx[5])),
        r => Err(format!("{what} failed with {}", errname(-r))),
    }
}

/// Put the error bounds and the status bits back, which a step of the clock clears.
fn put_back(old: &[i64; 26]) -> Checked {
    let mut tx = *old;
    tx[0] = 0x4 | 0x8 | 0x10;
    call("restore the clock's status", &mut tx)
}

/// Run `body` on a clock with the usual rate and no correction left, and give
/// it back what a time service had set.
fn at_the_usual_rate(body: impl FnOnce() -> CaseResult) -> CaseResult {
    let mut found = [0; 26];
    call("adjtimex query", &mut found)?;
    let rate = |what: &str, offset: i64, frequency: i64, tick: i64| {
        let mut tx = found;
        // ADJ_OFFSET moves the clock only while STA_PLL is set.
        tx[0] = 0x2 | 0x4000 | i64::from(found[1] != 0);
        (tx[1], tx[2], tx[11]) = (offset, frequency, tick);
        call(what, &mut tx)
    };
    rate("set the usual rate", 0, 0, TICK)?;
    let result = body();
    rate("restore the clock's rate", found[1], found[2], found[11])?;
    result
}

fn measure(mode: i64, change: i64, expected: i64) -> CaseResult {
    at_the_usual_rate(|| measure_change(mode, change, expected))
}

fn measure_change(mode: i64, change: i64, expected: i64) -> CaseResult {
    let mut old = [0; 26];
    call("adjtimex query", &mut old)?;
    check(
        old[11] == TICK && old[2] == 0 && old[1] == 0,
        &format!("the usual rate reads back as {:?}", &old[..12]),
    )?;
    let shown = clock_ns(CLOCK_REALTIME)? / 1000 - (old[9] * 1_000_000 + old[10]);
    check(
        (0..1_000_000).contains(&shown) && old[7] == 1 && old[8] == 32_768_000,
        &format!("the record's time, precision, and tolerance: {:?}, {shown} us ago", &old[..12]),
    )?;
    let wall = RealtimeGuard::new()?;
    let mut tx = old;
    tx[0] = mode;
    let word = if mode == 2 { 2 } else { 11 };
    tx[word] = change;
    let result = (|| -> CaseResult {
        call("set clock rate", &mut tx)?;
        let mut query = [-1; 26];
        query[0] = 0;
        call("read clock rate", &mut query)?;
        let applied = if mode == 2 { 32_768_000 } else { change };
        check(
            tx[word] == applied && query[word] == applied && query[5] == old[5],
            "timex readback",
        )?;
        let (r0, m0, _) = realtime_pair()?;
        wait_for(1000, if mode == 2 { "freq" } else { "tick" });
        pause_ms(1000);
        let (r1, m1, _) = realtime_pair()?;
        let drift = ppm(r1 - r0, m1 - m0);
        value(
            if mode == 2 { "freq" } else { "tick" },
            drift,
            "ppm",
            Some((expected - 125, expected + 125)),
        );
        // realtime_pair brackets each sample to 100 us over at least one second.
        check(
            (drift - expected).abs() <= 125,
            &format!("measured {drift} ppm, expected {expected}"),
        )?;
        let page = libbreenix::time::now_realtime()?;
        let fast = page.tv_sec * NS + page.tv_nsec;
        check(
            fast >= r1 && fast <= clock_ns(CLOCK_REALTIME)?,
            "shared page outside syscall clocks",
        )
    })();
    old[0] = mode;
    let status = old;
    let reset = call("restore clock rate", &mut old);
    wall.restore()?;
    reset?;
    put_back(&status)?;
    result
}

pub fn frequency() -> CaseResult {
    in_child(|| {
        zero("setuid", setuid(USER_A))?;
        let mut tx = [0; 26];
        tx[0] = 0xa001;
        call("read remaining correction", &mut tx)?;
        if tx[11] != TICK || tx[1] != 0 {
            return Err("unprivileged query".into());
        }
        for mode in [2, 0x4000, 0x8001] {
            tx[0] = mode;
            if adj(&mut tx) != -1 {
                return Err(format!("mode {mode:#x} did not return EPERM"));
            }
        }
        Ok(())
    })?;
    measure(2, i64::MAX, 500)
}

/// The errors and the status, a phase offset for the loop, and a step.
pub fn status() -> CaseResult {
    let mut old = [0; 26];
    call("adjtimex query", &mut old)?;
    let wall = RealtimeGuard::new()?;
    let result = (|| -> CaseResult {
        let set = |mode: i64, words: &[(usize, i64)]| -> Result<[i64; 26], CaseError> {
            let mut tx = [0; 26];
            tx[0] = mode;
            for &(word, value) in words {
                tx[word] = value;
            }
            call(&format!("adjtimex mode {mode:#x} {words:?}"), &mut tx)?;
            Ok(tx)
        };
        let told = set(0x1c, &[(3, 1000), (4, 200)])?;
        check(told[3] <= 1001 && told[4] == 200 && told[5] == 0, &format!("told {:?}", &told[..12]))?;
        pause_ms(100);
        let grown = set(0, &[])?;
        // 500 ppm of 100 ms is 50 us.
        check((1050..100_000).contains(&grown[3]) && grown[4] == 200, &format!("grown {:?}", &grown[..12]))?;
        // ADJ_OFFSET moves the clock only while STA_PLL is set.
        let still = set(0x1, &[(1, 2000)])?;
        let loops = set(0x31, &[(1, 2000), (5, 1), (6, 2)])?;
        check(still[1] == 0 && loops[1] == 2000 && loops[5] == 1 && loops[6] == 6,
            &format!("offset {:?} then {:?}", &still[..12], &loops[..12]))?;
        pause_ms(1000);
        let left = set(0, &[])?[1];
        value("offset-left", left, "us", Some((0, 1500)));
        check((0..=1500).contains(&left), &format!("{left} us of 2000 are left after a second at 500 ppm"))?;
        let ahead = set(0x100, &[(9, 1), (10, 500_000)])?;
        let off = clock_ns(CLOCK_REALTIME)? - wall.now();
        check((1500 * MS..1600 * MS).contains(&off) && ahead[11] == TICK, &format!("ADJ_SETOFFSET moved the clock {off} ns"))?;
        let mut bad = [0; 26];
        bad[0] = 0x10;
        bad[5] = 0x1_0000;
        want_err("a status bit that is none", adj(&mut bad), 22)
    })();
    let mut rate = old;
    rate[0] = 0x4000 | 0x2;
    let reset = call("restore clock rate", &mut rate);
    wall.restore()?;
    reset?;
    put_back(&old)?;
    result
}

pub fn tick() -> CaseResult {
    let mut invalid = [0; 26];
    invalid[0] = 0x4000;
    invalid[11] = TICK * 9 / 10 - 1;
    want_err("tick below 900000/HZ", adj(&mut invalid), 22)?;
    measure(0x4000, TICK - 10, -1000)
}
