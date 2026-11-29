"""Exercise scanner boundaries using the production capture and suite parser."""
from pathlib import Path
import os
import subprocess
import sys
import tempfile

root = Path(__file__).resolve().parents[1]
probe = r'''
#[cfg(test)] mod boundary_checks {
    use super::graphics::boot_ribbon::{byte, drain, reached, serial, serial_timed, suite_status};
    fn emit(line: &str) { for b in line.bytes() { byte(b); } drain(); }
    #[test] fn boundaries_and_lap() {
        emit("boot\n");
        emit("SUITE first START cases=1\n");
        // Coordinator 2:30 PM ET: late DHCP must latch and remain independently visible.
        emit("[net] DHCP bound late\n");
        emit("[net] ARP reply late\n");
        emit("[net] DHCP bound duplicate\n");
        assert_eq!(reached(), Some(vec![true, true, false]), "late stages must latch");
        assert_eq!(serial().unwrap(), "boot\n[net] DHCP bound late\n[net] ARP reply late\n",
            "retain the first producer line per late stage in stream order");
        emit("SUITE invalid START cases=no\n");
        let timed = serial_timed().unwrap();
        assert!(timed.starts_with("0|SUITE first START cases=1\n"));
        assert!(timed.ends_with("0|SUITE invalid START cases=no\n"));
        emit("SUITE second START cases=1\n");
        assert_eq!(serial_timed().unwrap(), "0|SUITE second START cases=1\n");
        assert_eq!(serial().unwrap(), "boot\n[net] DHCP bound late\n[net] ARP reply late\n");
        for _ in 0..(11 * 1024 * 1024 / 10) { byte(b'x'); }
        drain();
        assert!(suite_status().is_none(), "an overwritten scanner must refuse status");
        drain();
        assert!(suite_status().is_none(), "lap must stay sticky");
    }
}
'''
with tempfile.TemporaryDirectory(prefix='boot-ribbon-boundaries-') as tmp:
    path = Path(tmp)
    (path / 'src').mkdir()
    (path / 'Cargo.toml').write_text('[package]\nname="ribbon-boundaries"\nversion="0.1.0"\nedition="2021"\n[dependencies]\nspin="0.9.8"\n')
    (path / 'boot_ribbon.rs').write_text('&["DHCP bound", "ARP reply", "DNS resolved"]\n')
    (path / 'src/lib.rs').write_text(f'''extern crate alloc;
pub fn arch_interrupts_enabled() -> bool {{ true }}
pub mod time {{ pub fn get_monotonic_time_ns() -> (u64,u64) {{ (0,0) }} }}
pub mod console {{ #[path="{root}/kernel/src/console/status.rs"] pub mod status; }}
pub mod graphics {{
#[path="{root}/kernel/src/graphics/boot_producer.rs"] pub mod boot_producer;
#[path="{root}/kernel/src/graphics/boot_ribbon.rs"] pub mod boot_ribbon;
}}
''' + probe)
    subprocess.run((['taskpolicy', '-b'] if sys.platform == 'darwin' else []) +
                   ['cargo', 'test', '--manifest-path', str(path / 'Cargo.toml'), '--lib'],
                   check=True, env=dict(os.environ, CARGO_BUILD_JOBS='4', RUSTFLAGS='-Dwarnings', OUT_DIR=tmp))
