use super::*;

#[cfg(target_os = "macos")]
#[test]
fn udp_error_with_native_quoted_length() {
    // Local UDP fixture, including the checksum from the wire.
    let mut report = [
        3, 3, 0xd6, 0xc2, 0, 0, 0, 0, 0x45, 0, 30, 0, 0x91, 0x98, 0, 0, 1, 17, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 0, 0xcd, 0xca, 0x82, 0x9a, 0, 10, 0, 0,
    ];
    report[20..24].copy_from_slice(&Ipv4Addr::LOCALHOST.octets());
    report[24..28].copy_from_slice(&Ipv4Addr::LOCALHOST.octets());
    assert!(valid_error(&report));
    report[29] ^= 1;
    assert!(!valid_error(&report));
}

#[test]
fn odd_echo_checks_wire_bytes_identity_and_sequence() {
    let mut packet = request(0x1234, 7, 1);
    assert_eq!(packet, [8, 0, 0xe5, 0xc4, 0x12, 0x34, 0, 7, 0]);
    packet[0] = 0;
    packet[2] = 0xed;
    assert_eq!(reply(&packet, 0x1234, 1), Some(7));
    assert_eq!(reply(&packet, 0x1235, 1), None);
    packet[8] ^= 1;
    assert_eq!(reply(&packet, 0x1234, 1), None);
    assert_eq!(reply(&packet[..7], 0x1234, 1), None);
}

#[test]
fn ipv4_options_and_truncated_udp_quotation() {
    let mut quote = vec![0; 32];
    quote[0] = 0x46;
    quote[9] = 17;
    quote[16..20].copy_from_slice(&Ipv4Addr::LOCALHOST.octets());
    quote[24..28].copy_from_slice(&[1, 2, 3, 4]);
    let dest = SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0x304);
    assert!(quoted(&quote, dest, 0x102, 0));
    assert!(!quoted(&quote[..31], dest, 0x102, 0));
    assert!(!quoted(&quote, dest, 0x101, 0));
    quote[7] = 1;
    assert!(!quoted(&quote, dest, 0x102, 0));
}

#[test]
fn send_sets_udp_ttl() {
    let sink = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let target = SocketAddrV4::new(Ipv4Addr::LOCALHOST, sink.local_addr().unwrap().port());
    let mut probe = Probe::new(target, 32).unwrap();
    sink.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
    for ttl in [1, 2] {
        probe.send(0, Some(ttl)).unwrap();
        let mut bytes = [0; 64];
        assert_eq!(sink.recv(&mut bytes).unwrap(), 32);
        assert_eq!(probe.udp.as_ref().unwrap().ttl().unwrap(), u32::from(ttl));
    }
}
