// claim-lint:ok: docs/gui/breengel.md specifies this assertion; the GPU lanes supply its implementation.
/// The active physical mode owns every screen allocation and row index (B8).
pub(crate) fn screen_size() -> Result<(usize,usize), breenix_suite::suite::CaseError> {
    let modes=bgl::modes().map_err(|r|format!("gpu-display: MODES {}",outcome(r))).cite("18")?;
    ensure(modes.current<modes.count,"18","gpu-display: invalid current mode")?;
    let mode=&modes.current_mode().expect("MODES current index is listed");
    let (_,expected)=modes.scale2_mode().ok_or("scale-2 mode absent")?;
    ensure(*mode==expected,"18","gpu-display: required scale-2 mode is absent")?;
    Ok((mode.width as usize,mode.height as usize))
}

/// The whole composed screen and its observation record (`SCANOUT_READBACK`, as root).
pub(crate) fn screen() -> Result<(Vec<u8>, [u8; 1024]), breenix_suite::suite::CaseError> {
    let (width,height) = screen_size()?;
    screen_at(width,height)
}

/// The kernel console is observed after the last owner gives the display back.
/// Its default mode can differ from the composed stage's scale-2 mode.
pub(crate) fn console_screen() -> Result<(Vec<u8>, [u8; 1024]), breenix_suite::suite::CaseError> {
    let modes=bgl::modes().map_err(|r|format!("gpu-display: MODES {}",outcome(r))).cite("23.7")?;
    ensure(modes.owner_depth==0,"23.7","kernel console observation still has a display owner")?;
    let mode=modes.current_mode().ok_or("kernel console has no listed current mode").cite("23.7")?;
    screen_at(mode.width as usize,mode.height as usize)
}

fn screen_at(width: usize,height: usize) -> Result<(Vec<u8>, [u8; 1024]), breenix_suite::suite::CaseError> {
    let mut px = vec![0u8; width * height * 4];
    let mut rec = [0u8; 1024];
    let mut rb = libbreenix::window::abi::Readback::ZERO;
    rb.dst = px.as_mut_ptr() as u64;
    rb.dst_len = px.len() as u64;
    rb.record = rec.as_mut_ptr() as u64;
    rb.record_len = 1024;
    let r = match libbreenix::window::readback(&mut rb) { Ok(()) => 0, Err(libbreenix::error::Error::Os(e)) => -(e as i64) };
    if r < 0 {
        return Err(breenix_suite::suite::CaseError::Fail(format!("gpu-display: B13 48-byte SCANOUT_READBACK {} reason {} ({CONTRACT} section 20.1)", outcome(r), rb.reason)));
    }
    ensure(super::handoff::word(&rec,0)==2 && super::handoff::word(&rec,4)==1024,
        "20.1", "gpu-display: B13 window observation must decode core record v2")?;
    use libbreenix::gpu::abi::record;
    ensure(super::handoff::word(&rec,record::WIDTH) as usize==width
        && super::handoff::word(&rec,record::HEIGHT) as usize==height,
        "20.1","gpu-display: observation dimensions differ from the requested mode")?;
    Ok((px, rec))
}
