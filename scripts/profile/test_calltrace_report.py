#!/usr/bin/env python3
"""Host test of calltrace_report.py: a version-5 dump with one traced mmap between
two clock_gettime calls splits into segments that add up to the window, and an IRQ
on the thread's CPU inside the window is counted."""
from pathlib import Path
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parent))
import bprof_report  # noqa: E402
import calltrace_report as ct  # noqa: E402
from test_bprof_report import make_dump  # noqa: E402

LENGTH = 64 << 20
TID, PID, CPU = 41, 40, 1


def syscall(ts, number, arg, body_points, extra=()):
    """A syscall's records from `ts`, one tick between points, and its RETURN last.
    `body_points` are the points between BODY_ENTER and BODY_EXIT."""
    points = [ct.HANDLER_ENTER, *extra, ct.SCOPE_ENTER, ct.BODY_ENTER, *body_points,
              ct.BODY_EXIT, ct.SCOPE_EXIT, ct.HANDLER_EXIT, ct.RETURN]
    records = []
    for offset, point in enumerate(points):
        value = arg if point == ct.HANDLER_ENTER else 0
        records.append((ts + offset * 10, value, TID, PID, point, CPU, number))
    return records, ts + (len(points) - 1) * 10


class CallTraceTest(unittest.TestCase):
    def test_window_splits_into_consecutive_segments(self):
        clock1, end1 = syscall(1000, ct.NR_CLOCK_GETTIME, 1, [])
        marks = [ct.MARK + stage for stage in range(1, 11)]
        mmap, end2 = syscall(end1 + 50, ct.NR_MMAP, LENGTH, marks, extra=(ct.CAL_A, ct.CAL_B))
        clock2, _ = syscall(end2 + 70, ct.NR_CLOCK_GETTIME, 1, [])
        # Another thread's mmap of another length, and an IRQ on the traced CPU.
        other = [(end1 + 5, 4096, TID + 1, PID + 1, ct.HANDLER_ENTER, 0, ct.NR_MMAP)]
        irq = [(end1 + 60, 0, 0, 0, ct.IRQ_ENTER, CPU, 0)]
        calls = sorted(clock1 + mmap + clock2 + other + irq)
        cpus = [(0,) * 8, (0,) * 8]
        dump = bprof_report.parse_dump(make_dump([], [], [], {}, {}, {}, cpus, 0, 10**6, calls=calls))
        self.assertEqual(len(dump["calls"]["records"]), len(calls))

        split = ct.split_sample(dump, LENGTH)
        clock1_body_exit = 1000 + 3 * 10
        clock2_body_entry = end2 + 70 + 2 * 10
        self.assertEqual(split["window"], clock2_body_entry - clock1_body_exit)
        self.assertEqual(sum(ticks for _, ticks in split["rows"]), split["window"])
        rows = dict(split["rows"])
        self.assertEqual(rows["ERET, EL0 to the mmap SVC, frame save"], 50)
        self.assertEqual(rows["ERET, EL0 to the clock SVC, frame save"], 70)
        self.assertEqual(rows["mmap body: file binding registration (file_map::bind)"], 10)
        self.assertEqual(split["calibration"], 10)
        self.assertEqual(split["irqs"], 1)
        self.assertFalse(split["migrated"])

    def test_missing_neighbour_is_reported(self):
        mmap, _ = syscall(1000, ct.NR_MMAP, LENGTH, [], extra=(ct.CAL_A, ct.CAL_B))
        cpus = [(0,) * 8, (0,) * 8]
        dump = bprof_report.parse_dump(make_dump([], [], [], {}, {}, {}, cpus, 0, 10**6, calls=mmap))
        with self.assertRaises(ct.Missing):
            ct.split_sample(dump, LENGTH)


if __name__ == "__main__":
    unittest.main()
