
use std::cell::{Cell, RefCell};
use std::ffi::{CStr, CString};

extern crate self as libbreenix;
pub mod process {
    pub const PR_SET_CHILD_SUBREAPER: i32 = 36;
    pub const PR_GET_CHILD_SUBREAPER: i32 = 37;
    pub const PR_SET_PDEATHSIG: i32 = 1;
    pub const PR_GET_PDEATHSIG: i32 = 2;
    pub const PR_GET_DUMPABLE: i32 = 3;
    pub const PR_SET_DUMPABLE: i32 = 4;
    pub const PR_SET_NAME: i32 = 15;
    pub const PR_GET_NAME: i32 = 16;
    pub const PR_GET_KEEPCAPS: i32 = 7;
    pub const PR_SET_KEEPCAPS: i32 = 8;
    pub const PR_CAPBSET_READ: i32 = 23;
    pub const PR_CAPBSET_DROP: i32 = 24;
    pub const PR_GET_SECUREBITS: i32 = 27;
    pub const PR_SET_SECUREBITS: i32 = 28;
    pub const PR_SET_NO_NEW_PRIVS: i32 = 38;
    pub const PR_GET_NO_NEW_PRIVS: i32 = 39;
    pub const PR_CAP_AMBIENT: i32 = 47;
    pub const PR_GET_SECCOMP: i32 = 21;
    pub const PR_SET_SECCOMP: i32 = 22;
    pub unsafe fn child_subreaper(request: i32, arg: u64) -> i64 {
        super::raw::syscall5(super::syscall::nr::PRCTL, request as u64, arg, 0, 0, 0) as i64
    }
}
pub mod syscall {
    pub mod nr {
        pub const PRCTL: u64 = 167;
    }
}
pub mod raw {
    pub unsafe fn syscall5(number: u64, option: u64, a: u64, b: u64, c: u64, d: u64) -> u64 {
        assert_eq!(number, super::syscall::nr::PRCTL);
        super::PRCTL_CALL.with(|call| call.set(Some((option, [a, b, c, d]))));
        super::PRCTL_RESULT.with(|result| result.get() as u64)
    }
}
pub fn syscall_result_to_c_int(result: i64) -> i32 {
    if result < 0 { pthread::set_errno(-result as i32); -1 } else { result as i32 }
}
thread_local! {
    static PRCTL_CALL: Cell<Option<(u64, [u64; 4])>> = const { Cell::new(None) };
    static PRCTL_RESULT: Cell<i64> = const { Cell::new(0) };
}

mod pthread {
    use super::Cell;
    thread_local!(static ERRNO: Cell<i32> = const { Cell::new(0) });
    pub fn errno() -> i32 { ERRNO.with(|e| e.get()) }
    pub fn set_errno(e: i32) { ERRNO.with(|v| v.set(e)); }
}
#[no_mangle]
pub static mut environ: *const *const u8 = core::ptr::null();
thread_local! {
    static PATH: RefCell<CString> = RefCell::new(CString::new("/one:/two").unwrap());
    static RESULTS: RefCell<Vec<i32>> = const { RefCell::new(Vec::new()) };
    static CALLS: RefCell<Vec<Vec<u8>>> = const { RefCell::new(Vec::new()) };
}
unsafe fn getenv(_: *const u8) -> *const u8 { PATH.with(|p| p.borrow().as_ptr() as *const u8) }
unsafe fn execve(path: *const u8, _: *const *const u8, _: *const *const u8) -> i32 {
    CALLS.with(|c| c.borrow_mut().push(CStr::from_ptr(path.cast()).to_bytes().to_vec()));
    pthread::set_errno(RESULTS.with(|r| r.borrow_mut().remove(0)));
    -1
}
/// Descriptor 7 is open, and no other.
unsafe fn fcntl(fd: i32, command: i32, _: u64) -> i32 {
    assert_eq!(command, 1);
    if fd == 7 { return 0; }
    pthread::set_errno(9);
    -1
}
unsafe fn malloc(n: usize) -> *mut u8 {
    let layout = std::alloc::Layout::from_size_align(n + 16, 16).unwrap();
    let p = std::alloc::alloc(layout);
    p.cast::<usize>().write(n);
    p.add(16)
}
unsafe fn free(p: *mut u8) {
    let base = p.sub(16);
    let n = base.cast::<usize>().read();
    std::alloc::dealloc(base, std::alloc::Layout::from_size_align(n + 16, 16).unwrap());
}
fn search(errors: &[i32]) -> i32 {
    RESULTS.with(|r| *r.borrow_mut() = errors.to_vec());
    CALLS.with(|c| c.borrow_mut().clear());
    let name = c"tool";
    let argv = [name.as_ptr() as *const u8, core::ptr::null()];
    unsafe { assert_eq!(execvp(name.as_ptr().cast(), argv.as_ptr()), -1); }
    pthread::errno()
}
#[test]
fn fatal_exec_errors_stop_at_first_candidate() {
    for error in [7, 12, 26, 40] {
        assert_eq!(search(&[error]), error);
        assert_eq!(CALLS.with(|c| c.borrow().len()), 1);
    }
}
#[test]
fn search_remembers_permission_denial_and_skips_missing_directories() {
    assert_eq!(search(&[13, 2]), 13);
    assert_eq!(search(&[20, 2]), 2);
}
#[test]
fn overlong_candidate_is_skipped_for_later_path_entry() {
    PATH.with(|p| *p.borrow_mut() = CString::new(format!("{}:/two", "x".repeat(4096))).unwrap());
    assert_eq!(search(&[13]), 13);
    assert_eq!(CALLS.with(|c| c.borrow().clone()), [b"/two/tool".to_vec()]);
    PATH.with(|p| *p.borrow_mut() = CString::new("/one:/two").unwrap());
}
#[test]
fn executable_format_error_runs_shell_and_preserves_shell_error() {
    assert_eq!(search(&[8, 12]), 12);
    assert_eq!(CALLS.with(|c| c.borrow().clone()), [b"/one/tool".to_vec(), b"/bin/sh".to_vec()]);
}
#[test]
fn fexecve_runs_the_open_file_and_refuses_what_is_not_open() {
    RESULTS.with(|r| *r.borrow_mut() = vec![8]);
    CALLS.with(|c| c.borrow_mut().clear());
    let argv = [c"tool".as_ptr() as *const u8, core::ptr::null()];
    let run = |fd| unsafe {
        assert_eq!(fexecve(fd, argv.as_ptr(), argv[1..].as_ptr()), -1);
        pthread::errno()
    };
    assert_eq!((run(-1), run(6)), (22, 9));
    assert!(CALLS.with(|c| c.borrow().is_empty()));
    // No shell runs a file that is no program.
    assert_eq!(run(7), 8);
    assert_eq!(CALLS.with(|c| c.borrow().clone()), [b"/proc/self/fd/7".to_vec()]);
}
#[test]
fn unsupported_prctl_reads_no_optional_arguments() {
    PRCTL_CALL.with(|call| call.set(None));
    unsafe { assert_eq!(prctl(5), -1); }
    assert_eq!(pthread::errno(), 38);
    assert_eq!(PRCTL_CALL.with(Cell::get), None);
    // Also type-check every exported exec wrapper without executing it.
    let _ = (execv, execvpe, execl, execle, execlp, c_len, with_arg_list);
}

#[test]
fn subreaper_prctl_routes_only_its_typed_argument_and_translates_errno() {
    PRCTL_RESULT.with(|result| result.set(0));
    unsafe { assert_eq!(prctl(process::PR_SET_CHILD_SUBREAPER, 1i32), 0); }
    assert_eq!(PRCTL_CALL.with(Cell::get), Some((36, [1, 0, 0, 0])));
    let mut flag = 0i32;
    unsafe { assert_eq!(prctl(process::PR_GET_CHILD_SUBREAPER, &mut flag as *mut i32), 0); }
    assert_eq!(PRCTL_CALL.with(Cell::get), Some((37, [&mut flag as *mut i32 as u64, 0, 0, 0])));
    unsafe { assert_eq!(prctl(process::PR_GET_PDEATHSIG, &mut flag as *mut i32), 0); }
    assert_eq!(PRCTL_CALL.with(Cell::get), Some((2, [&mut flag as *mut i32 as u64, 0, 0, 0])));
    let mut name = *b"worker\0";
    for request in [process::PR_SET_NAME, process::PR_GET_NAME] {
        unsafe { assert_eq!(prctl(request, name.as_mut_ptr()), 0); }
        assert_eq!(PRCTL_CALL.with(Cell::get), Some((request as u64, [name.as_ptr() as u64, 0, 0, 0])));
    }
    PRCTL_RESULT.with(|result| result.set(-14));
    unsafe { assert_eq!(prctl(process::PR_GET_CHILD_SUBREAPER, core::ptr::null_mut::<i32>()), -1); }
    assert_eq!(pthread::errno(), 14);
}

#[test]
fn privilege_prctls_pass_the_arguments_their_pages_give() {
    PRCTL_RESULT.with(|result| result.set(1));
    // Each case: the request, the arguments given, and how many its page has.
    for (option, given, own) in [
        (process::PR_SET_NO_NEW_PRIVS, [1, 0, 0, 4], 4),
        (process::PR_GET_NO_NEW_PRIVS, [0, 0, 0, 5], 4),
        (process::PR_CAP_AMBIENT, [1, 40, 0, 6], 4),
        (process::PR_SET_PDEATHSIG, [15, 7, 8, 9], 1),
        (process::PR_SET_DUMPABLE, [0, 7, 8, 9], 1),
        (process::PR_GET_DUMPABLE, [6, 7, 8, 9], 0),
        (process::PR_SET_KEEPCAPS, [1, 7, 8, 9], 1),
        (process::PR_GET_KEEPCAPS, [6, 7, 8, 9], 0),
        (process::PR_CAPBSET_READ, [40, 7, 8, 9], 1),
        (process::PR_CAPBSET_DROP, [40, 7, 8, 9], 1),
        (process::PR_SET_SECUREBITS, [3, 7, 8, 9], 1),
        (process::PR_GET_SECUREBITS, [6, 7, 8, 9], 0),
        // Strict mode has the mode alone.
        (process::PR_SET_SECCOMP, [1, 0x1000, 8, 9], 1),
        (process::PR_GET_SECCOMP, [6, 7, 8, 9], 0),
    ] {
        let [a, b, c, d]: [i64; 4] = given;
        unsafe { assert_eq!(prctl(option, a, b, c, d), 1); }
        let mut passed = given.map(|v| v as u64);
        passed[own..].fill(0);
        assert_eq!(PRCTL_CALL.with(Cell::get), Some((option as u64, passed)));
    }
    // The filter mode has a struct sock_fprog pointer after it, laid out as
    // the kernel reads it.
    let mut allow = [SockFilter { code: 0x06, jt: 0, jf: 0, k: 0x7fff_0000 }];
    let program = SockFprog { len: 1, filter: allow.as_mut_ptr() };
    assert_eq!((size_of::<SockFilter>(), std::mem::offset_of!(SockFilter, k)), (8, 4));
    assert_eq!((size_of::<SockFprog>(), std::mem::offset_of!(SockFprog, filter)), (16, 8));
    let program: *const SockFprog = &program;
    unsafe { assert_eq!(prctl(process::PR_SET_SECCOMP, 2i64, program), 1); }
    assert_eq!(PRCTL_CALL.with(Cell::get), Some((22, [2, program as u64, 0, 0])));
    PRCTL_RESULT.with(|result| result.set(-22));
    unsafe { assert_eq!(prctl(process::PR_SET_NO_NEW_PRIVS, 0i64, 0i64, 0i64, 0i64), -1); }
    assert_eq!(pthread::errno(), 22);
}
