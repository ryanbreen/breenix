pub fn main(args: impl Iterator<Item = std::ffi::OsString>) -> std::process::ExitCode {
    ifup::dispatch(false, args)
}
