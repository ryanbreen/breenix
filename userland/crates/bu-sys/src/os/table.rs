// The source and behavioral test travel with each group of ABI values.
// Only manual sections and the named probes belong in the source column.
macro_rules! table {
    ($($source:literal => $probe:ident { $($name:ident : $ty:ty = $value:expr;)* })*) => {
        $($(#[doc = concat!($source, ", tested by ", stringify!($probe))]
             pub const $name: $ty = $value;)*)*
        #[cfg(all(test, any(target_os = "linux", target_os = "macos", target_os = "freebsd")))]
        pub(super) const ROW_NAMES: &[&str] = &[$($(stringify!($name),)*)*];
        #[test]
        fn cited_rows_have_probes() {
            #[cfg(not(target_os = "linux"))]
            let probes = concat!(include_str!("posix/identity.rs"), include_str!("../../tests/names.rs"), include_str!("../../tests/posix.rs"), include_str!("../../tests/terminal.rs"));
            #[cfg(target_os = "linux")]
            let probes = concat!(include_str!("posix/identity.rs"), include_str!("../../tests/names.rs"), include_str!("../../tests/posix.rs"), include_str!("../../tests/linux.rs"));
            let probes = [probes, include_str!("../../tests/archive.rs"), include_str!("../../tests/terminal_flags.rs"), include_str!("../../tests/entries.rs"), include_str!("posix/config_probes.rs"), include_str!("../../tests/filesystems.rs"), include_str!("../../tests/screen.rs"), include_str!("../../tests/screen_input.rs"), include_str!("../../tests/processes.rs"), include_str!("posix/signal_probes.rs")].concat();
            $(
                assert!($source.split(", ").all(|page| {
                    page.ends_with(')') && page.split_once('(').is_some_and(|(name, section)|
                        name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') && matches!(section, "2)" | "3)" | "4)"))
                }));
                assert!(probes.contains(concat!("fn ", stringify!($probe), "(")));
            )*
        }
    };
}
