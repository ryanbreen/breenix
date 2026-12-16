//! Breenix clock discipline. See adjtimex(2) for units and mode combinations.
use std::io;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Request {
    Read,
    Rate {
        frequency: Option<i64>,
        tick: Option<i64>,
    },
    Offset(i64),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct State {
    pub offset: i64,
    pub frequency: i64,
    pub status: i32,
    pub tick: i64,
}

// Native word layout and mode values from kernel/src/time/discipline.rs
// and kernel/src/syscall/clocks.rs. SS_READ and SINGLESHOT stand alone.
pub fn adjust(request: Request) -> io::Result<State> {
    let mut tx = [0; 26];
    match request {
        Request::Read => tx[0] = 0xa001,
        Request::Offset(us) => {
            tx[0] = 0x8001;
            tx[1] = us;
        }
        Request::Rate { frequency, tick } => {
            if let Some(f) = frequency {
                tx[0] |= 0x0002;
                tx[2] = f;
            }
            if let Some(t) = tick {
                tx[0] |= 0x4000;
                tx[11] = t;
            }
        }
    }
    call(&mut tx)?;
    Ok(State {
        offset: tx[1],
        frequency: tx[2],
        status: tx[5] as i32,
        tick: tx[11],
    })
}

#[cfg(target_os = "breenix")]
fn call(tx: &mut [i64; 26]) -> io::Result<()> {
    // ADJTIMEX_SYSCALL_NUMBER in kernel/src/syscall/mod.rs.
    #[cfg(target_arch = "aarch64")]
    const NR: u64 = 171;
    #[cfg(target_arch = "x86_64")]
    const NR: u64 = 159;
    // SAFETY: tx is the full writable native timex for the duration of the call.
    let rc = unsafe { libbreenix::syscall::raw::syscall1(NR, tx.as_mut_ptr() as u64) };
    libbreenix::error::Error::from_syscall(rc as i64)
        .map(|_| ())
        .map_err(super::os_error)
}

#[cfg(not(target_os = "breenix"))]
fn call(_: &mut [i64; 26]) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

/// Read the rate consumed by the userspace realtime fast path, independently
/// of the parameters returned by adjtimex. Only this one atomic is sampled.
#[cfg(target_os = "breenix")]
pub fn published_rate() -> io::Result<i64> {
    use std::sync::atomic::{AtomicI64, Ordering};
    extern "C" {
        fn getauxval(kind: u64) -> u64;
    }
    // SAFETY: the kernel maps AT_BREENIX_CLOCK read-only for the process lifetime.
    let address = unsafe { getauxval(libbreenix::auxv::AT_BREENIX_CLOCK) };
    if address == 0 {
        return Err(io::Error::other("no shared clock page"));
    }
    // SAFETY: rate is the eighth aligned word in libbreenix/src/clock_page.rs.
    let rate = unsafe { &*(address as *const AtomicI64).add(7) };
    Ok(rate.load(Ordering::Acquire))
}

#[cfg(not(target_os = "breenix"))]
pub fn published_rate() -> io::Result<i64> {
    Err(io::ErrorKind::Unsupported.into())
}
