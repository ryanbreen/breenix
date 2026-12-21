use super::*;

#[test]
fn guest_is_not_counted_twice_and_reset_does_not_wrap() {
    let old = [20, 0, 55, 0, 0, 0, 0, 0, 5, 0];
    let now = [40, 0, 3, 80, 0, 0, 0, 0, 10, 0];
    assert_eq!(cpu(now, old), [15., 0., 0., 0., 0., 0., 0., 5., 0., 80.]);
}
#[test]
fn sector_deltas_and_await() {
    let old = disks(b"8 0 vd\xff 10 0 40 20 10 0 10 20 0 0 0\n").unwrap();
    let now = disks(b"8 0 vd\xff 14 0 60 32 12 0 20 22 0 30 40\n").unwrap();
    let d = delta(now[b"vd\xff".as_slice()], old[b"vd\xff".as_slice()]);
    assert_eq!(rates(&d, 2., 2.), [3., 5., 2.5, 0.]);
    assert_eq!(await_ms(&d, 0), 3.);
}
#[test]
fn history_replays_bytes_and_rejects_torn_tail() {
    let mut bytes = vec![];
    let mut sample = history::Record::new(100);
    sample
        .fields
        .insert(b"stat".to_vec(), b"cpu 1 0 0 3\n".to_vec());
    sample
        .fields
        .insert(b"comment".to_vec(), b"\xff\n".to_vec());
    sample.write(&mut bytes).unwrap();
    let decoded = history::Record::read(&mut &bytes[..]).unwrap().unwrap();
    assert_eq!(decoded.fields, sample.fields);
    bytes.pop();
    assert!(history::Record::read(&mut &bytes[..]).is_err());
}
#[test]
fn replay_reports_the_recording_system() {
    let mut sample = history::Record::new(100);
    assert!(sample.system().is_none());
    sample
        .fields
        .insert(b"system".to_vec(), b"Linux\0h\xff\x006.1\0aarch64".to_vec());
    let mut bytes = vec![];
    sample.write(&mut bytes).unwrap();
    let decoded = history::Record::read(&mut &bytes[..]).unwrap().unwrap();
    assert_eq!(
        decoded.system().unwrap(),
        [&b"Linux"[..], b"h\xff", b"6.1", b"aarch64"].map(<[u8]>::to_vec)
    );
    let mut out = vec![];
    header(&mut out, 0, 2, &decoded.system().unwrap()).unwrap();
    assert!(out.starts_with(b"Linux 6.1 (h\xff) \t"));
    sample
        .fields
        .insert(b"system".to_vec(), b"Linux\0h\x006.1".to_vec());
    assert!(sample.system().is_none());
}
