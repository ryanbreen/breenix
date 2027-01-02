//! Seccomp filters (K51, `docs/users/seccomp.md`): the programs a thread
//! installs, what they answer for a system call, and the entry hook that runs
//! them.
//!
//! A filter is a classic BPF program over `struct seccomp_data`. User mode
//! supplies it, so [`Compiler`] is the boundary: it turns each instruction
//! into an [`Op`], whose operands are already checked, or refuses the program.
//! What runs is a list of `Op`s, not the user's encoding. A compiled program
//! ends: each jump goes forward to an instruction of the program, and the last
//! instruction is a return. It reads only the 16 words of the call's data and
//! its own 16 words of scratch memory, which start at 0.
//!
//! Sources: seccomp(2) for `struct sock_fprog`, `struct sock_filter`,
//! `struct seccomp_data`, the actions with their precedence, the limits, and
//! the errors; the rust-lang libc crate (0.2.192, `linux_like/linux/mod.rs`)
//! for the BPF_* and SECCOMP_* numbers; and S. McCanne and V. Jacobson, "The
//! BSD Packet Filter" (USENIX Winter 1993), section 3.3, for what the
//! instructions do. Where these leave a choice open, the answer is what
//! Linux 7.0 gave a probe written from the pages: which instructions a filter
//! may use (BPF_MOD is refused), a division by an X of 0 (the filter returns
//! 0, SECCOMP_RET_KILL_THREAD), a shift by X (its low 5 bits), A and X
//! starting at 0, and an errno above 4095 (4095). One difference: Linux
//! refuses a program that may read scratch memory it has not written, and
//! here it reads 0.

use crate::syscall::errno::{EINVAL, ENOMEM};
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicPtr, AtomicU32, Ordering};

/// BPF_MAXINSNS: the longest program.
pub const MAX_LEN: usize = 4096;
/// MAX_INSNS_PER_PATH (seccomp(2)): the most instructions a thread's
/// filters may hold together, each filter already there counting
/// `FILTER_COST` more.
const MAX_TOTAL: usize = 32768;
const FILTER_COST: usize = 4;
/// BPF_MEMWORDS: the words of scratch memory.
const MEMORY_WORDS: usize = 16;
/// The words of `struct seccomp_data`, and its size in bytes.
const DATA_WORDS: usize = 16;
const DATA_SIZE: u32 = 64;

/// SECCOMP_RET_* (seccomp(2)). An action is the value's high 16 bits, and the
/// data its low 16.
pub const RET_KILL_PROCESS: u32 = 0x8000_0000;
pub const RET_KILL_THREAD: u32 = 0x0000_0000;
pub const RET_ERRNO: u32 = 0x0005_0000;
pub const RET_TRACE: u32 = 0x7ff0_0000;
pub const RET_ALLOW: u32 = 0x7fff_0000;
const RET_ACTION_FULL: u32 = 0xffff_0000;
const RET_DATA: u32 = 0x0000_ffff;

/// The largest errno a system call returns, which caps SECCOMP_RET_ERRNO's.
const MAX_ERRNO: u32 = 4095;

/// AUDIT_ARCH_* (seccomp(2); the published <linux/audit.h>, an interface
/// fact): the ELF machine number with the 64-bit and little-endian bits. The
/// kernel has one system call table, so `int 0x80` carries it too.
#[cfg(target_arch = "x86_64")]
pub const ARCH: u32 = 0xc000_003e;
#[cfg(target_arch = "aarch64")]
pub const ARCH: u32 = 0xc000_00b7;

/// struct sock_filter.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Insn {
    pub code: u16,
    pub jt: u8,
    pub jf: u8,
    pub k: u32,
}

/// `struct seccomp_data` as the words a filter loads: nr, arch, the address
/// after the system call instruction, and the six arguments, each 64-bit field
/// low word first. `nr` is an int, the number's low 32 bits. The dispatchers
/// match the full 64, so a number with a high bit set runs no call but ENOSYS.
pub fn data(number: u64, instruction_pointer: u64, args: [u64; 6]) -> [u32; DATA_WORDS] {
    let mut words = [0; DATA_WORDS];
    words[0] = number as u32;
    words[1] = ARCH;
    let wide = core::iter::once(instruction_pointer).chain(args);
    for (pair, value) in words[2..].chunks_exact_mut(2).zip(wide) {
        pair[0] = value as u32;
        pair[1] = (value >> 32) as u32;
    }
    words
}

/// What a load reads. An index is below 16.
#[derive(Clone, Copy, Debug)]
enum Source {
    Constant(u32),
    Data(u8),
    Memory(u8),
}

/// The second operand of an arithmetic instruction or a test.
#[derive(Clone, Copy, Debug)]
enum Operand {
    K(u32),
    X,
}

#[derive(Clone, Copy, Debug)]
enum Math {
    Add,
    Sub,
    Mul,
    Div,
    Or,
    And,
    Lsh,
    Rsh,
    Xor,
}

#[derive(Clone, Copy, Debug)]
enum Test {
    Equal,
    Greater,
    GreaterOrEqual,
    AnyBit,
}

/// A checked instruction. A jump names its target's index.
#[derive(Clone, Copy, Debug)]
enum Op {
    LoadA(Source),
    LoadX(Source),
    StoreA(u8),
    StoreX(u8),
    Math(Math, Operand),
    Negate,
    Jump(u16),
    Branch(Test, Operand, u16, u16),
    ReturnK(u32),
    ReturnA,
    CopyAToX,
    CopyXToA,
}

/// The instruction codes a filter may use: a class (BPF_LD 0, BPF_LDX 1,
/// BPF_ST 2, BPF_STX 3, BPF_ALU 4, BPF_JMP 5, BPF_RET 6, BPF_MISC 7) with its
/// mode or operation. Each load is of a word (BPF_W 0).
mod code {
    pub const LD_IMM: u16 = 0x00;
    pub const LD_ABS: u16 = 0x20;
    pub const LD_MEM: u16 = 0x60;
    pub const LD_LEN: u16 = 0x80;
    pub const LDX_IMM: u16 = 0x01;
    pub const LDX_MEM: u16 = 0x61;
    pub const LDX_LEN: u16 = 0x81;
    pub const ST: u16 = 0x02;
    pub const STX: u16 = 0x03;
    pub const NEG: u16 = 0x84;
    pub const JA: u16 = 0x05;
    pub const RET_K: u16 = 0x06;
    pub const RET_A: u16 = 0x16;
    pub const TAX: u16 = 0x07;
    pub const TXA: u16 = 0x87;
    /// BPF_X, the bit that names X rather than k as the operand.
    pub const X: u16 = 0x08;
    /// BPF_ALU with BPF_ADD to BPF_XOR.
    pub const ADD: u16 = 0x04;
    pub const SUB: u16 = 0x14;
    pub const MUL: u16 = 0x24;
    pub const DIV: u16 = 0x34;
    pub const OR: u16 = 0x44;
    pub const AND: u16 = 0x54;
    pub const LSH: u16 = 0x64;
    pub const RSH: u16 = 0x74;
    pub const XOR: u16 = 0xa4;
    /// BPF_JMP with BPF_JEQ to BPF_JSET.
    pub const JEQ: u16 = 0x15;
    pub const JGT: u16 = 0x25;
    pub const JGE: u16 = 0x35;
    pub const JSET: u16 = 0x45;
}

/// Instruction `at` of a program of `len`, if a filter may hold it.
fn decode(insn: Insn, at: usize, len: usize) -> Option<Op> {
    let k = insn.k;
    let memory = || ((k as usize) < MEMORY_WORDS).then_some(k as u8);
    // A jump counts from the next instruction.
    let target = |offset: u32| {
        let index = (at + 1).checked_add(offset as usize)?;
        (index < len).then_some(index as u16)
    };
    Some(match insn.code {
        code::LD_IMM => Op::LoadA(Source::Constant(k)),
        code::LD_ABS if k % 4 == 0 && k < DATA_SIZE => Op::LoadA(Source::Data((k / 4) as u8)),
        code::LD_MEM => Op::LoadA(Source::Memory(memory()?)),
        code::LD_LEN => Op::LoadA(Source::Constant(DATA_SIZE)),
        code::LDX_IMM => Op::LoadX(Source::Constant(k)),
        code::LDX_MEM => Op::LoadX(Source::Memory(memory()?)),
        code::LDX_LEN => Op::LoadX(Source::Constant(DATA_SIZE)),
        code::ST => Op::StoreA(memory()?),
        code::STX => Op::StoreX(memory()?),
        code::NEG => Op::Negate,
        code::JA => Op::Jump(target(k)?),
        code::RET_K => Op::ReturnK(k),
        code::RET_A => Op::ReturnA,
        code::TAX => Op::CopyAToX,
        code::TXA => Op::CopyXToA,
        other => {
            let operand = if other & code::X != 0 { Operand::X } else { Operand::K(k) };
            let test = match other & !code::X {
                code::JEQ => Some(Test::Equal),
                code::JGT => Some(Test::Greater),
                code::JGE => Some(Test::GreaterOrEqual),
                code::JSET => Some(Test::AnyBit),
                _ => None,
            };
            if let Some(test) = test {
                return Some(Op::Branch(test, operand, target(insn.jt.into())?, target(insn.jf.into())?));
            }
            let math = match other & !code::X {
                code::ADD => Math::Add,
                code::SUB => Math::Sub,
                code::MUL => Math::Mul,
                code::DIV => Math::Div,
                code::OR => Math::Or,
                code::AND => Math::And,
                code::LSH => Math::Lsh,
                code::RSH => Math::Rsh,
                code::XOR => Math::Xor,
                _ => return None,
            };
            match (math, operand) {
                (Math::Div, Operand::K(0)) | (Math::Lsh | Math::Rsh, Operand::K(32..)) => return None,
                _ => Op::Math(math, operand),
            }
        }
    })
}

/// A program being checked, one instruction at a time.
pub struct Compiler {
    ops: Vec<Op>,
    len: usize,
}

/// A checked program.
pub struct Program(Vec<Op>);

impl Compiler {
    /// For a program of `len` instructions: EINVAL for 0 or too many.
    pub fn new(len: usize) -> Result<Self, i32> {
        if len == 0 || len > MAX_LEN {
            return Err(EINVAL);
        }
        let mut ops = Vec::new();
        ops.try_reserve_exact(len).map_err(|_| ENOMEM)?;
        Ok(Self { ops, len })
    }

    /// Check the program's next instruction.
    pub fn push(&mut self, insn: Insn) -> Result<(), i32> {
        let at = self.ops.len();
        if at == self.len {
            return Err(EINVAL);
        }
        self.ops.push(decode(insn, at, self.len).ok_or(EINVAL)?);
        Ok(())
    }

    /// The program, once each instruction is there and the last returns.
    pub fn finish(self) -> Result<Program, i32> {
        let returns = matches!(self.ops.last(), Some(Op::ReturnK(_) | Op::ReturnA));
        if self.ops.len() == self.len && returns {
            Ok(Program(self.ops))
        } else {
            Err(EINVAL)
        }
    }
}

impl Program {
    /// What the program returns for a system call. It ends after at most its
    /// length in steps, since `pc` only grows.
    fn run(&self, data: &[u32; DATA_WORDS]) -> u32 {
        let mut memory = [0u32; MEMORY_WORDS];
        let (mut a, mut x) = (0u32, 0u32);
        let mut pc = 0usize;
        // `decode` keeps each index below 16 and `pc` inside the program; an
        // index past either would end the process, not run the call.
        while let Some(op) = self.0.get(pc) {
            pc += 1;
            let load = |source, memory: &[u32; MEMORY_WORDS]| match source {
                Source::Constant(k) => k,
                Source::Data(at) => data[usize::from(at) % DATA_WORDS],
                Source::Memory(at) => memory[usize::from(at) % MEMORY_WORDS],
            };
            let value = |operand| match operand {
                Operand::K(k) => k,
                Operand::X => x,
            };
            match *op {
                Op::LoadA(source) => a = load(source, &memory),
                Op::LoadX(source) => x = load(source, &memory),
                Op::StoreA(at) => memory[usize::from(at) % MEMORY_WORDS] = a,
                Op::StoreX(at) => memory[usize::from(at) % MEMORY_WORDS] = x,
                Op::Negate => a = a.wrapping_neg(),
                Op::CopyAToX => x = a,
                Op::CopyXToA => a = x,
                Op::Math(math, operand) => {
                    let b = value(operand);
                    a = match math {
                        Math::Add => a.wrapping_add(b),
                        Math::Sub => a.wrapping_sub(b),
                        Math::Mul => a.wrapping_mul(b),
                        Math::Div => match a.checked_div(b) {
                            Some(quotient) => quotient,
                            None => return RET_KILL_THREAD,
                        },
                        Math::Or => a | b,
                        Math::And => a & b,
                        Math::Lsh => a.wrapping_shl(b),
                        Math::Rsh => a.wrapping_shr(b),
                        Math::Xor => a ^ b,
                    };
                }
                Op::Jump(target) => pc = target.into(),
                Op::Branch(test, operand, yes, no) => {
                    let b = value(operand);
                    let holds = match test {
                        Test::Equal => a == b,
                        Test::Greater => a > b,
                        Test::GreaterOrEqual => a >= b,
                        Test::AnyBit => a & b != 0,
                    };
                    pc = if holds { yes } else { no }.into();
                }
                Op::ReturnK(k) => return k,
                Op::ReturnA => return a,
            }
        }
        RET_KILL_PROCESS
    }
}

/// What the filters decided about a system call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Run it.
    Allow,
    /// Do not run it, and return this errno. 0 is a success without the call.
    Errno(u32),
    /// Tell the thread's tracer, with this data; without one that asked for
    /// it, do not run it (ENOSYS).
    Trace(u32),
    /// Do not run it, and end the calling thread.
    KillThread,
    /// Do not run it, and end the process.
    KillProcess,
}

/// The verdict a filter's return value gives. An action Breenix does not have
/// (SECCOMP_RET_TRAP, _USER_NOTIF, and _LOG) ends the process, as
/// seccomp(2) gives for an action the kernel does not know.
fn verdict(value: u32) -> Verdict {
    match value & RET_ACTION_FULL {
        RET_ALLOW => Verdict::Allow,
        RET_ERRNO => Verdict::Errno((value & RET_DATA).min(MAX_ERRNO)),
        RET_TRACE => Verdict::Trace(value & RET_DATA),
        RET_KILL_THREAD => Verdict::KillThread,
        _ => Verdict::KillProcess,
    }
}

/// SECCOMP_GET_ACTION_AVAIL: whether `action` is one the kernel has. A value
/// with data bits set is not an action.
pub fn has_action(action: u32) -> bool {
    matches!(action, RET_KILL_PROCESS | RET_KILL_THREAD | RET_ERRNO | RET_TRACE | RET_ALLOW)
}

/// One installed filter, and the filters installed before it. Threads that
/// inherited the older ones share them.
pub struct Filter {
    program: Program,
    older: Option<Arc<Filter>>,
    /// How many filters this chain holds, and what they count against
    /// `MAX_TOTAL`.
    count: u32,
    cost: usize,
}

impl Filter {
    fn chain(&self) -> impl Iterator<Item = &Filter> {
        core::iter::successors(Some(self), |filter| filter.older.as_deref())
    }

    /// Run each filter, the newest first, and take the action of highest
    /// precedence: the lowest, read as a signed number. The first filter to
    /// return it gives its data.
    fn verdict(&self, data: &[u32; DATA_WORDS]) -> Verdict {
        let action = |value: u32| (value & RET_ACTION_FULL) as i32;
        let lowest = self.chain().map(|filter| filter.program.run(data)).reduce(|kept, value| {
            if action(value) < action(kept) { value } else { kept }
        });
        lowest.map_or(Verdict::KillProcess, verdict)
    }
}

impl Drop for Filter {
    /// Free the older filters no other thread shares, one after another: a
    /// drop that recursed through a long chain would overflow the kernel stack.
    fn drop(&mut self) {
        let mut next = self.older.take();
        while let Some(mut filter) = next.and_then(Arc::into_inner) {
            next = filter.older.take();
        }
    }
}

/// Work a thread has at system call entry: its filters, the tracer that asked
/// for its calls, and the one that steps it.
const FILTERED: u32 = 1;
const TRACED: u32 = 2;
const STEPPED: u32 = 4;

/// A thread's entry hook: the word system call entry tests, and the thread's
/// filters. No call removes one: exec keeps the hook, and a new thread
/// or process starts with its creator's filters (`for_child`). They go once the
/// thread has (`release`), not with the hook, which a pidfd or a CPU-time timer
/// of another process can keep.
#[derive(Default)]
pub struct EntryHook {
    /// Nonzero when system call entry has work for this thread. System call
    /// entry tests this one word, and is done with the hook while it is 0.
    work: AtomicU32,
    /// The newest filter, one strong reference to it, or null. It is replaced
    /// only by a filter whose chain holds it (`add`, `follow`), so what it has
    /// pointed to stays allocated until the hook goes or the thread has
    /// (`release`). Only the thread itself reads through it.
    newest: AtomicPtr<Filter>,
    /// How many filters there are, for any reader. It outlasts them.
    count: AtomicU32,
}

impl EntryHook {
    /// Whether system call entry has work for this thread.
    #[inline(always)]
    pub fn armed(&self) -> bool {
        self.work.load(Ordering::Relaxed) != 0
    }

    /// Whether the thread's tracer is to see its system calls.
    pub fn traced(&self) -> bool {
        self.work.load(Ordering::Relaxed) & TRACED != 0
    }

    /// Set by a tracer, with PROCESS_MANAGER held, while the thread is in a
    /// stop, and taken back when it lets go: whether it sees the thread's
    /// calls, and whether it steps the thread, which the end of a call ends.
    pub fn set_traced(&self, calls: bool, step: bool) {
        for (bit, on) in [(TRACED, calls), (STEPPED, step)] {
            if on {
                self.work.fetch_or(bit, Ordering::Relaxed);
            } else {
                self.work.fetch_and(!bit, Ordering::Relaxed);
            }
        }
    }

    fn newest(&self) -> Option<&Filter> {
        // SAFETY: null, or a filter this hook keeps allocated (`newest`'s
        // comment) until the thread, the only caller, has run for the last
        // time. It is not changed once published.
        unsafe { self.newest.load(Ordering::Acquire).as_ref() }
    }

    fn shared(&self) -> Option<Arc<Filter>> {
        self.newest().map(|filter| {
            let filter: *const Filter = filter;
            // SAFETY: the pointer came from `Arc::into_raw`, and the hook
            // holds a reference to the filter for as long as `self` lives.
            unsafe {
                Arc::increment_strong_count(filter);
                Arc::from_raw(filter)
            }
        })
    }

    /// How many filters the thread has.
    pub fn count(&self) -> u32 {
        self.count.load(Ordering::Relaxed)
    }

    /// The verdict of the thread's filters; Allow without one.
    pub fn verdict(&self, data: &[u32; DATA_WORDS]) -> Verdict {
        self.newest().map_or(Verdict::Allow, |filter| filter.verdict(data))
    }

    /// Install `program` ahead of the thread's filters: ENOMEM without
    /// memory, or past `MAX_TOTAL`. The caller holds PROCESS_MANAGER, as each
    /// that puts a filter into a hook does.
    pub fn add(&self, program: Program) -> Result<(), i32> {
        let older = self.shared();
        let len = program.0.len();
        let held = older.as_ref().map_or(0, |filter| filter.cost);
        if held + len > MAX_TOTAL {
            return Err(ENOMEM);
        }
        let before = older.as_ref().map_or(core::ptr::null(), Arc::as_ptr).cast_mut();
        let count = older.as_ref().map_or(0, |filter| filter.count) + 1;
        let filter = Filter { program, older, count, cost: held + len + FILTER_COST };
        let filter = Arc::into_raw(Arc::try_new(filter).map_err(|_| ENOMEM)?).cast_mut();
        // PROCESS_MANAGER keeps rivals away. Were that to change, this must not
        // drop a filter it has not chained.
        match self.newest.compare_exchange(before, filter, Ordering::AcqRel, Ordering::Acquire) {
            Ok(before) => {
                self.count.store(count, Ordering::Relaxed);
                self.work.fetch_or(FILTERED, Ordering::Release);
                if !before.is_null() {
                    // SAFETY: the hook's own reference to the filter it held.
                    // The new filter holds another, so the older one stays.
                    drop(unsafe { Arc::from_raw(before) });
                }
                Ok(())
            }
            Err(_) => {
                // SAFETY: the reference `into_raw` gave up above; not published.
                drop(unsafe { Arc::from_raw(filter) });
                Err(ENOMEM)
            }
        }
    }

    /// Whether this thread can take the filters of `caller`, which is the running
    /// thread's hook: it has none, or those that `caller` has had too. The caller
    /// holds PROCESS_MANAGER.
    pub fn can_follow(&self, caller: &Self) -> bool {
        // Compared and not read: it is another thread's.
        let newest = self.newest.load(Ordering::Acquire).cast_const();
        newest.is_null()
            || caller.newest().is_some_and(|filter| filter.chain().any(|older| core::ptr::eq(older, newest)))
    }

    /// Give this thread the filters of `caller`, the running thread's hook, from
    /// its next system call on. It `can_follow`, by the same hold of
    /// PROCESS_MANAGER. The thread may be running its filters now: what it reads
    /// is in the chain that it gets.
    pub fn follow(&self, caller: &Self) {
        let Some(filter) = caller.shared() else {
            return;
        };
        let count = filter.count;
        let before = self.newest.swap(Arc::into_raw(filter).cast_mut(), Ordering::AcqRel);
        self.count.store(count, Ordering::Relaxed);
        self.work.fetch_or(FILTERED, Ordering::Release);
        if !before.is_null() {
            // SAFETY: the hook's own reference to the filter it held. The chain
            // that replaced it holds another.
            drop(unsafe { Arc::from_raw(before) });
        }
    }

    /// The hook a thread or process this thread creates starts with.
    pub fn for_child(&self) -> Self {
        let Some(filter) = self.shared() else {
            return Self::default();
        };
        Self {
            work: AtomicU32::new(FILTERED),
            count: AtomicU32::new(filter.count),
            newest: AtomicPtr::new(Arc::into_raw(filter).cast_mut()),
        }
    }

    /// Give a new process's thread, which has not run and has no filter, the
    /// hook its creator made for it.
    pub fn start_with(&self, mut inherited: Self) {
        let newest = core::mem::replace(inherited.newest.get_mut(), core::ptr::null_mut());
        if !newest.is_null() {
            // What this replaces is null. A filter there would stay allocated.
            self.newest.store(newest, Ordering::Release);
            self.work.fetch_or(FILTERED, Ordering::Relaxed);
            self.count.store(*inherited.count.get_mut(), Ordering::Relaxed);
        }
    }

    /// Free the filters of a thread that has gone. `count` still tells how many
    /// it had.
    ///
    /// # Safety
    ///
    /// The thread has run for the last time: no call that reads the filters
    /// (`verdict`, `add`, `for_child`, `can_follow` and `follow` as the caller) is
    /// under way or follows.
    pub unsafe fn release(&self) {
        let newest = self.newest.swap(core::ptr::null_mut(), Ordering::AcqRel);
        if !newest.is_null() {
            // SAFETY: the hook's own reference, given up here, once: the swap
            // took it out. By the contract nobody reads the filter any more.
            drop(unsafe { Arc::from_raw(newest) });
        }
    }
}

impl Drop for EntryHook {
    fn drop(&mut self) {
        // SAFETY: nobody else has the hook.
        unsafe { self.release() }
    }
}

/// Run by tools/process-needs-host-tests. The expected answers are those a
/// Linux 7.0 kernel gave the same programs, unless a test says otherwise.
#[cfg(test)]
mod tests {
    use super::*;

    const NUMBER: u64 = 173;
    const IP: u64 = 0xffff_1234_5678_9abc;
    const ARGS: [u64; 6] = [0x1111_2222_3333_4444, 1, 2, 3, 4, 0x5555_6666_7777_8888];

    fn insn(code: u16, k: u32) -> Insn {
        Insn { code, jt: 0, jf: 0, k }
    }

    fn jump(code: u16, k: u32, jt: u8, jf: u8) -> Insn {
        Insn { code, jt, jf, k }
    }

    fn compile(insns: &[Insn]) -> Result<Program, i32> {
        let mut compiler = Compiler::new(insns.len())?;
        for &insn in insns {
            compiler.push(insn)?;
        }
        compiler.finish()
    }

    fn accepted(insns: &[Insn]) -> bool {
        match compile(insns) {
            Ok(_) => true,
            Err(errno) => {
                assert_eq!(errno, EINVAL);
                false
            }
        }
    }

    /// The program's return value, `body` followed by BPF_RET of A.
    fn run(body: &[Insn]) -> u32 {
        let mut insns = body.to_vec();
        insns.push(insn(code::RET_A, 0));
        compile(&insns).unwrap().run(&data(NUMBER, IP, ARGS))
    }

    fn returns(value: u32) -> Program {
        compile(&[insn(code::RET_K, value)]).unwrap()
    }

    fn hook(values: &[u32]) -> EntryHook {
        let hook = EntryHook::default();
        for &value in values {
            hook.add(returns(value)).unwrap();
        }
        hook
    }

    fn answer(hook: &EntryHook) -> Verdict {
        hook.verdict(&data(NUMBER, IP, ARGS))
    }

    #[test]
    fn k51_only_the_filter_instructions_are_accepted() {
        // Each code with k 0 and 1, between two scratch stores and a return.
        const BOTH: &[u16] = &[
            0x00, 0x01, 0x02, 0x03, 0x04, 0x06, 0x07, 0x0c, 0x14, 0x15, 0x16, 0x1c, 0x1d, 0x24, 0x25, 0x2c, 0x2d,
            0x35, 0x3c, 0x3d, 0x44, 0x45, 0x4c, 0x4d, 0x54, 0x5c, 0x60, 0x61, 0x64, 0x6c, 0x74, 0x7c, 0x80, 0x81,
            0x84, 0x87, 0xa4, 0xac,
        ];
        let end = insn(code::RET_K, RET_ALLOW);
        for code in 0..=0x1ffu16 {
            for k in [0, 1] {
                let want = BOTH.contains(&code) || matches!((code, k), (0x05 | 0x20, 0) | (0x34, 1));
                let program = [insn(code::ST, 0), insn(code::ST, 1), insn(code, k), end];
                assert_eq!(accepted(&program), want, "{code:#x} k {k}");
            }
        }
    }

    #[test]
    fn k51_operands_and_lengths_are_bounded() {
        let end = insn(code::RET_K, RET_ALLOW);
        for (k, want) in [
            (0, true), (4, true), (60, true), (2, false), (61, false), (64, false), (68, false),
            (0xffff_fffc, false), (0xffff_f000, false),
        ] {
            assert_eq!(accepted(&[insn(code::LD_ABS, k), end]), want, "offset {k:#x}");
        }
        for code in [code::ST, code::STX, code::LD_MEM, code::LDX_MEM] {
            assert!(accepted(&[insn(code, 15), end]));
            for k in [16, 0x100, u32::MAX] {
                assert!(!accepted(&[insn(code, k), end]), "{code:#x} word {k:#x}");
            }
        }
        for (code, k, want) in [(code::DIV, 0, false), (code::LSH, 31, true), (code::LSH, 32, false), (code::RSH, 32, false)] {
            assert_eq!(accepted(&[insn(code, k), end]), want, "{code:#x} by {k}");
        }
        // A jump reaches only a later instruction of the program, whatever k is.
        for (k, want) in [(0, true), (1, false), (0x7fff_fffe, false), (u32::MAX - 1, false), (u32::MAX, false), (0x1_0000, false)] {
            assert_eq!(accepted(&[insn(code::JA, k), end]), want, "ja {k:#x}");
        }
        for (jt, jf) in [(1, 0), (0, 1), (255, 0), (0, 255)] {
            assert!(!accepted(&[jump(code::JEQ, 0, jt, jf), end]));
            assert!(!accepted(&[jump(code::JEQ | code::X, 0, jt, jf), end]));
        }
        // It ends in a return.
        for last in [code::JA, code::JEQ, code::LD_IMM, code::TAX] {
            assert!(!accepted(&[end, insn(last, 0)]));
        }
        assert!(!accepted(&[]));
        assert!(accepted(&vec![end; MAX_LEN]));
        assert!(!accepted(&vec![end; MAX_LEN + 1]));
        // Fewer or more instructions than the length given.
        let mut short = Compiler::new(2).unwrap();
        short.push(end).unwrap();
        assert!(short.finish().is_err());
        let mut long = Compiler::new(1).unwrap();
        long.push(end).unwrap();
        assert_eq!(long.push(end), Err(EINVAL));
    }

    #[test]
    fn k51_programs_compute_what_bpf_gives() {
        let a = |k| insn(code::LD_IMM, k);
        let x = |k| insn(code::LDX_IMM, k);
        let by_x = |code| insn(code | code::X, 0);
        for (body, want) in [
            (&[][..], 0),
            (&[a(1), insn(code::SUB, 2)], u32::MAX),
            (&[a(u32::MAX), insn(code::ADD, 2)], 1),
            (&[a(1 << 31), insn(code::MUL, 2)], 0),
            (&[a(7), x(2), by_x(code::DIV)], 3),
            // Division by an X of 0 ends the filter with 0, not A.
            (&[a(77), x(0), by_x(code::DIV), insn(code::OR, 9)], 0),
            (&[a(5), x(32), by_x(code::LSH)], 5),
            (&[a(5), x(33), by_x(code::LSH)], 10),
            (&[a(5), x(32), by_x(code::RSH)], 5),
            (&[a(0b1100), insn(code::AND, 0b0110)], 0b0100),
            (&[a(0b1100), insn(code::OR, 0b0110)], 0b1110),
            (&[a(0b1100), insn(code::XOR, 0b0110)], 0b1010),
            (&[a(1), insn(code::NEG, 0)], u32::MAX),
            (&[a(8), insn(code::TAX, 0), a(1), insn(code::TXA, 0)], 8),
            (&[insn(code::LD_LEN, 0)], 64),
            (&[insn(code::LDX_LEN, 0), insn(code::TXA, 0)], 64),
            (&[a(6), insn(code::ST, 15), a(0), insn(code::LD_MEM, 15)], 6),
            (&[x(6), insn(code::STX, 3), insn(code::LDX_MEM, 3), insn(code::TXA, 0)], 6),
            // Scratch memory starts at 0 (Linux refuses this program).
            (&[a(6), insn(code::LD_MEM, 2)], 0),
        ] {
            assert_eq!(run(body), want, "{body:?}");
        }
        // Tests are unsigned, and take the true or the false offset.
        for (code, value, k, holds) in [
            (code::JEQ, 5, 5, true), (code::JEQ, 5, 6, false),
            (code::JGT, u32::MAX, 1, true), (code::JGT, 5, 5, false),
            (code::JGE, 5, 5, true), (code::JGE, 4, 5, false),
            (code::JSET, 6, 2, true), (code::JSET, 6, 9, false),
        ] {
            let tail = [insn(code::RET_K, 100), insn(code::RET_K, 200)];
            for test in [&[a(value), jump(code, k, 0, 1)][..], &[a(value), x(k), jump(code | code::X, !k, 0, 1)]] {
                assert_eq!(run(&[test, &tail].concat()), if holds { 100 } else { 200 }, "{code:#x} {value} {k}");
            }
        }
        assert_eq!(run(&[insn(code::JA, 1), insn(code::RET_K, 1), a(2)]), 2);
    }

    #[test]
    fn k51_a_filter_reads_the_call() {
        let word = |offset| run(&[insn(code::LD_ABS, offset)]);
        assert_eq!([0, 4].map(word), [173, ARCH]);
        assert_eq!([8, 12].map(word), [0x5678_9abc, 0xffff_1234]);
        assert_eq!([16, 20, 24, 28].map(word), [0x3333_4444, 0x1111_2222, 1, 0]);
        assert_eq!([56, 60].map(word), [0x7777_8888, 0x5555_6666]);
        // nr is an int.
        assert_eq!(data(1 << 32 | 173, 0, [0; 6])[0], 173);
    }

    #[test]
    fn k51_return_values_become_verdicts() {
        for (value, want) in [
            (RET_ALLOW, Verdict::Allow),
            (RET_ALLOW | 0xffff, Verdict::Allow),
            (RET_KILL_THREAD, Verdict::KillThread),
            (7, Verdict::KillThread),
            (RET_KILL_PROCESS, Verdict::KillProcess),
            (RET_ERRNO, Verdict::Errno(0)),
            (RET_ERRNO | 1, Verdict::Errno(1)),
            (RET_ERRNO | 512, Verdict::Errno(512)),
            (RET_ERRNO | 4095, Verdict::Errno(4095)),
            (RET_ERRNO | 4096, Verdict::Errno(4095)),
            (RET_ERRNO | 0xffff, Verdict::Errno(4095)),
            // No such action.
            (0x0001_0000, Verdict::KillProcess),
            (0x7ffe_0000, Verdict::KillProcess),
            (0x8001_0000, Verdict::KillProcess),
            (0xffff_0000, Verdict::KillProcess),
            (RET_TRACE, Verdict::Trace(0)),
            (RET_TRACE | 0xffff, Verdict::Trace(0xffff)),
            // TRAP, USER_NOTIF, and LOG, which Breenix does not have.
            (0x0003_0000, Verdict::KillProcess),
            (0x7fc0_0000, Verdict::KillProcess),
            (0x7ffc_0000, Verdict::KillProcess),
        ] {
            assert_eq!(answer(&hook(&[value])), want, "{value:#x}");
            let actions = [RET_ALLOW, RET_TRACE, RET_KILL_THREAD, RET_KILL_PROCESS, RET_ERRNO];
            assert_eq!(has_action(value), actions.contains(&value));
        }
    }

    #[test]
    fn k51_the_strictest_filter_decides() {
        // Installed first to last.
        for (values, want) in [
            (&[RET_ERRNO | 5, RET_ERRNO | 6][..], Verdict::Errno(6)),
            (&[RET_ERRNO | 5, RET_ALLOW], Verdict::Errno(5)),
            (&[RET_ERRNO | 5, RET_TRACE | 6], Verdict::Errno(5)),
            (&[RET_TRACE | 6, RET_ALLOW], Verdict::Trace(6)),
            (&[RET_ALLOW, RET_ERRNO | 6], Verdict::Errno(6)),
            (&[RET_ERRNO | 5, RET_KILL_THREAD], Verdict::KillThread),
            (&[RET_KILL_THREAD, RET_ERRNO | 5], Verdict::KillThread),
            (&[RET_KILL_THREAD, RET_KILL_PROCESS], Verdict::KillProcess),
            (&[RET_KILL_PROCESS, RET_KILL_THREAD, RET_ALLOW], Verdict::KillProcess),
            (&[0x0006_0000, RET_ERRNO | 5], Verdict::Errno(5)),
        ] {
            assert_eq!(answer(&hook(values)), want, "{values:x?}");
        }
    }

    #[test]
    fn k51_a_child_starts_with_its_creators_filters_and_shares_no_later_one() {
        let parent = EntryHook::default();
        assert!(!parent.armed() && !parent.for_child().armed());
        assert_eq!((answer(&parent), parent.count()), (Verdict::Allow, 0));
        parent.add(returns(RET_ERRNO | 5)).unwrap();
        let child = EntryHook::default();
        child.start_with(EntryHook::default());
        assert!(!child.armed());
        // A spawned process's thread; fork and clone take `for_child` itself.
        child.start_with(parent.for_child());
        assert!(parent.armed() && child.armed() && parent.for_child().armed());
        child.add(returns(RET_KILL_THREAD)).unwrap();
        parent.add(returns(RET_ERRNO | 6)).unwrap();
        assert_eq!((answer(&parent), parent.count()), (Verdict::Errno(6), 2));
        assert_eq!((answer(&child), child.count()), (Verdict::KillThread, 2));
        // The first filter: one reference from each of the two newer ones, and `first`'s.
        let first = child.newest().unwrap().older.clone().unwrap();
        assert_eq!(Arc::strong_count(&first), 3);
        drop(parent);
        assert_eq!(answer(&child), Verdict::KillThread);
        let newest = child.shared().unwrap();
        drop(child);
        assert_eq!((Arc::strong_count(&newest), Arc::strong_count(&first)), (1, 2));
        drop(newest);
        assert_eq!(Arc::strong_count(&first), 1);
    }

    /// SECCOMP_FILTER_FLAG_TSYNC: another thread takes the caller's filters when
    /// its own are among them, and keeps what it has when they are not.
    #[test]
    fn a_thread_follows_one_whose_filters_hold_its_own() {
        let caller = hook(&[RET_ALLOW, RET_ERRNO | 5]);
        let (bare, before) = (EntryHook::default(), caller.for_child());
        let older = before.shared().unwrap();
        let other = hook(&[RET_ALLOW]);
        caller.add(returns(RET_ERRNO | 6)).unwrap();
        let ahead = caller.for_child();
        ahead.add(returns(RET_ALLOW)).unwrap();
        assert!(!other.can_follow(&caller) && !ahead.can_follow(&caller));
        assert!(!before.can_follow(&EntryHook::default()) && bare.can_follow(&EntryHook::default()));
        for thread in [&bare, &before, &caller.for_child()] {
            assert!(thread.can_follow(&caller));
            thread.follow(&caller);
            assert!(thread.armed());
            assert_eq!((answer(thread), thread.count()), (Verdict::Errno(6), 3));
        }
        // What the second thread was reading is held by the chain it has now:
        // this test, and the newest filter.
        assert_eq!(Arc::strong_count(&older), 2);
        drop((caller, bare, ahead));
        assert_eq!(answer(&before), Verdict::Errno(6));
        drop(before);
        assert_eq!(Arc::strong_count(&older), 1);
    }

    /// A pidfd keeps the hook of a thread that has gone, and not its filters (#4515).
    #[test]
    fn the_filters_go_with_the_thread_and_their_number_stays() {
        let thread = Arc::new(hook(&[RET_ALLOW, RET_ERRNO | 5]));
        let (pidfd, child) = (thread.clone(), thread.for_child());
        let newest = thread.shared().unwrap();
        // SAFETY: this test makes no later call for the thread's filters.
        unsafe { thread.release() };
        assert_eq!(Arc::strong_count(&newest), 2, "the child's and this test's");
        drop(thread);
        assert_eq!((pidfd.count(), child.count()), (2, 2));
        assert_eq!(answer(&child), Verdict::Errno(5));
        drop(child);
        assert_eq!(Arc::strong_count(&newest), 1);
        drop(pidfd);
        assert_eq!(Arc::strong_count(&newest), 1);
    }

    /// seccomp(2)'s limit, by the page's count: 32768 instructions, with 4
    /// more for each filter already there. The longest chain is freed on a
    /// stack no larger than a kernel stack.
    #[test]
    fn k51_the_chain_is_bounded_and_freed_without_recursion() {
        let installs = |len: usize| {
            let hook = EntryHook::default();
            let program = || compile(&vec![insn(code::RET_K, RET_ALLOW); len]).unwrap();
            while hook.add(program()).is_ok() {}
            assert_eq!(hook.add(program()), Err(ENOMEM));
            assert_eq!(answer(&hook), Verdict::Allow);
            hook.count()
        };
        assert_eq!(installs(4096), 7);
        let chain = std::thread::Builder::new().stack_size(64 * 1024).spawn(move || installs(1)).unwrap();
        assert_eq!(chain.join().unwrap(), 6554);
    }
}
