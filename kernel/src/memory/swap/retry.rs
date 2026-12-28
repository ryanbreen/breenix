//! A call that found no memory, made again. The host tests compile this file as
//! it is (tools/swap-host-tests).

/// Make a call with `attempt`, and again while its result is `refused` and
/// `wait` says that there may be memory now. `wait` ends the tries.
pub fn again<T>(refused: impl Fn(&T) -> bool, mut wait: impl FnMut() -> bool, mut attempt: impl FnMut() -> T) -> T {
    loop {
        let result = attempt();
        if !refused(&result) || !wait() {
            return result;
        }
    }
}
