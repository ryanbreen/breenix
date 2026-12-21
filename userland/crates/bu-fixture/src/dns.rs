//! DNS over UDP from RFC 1035: an authoritative answer from the fixture's
//! records, NXDOMAIN for a name it lacks, and an empty answer for a name it
//! has with no record of the asked type. EDNS options are not echoed.
use crate::fixture::DnsRow;
use std::net::UdpSocket;

/// The lowercase question name, its end, and the type.
pub(crate) fn question(query: &[u8]) -> Option<(Vec<u8>, usize, u16)> {
    let mut end = 12;
    let mut name = Vec::new();
    loop {
        let len = *query.get(end)? as usize;
        end += 1;
        if len == 0 {
            break;
        }
        if len > 63 {
            return None;
        }
        if !name.is_empty() {
            name.push(b'.');
        }
        name.extend(query.get(end..end + len)?.to_ascii_lowercase());
        end += len;
    }
    let kind = query.get(end..end + 4)?;
    Some((name, end + 4, u16::from_be_bytes([kind[0], kind[1]])))
}

pub(crate) fn answer(query: &[u8], rows: &[DnsRow]) -> Option<Vec<u8>> {
    if query.len() < 12 || query[2] & 0x80 != 0 || u16::from_be_bytes([query[4], query[5]]) != 1 {
        return None;
    }
    let (name, end, kind) = question(query)?;
    let known: Vec<&DnsRow> = rows.iter().filter(|r| r.name == name).collect();
    let mut found: Vec<&DnsRow> = known
        .iter()
        .copied()
        .filter(|r| r.kind == kind || kind == 255)
        .collect();
    // An alias answers with its CNAME, then the target's records of the
    // asked type (RFC 1034 section 3.6.2). One step only.
    if found.is_empty() && kind != 5 {
        if let Some(alias) = known.iter().find(|r| r.kind == 5) {
            found.push(alias);
            found.extend(rows.iter().filter(|r| {
                r.kind == kind && crate::fixture::encode_name(&r.name).as_ref() == Some(&alias.data)
            }));
        }
    }
    let mut out = query[..end].to_vec();
    // QR and AA, the query's opcode and RD, then RA, and NOERROR or NXDOMAIN.
    out[2] = 0x84 | (query[2] & 0x79);
    out[3] = if known.is_empty() { 0x83 } else { 0x80 };
    out[4..12].copy_from_slice(&[0, 1, 0, found.len() as u8, 0, 0, 0, 0]);
    for row in found {
        if row.name == name {
            out.extend([0xc0, 12]);
        } else {
            out.extend(crate::fixture::encode_name(&row.name)?);
        }
        out.extend(row.kind.to_be_bytes());
        out.extend([0, 1]);
        out.extend(row.ttl.to_be_bytes());
        out.extend((row.data.len() as u16).to_be_bytes());
        out.extend(&row.data);
    }
    Some(out)
}

pub(crate) fn serve(socket: UdpSocket, rows: &[DnsRow]) {
    let mut packet = [0; 4096];
    loop {
        let Ok((n, client)) = socket.recv_from(&mut packet) else {
            continue;
        };
        if let Some(reply) = answer(&packet[..n], rows) {
            let _ = socket.send_to(&reply, client);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn query(name: &[u8], kind: u16) -> Vec<u8> {
        let mut q = vec![0x12, 0x34, 0x01, 0x20, 0, 1, 0, 0, 0, 0, 0, 1];
        q.extend(crate::fixture::encode_name(name).unwrap());
        q.extend(kind.to_be_bytes());
        q.extend([0, 1]);
        // An EDNS OPT record in the additional section, as dig sends.
        q.extend([0, 0, 41, 4, 0, 0, 0, 0, 0, 0, 0]);
        q
    }

    #[test]
    fn answers_come_from_the_rows() {
        let rows = [DnsRow {
            name: b"mail.test".to_vec(),
            kind: 15,
            ttl: 60,
            data: vec![0, 5, 1, b'm', 0],
        }];
        let reply = answer(&query(b"MAIL.test.", 15), &rows).unwrap();
        assert_eq!(&reply[..12], [0x12, 0x34, 0x85, 0x80, 0, 1, 0, 1, 0, 0, 0, 0]);
        assert_eq!(&reply[reply.len() - 17..], [0xc0, 12, 0, 15, 0, 1, 0, 0, 0, 60, 0, 5, 0, 5, 1, b'm', 0]);
        let empty = answer(&query(b"mail.test", 16), &rows).unwrap();
        assert_eq!((empty[3], empty[7]), (0x80, 0));
        let missing = answer(&query(b"other.test", 15), &rows).unwrap();
        assert_eq!((missing[3], missing[7]), (0x83, 0));
        assert!(answer(&[0; 11], &rows).is_none());
        let mut aliased = rows.to_vec();
        aliased.push(DnsRow {
            name: b"alias.test".to_vec(),
            kind: 5,
            ttl: 60,
            data: crate::fixture::encode_name(b"mail.test").unwrap(),
        });
        let chased = answer(&query(b"alias.test", 15), &aliased).unwrap();
        assert_eq!(chased[7], 2);
        assert!(chased.ends_with(b"\x04mail\x04test\x00\x00\x0f\x00\x01\x00\x00\x00\x3c\x00\x05\x00\x05\x01m\x00"));
    }
}
