//! Process one request and release its scratch storage before reading again.
use std::{
    io::{self, Read, Write},
    time::Instant,
};
use ufs_abi::{Reply, Request, MAX_MESSAGE};

pub(super) fn serve_requests(
    dev: &mut (impl Read + Write),
    mut serve: impl FnMut(&Request<'_>, u64) -> (Result<Vec<u8>, i32>, u64),
    mut release_cache: impl FnMut(),
) -> Result<(), String> {
    let start = Instant::now();
    let mut input = vec![0; MAX_MESSAGE];
    let mut output = vec![0; MAX_MESSAGE];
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
