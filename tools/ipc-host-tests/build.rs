//! Compile the production number declarations without the kernel dispatcher.
fn main() {
    let source = "../../kernel/src/syscall/mod.rs";
    println!("cargo:rerun-if-changed={source}");
    let text = std::fs::read_to_string(source).unwrap();
    let declarations = text
        .split_once("// Linux IPC number constants.\n")
        .unwrap()
        .1;
    let declarations = declarations.split_once("// End Linux IPC number constants.").unwrap().0;
    let output = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    std::fs::write(output.join("ipc_numbers.rs"), declarations).unwrap();

    let source = "../../kernel/src/syscall/ioctl.rs";
    println!("cargo:rerun-if-changed={source}");
    let ioctl = std::fs::read_to_string(source).unwrap();
    std::fs::write(output.join("fd_state.rs"),
        item_range(&ioctl, "fn fd_state(", "/// The console terminal")).unwrap();

    // Compile the flock registry and destructor without the syscall and scheduler.
    let source = "../../kernel/src/fs/flock.rs";
    println!("cargo:rerun-if-changed={source}");
    let text = std::fs::read_to_string(source).unwrap();
    let registry = item_range(&text, "static FILES:", "static DEFERRED:");
    let constructor = item_range(&text, "pub(crate) struct FileLocks", "    fn with_table");
    let destructor = item_range(&text, "impl Drop for FileLocks", "/// Snapshot weak references");
    std::fs::write(
        output.join("flock_registry.rs"),
        format!("{registry}{constructor}}}\n{destructor}"),
    )
    .unwrap();

    // Keep the queue admission and descriptor code together in this fixture.
    let source = "../../kernel/src/ipc/mqueue.rs";
    println!("cargo:rerun-if-changed={source}");
    let queue = std::fs::read_to_string(source).unwrap();
    let source = "../../kernel/src/ipc/mqueue/calls.rs";
    println!("cargo:rerun-if-changed={source}");
    let calls = std::fs::read_to_string(source).unwrap();
    let globals = item_range(&queue, "pub static MQ_NAMES", "/// What fstat reports");
    let types = item_range(&queue, "pub struct MqInner", "fn realtime_ns");
    let delivery = item_range(&queue, "/// The length of a SIGEV_THREAD cookie.", "/// How a registration asks").to_owned()
        + &item_range(&queue, "/// What a SIGEV_THREAD registration sends", "impl core::fmt::Debug for Delivery");
    let transfer = item_range(&queue, "impl MessageQueue {", "    /// mq_notify from process");
    let gave_up = item_range(&queue, "/// The errno of a call whose wait ended", "/// Tell the registered process");
    let drop_impl = item_range(&queue, "impl Drop for MessageQueue", "/// The permission bits mq_open's");
    let open = item_range(&queue, "fn wanted_access", "/// A queue's status text");
    let open_descriptor = item_range(&calls, "pub(super) fn open_descriptor", "/// mq_unlink(name)");
    std::fs::write(output.join("mq_admission.rs"),
        format!("{globals}{delivery}{types}{transfer}}}\n{gave_up}{drop_impl}{open}mod calls {{\nuse super::*;\n{open_descriptor}}}"))
        .unwrap();

    // The readiness of the files the epoll tests watch.
    let source = "../../kernel/src/ipc/poll.rs";
    println!("cargo:rerun-if-changed={source}");
    let poll = std::fs::read_to_string(source).unwrap();
    let events = item_range(&poll, "/// Poll event flags", "/// pollfd structure");
    let ipc = item_range(&poll, "        FdKind::Ipc(object)", "        FdKind::StdIo(n)");
    let pipes = item_range(&poll, "        FdKind::PipeRead(buffer)", "        FdKind::Socket(socket)");
    let sockets = item_range(&poll, "        FdKind::Socket(socket)", "        FdKind::RegularFile(");
    let procfs = item_range(&poll, "        FdKind::ProcfsFile(file)", "        FdKind::Device(");
    let epoll = item_range(&poll, "        FdKind::Epoll(instance)", "    }\n\n    revents\n}");
    std::fs::write(output.join("poll_files.rs"), format!(
        "{events}fn look(fd_entry: &FileDescriptor, events: i16) -> i16 {{\n    let mut revents: i16 = 0;\n    \
         match &fd_entry.kind {{\n{ipc}{pipes}{sockets}{procfs}{epoll}        _ => unreachable!(),\n    }}\n    revents\n}}\n"))
        .unwrap();

    // What poll and epoll wait on, all but the sleep itself.
    let source = "../../kernel/src/syscall/multiplex.rs";
    println!("cargo:rerun-if-changed={source}");
    let multiplex = std::fs::read_to_string(source).unwrap();
    let wait_set = item_range(&multiplex, "/// A source a poll-style wait sleeps on.", "    /// Sleep until a source wakes the thread");
    let step = item_range(&multiplex, "/// A step of a poll-style wait that needs memory", "/// What a signal ends a wait");
    let duration = item_range(&multiplex, "#[repr(C)]\n#[derive(Clone, Copy)]\nstruct TimePair {", "/// Set the temporary mask");
    std::fs::write(output.join("wait_set.rs"), format!("{wait_set}}}\n{step}{duration}")).unwrap();

    // The queues of a socket's exclusive waits, and what wakes them.
    let source = "../../kernel/src/socket/object.rs";
    println!("cargo:rerun-if-changed={source}");
    let object = std::fs::read_to_string(source).unwrap();
    let side = item_range(&object, "/// The side of a socket", "/// Shared options");
    let wakes = item_range(&object, "    /// The queue whose waiters", "    /// The number of state changes");
    std::fs::write(output.join("socket_wakes.rs"), format!("{side}impl Common {{\n{wakes}}}\n")).unwrap();

    // How a pseudo-terminal counts its slave's references, and whom that wakes.
    let source = "../../kernel/src/tty/pty/pair.rs";
    println!("cargo:rerun-if-changed={source}");
    let pair = std::fs::read_to_string(source).unwrap();
    let references = item_range(&pair, "    /// Increment slave reference count", "    /// Record that the last master reference");
    std::fs::write(output.join("slave_references.rs"), format!("impl PtyPair {{\n{references}}}\n")).unwrap();

    // The /dev/mqueue listing, from its record kinds to the end of the file.
    let source = "../../kernel/src/ipc/mqueue/dev.rs";
    println!("cargo:rerun-if-changed={source}");
    let dev = std::fs::read_to_string(source).unwrap();
    let kinds = item_range(&dev, "const DT_DIR", "/// What `path` names");
    let directory = &dev[dev.find("/// An open /dev/mqueue directory").unwrap()..];
    std::fs::write(output.join("mq_directory.rs"), format!("{kinds}{directory}")).unwrap();
}

fn item_range<'a>(text: &'a str, start: &str, end: &str) -> &'a str {
    let start = text.find(start).expect(start);
    let text = &text[start..];
    &text[..text.find(end).expect(end)]
}
