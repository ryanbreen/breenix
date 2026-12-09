#!/usr/bin/env python3
"""receipt_counters reads each system's /proc layout (DEV-311(4d, 4e, 4g)).

Defect this catches: a /proc/stat read with the other system's layout (Breenix's
`cpuN ticks idle` in ms_per_tick against Linux's ten USER_HZ fields), or a
/proc/diskstats or /proc/self/stat field taken one column off.
"""
import unittest

import receipt_counters

LINUX_STAT = ("cpu  9 0 9 9 0 0 0 0 0 0\n"
              "cpu0 100 2 30 500 7 1 3 0 0 0\n"
              "cpu1 50 0 20 600 0 0 0 0 0 0\nintr 5 0\nctxt 9\n")
LINUX_STAT_AFTER = ("cpu  9 0 9 9 0 0 0 0 0 0\n"
                    "cpu0 110 2 35 505 7 1 4 0 0 0\n"
                    "cpu1 50 0 20 610 0 0 0 0 0 0\nintr 9 0\nctxt 12\n")
BREENIX_STAT = "cpu0 1000 900\ncpu1 1000 990\nsyscalls 5\nms_per_tick 1\nmapping_faults 40\n"
BREENIX_STAT_AFTER = "cpu0 1100 950\ncpu1 1100 1080\nsyscalls 9\nms_per_tick 1\nmapping_faults 4140\n"
DISK = " 252       0 vda 10 1 80 5 20 2 160 9 0 7 14 0 0 0 0 3 1\n"
DISK_AFTER = " 252       0 vda 12 1 96 5 50 2 400 9 0 7 14 0 0 0 0 9 1\n"


class ReceiptCountersTest(unittest.TestCase):
    def test_each_systems_layout(self):
        linux = {"error": None, "phases": {"walk": {"before": LINUX_STAT, "after": LINUX_STAT_AFTER}},
                 "before": {"/proc/diskstats": DISK, "/proc/vmstat": "pgfault 100\n",
                            "/proc/self/stat": "7 (b b) R 1 7 7 0 -1 0 30 0 0"},
                 "after": {"/proc/diskstats": DISK_AFTER, "/proc/vmstat": "pgfault 65641\n",
                           "/proc/self/stat": "7 (b b) R 1 7 7 0 -1 0 65566 0 0"}}
        breenix = {"error": None, "phases": {"walk": {"before": BREENIX_STAT, "after": BREENIX_STAT_AFTER}},
                   "before": {"/proc/stat": BREENIX_STAT}, "after": {"/proc/stat": BREENIX_STAT_AFTER}}
        # Linux: busy 10+5+1 ticks on cpu0 (user, system, softirq), 10 ms each; idle 5+10.
        self.assertEqual(receipt_counters.phase_cpu(linux), {"walk": {"busyMs": 160, "capacityMs": 310}})
        # Breenix: (100-50) + (100-90) busy ticks of 1 ms over 200 ticks.
        self.assertEqual(receipt_counters.phase_cpu(breenix), {"walk": {"busyMs": 60, "capacityMs": 200}})
        self.assertEqual(receipt_counters.faults(linux), {"pgfault": 65541, "minflt": 65536})
        self.assertEqual(receipt_counters.faults(breenix), {"mappingFaults": 4100})
        self.assertEqual(receipt_counters.diskstats(linux), {"reads": 2, "sectorsRead": 16, "writes": 30,
                                                             "sectorsWritten": 240, "flushes": 6})


if __name__ == "__main__":
    unittest.main()
