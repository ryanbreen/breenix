//! macOS and other hosts: their interface, neighbour, and route requests
//! have other numbers and records, so every request is refused.
use std::io::{ErrorKind, Result};

pub fn ioctl(_: u32, _: &mut [u8]) -> Result<()> {
    Err(ErrorKind::Unsupported.into())
}

pub fn rtnetlink(_: &[u8]) -> Result<Vec<u8>> {
    Err(ErrorKind::Unsupported.into())
}

/// Hands each datagram of an answer on, and returns whether it was the last.
type Take<'a> = &'a mut dyn FnMut(&[u8]) -> Result<bool>;

pub fn netlink(_: i32, _: &[u8], _: Take) -> Result<()> {
    Err(ErrorKind::Unsupported.into())
}
