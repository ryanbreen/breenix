//! Virtual consoles and keyboards.

#[cfg(target_os = "breenix")]
mod breenix;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
