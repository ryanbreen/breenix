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
    Ok(())
}
