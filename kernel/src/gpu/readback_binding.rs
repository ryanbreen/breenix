fn require_readback_binding(target: u64) -> Result<(), Refused> {
    if target == 0
        && !with_core(|c| c.display.known && c.display.binding.is_some()).unwrap_or(false)
    {
        return Err(Refused::Eio(readback_reason::BINDING_UNKNOWN, 0));
    }
    Ok(())
}
