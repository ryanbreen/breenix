//! What waits for an answer of ARP's, for host checks that forward nothing.

#[derive(Debug, PartialEq, Eq)]
pub struct Forwarded {
    pub quote: Vec<u8>,
    pub seen: Option<super::firewall::Seen>,
}

pub fn run_due() -> Option<u64> {
    None
}
