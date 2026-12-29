use breenix_suite::suite::{check, CaseResult};
use libbreenix::memory::{self, MAP_ANONYMOUS, MAP_PRIVATE, PROT_READ, PROT_WRITE};

pub fn run() -> CaseResult {
    let heap = memory::sbrk(4096);
    check(!heap.is_null(), "grow heap")?;
    let mapping = {
        memory::mmap(
            core::ptr::null_mut(),
            4096,
            PROT_READ | PROT_WRITE,
            MAP_PRIVATE | MAP_ANONYMOUS,
            -1,
            0,
        )?
    };
    unsafe { (mapping as *mut u8).write_volatile(1) };
    let stack = &mapping as *const _ as usize;
    for name in ["maps", "smaps"] {
        let data =
            std::fs::read_to_string(format!("/proc/self/{name}")).map_err(|e| e.to_string())?;
        let mut end = 0;
        let mut found = [false; 4];
        for row in data.lines() {
            let mut fields = row.split_whitespace();
            let Some((a, b)) = fields.next().and_then(|f| f.split_once('-')) else {
                continue;
            };
            let lo = usize::from_str_radix(a, 16).map_err(|e| e.to_string())?;
            let hi = usize::from_str_radix(b, 16).map_err(|e| e.to_string())?;
            check(lo >= end && hi > lo, row)?;
            end = hi;
            let perms = fields.next().unwrap_or("");
            found[0] |= (lo..hi).contains(&(run as *const () as usize)) && perms.contains('x');
            found[1] |= (lo..hi).contains(&(heap as usize)) && row.ends_with("[heap]");
            found[2] |= (lo..hi).contains(&stack) && row.ends_with("[stack]");
            found[3] |= (lo..hi).contains(&(mapping as usize)) && perms == "rw-p";
        }
        check(
            found.iter().all(|v| *v),
            &format!("{name} program heap stack mmap {found:?}"),
        )?;
        if name == "smaps" {
            check(
                data.contains("Rss:") && data.contains("VmFlags:"),
                "smaps details",
            )?;
        }
    }
    memory::munmap(mapping, 4096)?;
    private_copy()?;
    path_bytes()
}

/// proc_pid_smaps(5): a page of a private file mapping that the process has only read is clean. Once written it is dirty,
/// and stays so when the mapping is made read-only. Two processes that share it after a fork have half of it each, also
/// before one of them has touched it again.
fn private_copy() -> CaseResult {
    use std::os::fd::AsRawFd;
    let tmp = super::Tmp::new()?;
    let path = tmp.path("map");
    std::fs::write(&path, [7; 4096]).map_err(|e| e.to_string())?;
    let file = std::fs::File::open(&path).map_err(|e| e.to_string())?;
    let mapping = memory::mmap(core::ptr::null_mut(), 4096, PROT_READ | PROT_WRITE, MAP_PRIVATE, file.as_raw_fd(), 0)?;
    // SAFETY: the mapping just made, which can always be read.
    let read = || unsafe { mapping.cast::<u8>().read_volatile() };
    let own = || page_of("self", mapping as usize).map(|page| page[1] + page[2]);
    read();
    let mut dirty = vec![own()?];
    // SAFETY: as above, and it is writable still.
    unsafe { mapping.cast::<u8>().write_volatile(1) };
    dirty.push(own()?);
    let mut shared = vec![after_a_fork(mapping as usize, || ())?];
    memory::mprotect(mapping, 4096, PROT_READ)?;
    dirty.push(own()?);
    shared.push(after_a_fork(mapping as usize, || ())?);
    shared.push(after_a_fork(mapping as usize, || { read(); })?);
    dirty.push(own()?);
    memory::munmap(mapping, 4096)?;
    check(dirty == [0, 4, 4, 4], &format!("kB dirty after a read, a write, mprotect, and another read: {dirty:?}"))?;
    let half = [2, 0, 4];
    check(shared == [[half, half, [4, 4, 0]]; 3], &format!("kB of Pss, Private_Dirty, and Shared_Dirty after a fork, for the parent, the child, and the parent alone again, when written, protected, and read: {shared:?}"))
}

/// The page at `address` in this process and in a new child, after `touch` here, and in this process when the child has
/// ended.
fn after_a_fork(address: usize, touch: impl Fn()) -> Result<[[u64; 3]; 3], String> {
    use libbreenix::process::{fork, waitpid, ForkResult};
    use libbreenix::signal;
    let ForkResult::Parent(child) = fork().map_err(|e| e.to_string())? else {
        loop { let _ = signal::pause(); }
    };
    touch();
    let both = page_of("self", address).and_then(|here| Ok([here, page_of(&child.raw().to_string(), address)?]));
    signal::kill(child.raw() as i32, signal::SIGKILL).map_err(|e| e.to_string())?;
    waitpid(child.raw() as i32, core::ptr::null_mut(), 0).map_err(|e| e.to_string())?;
    let [here, there] = both?;
    // The memory of a process can go a little after its parent has waited for it.
    let mut alone = page_of("self", address)?;
    for _ in 0..500 {
        if alone[2] == 0 { break; }
        std::thread::sleep(std::time::Duration::from_millis(10));
        alone = page_of("self", address)?;
    }
    Ok([here, there, alone])
}

/// Pss, Private_Dirty, and Shared_Dirty in kB of a process's mapping at `address`, as smaps has them.
fn page_of(process: &str, address: usize) -> Result<[u64; 3], String> {
    let smaps = std::fs::read_to_string(format!("/proc/{process}/smaps")).map_err(|e| e.to_string())?;
    let start = format!("{address:08x}-");
    let of = |key: &str| {
        let row = smaps.lines().skip_while(|line| !line.starts_with(&start)).skip(1);
        let mut row = row.take_while(|line| !line.starts_with("VmFlags:"));
        row.find(|line| line.starts_with(key))?.split_whitespace().nth(1)?.parse().ok()
    };
    match ["Pss:", "Private_Dirty:", "Shared_Dirty:"].map(of) {
        [Some(pss), Some(private), Some(shared)] => Ok([pss, private, shared]),
        _ => Err(format!("no mapping at {address:x} in the smaps of {process}")),
    }
}

/// proc_pid_maps(5): newline is escaped, other bytes survive unlink.
pub fn path_bytes() -> CaseResult {
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;

    let tmp = super::Tmp::new()?;
    let mut path = tmp.dir.as_bytes().to_vec();
    path.extend_from_slice(b"/map\x80\n\xff");
    let path = std::ffi::OsStr::from_bytes(&path);
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|e| e.to_string())?;
    let result = file
        .set_len(4096)
        .map_err(|e| e.to_string())
        .and_then(|()| {
            memory::mmap(
                core::ptr::null_mut(),
                4096,
                PROT_READ,
                MAP_PRIVATE,
                file.as_raw_fd(),
                0,
            )
            .map_err(|e| e.to_string())
        });
    std::fs::remove_file(path).map_err(|e| e.to_string())?;
    let mapping = result?;
    drop(file);
    let mut expected = tmp.dir.as_bytes().to_vec();
    expected.extend_from_slice(b"/map\x80\\012\xff (deleted)");
    for name in ["maps", "smaps"] {
        let data = std::fs::read(format!("/proc/self/{name}")).map_err(|e| e.to_string())?;
        check(
            data.split(|b| *b == b'\n')
                .any(|row| row.ends_with(&expected)),
            name,
        )?;
    }
    memory::munmap(mapping, 4096)?;
    Ok(())
}
