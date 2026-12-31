//! `kernel/src/task/first_use.rs` for a fixture with one thread, which rustc builds alone.
pub struct FirstUse<T>(std::sync::OnceLock<T>);

impl<T> FirstUse<T> {
    pub const fn new() -> Self {
        Self(std::sync::OnceLock::new())
    }

    #[allow(dead_code)] // Not every fixture asks.
    pub fn get(&self) -> Option<&T> {
        self.0.get()
    }

    pub fn start<E>(&self, start: impl FnOnce() -> Result<T, E>) -> Result<&T, E> {
        if self.0.get().is_none() {
            let _ = self.0.set(start()?);
        }
        Ok(self.0.get().expect("started"))
    }
}
