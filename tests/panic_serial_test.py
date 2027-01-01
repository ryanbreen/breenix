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
        gate = gate[gate.index('use core::'):gate.index('#[cfg')] + gate[gate.index('pub fn claim_or_park'):]
        sinks = []
        for name in ('write_com1_data', 'write_log_uart', 'refill_room',
                     'send_byte', 'write_com1_burst', 'drain_com1'):
            start = serial.index('fn ' + name + '(')
            sinks.append(serial[start:serial.index('\n}', start) + 2])
        main = (ROOT / 'kernel/src/main.rs').read_text()
        start = main.index('kernel::output_accounting::panicking()', main.index('fn panic('))
        before_banner = main[start:main.index('kernel::serial::panic_print', start)]
        drains = '\n'.join(line for line in before_banner.splitlines()
                           if line.strip().startswith('kernel::serial::'))
        queue = ROOT / 'kernel/src/serial_tx_queue.rs'
        source = f'#[allow(dead_code)] #[path = "{queue}"] mod serial_tx_queue;\n' + r'''
extern crate self as x86_64;
use std::sync::Mutex;
type TxQueue = serial_tx_queue::TxQueue<4096>;
static QUEUE: Mutex<TxQueue> = Mutex::new(TxQueue::new());
static TX_STOPPED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
const LSR_TRANSMITTER_EMPTY: u8 = 0x20;
fn com1_status() -> u8 { LSR_TRANSMITTER_EMPTY }
fn com1_burst() -> usize { 16 }
enum Sent { Byte, Empty, Full }
mod kernel {
    pub mod serial {
        #[allow(dead_code)]
        pub fn flush_log() { crate::drain_com1(&mut crate::QUEUE.lock().unwrap()); }
    }
}
// What /proc/tty/driver/serial counts is not asked for here.
mod serial_counts {
    pub struct Counts;
    impl Counts { pub fn sent(&self, _: usize) {} }
    pub static CONSOLE: Counts = Counts;
    pub static LOG: Counts = Counts;
}
static WIRE: Mutex<Vec<u8>> = Mutex::new(Vec::new());
const COM1_PORT: u16 = 1;
fn log_port() -> u16 { COM1_PORT }
pub mod instructions {
    pub fn hlt() { panic!("unexpected park"); }
    pub mod port {
    pub struct Port<T>(T);
    impl Port<u8> {
        pub fn new(port: u16) -> Self { Self(port as u8) }
        pub unsafe fn write(&mut self, byte: u8) { crate::WIRE.lock().unwrap().push(byte); }
    }
}}
mod panic_serial {
    pub fn try_claim() -> bool { claim() }
    pub fn tag() -> u64 { if std::thread::current().name() == Some("main") { 1 } else { 2 } }
''' + gate + '\n}\n' + '\n'.join(sinks) + r'''
fn main() {
    write_com1_data(b"before");
    for &byte in b"[DIAG:DOUBLEFAULT]\r\n" {
        assert!(QUEUE.lock().unwrap().push(byte, true));
    }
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
    panic_serial::claim_or_park();
    assert!(panic_serial::closed());
    // Let the transmitter run between takeover and the owner's drain.
    std::thread::spawn(|| {
        let mut queue = QUEUE.lock().unwrap();
        while let Sent::Byte = send_byte(&mut queue) {}
    }).join().unwrap();
''' + drains + r'''
    write_com1_data(b"KERNEL PANIC\r\n");
    panic_serial::write(|| WIRE.lock().unwrap().extend(b"[BXCAP:"));
    std::thread::spawn(|| {
        assert!(!panic_serial::try_claim());
        write_log_uart(b"census");
        write_com1_data(b"queued");
    }).join().unwrap();
    write_com1_data(b"END]");
    peer.join().unwrap();
    assert_eq!(&*WIRE.lock().unwrap(), b"before![DIAG:DOUBLEFAULT]\r\nKERNEL PANIC\r\n[BXCAP:END]");
}
'''
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / 'probe.rs'
            path.write_text(source)
            subprocess.run(['rustc', '--edition=2021', str(path), '-o', str(path.with_suffix(''))], check=True)
            subprocess.run([str(path.with_suffix(''))], check=True, timeout=10)


if __name__ == '__main__':
    unittest.main()
