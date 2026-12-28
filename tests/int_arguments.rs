//! An int, unsigned int, or pid_t argument of a system call has only the low
//! 32 bits of its register defined: a C library may pass an fd of -1 as
//! 0xffff_ffff, or leave anything at all in the upper half. Each place that
//! narrows such an argument is taken out of the kernel's source as it is, and
//! run with an upper half of zeros, of ones, and of something else.
//!
//! unshare(2) is not among them: Linux refuses its flags with EINVAL when a bit
//! above the low 32 is set, and so does Breenix.
use std::{fs, path::Path, process::Command};

const ENTRIES: [&str; 2] = ["syscall/handler.rs", "arch_impl/aarch64/syscall_entry.rs"];

fn kernel(name: &str) -> String {
    let path = Path::new(&std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("kernel/src").join(name);
    fs::read_to_string(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

/// The text between `start` and the next `end`.
fn between<'a>(source: &'a str, start: &str, end: &str) -> &'a str {
    let at = source.find(start).unwrap_or_else(|| panic!("no {start}")) + start.len();
    let len = source[at..].find(end).unwrap_or_else(|| panic!("no {end} after {start}"));
    source[at..at + len].trim()
}

/// What function `name` makes of its argument `arg` before it uses it.
fn narrowed(file: &str, name: &str, arg: &str) -> String {
    let source = kernel(file);
    let source = &source[source.find(&format!("fn {name}(")).unwrap_or_else(|| panic!("{file} has no {name}"))..];
    let body = &source[source.find("{\n").unwrap()..];
    let binding = format!("let {arg} = ");
    let at = body.find(&binding).unwrap_or_else(|| panic!("{file}: {name} does not narrow {arg}"));
    let mut before = body[..at].lines().filter(|line| !line.trim_start().starts_with("//"));
    let used = before.any(|line| line.split(|c: char| !c.is_alphanumeric() && c != '_').any(|word| word == arg));
    assert!(!used, "{file}: {name} uses {arg} before it narrows it");
    between(&body[at..], &binding, ";").to_string()
}

fn run(name: &str, cases: &str) {
    let dir = std::env::temp_dir().join(format!("breenix-int-{name}-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let (source, program) = (dir.join("cases.rs"), dir.join("cases"));
    fs::write(&source, cases).unwrap();
    let built = Command::new("rustc").args(["--edition=2021", "-Aunused"]).arg(&source).arg("-o").arg(&program).output().unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let ran = Command::new(&program).output().unwrap();
    assert!(ran.status.success(), "{}", String::from_utf8_lossy(&ran.stderr));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn an_int_argument_is_the_low_half_of_its_register() {
    // The file, the function, the argument, and whether its low half is signed.
    let functions = [
        ("syscall/ioctl.rs", "sys_ioctl", "fd", false),
        ("syscall/ioctl.rs", "sys_ioctl", "request", false),
        ("syscall/socket.rs", "sys_shutdown", "how", false),
        ("syscall/handlers.rs", "sys_prlimit64", "pid", false),
        ("syscall/handlers.rs", "sys_prlimit64", "resource", false),
        ("syscall/rusage.rs", "sys_getrusage", "who", true),
        ("syscall/memory_advice.rs", "sys_madvise", "advice", false),
        ("syscall/signal.rs", "sys_alarm", "seconds", false),
        ("syscall/iovec.rs", "sys_readv", "iovcnt", false),
        ("syscall/iovec.rs", "sys_writev", "iovcnt", false),
        ("syscall/prctl.rs", "sys_prctl", "option", false),
    ];
    let mut cases = String::from("fn int_arg(value: u64) -> i32 { value as u32 as i32 }\nfn main() {\n");
    let mut case = |what: &str, arg: &str, narrow: &str, signed: bool| {
        let read = if signed { "low as i32 as i64" } else { "low as i64" };
        cases += &format!(
            "for low in [0u32, 1, 2, 0x8004_5430, u32::MAX] {{ for high in [0u64, 0x1234, 0xffff_ffff] {{\n\
             let {arg} = high << 32 | u64::from(low);\n\
             assert_eq!(({narrow}) as i64, {read}, \"{what}: {{high:x}} above {{low:x}}\"); }} }}\n");
    };
    for (file, name, arg, signed) in functions {
        case(&format!("{name}'s {arg}"), arg, &narrowed(file, name, arg), signed);
    }
    let source = kernel("syscall/memory_advice.rs");
    let mlockall = &source[source.find("fn sys_mlockall(").unwrap()..];
    case("sys_mlockall's flags", "flags", between(mlockall, "let flags = ", ";"), false);
    let source = kernel("fs/ufs/mod.rs");
    case("sys_umount2's flags", "flags", between(&source, "match umount(target, ", ") {"), false);
    let source = kernel("syscall/priority.rs");
    case("getpriority's which", "which", &format!("which {}", between(&source, "match which", "{")), false);
    let source = kernel("log_buffer/kernel.rs");
    let mut syslog = between(&source, "match records::syslog(", ") {").split(", ");
    case("sys_syslog's action", "action", syslog.next().unwrap(), false);
    case("sys_syslog's len", "len", syslog.nth(1).unwrap(), false);
    for file in ENTRIES {
        let source = kernel(file);
        let kill = between(&source, "signal::sys_kill(", ",").replace("args.0", "arg1");
        case(&format!("{file}: kill's pid"), "arg1", &kill, true);
    }
    // arch_prctl(2) is x86-64's alone.
    let source = kernel(ENTRIES[0]);
    let code = between(&source[source.find("const ARCH_GET_FS").unwrap()..], "match ", " {").replace("args.0", "code");
    case("arch_prctl's code", "code", &code, false);
    run("arguments", &(cases + "}\n"));
}

/// mmap(2) with MAP_ANONYMOUS takes an fd of -1 as the GNU C library passes
/// it, and still refuses another.
#[test]
fn an_anonymous_mapping_takes_minus_one_whatever_the_upper_half() {
    let mmap = kernel("syscall/mmap.rs");
    let taken = between(&mmap[mmap.find("pub fn sys_mmap(").unwrap()..], "fd: ", ",").to_string();
    let refused = between(&mmap, "if file.is_none() && ", " {").to_string();
    let [x86, arm] = ENTRIES.map(kernel);
    let x86 = between(&x86[x86.find("SyscallNumber::Mmap) => {").unwrap()..], "let fd = ", ";").replace("args.4", "arg5");
    let arm = between(&arm, "mmap::sys_mmap(", ")").split(',').nth(4).unwrap().trim().to_string();
    let mut cases = String::from("fn main() {\n");
    for passed in [&x86, &arm] {
        cases += &format!(
            "for (arg5, no) in [(u64::MAX, false), (0xffff_ffff, false), (0x1234_ffff_ffff, false), (3, true)] {{\n\
             let fd: {taken} = {passed};\n\
             assert_eq!({refused}, no, \"{passed}: {{arg5:x}}\"); }}\n");
    }
    run("mapping", &(cases + "}\n"));
}
