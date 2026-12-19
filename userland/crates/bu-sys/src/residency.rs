use std::{fs::File, io, os::fd::AsRawFd};

#[cfg(not(target_os = "breenix"))]
extern "C" {
    fn mmap(addr: *mut u8, len: usize, prot: i32, flags: i32, fd: i32, offset: i64) -> *mut u8;
    fn mincore(addr: *mut u8, len: usize, pages: *mut u8) -> i32;
    fn munmap(addr: *mut u8, len: usize) -> i32;
}

/// Return the resident page count and native page size, without touching
/// file contents. Use bounded, page-aligned windows even on sparse files.
pub fn resident_pages(file: &File, len: u64) -> io::Result<(u64, u64)> {
    let page = crate::configuration::system(30)?
        .filter(|&n| n > 0)
        .ok_or(io::ErrorKind::Unsupported)? as u64;
    let mut count = 0;
    let mut offset = 0;
    while offset < len {
        let size = (len - offset).min(page * 4096);
        let mut vec = vec![0u8; size.div_ceil(page) as usize];
        let size = size as usize;
        #[cfg(not(target_os = "breenix"))]
        {
            // SAFETY: std has no mincore. Map a nonempty aligned window privately
            // with PROT_READ. Never dereference it, even if the file shrinks.
            let addr = unsafe {
                mmap(
                    std::ptr::null_mut(),
                    size,
                    1,
                    2,
                    file.as_raw_fd(),
                    offset as i64,
                )
            };
            if addr as isize == -1 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: the mapping is live and the vector holds one byte per page.
            let result = unsafe { mincore(addr, size, vec.as_mut_ptr()) };
            let error = (result != 0).then(io::Error::last_os_error);
            // SAFETY: release the exact window above, including on query failure.
            if unsafe { munmap(addr, size) } != 0 {
                return Err(io::Error::last_os_error());
            }
            if let Some(e) = error {
                return Err(e);
            }
        }
        #[cfg(target_os = "breenix")]
        {
            use libbreenix::{error::Error, memory, syscall::raw};
            #[cfg(target_arch = "aarch64")]
            const MINCORE: u64 = 232;
            #[cfg(target_arch = "x86_64")]
            const MINCORE: u64 = 27;
            let addr = memory::mmap(
                std::ptr::null_mut(),
                size,
                memory::PROT_READ,
                memory::MAP_PRIVATE,
                file.as_raw_fd(),
                offset as i64,
            )
            .map_err(crate::os_error)?;
            // SAFETY: std has no mincore. The mapping stays live and the vector
            // holds one writable byte for each page, including the partial tail.
            let result = unsafe {
                raw::syscall3(MINCORE, addr as u64, size as u64, vec.as_mut_ptr() as u64)
            };
            memory::munmap(addr, size).map_err(crate::os_error)?;
            Error::from_syscall(result as i64).map_err(crate::os_error)?;
        }
        count += vec.into_iter().filter(|v| v & 1 != 0).count() as u64;
        offset += size as u64;
    }
    Ok((count, page))
}
