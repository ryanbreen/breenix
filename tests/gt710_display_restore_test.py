"""Run shared ownership and console restoration with injected device receipts.

The production stack, binding publication, screen upload/bind/flush and native
adapter dispatch run on the host. Hardware latch/pixels stay with metal acceptance.
"""
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / 'tests'))
from gt710_gr_live_unwind_test import item


def x86_set_mode(display):
    """SET_MODE without the statements that only ARM64 has."""
    mode = re.sub(r'(?m)^ *#\[cfg\(target_arch = "aarch64"\)\]\n.*\n', '', item(display, 'pub(super) fn set_mode('))
    return mode.replace('#[cfg(target_arch = "x86_64")]', '')


def fixture_source(scripted_modes=False):
    display = (ROOT / 'kernel/src/gpu/display.rs').read_text()
    screen = (ROOT / 'kernel/src/gpu/screen.rs').read_text()
    screen += (ROOT / 'kernel/src/gpu/screen_bind.rs').read_text()
    device = (ROOT / 'kernel/src/gpu/dev.rs').read_text()
    source = (ROOT / 'kernel/src/gpu/mod.rs').read_text()
    linear = (ROOT / 'kernel/src/console/display/linear.rs').read_text()
    native = (ROOT / 'kernel/src/gpu/gk208/ce/readback.rs').read_text()
    fixture = (ROOT / 'tests/fixtures/gt710_display_restore.rs').read_text()
    definitions = display[display.index('pub(super) const PANEL_MODES:'):display.index('#[derive(Clone, Copy)]')]
    definitions += '\n#[derive(Clone, Copy)]\n' + item(display, 'pub(super) struct Binding')
    definitions += '\n' + item(display, 'pub(super) struct Owner')
    definitions += '\n' + item(display, 'pub(super) struct State')
    definitions += '\n' + item(display, 'impl State')
    methods = '\n'.join(item(display, marker) for marker in [
        'pub(super) fn native_console_restored(', 'pub(super) fn hold_scanout(',
        'fn unhold_scanouts_except(',
    ] if marker in display)
    methods = methods.replace('map_err(|_| ENOMEM)', 'map_err(|_| abi::errno::ENOMEM)')
    functions = '\n'.join(item(display, marker) for marker in [
        'pub(super) fn owner(', 'fn publish_owner(', 'pub(super) fn restored(',
        'pub(super) fn readable(', 'pub(super) fn binding(',
        'pub(super) fn activate_mode(', 'fn publish_mode(',
    ])
    functions += f'\ninclude!("{ROOT / "kernel/src/gpu/display_restore.rs"}");'
    if scripted_modes:
        functions += f'\ninclude!("{ROOT / "kernel/src/gpu/display_take.rs"}");'
        functions += '\n' + x86_set_mode(display)
    if 'fn activate_mode_report(' in display:
        functions += '\n' + item(display, 'fn activate_mode_report(')
        functions = functions.replace('    { activate_mode_report(mode).map(|_| ()).map_err(|report| report.errno) }',
                                      '    activate_mode_report(mode).map(|_| ()).map_err(|report| report.errno)')
    screen_methods = '\n'.join(item(screen, marker) for marker in [
        'fn fenced(', 'fn upload(', 'fn flush(', 'fn bind(', 'fn show(',
    ])
    screen_functions = '\n'.join(item(screen, marker) for marker in [
        'pub(super) fn show()', 'pub(super) fn show_saved()', 'pub(super) fn restore()',
        'pub(super) fn bind_saved(', 'pub(super) fn describe()',
    ])
    # Execute actual permission preflights, stopping before any user copy,
    # resource lookup, transition acquisition or device request.
    present = item(display, 'pub(super) fn present_as(')
    present = present[present.index('    if !owner(tgid)'):present.index('    // Wait for')]
    mode = item(display, 'pub(super) fn set_mode(')
    mode = mode[mode.index('    let tgid = caller()?;'):mode.index('    let detailed =')]
    readback = item(source, 'fn read_back_impl(')
    readback = (readback[readback.index('    let window ='):readback.index('    let deadline =')]
        + readback[readback.index('    let _presentation ='):readback.index('    let _scanout =')])
    replacements = {
        '"../../kernel/': f'"{ROOT}/kernel/',
        '// SCANOUT_HOLDS_IMPORT': 'use std::collections::BTreeSet;' if 'BTreeSet<u32>' in definitions else '',
        '// DEFINITIONS': definitions, '// CORE_METHODS': methods.replace('pub(super)', 'pub(crate)'),
        '// DISPLAY_FUNCTIONS': functions, '// SCREEN_METHODS': screen_methods,
        '// SCREEN_FUNCTIONS': screen_functions,
        '// FLUSH_RECT': item(device, 'pub fn flush_rect('),
        '// NATIVE_FLUSH_RECT': item(native, 'pub(crate) fn flush_rect(')
            .replace('super::super::adapter::Request', 'crate::Command')
            .replace('super::with_resources', 'with_resources')
            .replace('crate::gpu::dev::Tag', 'crate::Tag'),
        '// LINEAR_METHODS': '\n'.join([item(linear, marker) for marker in [
            'pub fn layout(', 'fn buffer(', 'pub fn available(', 'pub fn write(',
        ]] + ([item(linear, 'pub fn uses_gpu('), item(linear, 'pub fn begin_pass('), item(linear, 'fn gpu(')] if 'fn gpu(' in linear else [])),
        '// PRESENT_PERMISSION': present, '// MODE_PERMISSION': mode,
        '// READBACK_PERMISSION': readback,
        '// RESET_SCANOUT_HOLD': 'c.display.holds.push(22);' if 'pub holds: Vec<u32>' in definitions
            else 'c.display.holds.insert(22);',
        '// NATIVE_MODE': (
            'pub(crate) use crate::mode_attempt::ModeAttempt;\n'
            'pub(crate) fn set_mode(index: u32) -> Result<ModeAttempt, crate::abi::ModeReport> {\n'
            '    switch_mode(index);\n'
            '    Ok(ModeAttempt::new(index, crate::abi::mode_phase::RECORD, crate::now_ns(), [0; 4]))\n'
            '}' if 'fn activate_mode_report(' in display else
            "pub fn set_mode(index: u32) -> Result<(), &'static str> { switch_mode(index); Ok(()) }"
        ),
    }
    for marker, text in replacements.items():
        fixture = fixture.replace(marker, text)
    if 'ctx.early.insert_reserved(' in screen_methods:
        reserve = item(source, 'fn reserve_fence(').replace('map_err(|_| ENOMEM)', 'map_err(|_| abi::errno::ENOMEM)')
        fixture = fixture.replace('// RESERVE_FENCE', f'impl Context {{ {reserve} }}')
    else:
        fixture = fixture.replace('early:Rows<u32,()>', 'early:std::collections::BTreeSet<u32>')
    if 'Cow<' not in definitions:
        fixture = fixture.replace('borrow::Cow, ', '')
    if 'pub fn context_id(ctx: u32) -> u32' in device:
        fixture = fixture.replace('device_ctx:Option<u32>', 'device_ctx:u32')
        fixture = fixture.replace('fn context_id(c:u32)->Option<u32>{Some(c+1000)}', 'fn context_id(c:u32)->u32{c+1000}')
    if '.map(Request::Virgl)' not in replacements['// FLUSH_RECT']:
        fixture = fixture.replace('->Option<Command>{Some(Command{kind:"virgl",id,fence})}',
                                  '->Command{Command{kind:"virgl",id,fence}}')
    fixture = fixture.replace('#[cfg(target_arch = "x86_64")]', '')
    fixture = fixture.replace('    #[cfg(target_arch = "aarch64")]\n    { with_core(|c| publish_mode(c, mode)).ok_or(ENODEV) }', '')
    fixture = fixture.replace('#[cfg(target_arch = "aarch64")]\n        { true }', '')
    fixture = fixture.replace('{ !self.disabled.load(Ordering::Acquire) }', '!self.disabled.load(Ordering::Acquire)')
    if scripted_modes:
        fixture = fixture.replace('fn caller()->Result<u64,i64>{Ok(99)}',
                                  'fn caller()->Result<u64,i64>{Ok(GROUP.with(|g|g.get()))}')
        fixture = fixture.replace('impl Transition {',
                                  'impl Transition {fn for_mutation(_:u64)->Result<Self,i64>{Ok(Self)}')
        fixture = fixture.replace('pub(super) struct Transition;', 'pub(super) struct Transition;'
                                  'impl Drop for Transition{fn drop(&mut self){with_core(|c|c.display.changing=false);}}')
        fixture = fixture.replace('pub struct Presentation;',
                                  'pub fn take_display(_:u64,_:usize)->Result<(),i64>{Ok(())}\n'
                                  'pub fn take_display_nested(_:u64,_:usize)->Result<(),i64>{Ok(())}\n'
                                  'pub struct Presentation;')
        fixture = fixture.replace('c.native_console_restored();',
                                  'if NATIVE.with(|n|n.get()) { c.native_console_restored(); }')
    return fixture


class DisplayRestore(unittest.TestCase):
    def test_ownership_and_console_device_flow(self):
        fixture = fixture_source()
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory)
            (path / 'restore.rs').write_text(fixture)
            subprocess.run(['rustc', '--edition=2021', '--crate-name', 'gpu_abi',
                '--crate-type', 'rlib', str(ROOT / 'libs/gpu-abi/src/lib.rs'),
                '-o', str(path / 'libgpu_abi.rlib')], check=True)
            subprocess.run(['rustc', '--edition=2021', '--test', '-Dwarnings',
                '--extern', f'gpu_abi={path / "libgpu_abi.rlib"}', str(path / 'restore.rs'),
                '-o', str(path / 'restore')], check=True)
            subprocess.run([str(path / 'restore'), '--nocapture', '--test-threads=1'], check=True)

    def test_x86_entries_reach_shared_ownership_and_console(self):
        handlers = (ROOT / 'kernel/src/syscall/handlers.rs').read_text()
        for marker, call in [('pub fn sys_take_over_display(', 'if crate::gpu::display_active()'),
                             ('pub fn sys_give_back_display(', 'if crate::gpu::display_active()'),
                             ('pub(crate) fn console_owner_exited(', 'if crate::gpu::display_active()')]:
            function = item(handlers, marker)
            before = function[:function.index(call)].rstrip()
            self.assertFalse(before.endswith('#[cfg(target_arch = "aarch64")]'), marker)
        core = (ROOT / 'kernel/src/gpu/mod.rs').read_text()
        self.assertNotIn('#[cfg(target_arch = "aarch64")]\nmod compose;', core)
        display = (ROOT / 'kernel/src/gpu/display.rs').read_text()
        self.assertNotIn('#[cfg(target_arch = "aarch64")]\npub(super) fn give(', display)
        # Once native admission is active, normal console rows must go to the
        # shared backing, including the initially installed linear wrapper.
        linear = (ROOT / 'kernel/src/console/display/linear.rs').read_text()
        write = item(linear, 'pub fn write(')
        self.assertIn('gpu.write(', write)
        self.assertLess(write.index('gpu.write('), write.index('write_bands('))
        self.assertIn('gpu.flush(', linear)
        self.assertIn('gpu.settle(', item(linear, 'pub fn settle('))
        self.assertIn('gpu.read_line(', item(linear, 'pub fn read_line('))


if __name__ == '__main__':
    unittest.main()
