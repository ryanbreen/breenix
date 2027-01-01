//! The pieces the metal EFI applications share (docs/metal/README.md, "Delivery" and "Boot manager and persistent
//! install"): the UEFI declarations, COM1 progress lines, a boot disk attached from memory and started, files on a
//! FAT volume, and an HTTP client. Clean room: written only from the UEFI and PE/COFF specifications.
#![cfg_attr(not(test), no_std)]

pub mod answer;
pub mod bootdisk;
pub mod com1;
pub mod files;
pub mod firmware;
pub mod group;
/// The kernel's LACP, whose frames begin with the kernel's Ethernet header.
pub mod lacp;
mod ethernet {
    pub const ETHERNET_HEADER_SIZE: usize = 14;
}
pub mod http;
pub mod sha256;
pub mod uefi;

pub mod slot_transaction;

pub mod slot_store;

pub mod live_flash;
pub mod breenfs_files;
pub mod live_sequence;

#[cfg(test)]
#[path = "../tests/start.rs"]
mod start_tests;

#[cfg(test)]
#[path = "../tests/live_flash.rs"]
mod live_flash_tests;

#[cfg(test)]
#[path = "../tests/live_sequence.rs"]
mod live_sequence_tests;
