//! Process one request and release its scratch storage before reading again.
use std::{
    io::{self, Read, Write},
    time::Instant,
};
use ufs_abi::{Reply, Request, MAX_MESSAGE};

const PAGE: usize = 4096;

/// Give the whole pages of `buffer`'s first `used` bytes to `discard`, and
/// reset `used`. Only pages inside the buffer's bounds are given, since the
/// allocator may place other data beside it.
fn discard_used(buffer: &mut [u8], used: &mut usize, discard: &mut impl FnMut(*mut u8, usize)) {
    let start = buffer.as_mut_ptr() as usize;
    let first = start.next_multiple_of(PAGE);
    let end = (start + core::mem::take(used)).next_multiple_of(PAGE).min((start + buffer.len()) & !(PAGE - 1));
    if end > first {
        discard(first as *mut u8, end - first);
    }
}

/// Serve requests until the device ends. `discard` gives a whole-page range
/// of the daemon's I/O buffers back to the system (MADV_DONTNEED): their
/// contents are scratch between requests.
pub(super) fn serve_requests(
    dev: &mut (impl Read + Write),
    mut serve: impl FnMut(&Request<'_>, u64) -> (Result<Vec<u8>, i32>, u64),
    mut release_cache: impl FnMut(),
    mut discard: impl FnMut(*mut u8, usize),
) -> Result<(), String> {
    let start = Instant::now();
    let mut input = vec![0; MAX_MESSAGE];
    let mut output = vec![0; MAX_MESSAGE];
    let (mut input_used, mut output_used) = (0, 0);
    let mut reported_recoveries = 0;
    loop {
        // The daemon can wait here indefinitely. Return freed protocol/name
        // blocks instead of retaining their mappings for the lifetime of a mount.
        // The preceding iteration's reply payload has already been dropped;
        // live namespace entries and the reusable I/O buffers remain owned.
        release_cache();
        // A large request or reply leaves up to 16 more pages of each buffer
        // resident; a suite's large saves and reads left 33 (DEV-141(3)).
        discard_used(&mut input, &mut input_used, &mut discard);
        discard_used(&mut output, &mut output_used, &mut discard);
        let n = match dev.read(&mut input) {
            Ok(0) => return Ok(()),
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(format!("read /dev/ufs: {e}")),
        };
        input_used = n;
        let req = Request::decode(&input[..n]).map_err(|_| "invalid ufs request")?;
        let now = start.elapsed().as_nanos().min(u64::MAX as u128) as u64;
        let (result, recoveries) = serve(&req, now);
        let (errno, payload) = match result {
            Ok(p) => (0, p),
            Err(e) => (-e, vec![]),
        };
        if recoveries != reported_recoveries {
            let _ = writeln!(io::stderr(), "SMB recoveries={recoveries}");
            reported_recoveries = recoveries;
        }
        let n = Reply {
            id: req.id,
            errno,
            payload: &payload,
        }
        .encode(&mut output)
        .map_err(|_| "invalid ufs reply")?;
        output_used = n;
        let written = loop {
            match dev.write(&output[..n]) {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                // A detach can race the operation whose reply we are sending.
                Err(e) if e.raw_os_error() == Some(107) => return Ok(()),
                x => break x.map_err(|e| format!("write /dev/ufs: {e}"))?,
            }
        };
        if written != n {
            return Err("short /dev/ufs reply".into());
        }
    }
}
