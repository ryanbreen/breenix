"""The GPU core publishes the mode table installed for its device."""
from pathlib import Path
import subprocess
import tempfile
import unittest

from gt710_gr_live_unwind_test import item

ROOT = Path(__file__).resolve().parents[1]


class CoreModes(unittest.TestCase):
    def test_device_mode_table(self):
        gpu = ROOT / 'kernel/src/gpu'
        display = (gpu / 'display.rs').read_text()
        core = (gpu / 'mod.rs').read_text()
        targets = (gpu / 'window_targets.rs').read_text()
        native = (gpu / 'gk208/mod.rs').read_text()
        process = (gpu / 'gk208/ce/process.rs').read_text()
        for path in gpu.rglob('*.rs'):
            self.assertNotRegex(path.read_text(), r'\bMODES\s*(?:\[|\.iter\s*\()')
        screen = (gpu / 'screen.rs').read_text()
        self.assertIn('c.display.modes[display::KERNEL_MODE]', screen)
        self.assertNotRegex(screen, r'const (?:WIDTH|HEIGHT|PITCH)\b')
        self.assertIn('c.display.modes[c.display.mode as usize]', core)
        self.assertIn('c.display.modes[c.display.mode as usize]', targets)
        self.assertIn('modeset::display_modes(&modes)?', native)
        self.assertLess(native.index('native::runtime_rasters(&rom,&modes,route,head)?'), native.index('modeset::display_modes(&modes)?'))
        self.assertIn('install_native(native,', process)

        fixture = r'''
extern crate alloc;
extern crate gpu_abi as abi;
use std::cell::RefCell;
use abi::errno::{EINVAL, ENODEV, EINTR};
use abi::Plain;

#[allow(dead_code)] // The mode queries use the display state, not presentation.
mod display {
    use super::*;
    use alloc::borrow::Cow;
    @PANEL@
    @KERNEL_MODE@
    @DISPLAY_TYPES@
    @CURRENT@
    @MODES@
}
struct Core {
    display: display::State,
    queue_size: u16,
    status: u32,
    caps: Caps,
    dev: Option<Device>,
}
#[derive(Clone, Copy, Default)]
struct Caps { backend: u32, status: u32, missing: u32, max_width: u32, max_height: u32 }
thread_local! {
    static CORE: RefCell<Core> = RefCell::new(Core {
        display: display::State::new(), queue_size: 0, status: 0, caps: Caps::default(), dev: None,
    });
}
fn with_core<T>(f: impl FnOnce(&mut Core) -> T) -> Option<T> { Some(CORE.with(|core| f(&mut core.borrow_mut()))) }

// Model the hardware and syscall boundaries. Keep the real core install and mode queries.
mod gk208 {
    pub fn console_surface() -> Option<()> { Some(()) }
    pub mod adapter {
        pub struct Device;
        impl Device {
            pub fn caps(&self) -> super::super::Caps {
                use super::super::{abi, Caps};
                Caps { backend: abi::backend::GK208, status: abi::status::ADMITTED, ..Caps::default() }
            }
            pub fn needs_reset(&self) -> bool { false }
            pub fn queue_size(&self) -> u16 { 32 }
        }
    }
}
enum Device { Gk208(gk208::adapter::Device) }
use abi::capability;
fn native_console_backing(_: &()) -> Result<(), &'static str> { Ok(()) }
#[cfg(target_arch = "x86_64")]
mod arch { pub fn with_interrupts<T>(f: impl FnOnce() -> T) -> T { f() } }
#[cfg(target_arch = "x86_64")]
mod screen { pub fn await_binding() -> Result<(), i64> { Ok(()) } }
mod console {
    pub fn restoring(_: u64) -> bool { false }
    pub fn describe(_: &mut super::abi::Modes) {}
    pub fn request_repaint() {}
}
mod compose { pub fn register() {} }
mod dev { pub fn resource_id(_: u32) -> Option<u32> { None } }
fn now_ns() -> u64 { 0 }
#[allow(dead_code)] // The poll is immediately satisfied in this fixture.
enum Stop { Interrupted }
fn wait_for<T>(_: Option<u64>, _: bool, f: impl FnOnce(&mut Core) -> Option<T>) -> Result<T, Stop> {
    Ok(with_core(f).flatten().unwrap())
}
fn read_arg<T: Copy>(arg: u64, len: u64) -> Result<T, i64> {
    assert_eq!(len as usize, std::mem::size_of::<T>());
    Ok(unsafe { *(arg as *const T) })
}
fn write_arg<T: Copy>(arg: u64, value: &T) -> Result<(), i64> {
    unsafe { *(arg as *mut T) = *value; }
    Ok(())
}
@INSTALL@

fn mode(width: u32, height: u32, scale: u32) -> abi::Mode {
    abi::Mode { width, height, scale, reserved: 0 }
}
fn query() -> abi::Modes {
    let mut result = abi::Modes::ZERO;
    assert_eq!(display::modes(&mut result as *mut _ as u64, 256), Ok(0));
    let mut current = abi::Mode::ZERO;
    assert_eq!(display::current_mode(&mut current as *mut _ as u64, 16), Ok(0));
    assert_eq!(Some(current), result.current_mode());
    result
}
fn expect(report: &abi::Modes, entries: &[abi::Mode]) {
    assert_eq!((report.version, report.size), (1, 256));
    assert_eq!(report.count as usize, entries.len());
    assert_eq!(report.mode_list().map(|(_, entry)| entry).collect::<Vec<_>>(), entries);
}
fn main() {
    let panel = [mode(1280, 800, 1), mode(2560, 1600, 2)];
    let built_in = query();
    expect(&built_in, &panel);
    assert_eq!(built_in.current_mode(), Some(panel[1]));

    let native = [mode(1920, 1080, 1), mode(3840, 2160, 2), mode(1280, 720, 1), mode(2560, 1440, 2)];
    {
        let detected = native.to_vec();
        install_native(gk208::adapter::Device, detected).unwrap();
    }
    let installed = query();
    expect(&installed, &native);
    assert_eq!(installed.current_mode(), Some(native[1]));
    assert!(install_native(gk208::adapter::Device, panel.to_vec()).is_err());
    expect(&query(), &native);
    expect(&built_in, &panel);
    CORE.with(|core| core.borrow_mut().display = display::State::new());
    expect(&query(), &panel);
    expect(&installed, &native);
}
'''
        panel = display.index('pub(super) const PANEL_MODES:')
        for marker, source in {
            '@PANEL@': display[panel:display.index('];', panel) + 2],
            '@KERNEL_MODE@': next(line for line in display.splitlines() if 'const KERNEL_MODE:' in line),
            '@DISPLAY_TYPES@': display[display.index('#[derive(Clone, Copy)]'):display.index('/// What a `PRESENT`')],
            '@CURRENT@': item(display, 'pub(super) fn current_mode('),
            '@MODES@': item(display, 'pub(super) fn modes('),
            '@INSTALL@': item(core, 'pub(crate) fn install_native('),
        }.items():
            fixture = fixture.replace(marker, source)
        with tempfile.TemporaryDirectory(prefix='gt710-core-modes-') as tmp:
            source = Path(tmp) / 'modes.rs'
            source.write_text(fixture)
            executable = source.with_suffix('')
            abi = Path(tmp) / 'libgpu_abi.rlib'
            subprocess.run(['rustc', '--edition=2021', '-Dwarnings', '--crate-name', 'gpu_abi',
                            '--crate-type', 'rlib', ROOT / 'libs/gpu-abi/src/lib.rs', '-o', abi], check=True)
            subprocess.run(['rustc', '--edition=2021', '-Dwarnings', '--extern', f'gpu_abi={abi}',
                            source, '-o', executable], check=True)
            subprocess.run([executable], check=True)


if __name__ == '__main__':
    unittest.main()
