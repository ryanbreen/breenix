pub(super) fn remember_display_mode() {
    let (r, modes) = gpu::modes();
    DISPLAY_MODE.store(if r == 0 { modes.current } else { u32::MAX }, core::sync::atomic::Ordering::Relaxed);
}

/// Take custody and restore the mode selected when this stage started. A case
/// takes its own owner entry before selecting it; a kernel-screen giveback is
/// still free to restore the kernel's default in between.
pub(super) fn take_display() -> Result<(), String> {
    graphics::take_over_display().map_err(|e| std::format!("stage display ownership: {e:?}"))?;
    let wanted = DISPLAY_MODE.load(core::sync::atomic::Ordering::Relaxed);
    let (r, modes) = gpu::modes();
    if r != 0 || wanted >= modes.count {
        return Err(std::format!("stage mode catalogue: errno {}, requested {wanted}", -r));
    }
    if modes.current != wanted {
        let r = gpu::set_mode(wanted);
        if r != 0 { return Err(std::format!("stage SET_MODE: errno {}", -r)); }
    }
    Ok(())
}
/// Create the stage's GPU objects before the memory record's first sample, as the first
/// draw would, so both samples count them, and read the scanout's record into the kept
/// buffer, so the first frame's notice decodes a real record.
pub(super) fn prepare() -> Result<(), String> {
    take_display()?;
    let pid = process::getpid().map_err(|e| e.to_string())?.raw() as u64;
    let seen = {
        let mut guard = GPU.lock().unwrap();
        if guard.as_ref().is_none_or(|g| g.pid != pid) {
            *guard = Some(Gpu::new(pid)?);
        }
        let g = guard.as_mut().ok_or("stage GPU objects missing")?;
        let (r, modes) = gpu::modes();
        if r != 0 { return Err(std::format!("stage MODES: errno {}", -r)); }
        if modes.scanout_resource == 0 {
            // SET_MODE may leave the native console allocation outside the shared
            // binding. Establish the stage's own written target before observing.
            use gpu::abi::stream::encode;
            let mut stream = Vec::new();
            encode::begin(&mut stream, g.canvas);
            encode::clear(&mut stream, 0xFF00_0000);
            g.run(&stream, "stage initial canvas")?;
            g.present(false)?;
        }
        observe(&mut g.seen)?
    };
    // The font, too, is in both samples.
    FONT.lock().unwrap().ready().map_err(|e| std::format!("stage font: {e:?}"))?;
    if let Some(s) = SHOW.lock().unwrap().as_mut() {
        s.observation = Observation { backend: seen.backend, flags: seen.flags, boundary: seen.boundary };
        // And the painter's wall, glyph atlas and context: the first frame makes them.
        s.draw(0)?;
    }
    Ok(())
}

/// The cases whose property is the panel cursor, which the stage's compositor draws (ruling
/// B35): the display stays with the stage while they run.
const STAGE_CUSTODY: [&str; 2] = ["panel/cursor-restore", "panel/cursor-trail-detected"];

/// The cases whose property is the run stage's own frames, which the runner draws for them
/// (`remote`): the display stays with the stage while they run.
const LIVE_CHECKS: [&str; 4] = ["panel/judged-frame-shown", "panel/serial-agreement", "panel/quiet-window", "panel/boundary-notice"];

/// Whether case `name`'s process takes the display over when it starts, nesting above the
/// stage.
pub(super) fn case_takes_display(name: &str) -> bool {
    !STAGE_CUSTODY.contains(&name) && !LIVE_CHECKS.contains(&name)
}

pub(super) fn take_case_display(gui: bool, name: &str) -> Result<(), String> {
    if gui && case_takes_display(name) { take_display() } else { Ok(()) }
}
