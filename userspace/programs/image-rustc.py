#!/usr/bin/env python3
"""Keep Cargo's private artifact names, but give rustc a checkout-independent crate ID."""

import hashlib
import os
from pathlib import Path
import subprocess
import sys


def image_flags(args):
    # Cargo can keep the logical --manifest-path while rustc sees the real cwd.
    root = Path(__file__).absolute().parents[2]
    manifest = Path(os.environ["CARGO_MANIFEST_DIR"])
    paths = [(root, "/breenix")]
    if (physical := root.resolve()) != root:
        paths.append((physical, "/breenix"))
    # devvm's snapshot and the one made by rust-fork.sh have different
    # directory names. rustc uses the last matching prefix.
    if library := os.environ.get("__CARGO_TESTS_ONLY_SRC_ROOT"):
        paths.append((Path(library), "/breenix/rust-fork/library"))
    source = manifest.name
    for directory, prefix in paths:
        args.append(f"--remap-path-prefix={directory}={prefix}")
        if manifest.is_relative_to(directory):
            source = str(Path(prefix) / manifest.relative_to(directory))

    # Cargo hashes absolute dependency paths and linker flags before rustc
    # remaps file names. Replace its disambiguator, keeping Cargo's output
    # filenames and the separate std pin and overlay metadata arguments.
    identity = [source, os.environ["CARGO_PKG_NAME"], os.environ["CARGO_PKG_VERSION"],
                args[args.index("--crate-type") + 1], Path(args[args.index("--target") + 1]).name]
    identity.extend(value for flag, value in zip(args, args[1:]) if flag == "--cfg")
    for i, value in enumerate(args):
        if value.startswith("metadata=") and args[i - 1] == "-C":
            args[i] = "metadata=" + hashlib.sha256(os.fsencode("\0".join(identity))).hexdigest()
            return
    sys.exit("image-rustc: missing Cargo crate metadata")


def link_inputs(args):
    """The linker script and native archives that a program's flags name."""
    values = [value for flag, value in zip(args, args[1:]) if flag in ("-L", "-C")]
    values += [value[2:] for value in args if value.startswith(("-C", "-L")) and len(value) > 2]
    for value in values:
        if value.startswith("native="):
            yield from sorted(Path(value.removeprefix("native=")).glob("*.a"))
        elif value.startswith("link-arg=-T"):
            yield Path(value.removeprefix("link-arg=-T"))


def record_link_inputs(args):
    """Add them to the inputs rustc lists for Cargo, which does not see what the linker reads.

    Without this, a program stays as it was when only libc.a or the linker script changes.
    """
    name = args[args.index("--crate-name") + 1]
    suffix = next((value.removeprefix("extra-filename=") for value in args if value.startswith("extra-filename=")), "")
    listing = Path(args[args.index("--out-dir") + 1]) / f"{name}{suffix}.d"
    text = listing.read_text()
    first, rest = text.split("\n", 1)  # Cargo reads the first rule and no other.
    paths = "".join(" " + str(path.absolute()).replace(" ", "\\ ") for path in link_inputs(args))
    listing.write_text(first + paths + "\n" + rest)


if __name__ == "__main__":
    compiler, *flags = sys.argv[1:]
    # Leave build scripts, host tools, and Cargo's compiler probes alone.
    if "--target" in flags and "--crate-type" in flags and "--out-dir" in flags:
        # The commands of the development toolchain are compiled with the flags of bcargo.
        if "BREENIX_LINK_INPUTS_ONLY" not in os.environ:
            image_flags(flags)
        if flags[flags.index("--crate-type") + 1] == "bin":
            # rustc takes its job tokens from descriptors that Cargo opened.
            status = subprocess.run([compiler, *flags], close_fds=False).returncode
            if status:
                sys.exit(status if status > 0 else 128 - status)
            record_link_inputs(flags)
            sys.exit(0)
    os.execvp(compiler, [compiler, *flags])
