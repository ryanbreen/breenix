//! Standalone host exercise of the production ring and syslog actions.
extern crate alloc;
#[path = "../../../kernel/src/syscall/errno.rs"]
pub mod errno;
#[path = "../../../kernel/src/log_buffer/records.rs"]
pub mod records;
use records::*;
use std::sync::atomic::{AtomicBool, Ordering};
static ROOT: AtomicBool = AtomicBool::new(false);
fn privileged() -> bool {
    ROOT.load(Ordering::Relaxed)
}
fn micros() -> u64 {
    1234567
}
fn wait_read() -> Result<(), u64> {
    Err(errno::EINTR as u64)
}
fn copy_out(addr: u64, bytes: &[u8]) -> Result<(), u64> {
    if addr == 0 {
        return Err(errno::EFAULT as u64);
    }
    unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), addr as *mut u8, bytes.len()) }
    Ok(())
}
fn audit(_: &str) {}
#[test]
fn log_contract() {
    let mut buf = [0; 4096];
    let addr = buf.as_mut_ptr() as u64;
    for action in 0..=10 {
        assert_eq!(syslog(action, addr, 8), Err(errno::EPERM as u64));
    }
    ROOT.store(true, Ordering::Relaxed);
    assert_eq!(printk(), [7, 4, 1, 7]);
    set_printk([6, 5, 2, 7]);
    assert!(visible(5) && !visible(6));
    syslog(6, 0, 0).unwrap();
    syslog(6, 0, 0).unwrap();
    assert_eq!(printk()[0], 2);
    syslog(7, 0, 0).unwrap();
    assert_eq!(printk()[0], 6);
    assert_eq!(syslog(8, 0, 9), Err(errno::EINVAL as u64));
    syslog(8, 0, 1).unwrap();
    assert_eq!(printk()[0], 2);
    let mut cursor = oldest_cursor();
    assert_eq!(write_user(b"<3>test\\\n"), Ok(9));
    assert_eq!(read_record(&mut cursor, &mut []), Err(errno::EINVAL));
    let n = read_record(&mut cursor, &mut buf).unwrap();
    assert_eq!(&buf[..n], b"11,0,1234567,-;test\\x5c\n");
    assert_eq!(read_record(&mut cursor, &mut buf), Err(errno::EAGAIN));
    write_user(b"second").unwrap();
    assert!(record_ready(cursor));
    let n = read_record(&mut cursor, &mut buf).unwrap();
    assert_eq!(&buf[..n], b"13,1,1234567,-;second\n");
    let size = syslog(9, 0, 0).unwrap();
    assert_eq!(syslog(4, 0, 7), Err(errno::EFAULT as u64));
    assert_eq!(syslog(3, addr, 4096), Ok(size));
    let saved = buf[..size as usize].to_vec();
    assert_eq!(syslog(4, addr, 7), Ok(7));
    assert_eq!(&buf[..7], b"second\n");
    assert_eq!(clear_cursor(), end_cursor());
    assert_eq!(syslog(3, addr, 4096), Ok(0));
    assert_eq!(syslog(2, addr, 3), Ok(3));
    assert_eq!(syslog(9, 0, 0), Ok(size - 3));
    assert_eq!(syslog(2, addr + 3, 4093), Ok(size - 3));
    assert_eq!(&buf[..size as usize], saved);
    assert_eq!(syslog(2, addr, 1), Err(errno::EINTR as u64));
    let start = end_cursor();
    std::thread::scope(|scope| {
        for id in 0..4 {
            scope.spawn(move || {
                for i in 0..2000 {
                    let line =
                        format!("{id}-{i} {}", char::from(b'a' + id).to_string().repeat(500));
                    publish(id as u16, line.as_bytes());
                }
            });
        }
        while end_cursor() < start + 8000 {
            match read_record(&mut cursor, &mut buf) {
                Ok(n) => check(&buf[..n], cursor - 1),
                Err(errno::EPIPE | errno::EAGAIN) => (),
                other => panic!("{other:?}"),
            }
        }
    });
    assert_eq!(end_cursor(), start + 8000);
    cursor = start;
    assert_eq!(read_record(&mut cursor, &mut buf), Err(errno::EPIPE));
    assert_eq!(cursor, oldest_cursor());
    assert!(cursor < end_cursor());
    while cursor < end_cursor() {
        let n = read_record(&mut cursor, &mut buf).unwrap();
        check(&buf[..n], cursor - 1);
    }
}
fn check(bytes: &[u8], seq: u64) {
    let (header, line) = std::str::from_utf8(bytes).unwrap().split_once(';').unwrap();
    let id = line.as_bytes()[0] - b'0';
    assert_eq!(header, format!("{id},{seq},1234567,-"));
    assert_eq!(
        line.split_once(' ').unwrap().1,
        format!("{}\n", char::from(b'a' + id).to_string().repeat(500))
    );
}
