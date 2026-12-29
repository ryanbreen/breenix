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
/// and stays so when the mapping is made read-only.
fn private_copy() -> CaseResult {
    use std::os::fd::AsRawFd;
    let tmp = super::Tmp::new()?;
    let path = tmp.path("map");
    std::fs::write(&path, [7; 4096]).map_err(|e| e.to_string())?;
    let file = std::fs::File::open(&path).map_err(|e| e.to_string())?;
    let mapping = memory::mmap(core::ptr::null_mut(), 4096, PROT_READ | PROT_WRITE, MAP_PRIVATE, file.as_raw_fd(), 0)?;
    // SAFETY: the mapping just made, which can always be read.
    let read = || unsafe { mapping.cast::<u8>().read_volatile() };
    read();
    let mut dirty = vec![dirty_at(mapping as usize)?];
    // SAFETY: as above, and it is writable still.
    unsafe { mapping.cast::<u8>().write_volatile(1) };
    dirty.push(dirty_at(mapping as usize)?);
    memory::mprotect(mapping, 4096, PROT_READ)?;
    dirty.push(dirty_at(mapping as usize)?);
    read();
    dirty.push(dirty_at(mapping as usize)?);
    memory::munmap(mapping, 4096)?;
    check(dirty == [0, 4, 4, 4], &format!("kB dirty after a read, a write, mprotect, and another read: {dirty:?}"))
}

/// The dirty kilobytes of the mapping at `address`, as smaps has them.
fn dirty_at(address: usize) -> Result<u64, String> {
    let smaps = std::fs::read_to_string("/proc/self/smaps").map_err(|e| e.to_string())?;
    let start = format!("{address:08x}-");
    Ok(smaps
        .lines()
        .skip_while(|line| !line.starts_with(&start))
        .skip(1)
        .take_while(|line| !line.starts_with("VmFlags:"))
        .filter(|line| line.starts_with("Private_Dirty:") || line.starts_with("Shared_Dirty:"))
        .filter_map(|line| line.split_whitespace().nth(1)?.parse::<u64>().ok())
        .sum())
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
