#!/usr/bin/env python3
"""The ARM64 QEMU rig's profile mode (ruling DEV-121(3a)): attribute where a row's
time goes on Breenix.

  profile_rig.py --run ID --cases a,b [--out DIR] [--baseline SERIES] [--headed]

Run it through scripts/bench-qemu-arm64.sh profile, which holds the host's QEMU
slot. It builds the kernel with the `profile` feature (kernel/src/profile.rs) into
target/profile, boots the Breenix guest of the rig's shape on that kernel with the
image and bbench binaries build-breenix stamped at HEAD, and runs each named case
once under `bprof run`, which starts the instrument, runs bbench, stops it and
dumps it. Each row the case produces gets, under OUT/<row id>/: the dump
(`profile.bin`), bbench's receipt, and the report scripts/profile/bprof_report.py
makes against the profiled kernel and the userland ELFs of the same build.

These runs are not timed comparisons and write no series: one sample each, on an
instrumented kernel. With --baseline (a Breenix series file) OUT/SUMMARY.md sets
each row's profiled value beside that series' unprofiled median, so the
instrument's overhead is known.
"""
import argparse
from datetime import datetime, timezone
import json
import os
import posixpath
import re
from pathlib import Path
import shutil
import sys

import rig
import tables

sys.path.insert(0, str(rig.ROOT / "scripts/profile"))
import bprof_report  # noqa: E402

PROFILE_TARGET = rig.ROOT / "target/profile"
PROFILE_KERNEL = PROFILE_TARGET / "aarch64-breenix-kernel/release/kernel-aarch64"
BPROF = rig.BREENIX_RELEASE / "bprof"
KERNEL_BUILD = ["cargo", "build", "--release", "--features", "profile",
                "--target", "aarch64-breenix-kernel.json", "-Z", "build-std=core,alloc",
                "-Z", "build-std-features=compiler-builtins-mem", "-p", "kernel",
                "--bin", "kernel-aarch64", "--target-dir", str(PROFILE_TARGET)]
# The profile mode runs one sample of each case.
PROFILE_CASES = tuple(case for case in rig.CASES if case != "network")


def rows_of(case):
    return [row for row in tables.ROWS if row.case == case]


def userland_elves():
    """The userland ELFs of this build, matched by file name when one ELF has it: the
    rig's bbench, the programs, the dynamic loader and libc the image carries, and
    the hosted toolchain the compile rows stage (RIG.md, Inputs)."""
    paths = [rig.BREENIX_RELEASE, rig.ROOT / "userspace/programs/target/kd/aarch64"]
    builds = os.environ.get("BREENIX_RUSTC_PORT_BUILDS")
    if builds:
        # The K5 libc is an ABI reference. The ARM64 image gets the local
        # KD build above, with different instructions at the same offsets.
        paths += [Path(builds) / "hosted/bin", Path(builds) / "hosted/lib"]
    stage = os.environ.get("BREENIX_K7_STAGE")
    if stage:
        paths.append(Path(stage) / "aarch64/bin")
    return [path for path in paths if path.exists()]


def guest_elves(home=rig.BREENIX_HOME, inputs=None):
    """The bbench builds the rig uploads under other names (rig.Rig.setup), by the
    guest path they run from: the run's verified clones when `inputs` has them, else
    the build's files. The report looks these up by guest path before file name."""
    inputs = inputs or {}
    uploads = {"bbench": rig.BREENIX_RELEASE / "bbench",
               "bbench-exit": rig.BREENIX_RELEASE / "bbench-exit",
               "bbench-oz": rig.BREENIX_OZ / "bbench",
               "bbench-o3": rig.BREENIX_O3 / "bbench"}
    return {f"{home}/bbench/bin/{name}": inputs.get(source, source) for name, source in uploads.items()}


def guest_paths(guest, bprof, dump):
    """Guest paths for the images `dump` has no name for, {(mount, inode): path}. The
    kernel names only files opened or exec'd while started, so a process exec'd
    before the capture (a worker already running) has image records but no path;
    `bprof paths` walks the guest's tree for them. Only the pairs asked for are
    taken from its answer; a pair it does not find stays unnamed."""
    wanted = sorted({(image["mount"], image["ino"]) for image in dump["images"]}
                    - set(dump["names"]))
    if not wanted:
        return {}
    result = guest.ssh([bprof, "paths", *(f"{mount}:{ino}" for mount, ino in wanted)],
                       timeout=600, check=False)
    found = {}
    for line in result.stdout.decode(errors="replace").splitlines():
        parts = line.split(" ", 2)
        if len(parts) != 3 or not (parts[0].isdigit() and parts[1].isdigit()):
            continue
        key = (int(parts[0]), int(parts[1]))
        if key in wanted:
            found[key] = parts[2]
    return found


class ProfileRig(rig.Rig):
    """The rig's Breenix guest alone, on the profiled kernel."""

    def __init__(self, args, commit, kernel):
        super().__init__(args, commit)
        self.kernel = kernel
        self.profiling = None
        self.bprof = None
        # The ELFs uploaded under other names, as kept in OUT (`save_run_elves`).
        self.run_elves = None

    def boot(self):
        disk = self.run_dir / "breenix-disk.raw"
        stamped = tuple(path for path in rig.BREENIX_ARTIFACTS if path != rig.BREENIX_KERNEL)
        with rig.cache_lock(rig.WORKTREE_CACHE / ".lock"):
            rig.check_breenix_key_and_image()
            self.build, self.inputs = rig.snapshot_inputs(rig.BUILD_STAMP, self.commit, stamped,
                                                          self.run_dir / "inputs")
            self.inputs.pop(rig.BREENIX_IMAGE).rename(disk)
        kernel = self.run_dir / "inputs/kernel-aarch64-profile"
        bprof = self.run_dir / "inputs/bprof"
        rig.run_command(["cp", "-c", self.kernel, kernel])
        rig.run_command(["cp", "-c", BPROF, bprof])
        self.kernel, self.bprof = kernel, bprof
        self.guests["breenix"] = rig.Guest("breenix", self.run_dir, disk, self.args.headed,
                                           kernel=kernel)
        rig.wait_for_bench_host("breenix profile")
        self.guests["breenix"].start()
        self.setup("breenix")
        return self.commit

    def setup(self, system):
        super().setup(system)
        guest = self.guests[system]
        target = f"{guest.home}/bbench/bin/bprof"
        result = guest.scp(self.bprof, guest.remote(target))
        if result.returncode:
            raise RuntimeError(f"breenix: upload of bprof failed: {result.stderr!r}")
        guest.ssh(["/bin/chmod", "755", target])
        if guest.ssh([target, "status"], check=False).returncode:
            raise RuntimeError("breenix: the guest kernel has no profiling instrument")

    def dump_path(self, sample):
        return f"{self.guests['breenix'].home}/bbench/profile-{sample}.bin"

    def bbench(self, system, sample, words, binary="bbench", timeout=900, case=None):
        if sample != self.profiling:
            return super().bbench(system, sample, words, binary, timeout, case)
        guest = self.guests[system]
        data, reports = self.dirs(system)
        argv = [self.bin(system, "bprof"), "run", self.dump_path(sample), "--",
                *self.compile_env(system, case), self.bin(system, binary), data, reports, sample,
                *words]
        result = guest.ssh(argv, timeout=timeout, check=False)
        (self.run_dir / f"{sample}.bprof.stderr").write_bytes(result.stderr)
        try:
            value = json.loads(result.stdout)
        except ValueError:
            return rig.failure_receipt(sample, words, f"no receipt (ssh exit {result.returncode}: "
                                       f"{result.stderr.decode(errors='replace').strip()[:300]})")
        if value.get("sample") != sample:
            return rig.failure_receipt(sample, words, "receipt names another sample")
        return value

    def fs_counters(self, case):
        """The guest's filesystem counters, for a case that has disk rows."""
        if not any(row.id.startswith("disk.") for row in rows_of(case)):
            return None
        guest = self.guests["breenix"]
        if not guest.alive():
            return None
        return guest.ssh(["/bin/cat", "/proc/breenix/fs-mutation-costs"]).stdout

    def counted_sample(self, case, out, number):
        """One unprofiled sample with the filesystem counters read before and after it
        (--samples with --profile-cases)."""
        tag = sample_tag(case, number, self.args.samples)
        before = self.fs_counters(case)
        self.sample(case, number, "breenix")
        after = self.fs_counters(case)
        if before is not None and after is not None:
            (out / f"{tag}.fs-before.txt").write_bytes(before)
            (out / f"{tag}.fs-after.txt").write_bytes(after)
        receipt = self.out["breenix"] / f"{self.args.run}-{case}-{number}.json"
        if receipt.exists():
            (out / "samples").mkdir(exist_ok=True)
            shutil.copyfile(receipt, out / "samples" / f"{tag}.json")
        return receipt.exists()

    def profile_case(self, case, out, number=None):
        if number is None:
            number = 1
            if self.args.warmup:
                # The series' medians are mostly of later samples: one unprofiled sample
                # first leaves the caches as they were for those.
                self.sample(case, 1, "breenix")
                number = 2
        tag = sample_tag(case, number, self.args.samples)
        first = number == first_sample(self.args)
        name = f"{self.args.run}-{case}-{number}"
        guest = self.guests["breenix"]
        before = self.fs_counters(case)
        if before is not None:
            (out / f"{tag}.fs-before.txt").write_bytes(before)
        self.profiling = name
        try:
            self.sample(case, number, "breenix")
        finally:
            self.profiling = None
        after = self.fs_counters(case) if before is not None else None
        if after is not None:
            (out / f"{tag}.fs-after.txt").write_bytes(after)
        if self.args.samples > 1:
            receipt_copy = self.out["breenix"] / f"{name}.json"
            if receipt_copy.exists():
                (out / "samples").mkdir(exist_ok=True)
                shutil.copyfile(receipt_copy, out / "samples" / f"{tag}.json")
        receipt_path = self.out["breenix"] / f"{name}.json"
        receipt = json.loads(receipt_path.read_text()) if receipt_path.exists() else None
        local = self.run_dir / f"{name}.bin"
        fetched = guest.alive() and guest.scp(guest.remote(self.dump_path(name)), local).returncode == 0
        if fetched:
            guest.ssh(["/bin/rm", "-f", self.dump_path(name)], check=False)
        report = None
        guest_names = {}
        if fetched:
            dump = bprof_report.parse_dump(local.read_bytes())
            guest_names = guest_paths(guest, self.bin("breenix", "bprof"), dump)
            dump["names"].update(guest_names)
            if self.run_elves is None:
                guests = guest_elves(guest.home, self.inputs)
                guests[f"{guest.home}/bbench/bin/bprof"] = self.bprof
                self.run_elves = save_run_elves(out, guests)
            report = bprof_report.analyse(dump, self.kernel,
                                          bprof_report.index_elves(userland_elves(), self.run_elves),
                                          bprof_report.Symbolizer(bprof_report.find_symbolizer()))
        for row in rows_of(case):
            # The first sample keeps the layout SUMMARY.md reads; later ones (--samples)
            # go under the row's directory by sample number.
            directory = out / row.id if first else out / row.id / f"sample-{number}"
            directory.mkdir(parents=True, exist_ok=True)
            if receipt is not None:
                (directory / "receipt.json").write_text(json.dumps(receipt, indent=1) + "\n")
            if not fetched:
                (directory / "report.md").write_text(
                    f"## {row.id}\n\nNo dump: {receipt['error'] if receipt else 'the sample did not run'}\n")
                continue
            shutil.copyfile(local, directory / "profile.bin")
            # The guest's names for images the dump left unnamed, for --reanalyse.
            (directory / "guest-names.json").write_text(json.dumps(
                [[mount, ino, path] for (mount, ino), path in sorted(guest_names.items())],
                indent=1) + "\n")
            (directory / "report.md").write_text(bprof_report.render(f"{row.id} (case {case})", report))
            (directory / "report.json").write_text(json.dumps(report, indent=1) + "\n")
            profiled = None
            if receipt and receipt.get("error") is None:
                values = tables.values([receipt], row.fields, row.scale)
                profiled = values[0] if values else None
            (directory / "row.json").write_text(json.dumps({
                "row": row.id, "case": case, "sample": name, "profiled_value": profiled,
                "error": receipt.get("error") if receipt else "no receipt",
                "shared_with": [other.id for other in rows_of(case) if other.id != row.id],
            }, indent=1) + "\n")
        return fetched


def first_sample(args):
    return 2 if args.warmup else 1


def sample_tag(case, number, samples):
    """File-name stem of one sample's counters: the case alone when the run takes one
    sample per case (the layout before --samples), else the case and sample number."""
    return case if samples == 1 else f"{case}-{number}"


def fs_counter_deltas(before, after):
    """{(op, phase): (completed, total_ns)} that `after`'s fs-mutation-costs lines add to
    `before`'s. Slots absent before count from zero."""
    def slots(text):
        found = {}
        for line in text.splitlines():
            if not line.startswith("mutation_cost "):
                continue
            fields = dict(word.split("=", 1) for word in line.split()[1:] if "=" in word)
            key = (fields.get("op"), fields.get("phase"))
            found[key] = (int(fields.get("completed", 0)), int(fields.get("total_ns", 0)))
        return found
    old, new = slots(before), slots(after)
    return {key: (count - old.get(key, (0, 0))[0], total - old.get(key, (0, 0))[1])
            for key, (count, total) in new.items()}


# Per-sample columns of fs-samples.tsv: (heading, op, phase, field) where field 0 is
# the completed count and 1 the nanoseconds.
FS_SAMPLE_COLUMNS = (
    ("commits", "commit", "publication", 0),
    ("commit_ms", "commit", "publication", 1),
    ("drain_dirty_ms", "commit", "drain-dirty", 1),
    ("prepare_reap_ms", "commit", "prepare-reap", 1),
    ("write_cached_ms", "commit", "write-cached", 1),
    ("create_ms", "create", "operation", 1),
    ("create_wait_ms", "create", "wait", 1),
    ("unlink_ms", "unlink", "operation", 1),
    ("unlink_wait_ms", "unlink", "wait", 1),
    ("write_wait_ms", "write", "wait", 1),
    ("fsync_wait_ms", "fsync", "wait", 1),
)


def write_fs_samples(out, cases, numbers):
    """OUT/fs-samples.tsv: per sample, the commits that published during it and the
    time its operations spent, from the counters read around it, beside the sample's
    rows from its receipt."""
    lines = ["\t".join(["case", "sample", *(column[0] for column in FS_SAMPLE_COLUMNS), "rows"])]
    for case in cases:
        for number in numbers:
            tag = sample_tag(case, number, len(numbers))
            before, after = out / f"{tag}.fs-before.txt", out / f"{tag}.fs-after.txt"
            if not (before.exists() and after.exists()):
                continue
            deltas = fs_counter_deltas(before.read_text(), after.read_text())
            cells = []
            for _, op, phase, field in FS_SAMPLE_COLUMNS:
                value = deltas.get((op, phase), (0, 0))[field]
                cells.append(str(value) if field == 0 else f"{value / 1e6:.2f}")
            receipt_path = out / "samples" / f"{tag}.json"
            rows = []
            if receipt_path.exists():
                receipt = json.loads(receipt_path.read_text())
                for row in rows_of(case):
                    values = tables.values([receipt], row.fields, row.scale) if receipt.get("error") is None else []
                    rows.append(f"{row.id}={values[0]:.4g}" if values else f"{row.id}=err")
            lines.append("\t".join([case, str(number), *cells, " ".join(rows)]))
    (out / "fs-samples.tsv").write_text("\n".join(lines) + "\n")


def build_profile_kernel():
    env = {key: value for key, value in os.environ.items()
           if key not in ("CARGO_TARGET_DIR", "CARGO_BUILD_TARGET_DIR")}
    rig.run_command(KERNEL_BUILD, cwd=rig.ROOT, env=env)
    if not PROFILE_KERNEL.is_file():
        raise ValueError(f"the profiled kernel was not built at {PROFILE_KERNEL}")


# ---------------------------------------------------------------- summary

def baseline_rows(path):
    series = json.loads(Path(path).read_text())
    return series, {row["id"]: row for row in series["rows"]}


def fmt(value, unit):
    if value is None:
        return "-"
    return f"{value:.4g} {unit}"


def timed_seconds(directory):
    """The seconds bbench timed for a row in its receipt (its fields, summed)."""
    try:
        info = json.loads((directory / "row.json").read_text())
        receipt = json.loads((directory / "receipt.json").read_text())
    except (OSError, ValueError):
        return None
    row = next((row for row in tables.ROWS if row.id == info["row"]), None)
    if row is None or receipt.get("error"):
        return None
    try:
        return sum(receipt["wall_ns"] if field == "wall_ns" else receipt["metrics"][field]
                   for field in row.fields) / 1e9
    except KeyError:
        return None


RUN_ELVES = "elves.json"


def save_run_elves(out, guests):
    """Keep the ELFs the run uploaded under other names (its verified clones of the
    bbench builds, and bprof) in OUT/elves, mapped by guest path in OUT/elves.json,
    so a later --reanalyse reads these and not a later build's. Returns the map
    with OUT's copies."""
    directory = out / "elves"
    directory.mkdir(parents=True, exist_ok=True)
    saved = {}
    for guest, host in sorted(guests.items()):
        if not Path(host).is_file():
            continue
        copy = directory / posixpath.basename(guest)
        copy.unlink(missing_ok=True)
        rig.run_command(["cp", "-c", host, copy])
        saved[guest] = copy
    (out / RUN_ELVES).write_text(json.dumps(
        {guest: str(copy.relative_to(out)) for guest, copy in saved.items()}, indent=1) + "\n")
    return saved


def reanalyse(out, rows):
    """Rewrite each row's report from its saved dump, against OUT's profiled kernel,
    the ELFs the run kept (OUT/elves.json) and the guest names it saved. An ELF whose
    SHA-256 is not the one the row's previous report recorded for that guest path
    stops the re-analysis, so a saved profile is never symbolized against another
    build (claim-lint:ok: userland/bbench/test_profile_rig.py ReanalyseTest)."""
    kernel = out / "kernel-aarch64-profile"
    if not (out / RUN_ELVES).is_file():
        raise ValueError(f"{out} keeps no ELFs ({RUN_ELVES}): profile the rows again")
    guests = {guest: out / copy for guest, copy in json.loads((out / RUN_ELVES).read_text()).items()}
    symbolizer = bprof_report.Symbolizer(bprof_report.find_symbolizer())
    elves = bprof_report.index_elves(userland_elves(), guests)
    for row_id in rows:
        directory = out / row_id
        dump_path = directory / "profile.bin"
        if not dump_path.exists():
            continue
        info = json.loads((directory / "row.json").read_text())
        previous = json.loads((directory / "report.json").read_text()).get("elves")
        if previous is None:
            raise ValueError(f"{row_id}: its report records no ELF digests: profile it again")
        dump = bprof_report.parse_dump(dump_path.read_bytes())
        names_path = directory / "guest-names.json"
        if names_path.exists():
            dump["names"].update({(mount, ino): name
                                  for mount, ino, name in json.loads(names_path.read_text())})
        report = bprof_report.analyse(dump, kernel, elves, symbolizer)
        changed = sorted(guest for guest, digest in report["elves"].items()
                         if previous.get(guest) != digest)
        if changed:
            raise ValueError(f"{row_id}: not the ELF the run used for {', '.join(changed)}")
        (directory / "report.md").write_text(
            bprof_report.render(f"{row_id} (case {info['case']})", report))
        (directory / "report.json").write_text(json.dumps(report, indent=1) + "\n")


def summarize(out, rows, baseline=None, linux=None, meta=None, notes=None):
    """OUT/SUMMARY.md from each row's report.json and row.json."""
    base_series, base = baseline_rows(baseline) if baseline else (None, {})
    linux_rows = baseline_rows(linux)[1] if linux else {}
    lines = ["# Breenix ARM64 profile of the rows over 2x Linux", ""]
    if meta:
        lines += [f"Profiled at {meta['commit']} on {meta['when']} (UTC), kernel built with the "
                  f"`profile` feature (SHA-256 {meta['kernel_sha256'][:16]}), one profiled sample "
                  f"per case" + (", each after one unprofiled warm-up sample of that case"
                                 if meta.get("warmup") else ", the case's first") +
                  f". Run `{meta['run']}`.", ""]
    if base_series:
        lines += [f"Unprofiled medians: series `{base_series['id']}` (kernel {base_series['kernelCommit']})"
                  + (" and its Linux twin." if linux_rows else "."), ""]
    lines += ["How to read it: the CPU time split divides the profiled window's online CPU time "
              "(CPUs x wall). Idle and interrupt time are the kernel's CNTVCT accounting; the rest "
              "is split by PC samples (EL0 = user; EL1 by the thread's syscall or fault context). "
              "Syscall times run from entry to exit and include blocking. Rows that share a bbench "
              "case (small-files, sequential, file-map, rustc-version) share one profile: the "
              "syscall table shows which part belongs to which row.", ""]
    if notes:
        lines += [Path(notes).read_text().rstrip("\n"), ""]
    lines += ["## Overhead", "", "| row | unprofiled median (Breenix) | Linux median | profiled | profiled time / unprofiled time |",
              "|---|---:|---:|---:|---:|"]
    for row_id in rows:
        info_path = out / row_id / "row.json"
        info = json.loads(info_path.read_text()) if info_path.exists() else {}
        baseline_row = base.get(row_id, {})
        unit = baseline_row.get("unit", "")
        median = baseline_row.get("median")
        profiled = info.get("profiled_value")
        ratio = "-"
        if median and profiled:
            ratio = f"{(median / profiled if baseline_row.get('better') == 'higher' else profiled / median):.2f}x"
        lines.append(f"| {row_id} | {fmt(median, unit)} | {fmt(linux_rows.get(row_id, {}).get('median'), unit)} "
                     f"| {fmt(profiled, unit)}{'' if not info.get('error') else ' (' + str(info['error'])[:60] + ')'} "
                     f"| {ratio} |")
    lines.append("")
    lines += ["## At a glance", "",
              "Each row's Breenix/Linux time ratio from the baseline series, the time bbench timed "
              "for the row beside the profiled window (the whole bbench case: setup, every row of "
              "the case, cleanup), and the window's three largest non-idle parts of CPU time with "
              "its top kernel function. Where the timed part is a small slice of the window, the "
              "row's own syscalls in its section's syscall table are the precise attribution.", "",
              "| row | Breenix/Linux | timed | window | busy CPU-s | largest parts (CPU-s) | top kernel function |",
              "|---|---:|---:|---:|---:|---|---|"]
    for row_id in rows:
        report_path = out / row_id / "report.json"
        if not report_path.exists():
            lines.append(f"| {row_id} | - | - | - | - | not profiled | - |")
            continue
        report = json.loads(report_path.read_text())
        timed = timed_seconds(out / row_id)
        breenix, other = base.get(row_id, {}), linux_rows.get(row_id, {})
        ratio = "-"
        if breenix.get("median") and other.get("median"):
            value = (other["median"] / breenix["median"] if breenix.get("better") == "higher"
                     else breenix["median"] / other["median"])
            ratio = f"{value:.1f}x"
        parts = sorted(((name, value) for name, value in report["split"].items() if name != "idle"),
                       key=lambda item: -item[1])
        busy = sum(value for _, value in parts)
        largest = "; ".join(f"{name} {value:.3f}" for name, value in parts[:3])
        top = report["kernel_functions"][0][0] if report["kernel_functions"] else "-"
        top = re.sub(r"::h[0-9a-f]{16}.*$", "", top)[:70]
        timed_text = f"{timed:.4g} s" if timed is not None else "-"
        lines.append(f"| {row_id} | {ratio} | {timed_text} | {report['window_s']:.3f} s | {busy:.3f} | "
                     f"{largest} | `{top}` |")
    lines.append("")
    for row_id in rows:
        report_path = out / row_id / "report.md"
        info_path = out / row_id / "row.json"
        info = json.loads(info_path.read_text()) if info_path.exists() else {}
        if not report_path.exists():
            lines += [f"## {row_id}", "", "Not profiled.", ""]
            continue
        text = report_path.read_text()
        if info.get("shared_with"):
            text = text.replace("\n", f"\n\nShares its profile with {', '.join(info['shared_with'])}.\n", 1)
        lines.append(text)
    (out / "SUMMARY.md").write_text("\n".join(lines) + "\n")


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--run", required=True, help="run ID (letters, digits, hyphens)")
    parser.add_argument("--cases", required=True, help="comma-separated rig cases or row IDs")
    parser.add_argument("--out", type=Path, help="where the rows' dumps and reports go "
                        "(default: ~/Library/Caches/breenix-bench/profiles/RUN)")
    parser.add_argument("--baseline", type=Path, help="a Breenix series file for SUMMARY.md")
    parser.add_argument("--linux", type=Path, help="the baseline's Linux series file")
    parser.add_argument("--notes", type=Path, help="Markdown inserted into SUMMARY.md after its preamble")
    parser.add_argument("--headed", action="store_true")
    parser.add_argument("--warmup", action="store_true",
                        help="run each case once unprofiled, then profile its second sample")
    parser.add_argument("--summary-only", action="store_true",
                        help="rewrite SUMMARY.md from OUT's reports without booting")
    parser.add_argument("--reanalyse", action="store_true",
                        help="with --summary-only, first rewrite each row's report from its dump")
    parser.add_argument("--build-kernel-only", action="store_true",
                        help="build the profiled kernel and stop (the launcher runs this first)")
    parser.add_argument("--prebuilt-kernel", action="store_true",
                        help="use the profiled kernel already in target/profile")
    parser.add_argument("--samples", type=int, default=1,
                        help="samples per case, taken in the paired rig's round order (each case's "
                        "samples in turn), each with the filesystem counters read before and after "
                        "it into OUT/fs-samples.tsv")
    parser.add_argument("--profile-cases",
                        help="with --samples, the cases whose samples are profiled (default: all); "
                        "the others' samples run unprofiled and keep their counters")
    args = parser.parse_args(argv)
    args.count = 1
    if args.samples < 1:
        parser.error("--samples must be at least 1")
    if not args.run.replace("-", "").isalnum():
        parser.error("--run must contain only letters, digits or hyphens")
    case_by_row = {row.id: row.case for row in tables.ROWS}
    cases = list(dict.fromkeys(case_by_row.get(name, name) for name in args.cases.split(",")))
    unknown = set(cases) - set(PROFILE_CASES)
    if unknown:
        parser.error(f"unknown cases: {', '.join(sorted(unknown))}")
    out = args.out or rig.CACHE / "profiles" / args.run
    out.mkdir(parents=True, exist_ok=True)
    rows = [row.id for case in cases for row in rows_of(case)]
    meta_path = out / "profile-run.json"
    if args.summary_only:
        meta = json.loads(meta_path.read_text()) if meta_path.exists() else None
        if args.reanalyse:
            reanalyse(out, rows)
        summarize(out, rows, args.baseline, args.linux, meta, args.notes)
        return 0
    if rig.git("status", "--porcelain", "--untracked-files=no"):
        parser.error("commit the tree first: the profile records its commit")
    commit = rig.git("rev-parse", "HEAD")
    rig.read_build_stamp(rig.BUILD_STAMP, commit)
    rig.check_breenix_key_and_image()
    if not BPROF.is_file():
        parser.error(f"missing {BPROF}: run build-breenix")
    if args.build_kernel_only:
        build_profile_kernel()
        return 0
    if not args.prebuilt_kernel:
        build_profile_kernel()
    if not PROFILE_KERNEL.is_file():
        parser.error(f"missing {PROFILE_KERNEL}: build it without --prebuilt-kernel")
    profile = ProfileRig(args, commit, PROFILE_KERNEL)
    meta = {"run": args.run, "commit": commit, "cases": cases, "warmup": args.warmup,
            "when": datetime.now(timezone.utc).replace(microsecond=0).isoformat(),
            "kernel_sha256": rig.sha256(PROFILE_KERNEL), "bprof_sha256": rig.sha256(BPROF),
            "run_dir": str(profile.run_dir), "results": {}}
    profiled = set(cases)
    if args.profile_cases:
        profiled = {case_by_row.get(name, name) for name in args.profile_cases.split(",")}
        if profiled - set(cases):
            parser.error(f"--profile-cases names cases not in --cases: "
                         f"{', '.join(sorted(profiled - set(cases)))}")
    numbers = list(range(first_sample(args), first_sample(args) + args.samples))
    meta["samples"] = args.samples
    meta["profiled_cases"] = sorted(profiled)
    try:
        profile.boot()
        for case in cases:
            if args.samples == 1:
                print(f"profile {case}", flush=True)
                meta["results"][case] = profile.profile_case(case, out)
            else:
                if args.warmup:
                    profile.sample(case, 1, "breenix")
                results = []
                # As in the paired rig's first round: bcc takes one sample.
                for number in numbers[:rig.samples_for(case, len(numbers))]:
                    print(f"{'profile' if case in profiled else 'count'} {case} {number}", flush=True)
                    if case in profiled:
                        results.append(profile.profile_case(case, out, number))
                    else:
                        results.append(profile.counted_sample(case, out, number))
                meta["results"][case] = results
            meta_path.write_text(json.dumps(meta, indent=1) + "\n")
        if args.samples > 1:
            write_fs_samples(out, cases, numbers)
    finally:
        for guest in profile.guests.values():
            guest.stop()
        profile.endpoint.shutdown()
        rig.remove_run_disks(profile.run_dir)
    shutil.copyfile(profile.kernel, out / "kernel-aarch64-profile")
    meta_path.write_text(json.dumps(meta, indent=1) + "\n")
    summarize(out, rows, args.baseline, args.linux, meta, args.notes)
    print(f"profile reports in {out}")
    return 0


if __name__ == "__main__":
    rig.signal.signal(rig.signal.SIGTERM, lambda *_: sys.exit(143))
    raise SystemExit(main())
