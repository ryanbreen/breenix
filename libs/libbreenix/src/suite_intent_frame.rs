struct Frame { context: Option<bgl::Context>, texture: u64, target: u64, display: bool, stage: bool }
impl Drop for Frame {
    fn drop(&mut self) {
        if self.display { let _ = graphics::give_back_display(); }
        if self.target != 0 { let _ = gpu::resource_destroy(self.target); }
        if self.texture != 0 { let _ = gpu::resource_destroy(self.texture); }
    }
}

impl Frame {
    fn new(suite: &str) -> Self {
        Self { context: None, texture: 0, target: 0, display: false, stage: suite == "breengel" }
    }

    fn takeover(&mut self) -> Result<(), &'static str> {
        if self.stage {
            // Each page's giveback may have restored the kernel mode.
            crate::suite_stage::take_display().map_err(|_| "intent-display")?;
        } else {
            graphics::take_over_display().map_err(|_| "intent-display")?;
        }
        self.display = true;
        Ok(())
    }
}
