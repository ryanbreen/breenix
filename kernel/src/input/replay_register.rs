/// First bound keyboard/pointer wins; the driver revalidates its instance on each replay.
pub fn register(driver: &'static dyn Replay, pointer: bool) {
    crate::arch_without_interrupts(|| {
        BOUND.lock()[usize::from(pointer)].get_or_insert(driver);
    })
}
