//! Process one request and release its scratch storage before reading again.
use std::{
    io::{self, Read, Write},
    time::Instant,
};
use ufs_abi::{Reply, Request, MAX_MESSAGE};

const PAGE: usize = 4096;

/// Write each page of `buffer`, so each of its pages is resident from now on.
/// A zero-filled block this large is its own mapping, whose pages become
/// resident only when written; the I/O buffers live as long as the daemon,
/// so written up front, its resident set does not depend on the size of the
/// last request or reply when a suite's memory is read (DEV-141(3)).
fn make_resident(buffer: &mut [u8]) {
    let base = buffer.as_mut_ptr();
    // Each PAGE-th byte, then the last: one byte in each page the buffer spans.
    for offset in (0..buffer.len()).step_by(PAGE).chain(buffer.len().checked_sub(1)) {
        // SAFETY: `offset` is below `buffer.len()`. A volatile write, which
        // the compiler keeps though the byte already reads 0.
        unsafe { base.add(offset).write_volatile(0) };
    }
}

/// Serve requests until the device ends.
pub(super) fn serve_requests(
    dev: &mut (impl Read + Write),
    mut serve: impl FnMut(&Request<'_>, u64) -> (Result<Vec<u8>, i32>, u64),
    mut release_cache: impl FnMut(),
) -> Result<(), String> {
    let start = Instant::now();
    let mut input = vec![0; MAX_MESSAGE];
    let mut output = vec![0; MAX_MESSAGE];
    // A large request or reply wrote up to 16 more pages of each buffer,
    // which then stayed resident: 33 pages over a suite's large saves and
    // reads (DEV-141(3)). Written now, they are resident at both readings.
    make_resident(&mut input);
    make_resident(&mut output);
    let mut reported_recoveries = 0;
    loop {
        // The daemon can wait here indefinitely. Return freed protocol/name
        // blocks instead of retaining their mappings for the lifetime of a mount.
        // The preceding iteration's reply payload has already been dropped;
        // live namespace entries and the reusable I/O buffers remain owned.
        release_cache();
        let n = match dev.read(&mut input) {
            Ok(0) => return Ok(()),
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(format!("read /dev/ufs: {e}")),
        };
        let req = Request::decode(&input[..n]).map_err(|_| "invalid ufs request")?;
        let now = start.elapsed().as_nanos().min(u64::MAX as u128) as u64;
        let (result, recoveries) = serve(&req, now);
        let (errno, payload) = match result {
            Ok(p) => (0, p),
            Err(e) => (-e, vec![]),
        };
        if recoveries != reported_recoveries {
            // One write, so one line where this is the kernel's log.
            let line = format!("smbfsd: SMB recoveries={recoveries}\n");
            let _ = io::stderr().write_all(line.as_bytes());
            reported_recoveries = recoveries;
        }
        let n = Reply {
            id: req.id,
            errno,
            payload: &payload,
        }
        .encode(&mut output)
        .map_err(|_| "invalid ufs reply")?;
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
