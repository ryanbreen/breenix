//! macOS and other hosts: their interface, neighbour, and route requests
//! have other numbers and records, so every request is refused.
use std::io::{ErrorKind, Result};

pub fn ioctl(_: u32, _: &mut [u8]) -> Result<()> {
    Err(ErrorKind::Unsupported.into())
}

pub fn rtnetlink(_: &[u8]) -> Result<Vec<u8>> {
    Err(ErrorKind::Unsupported.into())
}
