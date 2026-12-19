use super::*;
#[test]
fn resources() {
    let mut r = [0; 16];
    r[0] = 0x1234;
    r[2] = 0o640 << 32;
    r[6] = 4096;
    r[9] = 66;
    r[10] = 4;
    r[11] = 3;
    assert_eq!(
        fields(Ipc::Memory, 42, &r, b"a\xff", true)[..6],
        [
            b"0x00001234".as_slice(),
            b"42",
            b"rw-r-----",
            b"a\xff",
            b"4096",
            b"3"
        ]
    );
    assert_eq!(
        fields(Ipc::Queue, 44, &r, b"b", true)[4..6],
        [b"66".as_slice(), b"4"]
    );
    r[if cfg!(target_arch = "x86_64") { 10 } else { 8 }] = 29;
    assert_eq!(fields(Ipc::Semaphore, 2, &r, b"c", true)[4], b"29");
}
