//! read(2)'s regular-file arm copies through the bounded helper (#3040).
//!
//! `src/lib.rs` checks the helper's behavior; this ties sys_read and pread64
//! to it, so a kernel buffer the size of the request cannot come back there.

mod kernel_source;
use kernel_source::item;

const HANDLERS: &str = include_str!("../../../kernel/src/syscall/handlers.rs");

fn regular_file_arm() -> &'static str {
    let sys_read = HANDLERS.find("pub fn sys_read(").expect("sys_read in handlers.rs");
    let rest = &HANDLERS[sys_read..];
    let start = rest
        .find("FdKind::RegularFile(file_ref) => {")
        .expect("sys_read's regular-file arm");
    let arm = &rest[start..];
    let end = arm.find("FdKind::Directory(_) =>").expect("the arm after it");
    &arm[..end]
}

#[test]
fn regular_file_read_uses_the_bounded_buffer() {
    let read = item(HANDLERS, "read_file_at");
    assert!(
        read.contains("regular_read::read(") && read.contains("regular_read::CHUNK"),
        "read_file_at must copy through regular_read::read with CHUNK:\n{read}"
    );
    assert!(
        read.contains("regular_read::read_whole(") && read.contains("fs.read_pieces("),
        "a positional read must be one read of the file:\n{read}"
    );
    for arm in [regular_file_arm(), item(HANDLERS, "do_pread64")] {
        assert!(arm.contains("read_file_at("), "a read of a regular file must go through read_file_at:\n{arm}");
        assert!(
            !arm.contains("try_reserve") && !arm.contains("Vec::") && !arm.contains("zeroed("),
            "a read of a regular file allocates its own buffer:\n{arm}"
        );
    }
}

/// #2400: a read of a pipe, a FIFO, or the terminal for more bytes than the
/// kernel heap has asked for all of them before it looked at the pipe.
#[test]
fn a_stream_read_never_asks_for_the_whole_request() {
    for (name, text) in [("sys_read", item(HANDLERS, "sys_read")), ("read_pipe", item(HANDLERS, "read_pipe"))] {
        assert!(!text.contains("zeroed(count as usize)"), "{name} allocates a buffer of the request's size");
        assert!(text.contains("(count as usize).min(regular_read::CHUNK)"), "{name} has no bounded buffer");
    }
}
