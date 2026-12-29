//! Socket subsystem for Breenix
//!
//! Provides socket management and networking infrastructure.

pub mod addr;
pub(crate) mod addr6;
pub mod control;
pub mod datagram;
pub mod filter;
pub mod groups4;
pub mod groups6;
pub mod icmp;
pub mod icmp6;
pub mod netlink;
pub mod object;
pub mod opts;
pub mod owner;
pub mod packet;
pub mod paths6;
mod ping_groups;
pub mod tcp;
pub mod types;
pub mod udp;
pub mod unix;
pub mod unix_msg;
pub mod unix_ns;
pub mod wait;

pub use udp::{udp_ports_lookup_refused, SOCKET_REGISTRY};

// Unix names are reserved by the Unix protocol at bind, independently of listen.
pub use unix_ns::UNIX_SOCKET_REGISTRY;
