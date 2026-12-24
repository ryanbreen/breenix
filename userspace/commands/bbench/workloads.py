"""Workload recipes shared by the R240 and ARM64 QEMU runners."""

from pathlib import Path

SELFHOST = ("bobj", "bld", "bmake", "bcc")


def cargo_build(workspace, recipe, package, profile, output, target=()):
    return ["command", workspace, *recipe, "build", "--offline", "--frozen",
            "--profile", profile, "-p", package, "--target-dir", output, *target]


def selfhost_build(source, recipe, package, output, target=()):
    return cargo_build(Path(source) / "toolchain", recipe, package, "selfhost", output, target)


def samples_for(case, count):
    return 1 if case == "bcc" else count
