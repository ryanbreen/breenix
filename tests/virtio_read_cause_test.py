#!/usr/bin/env python3
"""E24 ledger 520(r): execute ARM wrapper error translation on the host."""
from pathlib import Path
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
REASON = 'Block MMIO request already in progress'


def block(source, start):
    at = source.index('{', start)
    depth = 1
    end = at + 1
    while depth:
        depth += (source[end] == '{') - (source[end] == '}')
        end += 1
    return source[start:end]


class VirtioReadCause(unittest.TestCase):
    def test_arm_wrapper_preserves_driver_failure(self):
        wrapper = (ROOT / 'kernel/src/block/virtio.rs').read_text()
        arm = wrapper.index('// ARM64 version:')
        method = block(wrapper, wrapper.index('fn read_blocks(', arm))
        write = block(wrapper, wrapper.index('fn write_blocks(', arm))
        start = block(wrapper, wrapper.index('fn start_write(', arm))
        errors = (ROOT / 'kernel/src/block/mod.rs').read_text()
        enum = '#[derive(Debug, Clone, Copy, PartialEq, Eq)]\n' + block(errors, errors.index('pub enum BlockError'))
        enum += '\n' + block(errors, errors.index("impl From<&'static str> for BlockError"))
        write_block = block(wrapper, wrapper.index('fn write_block(', arm))
        finish = block(wrapper, wrapper.index('fn finish_write(', arm))
        detail = ROOT / 'kernel/src/block/read_failure.rs'
        if detail.exists():
            types = f'#[path = "{detail}"] pub mod read_failure;\nuse read_failure::VirtioReadFailure;'
            failure = '''VirtioReadFailure {
                reason: "Block MMIO request already in progress", stage: "gate-cannot-sleep",
                device: 0, sector: 444976, bytes: 16384,
                thread: Some(73), context_count: 0, kill_custody: Some(1), in_irq_context: false,
                interrupts_enabled: true, timer_ready: true,
                gate_locked: true, gate_wedged: false, pending_token: 17, completed_token: 0, waiter_thread: 0,
                completed_desc: u32::MAX, completed_status: u32::MAX,
                used_idx: 9, last_used_idx: 9, device_status: 15,
            }'''
            error_type = 'VirtioReadFailure'
        else:
            types, failure, error_type = '', f'"{REASON}"', "&'static str"
        program = f'''
{types}
{enum}
use std::sync::atomic::{{AtomicUsize, Ordering::Relaxed}};
static INPUT: AtomicUsize = AtomicUsize::new(0);
static OUTPUT: AtomicUsize = AtomicUsize::new(0);
pub mod task {{ pub mod usage {{
    pub fn io(write: bool, bytes: usize) {{
        let counter = if write {{ &crate::OUTPUT }} else {{ &crate::INPUT }};
        counter.fetch_add(bytes, crate::Relaxed);
    }}
}} }}
mod block {{ pub struct WriteTicket {{ pub bytes: usize }} }}
mod stats {{ pub fn finish_started(_: Option<&'static crate::Stats>, _: usize, _: bool) {{}} }}
// The sectors whose write a kill ends at its wait, and the disk fails.
const KILLED: u64 = 7;
const FAILED: u64 = 8;
mod block_driver {{
    {"use super::VirtioReadFailure;" if detail.exists() else ""}
    pub fn read_sectors(_: usize, sector: u64, _: &mut [u8]) -> Result<(), {error_type}> {{
        if sector == 0 {{ Ok(()) }} else {{ Err({failure}) }}
    }}
    pub fn write_sectors(_: usize, sector: u64, _: &[u8]) -> Result<(), &'static str> {{
        match sector {{
            crate::KILLED => Err(crate::read_failure::KILLED_ERROR),
            crate::FAILED => Err("Device returned error status"),
            _ => Ok(()),
        }}
    }}
    pub fn write_sector(device: usize, sector: u64, bytes: &[u8; 512]) -> Result<(), &'static str> {{
        write_sectors(device, sector, bytes)
    }}
    pub fn start_write(device: usize, sector: u64, bytes: &[u8]) -> Result<Option<crate::block::WriteTicket>, &'static str> {{
        write_sectors(device, sector, bytes)?;
        Ok((sector == 0).then_some(crate::block::WriteTicket {{ bytes: bytes.len() }}))
    }}
    pub fn finish_write(_: usize, _: crate::block::WriteTicket) -> Result<(), &'static str> {{
        Err("Device returned error status")
    }}
}}
// The disk counters behind /proc/diskstats are not what this probe is about.
struct Stats;
enum Kind {{ Read, Write }}
struct Request;
impl Request {{
    fn begin(_: Option<&'static Stats>, _: Kind) -> Self {{ Self }}
    fn completed(self, _: usize) {{}}
    fn started(self) {{}}
}}
struct VirtioBlockWrapper {{ block_size: usize, device_index: usize, stats: Option<&'static Stats> }}
impl VirtioBlockWrapper {{
    fn num_blocks(&self) -> u64 {{ 1_000_000 }}
    {method}
    {write}
    {write_block}
    {start}
    {finish}
}}
fn main() {{
    let wrapper = VirtioBlockWrapper {{ block_size: 512, device_index: 0, stats: None }};
    let error = wrapper.read_blocks(444976, 32, &mut [0; 16384]).unwrap_err();
    assert_eq!(INPUT.load(Relaxed), 0);
    wrapper.read_blocks(0, 2, &mut [0; 4096]).unwrap();
    wrapper.write_blocks(0, 4, &[0; 4096]).unwrap();
    assert_eq!(INPUT.load(Relaxed), 1024);
    assert_eq!(OUTPUT.load(Relaxed), 2048);
    assert!(wrapper.start_write(1, &[0; 512]).unwrap().is_none());
    // None means the driver completed the write synchronously.
    assert_eq!(OUTPUT.load(Relaxed), 2560);
    let ticket = wrapper.start_write(0, &[0; 512]).unwrap().unwrap();
    assert_eq!(OUTPUT.load(Relaxed), 3072);
    // A write that a kill ended is no failure of the disk.
    for (sector, error) in [(KILLED, BlockError::KillClaimed), (FAILED, BlockError::IoError)] {{
        assert_eq!(wrapper.write_block(sector, &[0; 512]), Err(error));
        assert_eq!(wrapper.write_blocks(sector, 1, &[0; 512]), Err(error));
        assert_eq!(wrapper.start_write(sector, &[0; 512]).err(), Some(error));
    }}
    assert_eq!(wrapper.finish_write(ticket), Err(BlockError::IoError));
    assert_eq!(OUTPUT.load(Relaxed), 3072);
    let actual = format!("{{error:?}}");
    for expected in ["{REASON}", "gate-cannot-sleep", "context_count: 0",
        "pending_token: 17", "completed_desc: 4294967295", "completed_status: 4294967295",
        "device_status: 15"] {{ assert!(actual.contains(expected), "lost {{expected}}: {{actual}}"); }}
}}
'''
        with tempfile.TemporaryDirectory() as tmp:
            source, binary = Path(tmp) / 'probe.rs', Path(tmp) / 'probe'
            source.write_text(program)
            subprocess.run(['taskpolicy', '-b', 'rustc', '--edition=2021', '-Dwarnings',
                            str(source), '-o', str(binary)], check=True, timeout=45)
            subprocess.run([str(binary)], check=True, timeout=5)


if __name__ == '__main__':
    unittest.main()
