//! Two readers of one pipe.
use crate::ipc::sleep_mutex::WAITED;
use crate::pipe::{read_to_user, PipeBuffer, PipeUser};
use crate::syscall::userptr::DURING_COPY;
use std::sync::{atomic::Ordering, Arc};

/// Defect: two readers copy the same bytes out, and the one that comes too late
/// to claim them reports fewer, or none, although its memory has changed.
#[test]
fn a_reader_gets_no_byte_that_its_count_does_not_report() {
    // What is in the pipe, and what the second reader, who asks for 8, then gets.
    for (held, second) in [(&b"abcd"[..], Err(11)), (b"abcdef", Ok(2_usize))] {
        let pipe = Arc::new(spin::Mutex::new(PipeBuffer::try_new(PipeUser::KERNEL).expect("fixture pipe buffer")));
        assert_eq!(pipe.lock().write(held), Ok(held.len()));
        let (send, other) = std::sync::mpsc::channel();
        let shared = pipe.clone();
        DURING_COPY.set(Some(Box::new(move || {
            let waited = WAITED.load(Ordering::SeqCst);
            let reader = std::thread::spawn(move || {
                let (mut memory, mut piece) = ([0xee_u8; 8], [0; 8]);
                let count = read_to_user(&shared, &mut piece, memory.as_mut_ptr() as u64, 8);
                (count, memory)
            });
            while !reader.is_finished() && WAITED.load(Ordering::SeqCst) == waited {
                std::thread::yield_now();
            }
            send.send(reader).unwrap();
        })));
        let (mut memory, mut piece) = ([0xee_u8; 4], [0; 4]);
        assert_eq!(read_to_user(&pipe, &mut piece, memory.as_mut_ptr() as u64, 4), Ok(4));
        assert_eq!(&memory, b"abcd");

        let (count, memory) = other.recv().unwrap().join().unwrap();
        let mut expected = held[4..].to_vec();
        expected.resize(8, 0xee);
        assert_eq!((count, memory.to_vec()), (second, expected));
        assert_eq!(pipe.lock().available(), 0);
    }
}
