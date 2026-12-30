//! What a debugger does through ptrace(2) and /proc/PID/mem, as text: breakpoints that it writes
//! into code, single steps, watched addresses, and register sets. `debug_cases.txt` and
//! `debug_cases.x86_64.txt` hold what Linux answered to the same code on each machine
//! (`suite_ptrace`). The program that is stepped is a few instructions with names, so the text
//! says where it stands without an address.
use super::*;

pub const CASES: &[Case] = &[
    ("steps", steps),
    ("step-calls", step_calls),
    ("step-signals", step_signals),
    ("step-children", step_children),
    ("step-threads", step_threads),
    ("step-ends", step_ends),
    ("breakpoint", breakpoint),
    ("private-copy", private_copy),
    ("shared-pages", shared_pages),
    ("memory-file", memory_file),
    ("memory-file-ends", memory_file_ends),
    ("memory-file-who", memory_file_who),
    ("float-registers", float_registers),
    ("watch", watch),
    ("watch-each", watch_each),
    ("thread-pidfds", thread_pidfds),
];

// The program that is stepped. Each name is one instruction.
#[cfg(target_arch = "aarch64")]
core::arch::global_asm!(
    ".balign 4", ".globl debug_first", "debug_first: nop", "debug_second: nop", "debug_number: mov x8, #172",
    "debug_call: svc #0", "debug_after: nop", "debug_trap: brk #0", "debug_past: nop", "debug_end: ret",
    ".globl debug_second", ".globl debug_number", ".globl debug_call", ".globl debug_after", ".globl debug_trap",
    ".globl debug_past", ".globl debug_end",
    // Adds 1 to its argument: a breakpoint goes on its first instruction.
    ".globl debug_add", "debug_add: add x0, x0, #1", "ret",
    ".globl debug_store", "debug_store: str w1, [x0]", ".globl debug_stored", "debug_stored: ldr w1, [x0]",
    ".globl debug_loaded", "debug_loaded: ret",
    // A handler that is two instructions long: an atomic addition cannot be stepped on this machine.
    ".globl debug_handler", "debug_handler: nop", "ret",
    ".globl debug_float", "debug_float: fmov d8, x0", "fmov v8.d[1], x1", ".globl debug_floated", "debug_floated: brk #0",
    "nop", "fmov x0, d8", "ret",
);
#[cfg(target_arch = "x86_64")]
core::arch::global_asm!(
    ".globl debug_first", "debug_first: nop", "debug_second: nop", "debug_number: mov eax, 39",
    "debug_call: syscall", "debug_after: nop", "debug_trap: int3", "debug_past: nop", "debug_end: ret",
    ".globl debug_second", ".globl debug_number", ".globl debug_call", ".globl debug_after", ".globl debug_trap",
    ".globl debug_past", ".globl debug_end",
    ".globl debug_add", "debug_add: lea rax, [rdi + 1]", "ret",
    ".globl debug_store", "debug_store: mov dword ptr [rdi], esi", ".globl debug_stored", "debug_stored: mov esi, dword ptr [rdi]",
    ".globl debug_loaded", "debug_loaded: ret",
    ".globl debug_handler", "debug_handler: nop", "ret",
    ".globl debug_float", "debug_float: movq xmm8, rdi", "pinsrq xmm8, rsi, 1", "int3", ".globl debug_floated", "debug_floated: nop",
    "movq rax, xmm8", "ret",
);
unsafe extern "C" {
    fn debug_first();
    fn debug_second();
    fn debug_number();
    fn debug_call();
    fn debug_after();
    fn debug_trap();
    fn debug_past();
    fn debug_end();
    fn debug_add(n: u64) -> u64;
    fn debug_store(at: *mut u32, value: u32);
    fn debug_stored();
    fn debug_loaded();
    fn debug_handler();
    fn debug_float(low: u64, high: u64) -> u64;
}
/// The program's instructions, or calls of `debug_add` and `debug_store`, from Rust.
fn walk() {
    // SAFETY: a few instructions that change only registers a call may change.
    unsafe { debug_first() }
}
fn add(n: u64) -> u64 {
    // SAFETY: as in `walk`.
    unsafe { debug_add(n) }
}
fn store(at: *mut u32, value: u32) {
    // SAFETY: each caller gives a word of its own, or one that it may not write, on purpose.
    unsafe { debug_store(at, value) }
}

const TRAP_FLAG: u64 = 0x100;
const FLAGS: usize = 18;
const POKETEXT: u64 = 4;
const BREAK: u64 = if cfg!(target_arch = "x86_64") { 0xcc } else { 0xd420_0000 };
const BREAK_MASK: u64 = if cfg!(target_arch = "x86_64") { 0xff } else { 0xffff_ffff };
/// How far past a breakpoint instruction the program stands when it has stopped there.
const PAST: u64 = if cfg!(target_arch = "x86_64") { 1 } else { 0 };

static HELD: AtomicU64 = AtomicU64::new(0);
/// A handler that keeps what the kernel told it.
extern "C" fn told(signal: i32, info: *const [i32; 32], context: *const u8) {
    // SAFETY: the kernel gives a handler with SA_SIGINFO a siginfo_t and a ucontext_t.
    let (info, flags) = unsafe { (&*info, saved_flags(context)) };
    let here = u64::from(info[4] as u32) | u64::from(info[5] as u32) << 32;
    HELD.store(here, Ordering::Relaxed);
    CAUGHT.store((signal as u32) << 16 | info[2] as u32 & 0xff | u32::from(flags) << 8, Ordering::Relaxed);
}
/// Whether the registers that a handler returns to say that the program is stepped.
unsafe fn saved_flags(context: *const u8) -> bool {
    // SAFETY: inside the ucontext_t; the offset is that of the libc crate's mcontext_t.
    cfg!(target_arch = "x86_64") && (unsafe { context.add(40 + 17 * 8).cast::<u64>().read_unaligned() }) & TRAP_FLAG != 0
}

fn at(address: u64) -> String {
    let places: [(&str, u64); 15] = [
        ("first", debug_first as *const () as u64), ("second", debug_second as *const () as u64),
        ("number", debug_number as *const () as u64), ("call", debug_call as *const () as u64),
        ("after", debug_after as *const () as u64), ("trap", debug_trap as *const () as u64),
        ("past", debug_past as *const () as u64), ("end", debug_end as *const () as u64),
        ("add", debug_add as *const () as u64), ("store", debug_store as *const () as u64),
        ("stored", debug_stored as *const () as u64), ("loaded", debug_loaded as *const () as u64),
        ("handler", debug_handler as *const () as u64), ("return", ptrace_cases_return as *const () as u64),
        ("nowhere", 0),
    ];
    places.iter().find(|(_, place)| *place == address).map_or("elsewhere", |(name, _)| name).into()
}
/// Where the thread stands, whether its flags show a step, and what the siginfo says.
fn stands(pid: i32) -> String {
    let (_, _, words) = registers(pid);
    let (result, info) = siginfo(pid);
    // Linux on ARM64 shows a bit of the processor's here that is no flag of the program's.
    let shown = cfg!(target_arch = "x86_64") && words[FLAGS] & TRAP_FLAG != 0;
    let what = if result < 0 { errno(result) } else { format!("{} code {}", signal(info[0]), info[2]) };
    let address = u64::from(info[4] as u32) | u64::from(info[5] as u32) << 32;
    let place = if info[2] == 0 || info[2] >= 0x80 || info[2] < 0 { "-".into() } else if address == words[POINTER] { "here".into() } else { at(address) };
    format!("at {}, {what}, address {place}{}", at(words[POINTER]), if shown { ", flag shown" } else { "" })
}
/// Let `pid` go on, wait for it, and say where it stands. A step from the end of a call can end
/// where it began on Linux on ARM64: it is made once more.
fn go(log: &mut String, pid: i32, how: u64, give: i32) -> i32 {
    let from = (cfg!(target_arch = "aarch64") && how == SINGLESTEP && siginfo(pid).1[2] == 0).then(|| registers(pid).2[POINTER]);
    let mut result = pt(how, pid, 0, give as u64);
    if result != 0 { let _ = writeln!(log, "resume: {}", errno(result)); return 0; }
    let mut status = wait(pid);
    for _ in 0..3 {
        if !from.is_some_and(|from| stopped(status) && registers(pid).2[POINTER] == from) { break; }
        result = pt(how, pid, 0, 0);
        if result == 0 { status = wait(pid); }
    }
    let _ = if stopped(status) { writeln!(log, "{}: {}", status_text(status), stands(pid)) } else { writeln!(log, "{}", status_text(status)) };
    status
}
fn say(log: &mut String, what: &str, result: i64) { let _ = writeln!(log, "{what}: {}", plain(result)); }

/// A child that stops itself and then runs `body`, stopped.
fn held(options: u64, body: impl FnOnce()) -> i32 {
    let pid = child(|| { pt(TRACEME, 0, 0, 0); kill(getpid(), SIGSTOP); body(); });
    wait(pid);
    pt(SETOPTIONS, pid, 0, O_EXITKILL | options);
    pid
}
/// Write a breakpoint at `address` of `pid`. The word that was there.
fn plant(log: &mut String, pid: i32, address: u64) -> u64 {
    let word = peek(pid, address);
    let result = pt(POKETEXT, pid, address, word & !BREAK_MASK | BREAK);
    if result != 0 { say(log, "plant", result); }
    word
}
fn peek(pid: i32, address: u64) -> u64 {
    let mut word = 0u64;
    pt(PEEKDATA, pid, address, &raw mut word as u64);
    word
}
/// Bring the program to `address`, as a debugger does: a breakpoint there, run, take it out, and go back.
fn run_to(log: &mut String, pid: i32, address: u64) {
    let word = plant(log, pid, address);
    pt(CONT, pid, 0, 0);
    let status = wait(pid);
    let (_, _, mut words) = registers(pid);
    if !stopped(status) || words[POINTER] != address + PAST {
        let _ = writeln!(log, "not there: {} {}", status_text(status), if stopped(status) { stands(pid) } else { String::new() });
        return;
    }
    say(log, "take out", pt(POKETEXT, pid, address, word));
    words[POINTER] = address;
    set_registers(pid, &words);
}
fn end(log: &mut String, pid: i32) {
    kill(pid, SIGKILL);
    let _ = writeln!(log, "end: {}", status_text(wait(pid)));
}

/// Over plain instructions, a call, and a breakpoint of the program's own; then free.
fn steps() -> String {
    let mut log = String::new();
    let pid = held(0, || { walk(); walk(); exit(7) });
    run_to(&mut log, pid, debug_first as *const () as u64);
    for _ in 0..8 { go(&mut log, pid, SINGLESTEP, 0); }
    // The next time around it runs through to the breakpoint: no step is left over.
    go(&mut log, pid, CONT, 0);
    if cfg!(target_arch = "aarch64") {
        // The program counter stands at the instruction, so a step finds it again.
        go(&mut log, pid, SINGLESTEP, 0);
        let (_, _, mut words) = registers(pid);
        words[POINTER] += 4;
        set_registers(pid, &words);
    }
    go(&mut log, pid, CONT, 0);
    // An access that fails, stepped: the signal comes in place of the end of the step, each time.
    // Its handler is its own: a runtime may have one, or none.
    let pid = held(0, || {
        action(SIGSEGV, debug_handler as *const () as u64, SA_RESTART);
        store(8 as *mut u32, 1)
    });
    run_to(&mut log, pid, debug_store as *const () as u64);
    go(&mut log, pid, SINGLESTEP, 0);
    go(&mut log, pid, SINGLESTEP, 0);
    go(&mut log, pid, SINGLESTEP, SIGSEGV);
    // One that lets SIGTRAP not through.
    let pid = held(0, || {
        action(SIGTRAP, 1, 0);
        let mask = 1u64 << (SIGTRAP - 1);
        sc(nr::SIGPROCMASK, &[0, &raw const mask as u64, 0, 8]);
        add(1);
        let mut now = 0u64;
        sc(nr::SIGPROCMASK, &[0, 0, &raw mut now as u64, 8]);
        exit(now & 0xff);
    });
    // Its breakpoint is written before it blocks the signal.
    run_to(&mut log, pid, debug_add as *const () as u64);
    go(&mut log, pid, SINGLESTEP, 0);
    go(&mut log, pid, CONT, 0);
    // Not for one that runs, and no signal that is none.
    let pid = held(0, || { walk() });
    say(&mut log, "no such signal", pt(SINGLESTEP, pid, 0, 65));
    let other = child(|| sleep_ms(2000));
    say(&mut log, "one that is not traced", pt(SINGLESTEP, other, 0, 0));
    end(&mut log, other);
    end(&mut log, pid);
    log
}

/// At the stops of a call, over one that waits, one that makes a program, and the last one.
fn step_calls() -> String {
    let mut log = String::new();
    let pid = held(O_SYSGOOD, || { walk(); });
    run_to(&mut log, pid, debug_number as *const () as u64);
    go(&mut log, pid, SYSCALL, 0);
    let _ = writeln!(log, "{}", info_text(pid));
    // From the start of a call a step ends after the call.
    go(&mut log, pid, SINGLESTEP, 0);
    let _ = writeln!(log, "{}", info_text(pid));
    go(&mut log, pid, SINGLESTEP, 0);
    end(&mut log, pid);
    // From the end of one.
    let pid = held(O_SYSGOOD, || { walk(); });
    run_to(&mut log, pid, debug_number as *const () as u64);
    go(&mut log, pid, SYSCALL, 0);
    go(&mut log, pid, SYSCALL, 0);
    go(&mut log, pid, SINGLESTEP, 0);
    end(&mut log, pid);
    // A call that waits, in the place of getpid.
    let time = [0u64, 30_000_000];
    let pid = held(0, || { walk(); });
    run_to(&mut log, pid, debug_call as *const () as u64);
    let before = std::time::Instant::now();
    set_call(pid, nr::NANOSLEEP, &[time.as_ptr() as u64, 0]);
    go(&mut log, pid, SINGLESTEP, 0);
    let _ = writeln!(log, "it waited {}", before.elapsed().as_millis() >= 30);
    end(&mut log, pid);
    // A new program: the step ends before its first instruction.
    let path = c"/proc/self/exe";
    let words = [path.as_ptr() as u64, c"--set-user-id".as_ptr() as u64, 0];
    for options in [0, O_EXEC] {
        let pid = held(options, || { walk(); });
        run_to(&mut log, pid, debug_call as *const () as u64);
        set_call(pid, nr::EXECVE, &[path.as_ptr() as u64, words.as_ptr() as u64, &raw const words[2] as u64]);
        go(&mut log, pid, SINGLESTEP, 0);
        let (_, _, one) = registers(pid);
        go(&mut log, pid, SINGLESTEP, 0);
        let (_, _, two) = registers(pid);
        let _ = writeln!(log, "it moved {}", one[POINTER] != two[POINTER]);
        go(&mut log, pid, CONT, 0);
    }
    // The end.
    let pid = held(0, || { walk(); });
    run_to(&mut log, pid, debug_call as *const () as u64);
    set_call(pid, nr::EXIT_GROUP, &[9]);
    go(&mut log, pid, SINGLESTEP, 0);
    log
}
/// Make the call at which `pid` stands another one.
fn set_call(pid: i32, number: u64, arguments: &[u64]) {
    let (_, _, mut words) = registers(pid);
    #[cfg(target_arch = "aarch64")]
    let (places, at) = ([0, 1, 2], 8);
    #[cfg(target_arch = "x86_64")]
    let (places, at) = ([14, 13, 12], 10);
    for (&place, &argument) in places.iter().zip(arguments) { words[place] = argument; }
    words[at] = number;
    set_registers(pid, &words);
}

/// Into a handler, through it, and out of it.
fn step_signals() -> String {
    let mut log = String::new();
    let pid = held(0, || {
        action(SIGUSR1, debug_handler as *const () as u64, SA_RESTART);
        action(SIGUSR2, told as *const () as u64, 4);
        walk();
        exit(9);
    });
    run_to(&mut log, pid, debug_first as *const () as u64);
    go(&mut log, pid, SINGLESTEP, SIGUSR1);
    // To the end of the handler, however long it is.
    let mut count = 0;
    let mut last = String::new();
    while count < 200 {
        if pt(SINGLESTEP, pid, 0, 0) != 0 || !stopped(wait(pid)) { break; }
        count += 1;
        last = stands(pid);
        if last.starts_with("at return") || last.starts_with("at first") { break; }
    }
    let _ = writeln!(log, "{last}");
    let _ = writeln!(log, "it took steps {}", count > 1);
    // Linux on ARM64 has a return of its own, so where the call is made is not the same.
    for _ in 0..4 {
        pt(SINGLESTEP, pid, 0, 0);
        wait(pid);
        last = stands(pid);
        if last.starts_with("at first") { break; }
    }
    let _ = writeln!(log, "{last}");
    go(&mut log, pid, SINGLESTEP, 0);
    // A signal that comes while it is stepped is told first.
    kill(pid, SIGUSR2);
    go(&mut log, pid, SINGLESTEP, 0);
    // The handler finds no trace of the step in the registers that it returns to.
    let word = plant(&mut log, pid, debug_call as *const () as u64);
    go(&mut log, pid, CONT, SIGUSR2);
    pt(POKETEXT, pid, debug_call as *const () as u64, word);
    let _ = writeln!(log, "flags in the frame {}", peek(pid, &CAUGHT as *const _ as u64) & 0x100 != 0);
    end(&mut log, pid);
    // Stepped into a handler, and then let go: the registers it returns to are not stepped.
    let pid = held(0, || {
        action(SIGUSR2, told as *const () as u64, 4);
        walk();
    });
    run_to(&mut log, pid, debug_first as *const () as u64);
    pt(SINGLESTEP, pid, 0, SIGUSR2 as u64);
    let _ = writeln!(log, "stepped into it: {}", status_text(wait(pid)));
    go(&mut log, pid, CONT, 0);
    let _ = writeln!(log, "flags in the frame {}", peek(pid, &CAUGHT as *const _ as u64) & 0x100 != 0);
    end(&mut log, pid);
    log
}

/// A child that a stepped program makes is not stepped, traced or not.
fn step_children() -> String {
    let mut log = String::new();
    // SIGCHLD says whether a core was written, which the machine decides. One byte is enough for none.
    const PRLIMIT64: u64 = if cfg!(target_arch = "x86_64") { 302 } else { 261 };
    sc(PRLIMIT64, &[0, 4, [1u64, 1].as_ptr() as u64, 0]);
    for options in [0, O_FORK] {
        let pid = held(options, || { walk(); });
        run_to(&mut log, pid, debug_call as *const () as u64);
        #[cfg(target_arch = "aarch64")]
        set_call(pid, nr::CLONE, &[SIGCHLD as u64, 0]);
        #[cfg(target_arch = "x86_64")]
        set_call(pid, 57, &[]);
        go(&mut log, pid, SINGLESTEP, 0);
        let made = if options == 0 {
            let (_, _, words) = registers(pid);
            words[RESULT] as i32
        } else {
            let made = message(pid) as i32;
            go(&mut log, pid, SINGLESTEP, 0);
            let status = wait(made);
            let _ = writeln!(log, "the child: {} {}", status_text(status), siginfo_text(made));
            // It goes to the breakpoint of its own.
            go(&mut log, made, CONT, 0);
            made
        };
        if options == 0 {
            // Nobody traces it: the breakpoint in its way ends it.
            let ended = (0..100).any(|_| { sleep_ms(20); field(made, "State:").starts_with('Z') });
            let _ = writeln!(log, "the child ran on {ended}");
        } else {
            end(&mut log, made);
        }
        go(&mut log, pid, SINGLESTEP, 0);
        end(&mut log, pid);
    }
    log
}

static TURNS: AtomicU64 = AtomicU64::new(0);
extern "C" fn turns() { while CAUGHT.load(Ordering::Relaxed) == 0 { TURNS.fetch_add(1, Ordering::Relaxed); sc(nr::GETPID, &[]); } }

/// Two threads: one is stepped, and the other runs on.
fn step_threads() -> String {
    let mut log = String::new();
    let pid = held(O_CLONE, || {
        clone_with(THREAD, stack(), turns);
        walk();
    });
    go(&mut log, pid, CONT, 0);
    let other = message(pid) as i32;
    let _ = writeln!(log, "the thread: {}", status_text(wait(other)));
    run_to(&mut log, pid, debug_first as *const () as u64);
    let _ = writeln!(log, "let the other go {}", plain(pt(CONT, other, 0, 0)));
    for _ in 0..4 { go(&mut log, pid, SINGLESTEP, 0); }
    // Many steps, while the other shares the processors: each ends after one instruction.
    let first = debug_first as *const () as u64;
    let second = debug_second as *const () as u64;
    let (_, _, mut words) = registers(pid);
    let mut right = 0;
    for _ in 0..500 {
        words[POINTER] = first;
        set_registers(pid, &words);
        pt(SINGLESTEP, pid, 0, 0);
        if stopped(wait(pid)) && registers(pid).2[POINTER] == second { right += 1; }
    }
    let _ = writeln!(log, "right steps {right}");
    let (one, _) = (peek(pid, &TURNS as *const _ as u64), sleep_ms(20));
    let _ = writeln!(log, "the other never stopped {}", wait_as(other, WALL | WNOHANG).0 == 0 && peek(pid, &TURNS as *const _ as u64) > one);
    kill(pid, SIGKILL);
    let _ = writeln!(log, "end: {} {}", status_text(wait(other)), status_text(wait(pid)));
    log
}

/// A step that is under way when the tracer lets go or ends leaves nothing behind.
fn step_ends() -> String {
    let mut log = String::new();
    let pid = held(0, || { walk(); });
    pt(SETOPTIONS, pid, 0, 0);
    run_to(&mut log, pid, debug_first as *const () as u64);
    go(&mut log, pid, SINGLESTEP, 0);
    let (_, _, mut words) = registers(pid);
    words[POINTER] = debug_past as *const () as u64;
    set_registers(pid, &words);
    say(&mut log, "let it go", pt(DETACH, pid, 0, 0));
    let _ = writeln!(log, "{}", status_text(wait(pid)));
    // The tracer ends while a step goes over a call that waits.
    let pid = child(|| {
        CAUGHT.store(0, Ordering::Relaxed);
        sleep_ms(400);
        walk_past_trap();
        exit(5);
    });
    let tracer = child(|| {
        seize(pid, 0);
        pt(INTERRUPT, pid, 0, 0);
        wait(pid);
        pt(SINGLESTEP, pid, 0, 0);
        sleep_ms(50);
        exit(3);
    });
    let _ = writeln!(log, "the tracer: {}", status_text(wait(tracer)));
    let _ = writeln!(log, "the program: {}", status_text(wait(pid)));
    log
}
fn walk_past_trap() {
    // SAFETY: the last two instructions of `walk`.
    unsafe { debug_past() }
}

/// What a breakpoint tells: a handler of the program's own, and the tracer.
fn breakpoint() -> String {
    let mut log = String::new();
    // Nobody traces it.
    let pid = child(walk);
    let _ = writeln!(log, "untraced: {}", status_text(wait(pid)));
    let pid = child(|| {
        action(SIGTRAP, skip_trap as *const () as u64, 4);
        walk();
        let trap = debug_trap as *const () as u64;
        exit(u64::from(HELD.load(Ordering::Relaxed) == if cfg!(target_arch = "x86_64") { 0 } else { trap }) | u64::from(CAUGHT.load(Ordering::Relaxed) as u8) << 1);
    });
    let _ = writeln!(log, "its own handler: {}", status_text(wait(pid)));
    let pid = held(0, || walk());
    go(&mut log, pid, CONT, 0);
    // The signal goes on to the program, which has no handler.
    go(&mut log, pid, CONT, SIGTRAP);
    // One that a debugger wrote, hit twice: take it out, step, and write it once more.
    let pid = held(0, || { let sum = add(add(3)); exit(sum) });
    let word = plant(&mut log, pid, debug_add as *const () as u64);
    for _ in 0..2 {
        go(&mut log, pid, CONT, 0);
        let (_, _, mut words) = registers(pid);
        words[POINTER] -= PAST;
        set_registers(pid, &words);
        pt(POKETEXT, pid, debug_add as *const () as u64, word);
        pt(SINGLESTEP, pid, 0, 0);
        wait(pid);
        plant(&mut log, pid, debug_add as *const () as u64);
    }
    go(&mut log, pid, CONT, 0);
    log
}
extern "C" fn skip_trap(signal: i32, info: *const [i32; 32], context: *mut u8) {
    told(signal, info, context);
    if cfg!(target_arch = "aarch64") {
        // SAFETY: the program counter in the ucontext_t.
        unsafe { *context.add(176 + 8 + 32 * 8).cast::<u64>() += 4 };
    }
}

fn map(address: u64, length: u64, protection: u64, flags: u64, file: u64) -> u64 {
    let got = sc(nr::MMAP, &[address, length, protection, flags, file, 0]);
    assert!(got > 0, "mmap {got}");
    got as u64
}
const PRIVATE: u64 = 2;
const ANONYMOUS: u64 = 0x22;
const MPROTECT: u64 = if cfg!(target_arch = "x86_64") { 10 } else { 226 };
const LSEEK: u64 = if cfg!(target_arch = "x86_64") { 8 } else { 62 };
const PREAD: u64 = if cfg!(target_arch = "x86_64") { 17 } else { 67 };
const PWRITE: u64 = if cfg!(target_arch = "x86_64") { 18 } else { 68 };

/// A file of two pages of 'f', and its path.
fn letters(name: &str) -> String {
    let dir = std::env::var("PTRACE_CASES_DIR").unwrap_or_else(|_| "/var/lib".into());
    let path = format!("{dir}/debug-cases-{name}-{}", getpid());
    std::fs::write(&path, [b'f'; 8192]).expect("write a file");
    path
}
fn open(path: &str, write: bool) -> std::fs::File {
    std::fs::File::options().read(true).write(write).open(path).expect("open")
}
fn number(file: &std::fs::File) -> u64 {
    use std::os::fd::AsRawFd;
    file.as_raw_fd() as u64
}
fn byte(at: u64) -> u8 {
    // SAFETY: each caller gives a page of its own.
    unsafe { (at as *const u8).read_volatile() }
}

/// What a tracer writes into a page that the program may not write is for that process alone.
fn private_copy() -> String {
    let mut log = String::new();
    let pid = held(0, || { exit(add(3)) });
    plant(&mut log, pid, debug_add as *const () as u64);
    // The same code in the same file, in this process and in a new child of it.
    let _ = writeln!(log, "mine still adds {}", add(3));
    let _ = writeln!(log, "another's: {}", status_text(wait(child(|| exit(add(4))))));
    go(&mut log, pid, CONT, 0);
    end(&mut log, pid);
    // Private pages of a file and of nothing, read only and with no access at all.
    let path = letters("private");
    let file = open(&path, false);
    let pages = map(0, 8192, 1, PRIVATE, number(&file));
    let plain_page = map(0, 4096, 3, ANONYMOUS, u64::MAX);
    // SAFETY: the page is this process's own.
    unsafe { (plain_page as *mut u8).write_volatile(b'p') };
    sc(MPROTECT, &[plain_page, 4096, 1]);
    let fresh = map(0, 4096, 1, ANONYMOUS, u64::MAX);
    let shut = map(0, 4096, 0, ANONYMOUS, u64::MAX);
    byte(pages);
    let pid = held(0, || {
        // It sees them, and so does its child; a new protection keeps them.
        let look = || [pages, pages + 4096, plain_page, fresh].map(byte) == [b'Z'; 4];
        let mut good = u64::from(look());
        let made = child(|| exit(u64::from(look())));
        good |= (wait(made) as u64 >> 8) << 1;
        sc(MPROTECT, &[pages, 8192, 3]);
        sc(MPROTECT, &[plain_page, 4096, 3]);
        // SAFETY: both can be written now.
        unsafe { ((pages + 1) as *mut u8).write_volatile(1); ((plain_page + 1) as *mut u8).write_volatile(1) };
        good |= u64::from(look()) << 2;
        sc(MPROTECT, &[shut, 4096, 1]);
        good |= u64::from(byte(shut) == b'Z') << 3;
        exit(good);
    });
    let _ = writeln!(log, "peek at a page with no access: {}", plain(pt(PEEKDATA, pid, shut, &raw mut CAUGHT_WORD as u64)));
    for (what, at) in [("a file's page", pages), ("one not seen yet", pages + 4096), ("its own", plain_page), ("a new one", fresh), ("no access", shut)] {
        say(&mut log, what, pt(POKEDATA, pid, at, 0x5a5a_5a5a_5a5a_5a5a));
    }
    // It still may not write there itself.
    let _ = writeln!(log, "mine: {:?}", [pages, pages + 4096, plain_page, fresh].map(|at| byte(at) as char));
    let _ = writeln!(log, "the file: {}", std::fs::read(&path).expect("read") == [b'f'; 8192]);
    go(&mut log, pid, CONT, 0);
    // The write gave the program no right of its own.
    let pid = held(0, || store(pages as *mut u32, 1));
    pt(POKEDATA, pid, pages, 0);
    go(&mut log, pid, CONT, 0);
    end(&mut log, pid);
    let _ = std::fs::remove_file(&path);
    log
}
static mut CAUGHT_WORD: u64 = 0;

/// Shared mappings that are read only.
fn shared_pages() -> String {
    let mut log = String::new();
    let path = letters("shared");
    let (reader, writer) = (open(&path, false), open(&path, true));
    let one = map(0, 4096, 1, 1, number(&reader));
    let two = map(0, 4096, 1, 1, number(&writer));
    let nobodys = map(0, 4096, 1, 0x21, u64::MAX);
    let writable = map(0, 4096, 3, 1, number(&writer));
    let pid = held(0, || exit(byte(two).into()));
    for (what, at) in [("of a file open to read", one), ("of a file open to write", two), ("of no file", nobodys), ("that can be written", writable)] {
        say(&mut log, what, pt(POKEDATA, pid, at + 8, 0x5a5a_5a5a_5a5a_5a5a));
        let file = open(&format!("/proc/{pid}/mem"), true);
        let wrote = sc(PWRITE, &[number(&file), c"y".as_ptr() as u64, 1, at + 16]);
        let _ = writeln!(log, "  through the file {}", if wrote < 0 { errno(wrote) } else { wrote.to_string() });
    }
    let _ = writeln!(log, "mine: {:?}", [one, nobodys].map(|at| (byte(at + 8), byte(at + 16))));
    let now = std::fs::read(&path).expect("read");
    let _ = writeln!(log, "the file: {} {}", now[8] as char, now[16] as char);
    end(&mut log, pid);
    let _ = std::fs::remove_file(&path);
    log
}

/// /proc/PID/mem: where it reads and writes, and what its offset does.
fn memory_file() -> String {
    let mut log = String::new();
    let mut room = Room(core::array::from_fn(|i| i as u8));
    let place = room.0.as_mut_ptr() as u64;
    let hole = map(0, 8192, 3, ANONYMOUS, u64::MAX);
    sc(if cfg!(target_arch = "x86_64") { 11 } else { 215 }, &[hole + 4096, 4096]);
    let _ = byte(hole);
    let mut show = |what: &str, result: i64| { let _ = writeln!(log, "{what}: {}", if result < 0 { errno(result) } else { result.to_string() }); };
    // Not traced, but one that the caller may trace.
    let pid = child(|| sleep_ms(5000));
    let file = open(&format!("/proc/{pid}/mem"), true);
    let mut bytes = [0u8; 16];
    let into = bytes.as_mut_ptr() as u64;
    let file_number = number(&file);
    show("read", sc(PREAD, &[file_number, into, 4, place + 3]));
    show("  its first byte", i64::from(bytes[0]));
    show("seek", i64::from(sc(LSEEK, &[file_number, place + 5, 0]) == place as i64 + 5));
    show("read there", sc(nr::READ, &[file_number, into, 4]));
    show("  its first byte", i64::from(bytes[0]));
    show("it moved", sc(LSEEK, &[file_number, 0, 1]) - place as i64);
    show("seek back", sc(LSEEK, &[file_number, -4i64 as u64, 1]) - place as i64);
    show("seek from the end", sc(LSEEK, &[file_number, 0, 2]));
    show("write there", sc(nr::WRITE, &[file_number, c"ab".as_ptr() as u64, 2]));
    show("it moved", sc(LSEEK, &[file_number, 0, 1]) - place as i64);
    show("read what it wrote", sc(PREAD, &[file_number, into, 2, place + 5]));
    show("  its first byte", i64::from(bytes[0]));
    show("read nothing", sc(PREAD, &[file_number, into, 0, place]));
    show("read nowhere", sc(PREAD, &[file_number, into, 4, 8]));
    show("write nowhere", sc(PWRITE, &[file_number, into, 4, 8]));
    show("read across an end", sc(PREAD, &[file_number, into, 16, hole + 4096 - 4]));
    show("read past an end", sc(PREAD, &[file_number, into, 4, hole + 4096]));
    show("write across an end", sc(PWRITE, &[file_number, into, 16, hole + 4096 - 4]));
    show("into no buffer", sc(PREAD, &[file_number, 8, 4, place]));
    show("from no buffer", sc(PWRITE, &[file_number, 8, 4, place]));
    show("above the program", sc(PREAD, &[file_number, into, 4, 0xffff_ffff_ffff_0000]));
    let mut much = vec![0u8; 100_000];
    let many = map(0, 100_000, 1, ANONYMOUS, u64::MAX);
    drop(file);
    kill(pid, SIGKILL);
    wait(pid);
    let pid = child(|| sleep_ms(5000));
    let file = open(&format!("/proc/{pid}/mem"), true);
    show("many pages", sc(PREAD, &[number(&file), much.as_mut_ptr() as u64, 100_000, many + 10]));
    // Code, by a process that does not trace the program, and by one that does.
    let code = debug_add as *const () as u64;
    show("write its code", sc(PWRITE, &[number(&file), into, 4, code]));
    seize(pid, 0);
    show("write its code, traced", sc(PWRITE, &[number(&file), into, 4, code]));
    show("the program's own", sc(PWRITE, &[number(&open("/proc/self/mem", true)), much.as_ptr() as u64, 4, many]));
    let reader = open(&format!("/proc/{pid}/mem"), false);
    show("write to one open to read", sc(PWRITE, &[number(&reader), into, 4, place]));
    let thread = open(&format!("/proc/{pid}/task/{pid}/mem"), true);
    show("a thread's", sc(PREAD, &[number(&thread), into, 4, place]));
    let _ = writeln!(log, "mine is as it was {}", room.0 == core::array::from_fn(|i| i as u8));
    use std::os::unix::fs::MetadataExt;
    let about = std::fs::metadata(format!("/proc/{pid}/mem")).expect("stat");
    let _ = writeln!(log, "mode {:o} size {}", about.mode(), about.size());
    drop(file);
    end(&mut log, pid);
    log
}

/// A file that is open keeps to the memory it was opened for.
fn memory_file_ends() -> String {
    let mut log = String::new();
    let mut bytes = [0u8; 8];
    let into = bytes.as_mut_ptr() as u64;
    let place = &WORD as *const _ as u64;
    // A new program. This one maps the same file at the same place, or another: the old file has none of it.
    let pid = held(0, || {
        let words = [c"/proc/self/exe".as_ptr() as u64, c"--set-user-id".as_ptr() as u64, 0];
        sc(nr::EXECVE, &[words[0], words.as_ptr() as u64, &raw const words[2] as u64]);
    });
    let file = open(&format!("/proc/{pid}/mem"), true);
    let mut show = |what: &str, result: i64| { let _ = writeln!(log, "{what}: {}", if result < 0 { errno(result) } else { result.to_string() }); };
    show("before", sc(PREAD, &[number(&file), into, 4, place]));
    pt(CONT, pid, 0, 0);
    show("the new program", i64::from(wait(pid) >> 8));
    let stack = registers(pid).2[SP];
    show("after an exec", sc(PREAD, &[number(&file), into, 4, stack]));
    show("written after an exec", sc(PWRITE, &[number(&file), into, 4, stack]));
    let file = open(&format!("/proc/{pid}/mem"), true);
    show("opened again", sc(PREAD, &[number(&file), into, 4, stack]));
    kill(pid, SIGKILL);
    wait(pid);
    show("after the end", sc(PREAD, &[number(&file), into, 4, stack]));
    show("written after the end", sc(PWRITE, &[number(&file), into, 4, stack]));
    // One that has ended and is not waited for.
    let pid = child(|| {});
    sleep_ms(50);
    match std::fs::File::open(format!("/proc/{pid}/mem")) {
        Ok(file) => show("one that has ended", sc(PREAD, &[number(&file), into, 4, place])),
        Err(error) => show("open one that has ended", -i64::from(error.raw_os_error().unwrap_or(0))),
    }
    wait(pid);
    log
}
const SP: usize = if cfg!(target_arch = "x86_64") { 19 } else { 31 };

/// Who may open it.
fn memory_file_who() -> String {
    let mut log = String::new();
    if sc(nr::GETUID, &[]) != 0 { return "needs root".into(); }
    let _ = std::fs::read("/proc/self/stat");
    let place = &WORD as *const _ as u64;
    let of = |pid: i32, write: bool| {
        let asker = child(|| {
            become_user([1000; 3], [1000; 3]);
            let path = std::ffi::CString::new(format!("/proc/{pid}/mem")).expect("a path");
            let file = sc(if cfg!(target_arch = "x86_64") { 257 } else { 56 }, &[-100i64 as u64, path.as_ptr() as u64, if write { 2 } else { 0 }]);
            let mut byte = 0u8;
            exit(if file < 0 { -file } else { 100 + sc(PREAD, &[file as u64, &raw mut byte as u64, 1, place]) } as u64);
        });
        match wait(asker) >> 8 { got @ 0..100 => errno(-i64::from(got)), got => format!("read {}", got - 100) }
    };
    let programs: [(&str, fn()); 4] = [
        ("its own", || { become_user([1000; 3], [1000; 3]); sc(nr::PRCTL, &[4, 1, 0, 0, 0]); }),
        ("its own that lets nobody look", || become_user([1000; 3], [1000; 3])),
        ("another user's", || { become_user([1001; 3], [1001; 3]); sc(nr::PRCTL, &[4, 1, 0, 0, 0]); }),
        ("root's", || {}),
    ];
    for (what, prepare) in programs {
        let pid = child(|| { prepare(); sleep_ms(3000); });
        sleep_ms(40);
        let _ = writeln!(log, "{what}: {} {}", of(pid, false), of(pid, true));
        kill(pid, SIGKILL);
        wait(pid);
    }
    // Opened while it might, and read after the program has changed who it is.
    let (r, w) = pipe();
    let pid = child(|| { let mut byte = 0u8; sc(nr::READ, &[r, &raw mut byte as u64, 1]); become_user([1001; 3], [1001; 3]); sleep_ms(3000); });
    let asker = child(|| {
        let file = open(&format!("/proc/{pid}/mem"), false);
        become_user([1000; 3], [1000; 3]);
        sc(nr::WRITE, &[w, c"x".as_ptr() as u64, 1]);
        sleep_ms(40);
        let mut byte = 0u8;
        exit(100 + sc(PREAD, &[number(&file), &raw mut byte as u64, 1, place]) as u64);
    });
    let _ = writeln!(log, "open before: read {}", (wait(asker) >> 8) - 100);
    kill(pid, SIGKILL);
    wait(pid);
    log
}

const NT_FPREGSET: u64 = 2;
/// The floating-point registers, and the rest of the sets that a debugger asks for.
fn float_registers() -> String {
    let mut log = String::new();
    let pid = held(0, || {
        // SAFETY: changes only registers a call may change, but for the one that the compiler is told of here.
        let low = unsafe { debug_float(0x1111, 0x2222) };
        exit(low);
    });
    go(&mut log, pid, CONT, 0);
    let mut words = [0u64; 128];
    let mut ask = |kind: u64, length: u64, request: u64| {
        let mut piece = [words.as_mut_ptr() as u64, length];
        let result = pt(request, pid, kind, piece.as_mut_ptr() as u64);
        (plain(result), piece[1])
    };
    let _ = writeln!(log, "all {:?}", ask(NT_FPREGSET, 1024, GETREGSET));
    let _ = writeln!(log, "a part {:?}", ask(NT_FPREGSET, 32, GETREGSET));
    let _ = writeln!(log, "an odd size {:?}", ask(NT_FPREGSET, 6, GETREGSET).0);
    #[cfg(target_arch = "aarch64")]
    {
        let _ = writeln!(log, "threads' {:?}", ask(0x401, 8, GETREGSET));
        ask(NT_FPREGSET, 528, GETREGSET);
        let _ = writeln!(log, "v8 {:#x} {:#x}", words[16], words[17]);
        words[16] = 0x31;
        let mut piece = [words.as_mut_ptr() as u64, 528];
        let _ = writeln!(log, "set {}", plain(pt(SETREGSET, pid, NT_FPREGSET, piece.as_mut_ptr() as u64)));
        let mut general = registers(pid).2;
        general[POINTER] += 4;
        set_registers(pid, &general);
    }
    #[cfg(target_arch = "x86_64")]
    {
        const GETFPREGS: u64 = 14;
        const SETFPREGS: u64 = 15;
        let mut area = [0u64; 64];
        let _ = writeln!(log, "by the older request {}", plain(pt(GETFPREGS, pid, 0, area.as_mut_ptr() as u64)));
        // xmm8 in an FXSAVE area (FXSAVE, "Layout of the 64-bit-mode FXSAVE64 Map").
        let _ = writeln!(log, "xmm8 {:#x} {:#x}", area[36], area[37]);
        area[36] = 0x31;
        let _ = writeln!(log, "set {}", plain(pt(SETFPREGS, pid, 0, area.as_mut_ptr() as u64)));
    }
    let word = pt(SINGLESTEP, pid, 0, 0);
    wait(pid);
    say(&mut log, "a step", word);
    go(&mut log, pid, CONT, 0);
    log
}

static WATCHED: AtomicU32 = AtomicU32::new(5);
/// The registers of the processor that stop a program at an address.
#[cfg(target_arch = "aarch64")]
fn watch() -> String {
    const HW_BREAK: u64 = 0x402;
    const HW_WATCH: u64 = 0x403;
    let mut log = String::new();
    let word = WATCHED.as_ptr();
    let program = || { store(word, 6); store(word, 6); add(1); store(word, 7); };
    let pid = held(0, || { program(); exit(3) });
    let set = |pid: i32, kind: u64, address: u64, control: u32| {
        // dbg_info, then the address and the control of each: as the calls of a debugger showed under strace.
        let mut words = [0u64, address, u64::from(control)];
        let mut piece = [words.as_mut_ptr() as u64, 24];
        pt(SETREGSET, pid, kind, piece.as_mut_ptr() as u64)
    };
    let mut words = [0u64; 40];
    for kind in [HW_BREAK, HW_WATCH] {
        let mut piece = [words.as_mut_ptr() as u64, 320];
        let result = pt(GETREGSET, pid, kind, piece.as_mut_ptr() as u64);
        let _ = writeln!(log, "there are some {} {}, of {} bytes, all clear {}", plain(result), words[0] & 0xff > 0, piece[1], words[1..].iter().all(|&word| word == 0));
    }
    // Enabled, for user mode, on a store of four bytes (Arm DDI 0601, DBGWCR<n>_EL1).
    let control = |kind: u32, bytes: u32| bytes << 5 | kind << 3 | 2 << 1 | 1;
    let low = (word as u64 % 8) as u32;
    let four = 0xf << low;
    let aligned = word as u64 & !7;
    say(&mut log, "watch a store", set(pid, HW_WATCH, aligned, control(2, four)));
    let mut piece = [words.as_mut_ptr() as u64, 24];
    pt(GETREGSET, pid, HW_WATCH, piece.as_mut_ptr() as u64);
    let _ = writeln!(log, "it reads back {} {}", words[1] == aligned, words[2] as u32 == control(2, four));
    let told = |log: &mut String, pid: i32| {
        let (_, info) = siginfo(pid);
        let address = u64::from(info[4] as u32) | u64::from(info[5] as u32) << 32;
        let _ = writeln!(log, "  about the word {}", address == word as u64);
    };
    go(&mut log, pid, CONT, 0);
    told(&mut log, pid);
    let _ = writeln!(log, "  it holds {}", peek(pid, aligned) >> (8 * low) & 0xff);
    // It stands before the store: off, a step, and on.
    set(pid, HW_WATCH, aligned, 0);
    go(&mut log, pid, SINGLESTEP, 0);
    let _ = writeln!(log, "  it holds {}", peek(pid, aligned) >> (8 * low) & 0xff);
    say(&mut log, "watch a load", set(pid, HW_WATCH, aligned, control(1, four)));
    go(&mut log, pid, CONT, 0);
    told(&mut log, pid);
    set(pid, HW_WATCH, aligned, 0);
    // Code.
    say(&mut log, "break at code", set(pid, HW_BREAK, debug_add as *const () as u64, control(0, 0xf)));
    go(&mut log, pid, CONT, 0);
    // A step from there finds it again unless it is taken away.
    go(&mut log, pid, SINGLESTEP, 0);
    set(pid, HW_BREAK, debug_add as *const () as u64, 0);
    go(&mut log, pid, SINGLESTEP, 0);
    go(&mut log, pid, CONT, 0);
    // Not in the kernel's memory, and not of a size that is none.
    let pid = held(O_FORK, || { let made = child(|| store(word, 1)); wait(made); store(word, 2); });
    say(&mut log, "an address of the kernel's", set(pid, HW_WATCH, 0xffff_0000_0000_0000, control(2, 0xff)));
    say(&mut log, "no bytes", set(pid, HW_WATCH, aligned, control(2, 0)));
    say(&mut log, "bytes that are not together", set(pid, HW_WATCH, aligned, control(2, 5)));
    say(&mut log, "an odd address", set(pid, HW_WATCH, aligned + 1, control(2, 0xf)));
    say(&mut log, "for the kernel", set(pid, HW_WATCH, aligned, control(2, four) & !6 | 2));
    // A child does not have them, and a detach takes them away.
    say(&mut log, "watch a store", set(pid, HW_WATCH, aligned, control(2, four)));
    go(&mut log, pid, CONT, 0);
    let made = message(pid) as i32;
    wait(made);
    let mut piece = [words.as_mut_ptr() as u64, 24];
    pt(GETREGSET, made, HW_WATCH, piece.as_mut_ptr() as u64);
    let _ = writeln!(log, "the child's are clear {}", words[2] as u32 & 1 == 0);
    go(&mut log, made, CONT, 0);
    go(&mut log, pid, CONT, 0);
    go(&mut log, pid, CONT, SIGCHLD);
    told(&mut log, pid);
    say(&mut log, "let it go", pt(DETACH, pid, 0, 0));
    let _ = writeln!(log, "let go, it {}", status_text(wait(pid)));
    log
}
#[cfg(target_arch = "x86_64")]
fn watch() -> String {
    const PEEKUSER: u64 = 3;
    const POKEUSER: u64 = 6;
    // offsetof(struct user, u_debugreg), of the libc crate.
    let debug = |n: u64| 848 + 8 * n;
    let mut log = String::new();
    let word = WATCHED.as_ptr();
    let get = |pid: i32, at: u64| { let mut value = 0u64; let result = pt(PEEKUSER, pid, at, &raw mut value as u64); if result < 0 { errno(result) } else { format!("{value:#x}") } };
    let pid = held(0, || { store(word, 6); store(word, 6); add(1); store(word, 7); exit(3) });
    let _ = writeln!(log, "at first {} {} {}", get(pid, debug(0)), get(pid, debug(6)), get(pid, debug(7)));
    let _ = writeln!(log, "a register {}", get(pid, 8 * 16) != "0x0");
    say(&mut log, "an odd place", pt(PEEKUSER, pid, 4, HELD.as_ptr() as u64));
    say(&mut log, "a place that is not", pt(PEEKUSER, pid, 5000, HELD.as_ptr() as u64));
    say(&mut log, "address", pt(POKEUSER, pid, debug(0), word as u64));
    // DR7: address 0 is on, for a store of four bytes.
    say(&mut log, "watch a store", pt(POKEUSER, pid, debug(7), 0xd_0001));
    let _ = writeln!(log, "it reads back {} {}", get(pid, debug(0)) == format!("{:#x}", word as u64), get(pid, debug(7)));
    go(&mut log, pid, CONT, 0);
    let _ = writeln!(log, "status {}", get(pid, debug(6)));
    let _ = writeln!(log, "cleared {} {}", plain(pt(POKEUSER, pid, debug(6), 0)), get(pid, debug(6)));
    go(&mut log, pid, SINGLESTEP, 0);
    let _ = writeln!(log, "status {}", get(pid, debug(6)));
    pt(POKEUSER, pid, debug(7), 0);
    say(&mut log, "code", pt(POKEUSER, pid, debug(1), debug_add as *const () as u64));
    say(&mut log, "break at code", pt(POKEUSER, pid, debug(7), 0x4));
    go(&mut log, pid, CONT, 0);
    let _ = writeln!(log, "status {}", get(pid, debug(6)));
    go(&mut log, pid, SINGLESTEP, 0);
    let _ = writeln!(log, "status {}", get(pid, debug(6)));
    pt(POKEUSER, pid, debug(7), 0);
    go(&mut log, pid, CONT, 0);
    let pid = held(O_FORK, || { let made = child(|| store(word, 1)); wait(made); store(word, 2); });
    say(&mut log, "an address of the kernel's", pt(POKEUSER, pid, debug(0), 0xffff_8000_0000_0000));
    say(&mut log, "an odd address", pt(POKEUSER, pid, debug(0), word as u64 + 1));
    say(&mut log, "watch four bytes there", pt(POKEUSER, pid, debug(7), 0xd_0001));
    say(&mut log, "code of two bytes", pt(POKEUSER, pid, debug(7), 0x4_0001));
    say(&mut log, "eight bytes there", pt(POKEUSER, pid, debug(7), 0x9_0001));
    say(&mut log, "input and output", pt(POKEUSER, pid, debug(7), 0x2_0001));
    say(&mut log, "a register that is not", pt(POKEUSER, pid, debug(4), 1));
    say(&mut log, "address", pt(POKEUSER, pid, debug(0), word as u64));
    say(&mut log, "watch a store", pt(POKEUSER, pid, debug(7), 0xd_0001));
    go(&mut log, pid, CONT, 0);
    let made = message(pid) as i32;
    wait(made);
    go(&mut log, made, CONT, 0);
    go(&mut log, pid, CONT, 0);
    go(&mut log, pid, CONT, SIGCHLD);
    say(&mut log, "let it go", pt(DETACH, pid, 0, 0));
    let _ = writeln!(log, "let go, it {}", status_text(wait(pid)));
    log
}

/// What stops `pid` at `address`: 0 is the instruction there, 1 a store of four bytes, and 3 a load of them as well.
/// None takes it away.
#[cfg(target_arch = "aarch64")]
fn stop_at(pid: i32, address: u64, what: Option<u64>) -> i64 {
    let low = address % 8;
    let (set, control) = match what {
        Some(0) => (0x402, 0xf << 5 | 2 << 1 | 1),
        Some(1) => (0x403, 0xf << low << 5 | 2 << 3 | 2 << 1 | 1),
        Some(_) => (0x403, 0xf << low << 5 | 3 << 3 | 2 << 1 | 1),
        None => (0x403, 0),
    };
    if what.is_none() { stop_at_words(pid, 0x402, 0, 0); }
    stop_at_words(pid, set, if set == 0x402 { address } else { address - low }, control)
}
#[cfg(target_arch = "aarch64")]
fn stop_at_words(pid: i32, set: u64, address: u64, control: u64) -> i64 {
    let mut words = [0u64, address, control];
    let mut piece = [words.as_mut_ptr() as u64, 24];
    pt(SETREGSET, pid, set, piece.as_mut_ptr() as u64)
}
#[cfg(target_arch = "x86_64")]
fn stop_at(pid: i32, address: u64, what: Option<u64>) -> i64 {
    let control = |value| pt(6, pid, 848 + 56, value);
    control(0);
    let Some(what) = what else { return 0 };
    pt(6, pid, 848, address);
    control(1 | what << 16 | if what == 0 { 0 } else { 3 << 18 })
}
/// Whether nothing stops `pid` any more, as its registers have it.
#[cfg(target_arch = "aarch64")]
fn stops_nowhere(pid: i32) -> bool {
    [0x402u64, 0x403].into_iter().all(|set| {
        let mut words = [0u64; 3];
        let mut piece = [words.as_mut_ptr() as u64, 24];
        pt(GETREGSET, pid, set, piece.as_mut_ptr() as u64);
        words[2] as u32 & 1 == 0
    })
}
#[cfg(target_arch = "x86_64")]
fn stops_nowhere(pid: i32) -> bool {
    let mut control = 1u64;
    pt(3, pid, 848 + 56, &raw mut control as u64);
    control & 0xff == 0
}
/// Past the access at which the program stands: ARM64 stops a program before it, and x86-64 after.
fn pass(pid: i32, address: u64, what: u64) {
    if cfg!(target_arch = "aarch64") {
        stop_at(pid, address, None);
        pt(SINGLESTEP, pid, 0, 0);
        wait(pid);
        stop_at(pid, address, Some(what));
    }
}
extern "C" fn stores_beside() {
    store(WATCHED.as_ptr(), 1);
    CAUGHT.store(1, Ordering::Release);
}
/// A store that changes nothing, a load, a step over a store, what the kernel writes, another thread, an exec, and three
/// programs that take turns.
fn watch_each() -> String {
    let mut log = String::new();
    let word = WATCHED.as_ptr();
    let here = word as u64;
    let pid = held(0, || { store(word, 5); store(word, 5); add(1); exit(3) });
    say(&mut log, "watch a store", stop_at(pid, here, Some(1)));
    go(&mut log, pid, CONT, 0);
    pass(pid, here, 1);
    go(&mut log, pid, CONT, 0);
    pass(pid, here, 1);
    say(&mut log, "watch a load too", stop_at(pid, here, Some(3)));
    go(&mut log, pid, CONT, 0);
    say(&mut log, "nothing", stop_at(pid, here, None));
    go(&mut log, pid, CONT, 0);
    // A step over a store that is watched, and one over an instruction that is.
    let pid = held(0, || { store(word, 6); add(1); exit(3) });
    run_to(&mut log, pid, debug_store as *const () as u64);
    stop_at(pid, here, Some(1));
    go(&mut log, pid, SINGLESTEP, 0);
    #[cfg(target_arch = "x86_64")]
    {
        let mut status = 0u64;
        pt(3, pid, 848 + 48, &raw mut status as u64);
        let _ = writeln!(log, "status {status:#x}");
    }
    pass(pid, here, 1);
    go(&mut log, pid, SINGLESTEP, 0);
    stop_at(pid, here, None);
    run_to(&mut log, pid, debug_add as *const () as u64);
    stop_at(pid, debug_add as *const () as u64, Some(0));
    go(&mut log, pid, SINGLESTEP, 0);
    stop_at(pid, here, None);
    go(&mut log, pid, CONT, 0);
    // A handler that runs where an instruction stops the program, and the way back to it.
    let pid = held(0, || {
        action(SIGUSR1, debug_handler as *const () as u64, SA_RESTART);
        add(1);
        exit(3)
    });
    stop_at(pid, debug_add as *const () as u64, Some(0));
    go(&mut log, pid, CONT, 0);
    kill(pid, SIGUSR1);
    if cfg!(target_arch = "aarch64") { stop_at(pid, 0, None); }
    let _ = writeln!(log, "then a signal");
    if go(&mut log, pid, CONT, 0) & 0xff == 0x7f && go(&mut log, pid, CONT, SIGUSR1) & 0xff == 0x7f {
        stop_at(pid, 0, None);
        go(&mut log, pid, CONT, 0);
    }
    // The flag that takes the program past such an instruction (RFLAGS.RF), and registers that are set there.
    #[cfg(target_arch = "x86_64")]
    {
        const RESUME: u64 = 1 << 16;
        let pid = held(0, || { add(1); add(2); add(3); exit(3) });
        stop_at(pid, debug_add as *const () as u64, Some(0));
        go(&mut log, pid, CONT, 0);
        let (_, _, mut words) = registers(pid);
        let _ = writeln!(log, "resume flag {}", words[FLAGS] & RESUME != 0);
        say(&mut log, "set the same", set_registers(pid, &words));
        go(&mut log, pid, CONT, 0);
        words = registers(pid).2;
        words[FLAGS] &= !RESUME;
        say(&mut log, "set without it", set_registers(pid, &words));
        go(&mut log, pid, CONT, 0);
        words[FLAGS] |= RESUME;
        say(&mut log, "set with it", set_registers(pid, &words));
        let _ = writeln!(log, "resume flag {}", registers(pid).2[FLAGS] & RESUME != 0);
        for _ in 0..3 {
            if !stopped(go(&mut log, pid, CONT, 0)) { break; }
        }
    }
    // The kernel writes there for the program, and reads.
    let (r, w) = pipe();
    let pid = held(0, || {
        sc(nr::WRITE, &[w, [7u32].as_ptr() as u64, 4]);
        sc(nr::READ, &[r, here, 4]);
        add(1);
        sc(nr::WRITE, &[w, here, 4]);
        add(1);
        exit(3)
    });
    stop_at(pid, here, Some(3));
    let _ = writeln!(log, "the kernel's own accesses");
    for _ in 0..3 {
        if !stopped(go(&mut log, pid, CONT, 0)) { break; }
    }
    // Another thread is not stopped, and the word is its own business.
    let pid = held(0, || {
        CAUGHT.store(0, Ordering::Relaxed);
        clone_with(THREAD, stack(), stores_beside);
        while CAUGHT.load(Ordering::Acquire) == 0 { sleep_ms(1); }
        store(word, 9);
        exit(3)
    });
    stop_at(pid, here, Some(1));
    let _ = writeln!(log, "another thread first");
    go(&mut log, pid, CONT, 0);
    let _ = writeln!(log, "it holds what the other wrote {}", matches!(peek(pid, here) as u32, 1 | 9));
    pass(pid, here, 1);
    go(&mut log, pid, CONT, 0);
    // A program that it executes.
    let pid = held(O_EXEC, || {
        let arguments = [c"/bin/true".as_ptr(), core::ptr::null()];
        sc(nr::EXECVE, &[arguments[0] as u64, arguments.as_ptr() as u64, &raw const arguments[1] as u64]);
        exit(8);
    });
    stop_at(pid, here, Some(3));
    let _ = writeln!(log, "an exec");
    let status = go(&mut log, pid, CONT, 0);
    if stopped(status) { let _ = writeln!(log, "nothing is watched {}", stops_nowhere(pid)); }
    go(&mut log, pid, CONT, 0);
    let _ = writeln!(log, "in turn: {}", in_turn());
    log
}
/// A load of SS holds a trap back for one instruction, so one that is watched traps where the next one leads: at the first
/// instruction of the kernel, for SYSCALL, INT 0x80, and INT3. Breenix alone is asked: whether the program goes on, run and
/// stepped, and nothing but SIGTRAP stops it.
#[cfg(target_arch = "x86_64")]
pub fn traps_at_entry() -> Result<(), String> {
    static SEGMENT: core::sync::atomic::AtomicU16 = core::sync::atomic::AtomicU16::new(0);
    const ROUNDS: usize = 300;
    let at = SEGMENT.as_ptr();
    // SAFETY: SS is loaded with what it holds, and each call takes no argument.
    let enter = || unsafe {
        core::arch::asm!("mov word ptr [{at}], ss", at = in(reg) at);
        for _ in 0..ROUNDS {
            core::arch::asm!("mov ss, word ptr [{at}]", "syscall", at = in(reg) at, inlateout("rax") nr::GETPID => _,
                out("rcx") _, out("r11") _);
            core::arch::asm!("mov ss, word ptr [{at}]", "int 0x80", at = in(reg) at, inlateout("rax") nr::GETPID => _,
                out("rcx") _, out("r11") _);
            core::arch::asm!("mov ss, word ptr [{at}]", "int3", at = in(reg) at);
        }
        exit(3)
    };
    for steps in [0, 4000] {
        let pid = held(0, enter);
        pt(6, pid, 848, at as u64);
        // Two bytes, for a load as well.
        if pt(6, pid, 848 + 56, 0x7_0001) != 0 { return Err("not watched".into()); }
        let mut stops = 0;
        loop {
            pt(if stops < steps { SINGLESTEP } else { CONT }, pid, 0, 0);
            let status = wait(pid);
            if !stopped(status) {
                let _ = if stops >= ROUNDS && status == 3 << 8 { break } else { return Err(format!("{} after {stops} stops", status_text(status))) };
            }
            if status >> 8 != SIGTRAP { return Err(format!("{} after {stops} stops", status_text(status))); }
            stops += 1;
        }
    }
    Ok(())
}
/// Three programs store in turn, each to its own copy of the word, on whatever processors they get. The first two are
/// watched, one for a store and one for a load as well, and the third is not, and would die of a stop that is not its own.
fn in_turn() -> String {
    const ROUNDS: u32 = 100;
    let word = WATCHED.as_ptr();
    let pipes = [pipe(), pipe(), pipe()];
    let turns = |n: usize| for round in 0..ROUNDS {
        let mut byte = 0u8;
        sc(nr::READ, &[pipes[n].0, &raw mut byte as u64, 1]);
        store(word, round);
        sc(nr::WRITE, &[pipes[(n + 1) % 3].1, &raw const byte as u64, 1]);
    };
    let watched = [held(0, || turns(0)), held(0, || turns(1))];
    let free = child(|| turns(2));
    let mut stops = [0u32; 2];
    let mut elsewhere = 0;
    for (n, pid) in watched.into_iter().enumerate() {
        stop_at(pid, word as u64, Some(if n == 0 { 1 } else { 3 }));
        pt(CONT, pid, 0, 0);
    }
    sc(nr::WRITE, &[pipes[0].1, word as u64, 1]);
    let (mut ends, mut left) = ([-1; 2], 2);
    while left > 0 {
        let (got, status) = wait_as(-1, WALL);
        let Some(n) = watched.iter().position(|&pid| i64::from(pid) == got) else {
            if got < 0 { break; }
            // The third may be the first to end.
            elsewhere += u32::from(status != 0);
            continue;
        };
        if !stopped(status) {
            ends[n] = status;
            left -= 1;
            continue;
        }
        let place = registers(watched[n]).2[POINTER];
        if siginfo(watched[n]).1[2] == 4 && [debug_store as *const () as u64, debug_stored as *const () as u64, debug_loaded as *const () as u64].contains(&place) {
            stops[n] += 1;
        } else {
            elsewhere += 1;
        }
        pass(watched[n], word as u64, if n == 0 { 1 } else { 3 });
        pt(CONT, watched[n], 0, 0);
    }
    let (_, status) = wait_as(free, WALL | WNOHANG);
    pipes.into_iter().for_each(|(r, w)| { sc(nr::CLOSE, &[r]); sc(nr::CLOSE, &[w]); });
    format!("{stops:?} stops, {elsewhere} others, ends {ends:?} and {status}")
}

/// The first thread goes once the other is there, when this is set.
static FIRST_ENDS: AtomicU32 = AtomicU32::new(0);
extern "C" fn sleep_later() {
    write_number();
    sleep_ms(200);
    let arguments = [c"/bin/sleep".as_ptr(), c"0.3".as_ptr(), core::ptr::null()];
    sc(nr::EXECVE, &[arguments[0] as u64, arguments.as_ptr() as u64, &raw const arguments[2] as u64]);
    exit(8);
}
/// pidfd_open(2) with PIDFD_THREAD, of a thread that executes a program and of the first thread, whose number goes on
/// with that program: what poll(2) says of each at the start, over and over while the program runs, and at its end.
fn thread_pidfds() -> String {
    const PIDFD_OPEN: u64 = 434;
    const PIDFD_THREAD: u64 = 0o200;
    let mut log = String::new();
    for first_ends in [0, 1] {
        FIRST_ENDS.store(first_ends, Ordering::Relaxed);
        let (r, w) = pipe();
        let pid = child(|| {
            NUMBER.store(w as u32, Ordering::Relaxed);
            clone_with(THREAD, stack(), sleep_later);
            sleep_ms(50);
            if FIRST_ENDS.load(Ordering::Relaxed) == 1 { sc(nr::EXIT, &[0]); }
            loop { sleep_ms(1000); }
        });
        let mut thread = 0i32;
        sc(nr::READ, &[r, &raw mut thread as u64, 4]);
        sc(nr::CLOSE, &[r]);
        sc(nr::CLOSE, &[w]);
        let files = [(thread, PIDFD_THREAD), (pid, PIDFD_THREAD), (pid, 0)].map(|(id, flags)| sc(PIDFD_OPEN, &[id as u64, flags]));
        let look = || files.map(|file| {
            // struct pollfd: the descriptor, POLLIN, and what it is now.
            let (mut entry, now) = ([file as i32, 1], [0u64; 2]);
            sc(nr::PPOLL, &[entry.as_mut_ptr() as u64, 1, now.as_ptr() as u64, 0, 0]);
            entry[1] >> 16
        });
        let _ = writeln!(log, "the first thread ends before: {}", first_ends == 1);
        sleep_ms(120);
        let _ = writeln!(log, "{} {:x?}", if first_ends == 1 { "once it has ended" } else { "at the start" }, look());
        sleep_ms(200);
        let first = look();
        let same = (0..2000).filter(|_| look() == first).count();
        let _ = writeln!(log, "while the program runs {first:x?}, {same} times more");
        sleep_ms(300);
        let _ = writeln!(log, "at its end {:x?}", look());
        wait(pid);
        let _ = writeln!(log, "once waited for {:x?}", look());
        files.into_iter().for_each(|file| { sc(nr::CLOSE, &[file as u64]); });
    }
    log
}
