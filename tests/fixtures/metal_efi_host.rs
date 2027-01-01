//! Firmware services are supplied by the host case. Use the real slot protocol,
//! manifest parser and UEFI types without touching the host's serial hardware.
pub mod com1 {
    pub fn halt() -> ! { panic!("unexpected firmware halt in the host fixture") }
}

#[macro_export]
macro_rules! say {
    ($($arg:tt)*) => {{ let _ = format_args!($($arg)*); }};
}
#[path = "../../scripts/metal/efi-stub/src/answer.rs"]
pub mod answer;
#[path = "../../scripts/metal/efi-stub/src/bootdisk.rs"]
pub mod bootdisk;
#[path = "../../scripts/metal/efi-stub/src/breenfs_files.rs"]
pub mod breenfs_files;
#[path = "../../scripts/metal/efi-stub/src/files.rs"]
pub mod files;
#[path = "../../scripts/metal/efi-stub/src/http.rs"]
pub mod http;
#[path = "../../scripts/metal/efi-stub/src/live_flash.rs"]
pub mod live_flash;
#[path = "../../scripts/metal/efi-stub/src/live_sequence.rs"]
pub mod live_sequence;
#[path = "../../scripts/metal/efi-stub/src/sha256.rs"]
pub mod sha256;
#[path = "../../scripts/metal/efi-stub/src/slot_store.rs"]
pub mod slot_store;
#[path = "../../scripts/metal/efi-stub/src/slot_transaction.rs"]
pub mod slot_transaction;
#[path = "../../scripts/metal/efi-stub/src/uefi.rs"]
pub mod uefi;
