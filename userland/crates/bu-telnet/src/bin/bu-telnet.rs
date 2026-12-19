#![forbid(unsafe_code)]
use bu_telnet::Session;
fn main() {
    let mut s = Session::default();
    assert_eq!(s.receive(b"x\xff\xfb").0, b"x");
    let (text, reply) = s.receive(b"\x01\xff\xfb\x01\xff\xff\xff\xfd\x63");
    assert_eq!(text, [255]);
    assert_eq!(reply, [255, 253, 1, 255, 252, 99]);
    assert_eq!(s.send(b"\xff\n"), b"\xff\xff\r\n");
}
