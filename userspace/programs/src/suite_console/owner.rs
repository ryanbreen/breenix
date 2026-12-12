use super::{require, Verdict};

/// What the display owner painted on the GPU core: a scanout target of the display's mode,
/// cleared to 0x3c3c3c and presented, kept while the owner holds the display.
pub(super) struct Painted {
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) context: u64,
    pub(super) target: u64,
}

impl Drop for Painted {
    fn drop(&mut self) {
        let _ = libbreenix::gpu::resource_destroy(self.target);
        let _ = libbreenix::gpu::context_destroy(self.context);
    }
}

pub(super) fn paint_owner() -> Verdict<Painted> {
    use libbreenix::gpu::{self, abi::{self, stream::encode}};
    let (width, height) = display_size()?;
    let context = gpu::context_create().map_err(|e| format!("GPU context: errno {}", -e))?;
    let target = match gpu::scanout_target_create(abi::format::B8G8R8A8, width, height) {
        Ok(t) => t,
        Err(e) => {
            let _ = gpu::context_destroy(context);
            return Err(format!("scanout target: errno {}", -e));
        }
    };
    let painted = Painted { width, height, context, target };
    let mut words = Vec::new();
    encode::begin(&mut words, target);
    encode::clear(&mut words, 0xFF3c_3c3c);
    let (r, sub) = gpu::submit(context, &words);
    require(r == 0, &format!("GPU clear: errno {}", -r))?;
    let (r, w) = gpu::wait(context, sub.fence, 2_000_000_000);
    require(r == 0, &format!("GPU clear wait: errno {}, status {}", -r, w.status))?;
    let (r, _) = gpu::present(context, target);
    require(r == 0, &format!("GPU present: errno {}", -r))?;
    Ok(painted)
}

/// The GPU core's current display mode.
pub(super) fn display_size() -> Verdict<(u32, u32)> {
    let (r, modes) = libbreenix::gpu::modes();
    require(r == 0, &format!("MODES: errno {}", -r))?;
    modes.current_mode().map(|m| (m.width, m.height)).ok_or_else(|| "MODES has no current mode".to_string())
}

/// The displayed screen, read back from the device by the display owner: the scanout's
/// pixels as 0xRRGGBB words, row after row.
pub(super) fn read_screen() -> Verdict<(Vec<u32>, usize)> {
    use libbreenix::gpu::{self, abi};
    let (width, height) = display_size()?;
    let mut bytes = vec![0u8; width as usize * height as usize * 4];
    let mut record = Box::new([0u8; abi::record::SIZE]);
    let r = gpu::readback(0, [0, 0, width, height], &mut bytes, width * 4, &mut record);
    require(r == 0, &format!("scanout readback: errno {}", -r))?;
    let words = bytes.chunks_exact(4).map(|p| u32::from_le_bytes([p[0], p[1], p[2], p[3]]) & 0x00ff_ffff).collect();
    Ok((words, width as usize))
}

/// The displayed pixels at each `(x, y)`, as 0xRRGGBB, read back from the device's scanout.
pub(super) fn displayed(points: &[(i32, i32)]) -> Verdict<Vec<u32>> {
    let (screen, width) = read_screen()?;
    Ok(points.iter().map(|&(x, y)| screen[y as usize * width + x as usize]).collect())
}
