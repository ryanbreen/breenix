//! Breenix Wonderland's network fixtures: servers that answer the same way
//! on every run and never reach the real network.
//!
//! `fixture` serves a fixture directory (HTTP, FTP, TFTP, telnet, DNS,
//! whois, and raw TCP for nc) for the integration batteries and for
//! fixtured(1). `peer` holds the scripted per-case peers that the network
//! client suites use in btest, breplay, and bcapture.
#![forbid(unsafe_code)]
pub mod fixture;
mod dns;
mod ftp;
mod http;
pub mod peer;
mod tftp;
