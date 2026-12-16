//! adjtimex(2). Numbers, modes and 64-bit timex fields from rust-lang libc,
//! linux/gnu/{b64,mod.rs}. Each measurement restores the rate and wall time.
use super::*;

fn adj(tx: &mut [i64; 26]) -> i64 {
    #[cfg(target_arch = "x86_64")]
    const NR: u64 = 159;
    #[cfg(target_arch = "aarch64")]
    const NR: u64 = 171;
    sc(NR, &[tx.as_mut_ptr() as u64])
}

fn measure(mode: i64, change: i64, expected: i64) -> CaseResult {
    let mut old = [0; 26];
    zero("adjtimex query", adj(&mut old))?;
    check(
        old[11] == TICK_MS * 1000 && old[2] == 0 && old[1] == 0,
        "unexpected initial clock discipline",
    )?;
    let wall = RealtimeGuard::new()?;
    let mut tx = old;
    tx[0] = mode;
    let word = if mode == 2 { 2 } else { 11 };
    tx[word] = change;
    let result = (|| -> CaseResult {
        zero("set clock rate", adj(&mut tx))?;
        let mut query = [-1; 26];
        query[0] = 0;
        zero("read clock rate", adj(&mut query))?;
        let applied = if mode == 2 { 32_768_000 } else { change };
        check(
            tx[word] == applied && query[word] == applied && query[5] == 0,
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
    let reset = adj(&mut old);
    wall.restore()?;
    zero("restore clock rate", reset)?;
    result
}

pub fn frequency() -> CaseResult {
    in_child(|| {
        zero("setuid", setuid(USER_A))?;
        let mut tx = [0; 26];
        tx[0] = 0xa001;
        zero("read remaining correction", adj(&mut tx))?;
        if tx[11] != TICK_MS * 1000 || tx[1] != 0 {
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

pub fn tick() -> CaseResult {
    let mut invalid = [0; 26];
    invalid[0] = 0x4000;
    invalid[11] = TICK_MS * 900 - 1;
    want_err("tick below 900000/HZ", adj(&mut invalid), 22)?;
    measure(0x4000, TICK_MS * 999, -1000)
}
