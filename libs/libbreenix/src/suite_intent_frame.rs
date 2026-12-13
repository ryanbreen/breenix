struct Frame { context: Option<bgl::Context>, texture: u64, target: u64 }
impl Drop for Frame {
    fn drop(&mut self) {
        if self.target != 0 { let _ = gpu::resource_destroy(self.target); }
        if self.texture != 0 { let _ = gpu::resource_destroy(self.texture); }
    }
}

impl Frame {
    fn new() -> Self {
        Self { context: None, texture: 0, target: 0 }
    }
}

struct Display { stage: bool, taken: bool }
impl Drop for Display {
    fn drop(&mut self) {
        if self.taken { let _ = graphics::give_back_display(); }
    }
}

impl Display {
    fn takeover(&mut self) -> Result<abi::Mode, &'static str> {
        // CURRENT_MODE alone can still report the exited case's mode.
        // MODES observes the restore before the new owner inherits its mode.
        if gpu::modes().0 != 0 { return Err("intent-mode"); }
        graphics::take_over_display().map_err(|_| "intent-display")?;
        self.taken = true;
        if self.stage {
            crate::suite_stage::take_display().map_err(|_| "intent-display")?;
        }
        gpu::current_mode().map_err(|_| "intent-mode")
    }
}
