"""Run the production COM1 and log FIFO sinks against a recording port."""
from pathlib import Path
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]


class PanicSerial(unittest.TestCase):
    def test_queued_peer_and_second_panic(self):
        serial = (ROOT / 'kernel/src/serial.rs').read_text()
        gate = (ROOT / 'kernel/src/panic_serial.rs').read_text()
        gate = gate[gate.index('use core::'):gate.index('#[cfg')] + gate[gate.index('pub fn claim'):]
        sinks = []
        for name in ('write_com1_data', 'write_log_uart'):
            start = serial.index('fn ' + name + '(')
            sinks.append(serial[start:serial.index('\n}', start) + 2])
        source = r'''
extern crate self as x86_64;
use std::sync::Mutex;
static WIRE: Mutex<Vec<u8>> = Mutex::new(Vec::new());
const COM1_PORT: u16 = 1;
fn log_port() -> u16 { COM1_PORT }
pub mod instructions { pub mod port {
    pub struct Port<T>(T);
    impl Port<u8> {
        pub fn new(port: u16) -> Self { Self(port as u8) }
        pub unsafe fn write(&mut self, byte: u8) { crate::WIRE.lock().unwrap().push(byte); }
    }
}}
mod panic_serial {
    pub fn tag() -> u64 { if std::thread::current().name() == Some("main") { 1 } else { 2 } }
''' + gate + '\n}\n' + '\n'.join(sinks) + r'''
fn main() {
    write_com1_data(b"before");
    // Freeze a peer after admission. It must finish before the banner,
    // and its next store must be refused even before claim returns.
    let (entered, ready) = std::sync::mpsc::channel();
    let peer = std::thread::spawn(move || {
        panic_serial::write(|| {
            entered.send(()).unwrap();
            while !panic_serial::closed() { std::hint::spin_loop(); }
            WIRE.lock().unwrap().push(b'!');
        });
        write_log_uart(b"late");
    });
    ready.recv().unwrap();
    assert!(panic_serial::claim());
    assert!(panic_serial::closed());
    panic_serial::write(|| WIRE.lock().unwrap().extend(b"[BXCAP:"));
    std::thread::spawn(|| {
        assert!(!panic_serial::claim());
        write_log_uart(b"census");
        write_com1_data(b"queued");
    }).join().unwrap();
    write_com1_data(b"END]");
    peer.join().unwrap();
    assert_eq!(&*WIRE.lock().unwrap(), b"before![BXCAP:END]");
}
'''
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / 'probe.rs'
            path.write_text(source)
            subprocess.run(['rustc', '--edition=2021', str(path), '-o', str(path.with_suffix(''))], check=True)
            subprocess.run([str(path.with_suffix(''))], check=True, timeout=10)


if __name__ == '__main__':
    unittest.main()
