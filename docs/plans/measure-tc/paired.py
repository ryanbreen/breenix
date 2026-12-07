#!/usr/bin/env python3
"""Add process CPU accounting and a Linux crossover to the normal paired rig."""
import json
import os
from pathlib import Path
import re
import shlex
import signal
import sys
import tarfile

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[2]
sys.path.insert(0, str(ROOT / "userland/bbench"))
import rig
from workloads import selfhost_build

USAGE = re.compile(rb"^MEASURE_TC (\d+) (\d+) (\d+) (\d+) (\d+)$", re.MULTILINE)
FIXTURE = rig.BREENIX_TOOLCHAIN


def put(guest, source, destination):
    result = guest.scp(source, guest.remote(destination))
    if result.returncode:
        raise RuntimeError(result.stderr.decode(errors="replace"))


def fixture_files():
    builds = rig.ROOT / "userspace/programs/target"
    e6 = Path(os.environ.get("BREENIX_E6_TOOLCHAIN",
                            Path.home() / "Library/Caches/breenix-e25/e6/aarch64"))
    k5 = json.loads((rig.ROOT / "toolchain/rust-host/k5/aarch64.json").read_text())
    driver = k5["hosted_link"]["driver"]
    hosts = builds / "rustc/aarch64"
    files = {
        "lib/ld-breenix.so": builds / "kd/aarch64/ld-breenix.so",
        "lib/libc.so": builds / "kd/aarch64/libc.so",
        f"{FIXTURE}/bin/rustc": hosts / "rustc",
        f"{FIXTURE}/lib/{driver}": hosts / driver,
        f"{FIXTURE}/bin/bld": builds / "rust-link/aarch64/bld",
        f"{FIXTURE}/targets/aarch64-breenix.json": rig.ROOT / "aarch64-breenix.json",
        f"{FIXTURE}/targets/aarch64-breenix-hosted.json": rig.ROOT / "aarch64-breenix-hosted.json",
        f"{FIXTURE}/lib/libc.a": e6 / "lib/tools/libc.a",
        f"{FIXTURE}/lib/linker.ld": e6 / "lib/tools/linker.ld",
    }
    for archive in sorted((e6 / "sysroot").rglob("*.rlib")):
        files[f"{FIXTURE}/{archive.relative_to(e6)}"] = archive
    return {"/" + name.lstrip("/"): source for name, source in files.items()}


class MeasurementRig(rig.Rig):
    def __init__(self, *args):
        super().__init__(*args)
        self.cross_error = None
        self.cross_out = self.run_dir / "crossover-linux"
        self.cross_out.mkdir()
        self.files = fixture_files()
        self.identity = {path: rig.sha256(source) for path, source in self.files.items()}
        self.runners = {}
        self.logs = {}
        self.perf = False

    def setup(self, system):
        super().setup(system)
        guest = self.guests[system]
        path = self.bin(system, "child-usage")
        self.runners[system] = path
        if system == "breenix":
            put(guest, ROOT / "target/measure-tc/child-usage", path)
            guest.ssh(["/bin/chmod", "755", path])
            self.verify_fixture(system)
        else:
            source = f"{path}.c"
            put(guest, HERE / "child-usage.c", source)
            guest.ssh(["/usr/bin/gcc", "-Wall", "-Wextra", "-Werror", "-O2", source, "-o", path])
            try:
                self.setup_crossover()
            except RuntimeError as error:
                # Preserve the before/after native run even if Linux declines
                # to run the Breenix ABI. Keep the original diagnostic.
                self.cross_error = str(error)
                print(f"Linux crossover unavailable: {error}", flush=True)
        self.logs.setdefault(system, {})["page_size"] = int(
            guest.ssh([path, "--page-size"]).stdout)
        if system == "linux":
            perf = guest.ssh(["/usr/bin/perf", "stat", "-e",
                              "cycles:u,instructions:u,dTLB-load-misses:u", "/bin/true"],
                             check=False)
            diagnostic = perf.stderr.decode(errors="replace")
            self.perf = perf.returncode == 0 and "<not " not in diagnostic
            self.logs[system]["pmu"] = {
                "available": self.perf, "status": perf.returncode, "diagnostic": diagnostic}

    def verify_fixture(self, system):
        output = self.guests[system].ssh(["/bin/sha256sum", *self.identity]).stdout.decode()
        received = {path: digest for digest, path in (line.split() for line in output.splitlines())}
        if received != self.identity:
            raise RuntimeError(f"{system}: crossover fixture differs from the pinned rig inputs")

    def setup_crossover(self):
        guest = self.guests["linux"]
        bundle = self.run_dir / "crossover.tar"
        with tarfile.open(bundle, "w", dereference=True) as archive:
            for path, source in self.files.items():
                archive.add(source, arcname=path.lstrip("/"))
        remote = f"{guest.home}/crossover.tar"
        put(guest, bundle, remote)
        paths = ["/lib/ld-breenix.so", "/lib/libc.so", FIXTURE]
        guard = " && ".join(f"test ! -e {shlex.quote(path)}" for path in paths)
        guest.ssh(f"{guard} && sudo tar -xf {shlex.quote(remote)} -C /")
        guest.ssh(["rm", remote])
        bundle.unlink()
        self.verify_fixture("linux")
        traced = ["/usr/bin/env", f"RUST_TARGET_PATH={FIXTURE}/targets",
                  self.runners["linux"], "--start-breenix", f"{FIXTURE}/bin/rustc"]
        info = guest.ssh([*traced, "-vV"], timeout=60).stdout.decode()
        if rig.FORK[:9] not in info:
            raise RuntimeError("Linux crossover ran a different compiler")
        self.logs.setdefault("linux", {})["crossover_rustc"] = info.splitlines()

    def compile_env(self, system, case):
        if case not in rig.SELFHOST:
            return super().compile_env(system, case)
        env = super().compile_env(system, case)
        if system == "linux" and self.cross:
            env += [
                arg.replace(self.guests["breenix"].home, self.guests["linux"].home)
                for arg in super().compile_env("breenix", case)[1:]
            ]
            env.append("MEASURE_TC_TRACE=1")
        elif system == "linux":
            env.append(f"RUSTC={rig.LINUX_TOOLCHAIN}/rustc")
        return [*env, f"RUSTC_WRAPPER={self.runners[system]}",
                f"MEASURE_TC_RUSTC_LOG={self.usage_log}"]

    def bbench(self, system, sample, words, binary="bbench", timeout=900, case=None):
        if case not in rig.SELFHOST:
            return super().bbench(system, sample, words, binary, timeout, case)
        guest = self.guests[system]
        self.usage_log = f"{self.dirs(system)[0]}/{sample}-rustc-usage"
        command = [*words[:2], self.runners[system], "--usage"]
        if system == "linux" and self.perf:
            command += ["/usr/bin/perf", "stat", "-x", ",", "-e",
                        "cycles:u,instructions:u,dTLB-load-misses:u", "--"]
        command += words[2:]
        receipt = super().bbench(system, sample, command, binary, timeout, case)
        if receipt["error"]:
            return receipt
        cargo_log = (self.out[system] / f"{sample}.log").read_bytes()
        children = USAGE.findall(cargo_log)
        compiles = USAGE.findall(guest.ssh(["/bin/cat", self.usage_log], check=False).stdout)
        if len(children) != 1 or not compiles:
            receipt["error"] = "missing CPU accounting"
            return receipt
        metrics = receipt["metrics"]
        for name, total, compilers in zip(
            ("user_us", "system_us", "minor_faults", "major_faults", "translated_threads"),
            children[0], zip(*compiles)
        ):
            metrics[f"cargo_tree_{name}"] = int(total)
            metrics[f"compiler_tree_{name}"] = sum(map(int, compilers))
        metrics["compiler_invocations"] = len(compiles)
        return receipt

    def sample(self, case, number, system):
        # Alternate the toolchain that leads within the Linux rounds as well.
        cross = system == "linux" and self.cross_error is None
        cross_first = cross and (number - 1) // self.args.round_size % 2 == 1
        if cross_first:
            self.crossover_sample(case, number)
        self.cross = False
        super().sample(case, number, system)
        if cross and not cross_first:
            self.crossover_sample(case, number)

    def crossover_sample(self, case, number):
        system = "linux"
        self.cross = True
        name = f"{self.args.run}-crossover-{case}-{number}"
        print(f"linux {name} dispatch_ns={rig.time.monotonic_ns()}", flush=True)
        data, _ = self.dirs(system)
        words = selfhost_build(f"{self.guests[system].home}/src",
                               [f"{rig.LINUX_TOOLCHAIN}/cargo"], case,
                               f"{data}/{name}-artifacts",
                               ["--target", rig.BREENIX_TARGET])
        receipt = self.bbench(system, name, words, timeout=120, case=case)
        (self.cross_out / f"{name}.json").write_text(json.dumps(receipt) + "\n")
        (self.out[system] / f"{name}.log").rename(self.cross_out / f"{name}.log")
        if receipt["error"]:
            print(f"linux {name} failed: {receipt['error']}", flush=True)

    def facts(self, system):
        facts = super().facts(system)
        facts.update(self.logs[system])
        if system == "linux":
            facts["crossover_error"] = self.cross_error
        return facts

    def run(self):
        (self.run_dir / "crossover-inputs.json").write_text(json.dumps(self.identity, indent=2) + "\n")
        return super().run()

    def write(self, system, commit, before, after, facts):
        path = super().write(system, commit, before, after, facts)
        if system == "linux" and any(self.cross_out.glob("*.json")):
            session = f"{self.args.run}-crossover"
            groups = rig.collect_receipts(self.cross_out, [session], "scp-upload")
            profile = self.guests[system].profiles[0]
            metadata = {
                "system": system, "target": "arm64-qemu", "hardware": rig.hardware(profile),
                "kernelCommit": rig.kernel_release(facts["kernel"]),
                "userlandCommit": commit[:8],
                "toolchain": f"Breenix Rust fork {rig.FORK[:9]} hosted on Linux",
                "session": session, "pr": self.args.pr,
                "note": "Linux crossover. Breenix compiler, runtime, target, sysroot and linker.",
            }
            print("Crossover series:", rig.write_series(
                rig.SERIES_DIR, f"{session}-linux",
                self.started.isoformat().replace("+00:00", "Z"), metadata, groups,
                provenance={"commit": commit, "facts": facts, "inputs": self.identity},
            ), flush=True)
        return path


def main():
    # Keep the stock parser, validation, QMP round order, series and cleanup.
    # Use the rig's wait implementation with the stricter task load limit.
    run_path = rig.runpy.run_path

    def with_load_limit(path):
        result = run_path(path)
        result["quiet_threshold"] = lambda: 9
        return result

    rig.runpy.run_path = with_load_limit
    rig.Rig = MeasurementRig
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(143))
    return rig.cli(sys.argv[1:])


if __name__ == "__main__":
    raise SystemExit(main())
