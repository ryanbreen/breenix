"""init mounts the disks of /etc/fstab before its services, within a bound."""
from pathlib import Path
import subprocess
import tempfile
import unittest

from gt710_gr_live_unwind_test import item

SOURCES = Path(__file__).resolve().parents[1] / 'userspace/programs/src'


class LocalDisks(unittest.TestCase):
    def test_what_mount_says_and_the_bound(self):
        with tempfile.TemporaryDirectory() as tmp:
            test = tmp + '/init-disks'
            subprocess.run(['rustc', '--edition=2021', '--test', str(SOURCES / 'init_disks.rs'), '-o', test], check=True)
            subprocess.run([test], check=True)

    def test_each_start_mounts_them_before_the_network_and_the_services(self):
        source = (SOURCES / 'init.rs').read_text()
        for name in ('fn main()', 'fn run_console_mode()', 'fn run_desktop_mode()'):
            start = item(source, name)
            steps = [start.index(step) for step in (
                'init_disks::mount()', 'init_network::apply_saved_settings();', 'init_services::Supervisor::load(')]
            self.assertEqual(steps, sorted(steps), name)


if __name__ == '__main__':
    unittest.main()
