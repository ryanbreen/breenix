/// Evidence is not terminal text, a kernel log, or a boot producer's output.
pub fn screen_evidence_write(buf: &[u8]) -> Result<usize, i32> {
    if !crate::test_control::enabled() { return Err(38); }
    let caller = crate::window::Caller::current()?;
    if !caller.is_root() { return Err(1); }
    if buf.starts_with(screen_capture::REQUEST_MAGIC) {
        return screen_capture::write(buf);
    }
    if buf.starts_with(&gpu_abi::screen::CRC_MAGIC) {
        let request = gpu_abi::screen::CrcRequest::decode(buf).ok_or(22)?;
        crate::gpu::observe_screen_crc(request).map_err(|e| e as i32)?;
        return Ok(buf.len());
    }
    if buf.starts_with(&gpu_abi::screen::MAGIC) {
        let request = gpu_abi::screen::Request::decode(buf).ok_or(22)?;
        crate::gpu::observe_screen(request).map_err(|e| e as i32)?;
        return Ok(buf.len());
    }
    if buf.len() > 512 { return Err(22); }
    // x86 CASE and evidence share the serial FIFO; do not wait for the UART
    // while syscall entry has interrupts masked. ARM has a separate TTY queue.
    #[cfg(not(target_arch = "x86_64"))]
    crate::serial::drain_output();
    crate::serial::write_bytes_atomic(crate::serial::Writer::Evidence, buf);
    Ok(buf.len())
}
