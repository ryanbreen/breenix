std::thread_local! {
    static UNIX_TIME: core::cell::Cell<(u64, u32)> = const { core::cell::Cell::new((1, 0)) };
}

pub fn current_unix_time() -> u64 {
    UNIX_TIME.with(core::cell::Cell::get).0
}

pub fn current_unix_time_coarse() -> i64 {
    current_unix_time() as i64
}

std::thread_local! {
    /// Seconds since the boot, for what has a deadline.
    pub static SINCE_BOOT: core::cell::Cell<u64> = const { core::cell::Cell::new(1) };
}

pub fn get_monotonic_time_ns() -> (u64, u64) {
    (SINCE_BOOT.with(core::cell::Cell::get), 0)
}

pub fn get_real_time_ns() -> (i64, i64) {
    let (seconds, nanos) = UNIX_TIME.with(core::cell::Cell::get);
    (seconds as i64, i64::from(nanos))
}

pub fn with_unix_time<T>(seconds: u64, f: impl FnOnce() -> T) -> T {
    with_unix_time_ns(seconds, 0, f)
}

pub fn with_unix_time_ns<T>(seconds: u64, nanos: u32, f: impl FnOnce() -> T) -> T {
    struct Restore((u64, u32));
    impl Drop for Restore {
        fn drop(&mut self) { UNIX_TIME.with(|clock| clock.set(self.0)); }
    }
    let _restore = Restore(UNIX_TIME.with(|clock| clock.replace((seconds, nanos))));
    f()
}
