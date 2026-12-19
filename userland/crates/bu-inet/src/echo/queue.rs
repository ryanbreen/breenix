//! ip(7) and recvmsg(2). The name in an error names the destination.
//! Only SO_EE_OFFENDER identifies the router.
use super::*;
use bu_sys::icmp::queue;

#[derive(Default)]
struct Metadata {
    time: Option<SystemTime>,
    ttl: Option<u8>,
    error: Option<(Ipv4Addr, u8, u8)>,
}

fn controls(mut input: &[u8]) -> io::Result<Metadata> {
    let mut meta = Metadata::default();
    while input.len() >= 16 {
        let len = usize::from_ne_bytes(input[..8].try_into().unwrap());
        let num = |i| i32::from_ne_bytes(input[i..i + 4].try_into().unwrap());
        let data = input.get(16..len).ok_or(io::ErrorKind::InvalidData)?;
        match (num(8), num(12)) {
            (1, 29) if data.len() >= 16 => {
                let secs = u64::from_ne_bytes(data[..8].try_into().unwrap());
                let us = u64::from_ne_bytes(data[8..16].try_into().unwrap());
                if us < 1_000_000 {
                    meta.time =
                        SystemTime::UNIX_EPOCH.checked_add(Duration::new(secs, us as u32 * 1000));
                }
            }
            (0, 2) if data.len() >= 4 => meta.ttl = u8::try_from(num(16)).ok(),
            (0, 11) if data.len() >= 16 => match data[4] {
                1 => return Err(io::Error::from_raw_os_error(num(16))),
                2 if data.len() >= 32 && data[16..18] == 2u16.to_ne_bytes() => {
                    meta.error = Some((
                        Ipv4Addr::new(data[20], data[21], data[22], data[23]),
                        data[5],
                        data[6],
                    ));
                }
                _ => {}
            },
            _ => {}
        }
        input = input.get(len.next_multiple_of(8)..).unwrap_or_default();
    }
    Ok(meta)
}

impl Probe {
    pub(super) fn read(&mut self) -> io::Result<Option<Answer>> {
        let msg = match queue::receive(&self.receiver, &mut self.buffer, true) {
            Ok(msg) => {
                if msg.from.ip() != self.target.ip() || msg.from.port() != self.target.port() {
                    return Ok(None);
                }
                let meta = controls(&msg.control)?;
                let Some((from, kind, code)) = meta.error else {
                    return Ok(None);
                };
                let data = &self.buffer[..msg.size];
                let seq = if self.target.port() == 0 {
                    // The quote includes the original ICMP header, possibly
                    // preceded by the IPv4 header on a raw socket.
                    let header = if data.first().is_some_and(|v| v >> 4 == 4) {
                        let Some(h) = ipv4_body(data, 1) else {
                            return Ok(None);
                        };
                        h
                    } else {
                        data
                    };
                    if header.len() < 8 || header[..2] != [8, 0] || word(header, 4) != self.id {
                        return Ok(None);
                    }
                    word(header, 6)
                } else {
                    // RFC 792 need only quote the UDP header. A fresh
                    // socket per probe and its destination port identify it.
                    self.sequence
                };
                return Ok(Some(Answer {
                    from,
                    seq,
                    ttl: meta.ttl,
                    time: meta.time,
                    error: Some((kind, code)),
                }));
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                queue::receive(&self.receiver, &mut self.buffer, false)?
            }
            Err(e) => return Err(e),
        };
        if self.target.port() != 0 {
            return Ok(None);
        }
        let meta = controls(&msg.control)?;
        Ok(self.decode(*msg.from.ip(), msg.size, meta.time, meta.ttl))
    }
}

#[test]
fn router_is_not_the_destination_or_a_local_error() {
    let mut c = [0u8; 48];
    c[..8].copy_from_slice(&48usize.to_ne_bytes());
    c[12] = 11;
    c[16] = 113;
    c[20] = 2;
    c[21] = 11;
    c[32] = 2;
    c[36..40].copy_from_slice(&Ipv4Addr::LOCALHOST.octets());
    assert_eq!(
        controls(&c).unwrap().error,
        Some((Ipv4Addr::LOCALHOST, 11, 0))
    );
    assert!(controls(&c[..39]).is_err());
    c[20] = 1;
    assert_eq!(controls(&c).err().unwrap().raw_os_error(), Some(113));
}
