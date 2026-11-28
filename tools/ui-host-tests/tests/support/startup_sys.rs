pub mod time {
    pub fn now_monotonic() -> Result<std::time::Duration, ()> {
        Ok(std::time::Duration::from_nanos(99))
    }
}
pub mod process {
    pub fn getpid() -> Result<libbreenix_pid::Pid, String> {
        Ok(libbreenix_pid::Pid(std::process::id()))
    }
    mod libbreenix_pid {
        pub struct Pid(pub u32);
        impl Pid {
            pub fn raw(self) -> u32 {
                self.0
            }
        }
    }
}
