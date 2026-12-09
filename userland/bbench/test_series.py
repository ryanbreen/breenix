"""The series writer's attribution rows: units, direction and per-row reasons."""
from contextlib import redirect_stderr
from io import StringIO
import json
from pathlib import Path
import tempfile
import unittest

import rig
import series
import tables


def receipt(sample, error=None, **metrics):
    return {"sample": sample, "error": error, "wall_ns": 5 * 10**9, "metrics": metrics}


class PairedRows(unittest.TestCase):
    def test_round_medians_use_matching_receipts_and_each_pair_gets_one_vote(self):
        # Pair ratios are 4, 2, 1. Mixing successes from different ordinals in
        # the second pair, or dividing the pooled system medians, changes the result.
        def samples(times):
            return [receipt(f"run-getpid-{n}", error="guest error" if value is None else None,
                            getpid_ns=value)
                    for n, value in enumerate(times, 1)]

        linux = {"getpid": samples([8, 12, 20, 200, 100, 100, None, 50])}
        breenix = {"getpid": samples([30, 50, 40, None, 100, 100, 10, None])}
        rows = series.paired_rows(linux, breenix, round_size=2)
        self.assertEqual(rows["process.getpid"], {
            "median": 2.0, "min": 1.0, "max": 4.0,
            "attempts": 4, "pairs": {"1": 4.0, "2": 2.0, "3": 1.0},
        })

    def test_throughput_uses_linux_over_breenix(self):
        linux = {"tcp-send": [receipt("run-tcp-send-1", bytes=1000, tcp_ns=100)]}
        breenix = {"tcp-send": [receipt("run-tcp-send-1", bytes=1000, tcp_ns=400)]}
        rows = series.paired_rows(linux, breenix, round_size=5)
        self.assertEqual(rows["network.tcp-guest-to-host"]["median"], 4.0)

    def test_missing_fields_skip_the_same_ordinal_on_both_guests(self):
        first, second = "run-walk-1", "run-walk-2"
        linux = {"walk": [receipt(first, walk_ns=1, teardown_ns=100),
                          receipt(second, walk_ns=1, teardown_ns=200)]}
        breenix = {"walk": [receipt(first, walk_ns=1),
                            receipt(second, walk_ns=1, teardown_ns=200)]}
        message = StringIO()
        with redirect_stderr(message):
            rows = series.paired_rows(linux, breenix, round_size=2)
        self.assertEqual(rows["disk.walk-teardown"]["median"], 1.0)
        self.assertIn("disk.walk-teardown: skipping run-walk-1", message.getvalue())

    def test_mixed_versions_are_refused_even_with_the_same_fields(self):
        sample = "run-walk-1"
        linux = {"walk": [receipt(sample, walk_ns=1)]}
        breenix = {"walk": [{**receipt(sample, walk_ns=1), "probe_version": 2}]}
        with self.assertRaisesRegex(ValueError, "mixed bbench probe versions"):
            series.paired_rows(linux, breenix, round_size=1)


class AttributionRows(unittest.TestCase):
    def write(self, groups, **kwargs):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        metadata = {"system": "linux", "target": "arm64-qemu", "hardware": "virt",
                    "kernelCommit": None, "userlandCommit": "abc", "toolchain": None,
                    "session": None, "pr": None, "note": None}
        path = series.write_series(Path(temp.name), "rig", "2026-11-27T22:00:00Z",
                                   metadata, groups, **kwargs)
        return {row["id"]: row for row in json.loads(path.read_bytes())["rows"]}

    def test_throughput_rows_are_higher_is_better_megabytes_per_second(self):
        rows = self.write({"tcp-send": [
            receipt("rig-tcp-send-1", tcp_ns=10**9, bytes=32_000_000),
            receipt("rig-tcp-send-2", tcp_ns=2 * 10**9, bytes=32_000_000),
            receipt("rig-tcp-send-3", error="tcp send moved 0 of 32000000 bytes"),
        ]})
        row = rows["network.tcp-guest-to-host"]
        self.assertEqual((row["unit"], row["better"], row["area"]), ("MB/s", "higher", "network"))
        self.assertEqual((row["median"], row["min"], row["max"]), (24.0, 16.0, 32.0))
        self.assertEqual((row["completed"], row["attempts"]), (2, 3))

    def test_small_files_sync_uses_continuous_wall_time(self):
        sample = receipt("run-small-files-1", create_ns=10, stat_ns=20, unlink_ns=30, sync_ns=40,
                         small_files_sync_ns=110)
        rows = self.write({"small-files": [{**sample, "probe_version": 2}],
                           "ssh": [receipt("run-ssh-1")]})
        self.assertEqual(rows["disk.small-files-sync"]["median"], 110 / tables.SECOND)
        self.assertEqual(rows["ssh.round-trip"]["state"], "measured")

    def test_crypto_rows_keep_each_opt_level_apart(self):
        rows = self.write({
            "aes-gcm-oz": [receipt("rig-aes-gcm-oz-1", crypto_ns=4 * 10**9, bytes=8_000_000)],
            "aes-gcm-o3": [receipt("rig-aes-gcm-o3-1", crypto_ns=10**9, bytes=8_000_000)],
        })
        self.assertEqual(rows["ssh.aes256-gcm-oz"]["median"], 2.0)
        self.assertEqual(rows["ssh.aes256-gcm-o3"]["median"], 8.0)
        self.assertEqual(rows["ssh.aes256-gcm-o3"]["better"], "higher")
        self.assertEqual(rows["ssh.hmac-sha256-o3"]["state"], "deferred")

    def test_call_rows_are_lower_is_better_milliseconds(self):
        rows = self.write({
            "getpid": [receipt("rig-getpid-1", getpid_ns=250 * 10**6)],
            "malloc-4t": [receipt("rig-malloc-4t-1", malloc_ns=40 * 10**6)],
        })
        self.assertEqual((rows["process.getpid"]["median"], rows["process.getpid"]["unit"],
                          rows["process.getpid"]["better"]), (250.0, "ms", "lower"))
        self.assertEqual(rows["memory.malloc-4t"]["median"], 40.0)

    def test_rows_a_system_cannot_run_carry_the_given_reason(self):
        reason = "No aarch64 Breenix-hosted rustc in the standard image"
        rows = self.write({}, deferred={"rustc-version": reason})
        self.assertEqual((rows["compile.rustc-vv"]["state"], rows["compile.rustc-vv"]["reason"]),
                         ("deferred", reason))
        self.assertEqual(rows["process.rustc-first-output"]["reason"], reason)
        self.assertEqual(rows["memory.anonymous-touch"]["reason"], "No timed receipts")


class CopyRows(unittest.TestCase):
    """The probe copied 4 GiB (i32 buffers) until the rig's branch, then 1 GiB of bytes.
    The two measure different work, so they are different rows."""

    def receipts(self, *names):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        for name in names:
            Path(temp.name, f"{name}.json").write_text(json.dumps(
                receipt(name, copy_ns=10**9, bytes_copied=1 << 30)))
        return tables.collect_receipts(temp.name, ["rig"], "scp-upload")

    def write(self, groups):
        return AttributionRows.write(self, groups)

    def test_the_byte_copy_has_its_own_row(self):
        rows = self.write(self.receipts("rig-copy-bytes-1", "rig-copy-bytes-2"))
        self.assertEqual((rows["memory.copy-bytes"]["completed"],
                          rows["memory.copy-bytes"]["median"]), (2, 1.0))
        self.assertIn("1 GiB", rows["memory.copy-bytes"]["title"])
        self.assertEqual(rows["memory.copy"]["completed"], 0)

    def test_historical_copy_receipts_stay_on_the_4_gib_row(self):
        rows = self.write(self.receipts("rig-copy-1"))
        self.assertEqual(rows["memory.copy"]["completed"], 1)
        self.assertIn("4 GiB", rows["memory.copy"]["title"])
        self.assertEqual(rows["memory.copy-bytes"]["completed"], 0)

    def test_a_new_series_says_why_the_4_gib_row_is_empty(self):
        rows = self.write({})
        self.assertEqual(rows["memory.copy"]["state"], "deferred")
        self.assertIn("memory.copy-bytes", rows["memory.copy"]["reason"])

    def test_the_rig_runs_the_byte_copy(self):
        self.assertIn("copy-bytes", rig.CASES)
        self.assertNotIn("copy", rig.CASES)


if __name__ == "__main__":
    unittest.main()
