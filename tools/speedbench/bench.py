#!/usr/bin/env python3
"""Compare the release commands with the bcapture Linux and native macOS tools."""
import argparse
import bz2
import hashlib
import json
import os
from pathlib import Path
import random
import shutil
from statistics import median
import subprocess
import sys
import tempfile
import time

WORKER = Path(__file__).resolve().with_name("row.sh")
ROOT = WORKER.parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
import host_safety

CACHE = Path.home() / "Library/Caches/breenix/speedbench/v2"
KERNEL = ROOT / "target/aarch64-breenix-kernel/release/kernel-aarch64"
MIB = 1 << 20
# The speed bar for one input: the upper end of the paired ratio's interval.
BAR = 1.20
CODECS = {
    "gzip-1": ["-1"], "gzip-6": ["-6"], "gzip-9": ["-9"], "gzip-d": ["-6"],
    "bzip2-9": ["-9"], "bzip2-d": ["-9"],
    "xz-6-T1": ["-6", "-T1"], "xz-6-T0": ["-6", "-T0"], "xz-d": ["-6", "-T1"],
}
GREP = {
    "literal": ["-e", "unsafe"],
    "fold": ["-i", "-e", "unsafe"],
    "alternation": ["-E", "-e", "(error|warning|panic)[:!]"],
    "class": ["-E", "-e", r"fn [a-z_]+\(&mut self"],
    "repeat": ["-E", "-e", "[0-9]{4}"],
    "word": ["-w", "-e", "unsafe"],
    "invert": ["-v", "-e", "unsafe"],
    "count": ["-c", "-e", "unsafe"],
    "backref": ["-e", r"\([a-z]\)\1\1"],
}
ROWS = {
    f"{name}.{data}": (name.split("-")[0], data,
                       "decode" if name.endswith("-d") else "encode", [*args, "-c"])
    for name, args in CODECS.items() for data in ("busybox", "kernel", "random")
}
ROWS.update({f"gzip-d.{data}": ("gzip", data, "decode", [*CODECS["gzip-d"], "-c"])
             for data in ("hex", "dna", "decimal")})
ROWS.update({f"grep-{name}": ("grep", "source", "grep", args) for name, args in GREP.items()})


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def corpus(cache, kernel):
    if kernel is None:
        subprocess.run(["cargo", "build", "--offline", "--release", "-j", "8",
                        "--target", "aarch64-breenix-kernel.json", "-Zbuild-std=core,alloc",
                        "-Zbuild-std-features=compiler-builtins-mem", "-p", "kernel",
                        "--bin", "kernel-aarch64", "--target-dir", ROOT / "target"], check=True)
        kernel = KERNEL
    if kernel.read_bytes()[:4] != b"\x7fELF":
        raise ValueError("expected a release kernel ELF")
    # Treat the decompressed tar as an opaque byte stream.
    archive = ROOT / "vendor/busybox/busybox-1.37.0.tar.bz2"
    files = subprocess.check_output(["git", "ls-files", "-z", "--", "kernel/src/*.rs"])
    source = bytearray()
    for name in sorted(files.rstrip(b"\0").split(b"\0")):
        path = Path(os.fsdecode(name))
        if not path.is_symlink():
            source.extend(path.read_bytes())
            source.extend(b"\n")
    if not source.strip() or b"\0" in source:
        raise ValueError("expected nonempty source text")
    length = 32 * MIB
    source *= 1 + length // len(source)
    cache.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=cache.parent) as tmp:
        dest = Path(tmp) / "inputs"
        dest.mkdir()
        (dest / "source").write_bytes(source[:length - 1] + b"\n")
        (dest / "random").write_bytes(random.Random(472).randbytes(16 * MIB))
        # Large, narrow alphabets exercise short literal codes in long blocks.
        rng = random.Random(507)
        (dest / "hex").write_bytes(rng.randbytes(12_000_000).hex().encode("ascii"))
        bases = bytes.maketrans(bytes(range(256)), b"ACGT" * 64)
        (dest / "dna").write_bytes(rng.randbytes(24_000_000).translate(bases))
        with (dest / "decimal").open("wb") as pairs:
            for _ in range(1_200_000):
                pairs.write(b"%09d %09d\n" % (rng.randrange(10**9), rng.randrange(10**9)))
        (dest / "busybox").write_bytes(bz2.decompress(archive.read_bytes()))
        shutil.copyfile(kernel, dest / "kernel")
        hashes = {p.name: digest(p) for p in sorted(dest.iterdir())}
        (dest / "sha256.json").write_text(json.dumps(hashes, indent=2))
        dest.rename(cache)
    print(cache, hashes)


def load_gate():
    raw = subprocess.check_output(["sysctl", "-n", "vm.loadavg"], text=True)
    load = float(raw.strip(" {}\n").split()[0])
    if not 0 <= load <= 9:
        raise ValueError(f"refusing to start: one-minute load {load} outside 0..9")
    return load


def summary(samples, ours, ref):
    ratios = [p["ours"]["wall"] / p["ref"]["wall"] for p in samples]
    rng = random.Random(466)
    draws = sorted(median(rng.choices(ratios, k=len(ratios))) for _ in range(10000))
    ci = [draws[250], draws[9749]]
    return {
        "ratio": median(ratios), "ci": ci, "size_ratio": ours / ref,
        "ours_bytes": ours, "ref_bytes": ref,
        "bar": "pass" if ci[1] <= BAR and 100 * ours <= 101 * ref else "miss",
        **{f"{side}_{key}": median(p[side][key] for p in samples)
           for side in ("ours", "ref") for key in ("wall", "cpu")},
        "samples": samples,
    }


def parse(output, order):
    fields = output.split()
    if len(fields) != 2 + 6 * len(order):
        raise ValueError("incomplete worker output")
    ours, ref, *times = fields
    values = iter(times)
    pairs = []
    for first in order:
        sides = ("ours", "ref") if first == "O" else ("ref", "ours")
        pair = {"first": sides[0]}
        for side in sides:
            cpu = float(next(values)) + float(next(values))
            wall = int(next(values)) / 1_000_000
            if wall <= 0:
                raise ValueError("nonpositive wall time")
            pair[side] = {"wall": wall, "cpu": cpu}
        pairs.append(pair)
    return summary(pairs, int(ours), int(ref))


def build(target, tools, native):
    selection = ["--manifest-path", "userland/Cargo.toml"]
    for tool in sorted(tools):
        selection.extend(["-p", tool])
    if native and host_safety.linked(target, selection):
        raise ValueError(f"refusing native execution on {target}: libbreenix dependency")
    env = os.environ.copy()
    if not native:
        env[f"CARGO_TARGET_{target.upper().replace('-', '_')}_LINKER"] = "rust-lld"
    directory = ROOT / "userland/target"
    subprocess.run(["cargo", "build", "--locked", "--offline", "--release", "-j", "8",
                    "--target", target, "--target-dir", directory, *selection], env=env, check=True)
    return directory / target / "release"


def linux_image():
    # Use the archive suites' immutable oracle by default. The local Docker
    # tag may predate the addition of the archive packages.
    oracle = ROOT / "userland/xz/suite/golden/ORACLE"
    os.environ.setdefault("BCAPTURE_LINUX_IMAGE", oracle.read_text().split()[1])
    return host_safety.linux_image()


def measure(image, source, binary, reference, mode, args, order):
    with tempfile.TemporaryDirectory() as tmp:
        if image:
            cmd = [
                "docker", "run", "--rm", "--pull=never", "--network=none", "--read-only",
                "--cap-drop=ALL", "--security-opt=no-new-privileges", "--user=65534:65534",
                "--tmpfs=/tmp:mode=1777", "--workdir=/tmp", "--env=RAYON_NUM_THREADS=8",
                "-v", f"{source}:/source:ro", "-v", f"{binary}:/ours/{binary.name}:ro",
                "-v", f"{WORKER}:/row.sh:ro", image, "/usr/bin/nice", "-n", "15",
                "/bin/bash", "/row.sh", "/source", f"/ours/{binary.name}", reference,
            ]
        else:
            cmd = ["bash", WORKER, source, binary, reference]
        output = subprocess.check_output([*cmd, mode, order, *args], cwd=tmp, text=True)
    return parse(output, order)


def markdown(rows):
    lines = ["| Host | Row | Wall s (ours/ref) | CPU s (ours/ref) | Paired wall ratio [95% CI] | Size ratio | Bar |",
             "|---|---|---:|---:|---:|---:|---|"]
    for row in rows:
        label = f"| {row['host']} | {row['name']} |"
        if "bar" not in row:
            lines.append(label + f" — | — | — | — | {row['status']} |")
            continue
        lo, hi = row["ci"]
        lines.append(label + f" {row['ours_wall']:.5f}/{row['ref_wall']:.5f} |"
                     f" {row['ours_cpu']:.3f}/{row['ref_cpu']:.3f} |"
                     f" {row['ratio']:.3f} [{lo:.3f}, {hi:.3f}] |"
                     f" {row['size_ratio']:.4f} | {row['bar']} |")
    return "\n".join(lines) + "\n"


def run(opts, cache):
    load_gate()
    names = opts.rows or list(ROWS)
    if len(set(names)) != len(names) or opts.rounds < 1:
        raise ValueError("select distinct rows and a positive round count")
    hashes = json.loads((cache / "sha256.json").read_text())
    for key in {ROWS[name][1] for name in names}:
        if digest(cache / key) != hashes[key]:
            raise ValueError(f"changed corpus input: {key}")
    tools = {ROWS[name][0] for name in names}
    hosts = {}
    if opts.host != "macos":
        image, target = linux_image()
        hosts["linux"] = (image, build(target, tools, False),
                          {tool: f"/usr/bin/{tool}" for tool in tools})
    if opts.host != "linux":
        refs = {tool: shutil.which(tool, path="/usr/bin:/opt/homebrew/bin:/usr/local/bin")
                for tool in tools}
        present = {tool for tool in refs if refs[tool]}
        native = build(host_safety.native_target(), present, True) if present else None
        hosts["macos"] = (None, native, refs)

    rows = []
    report = {"head": subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip(),
              "load": load_gate(), "started": time.time(), "sha256": hashes,
              "rounds": opts.rounds, "rows": rows}
    opts.out.mkdir(parents=True)
    failed = False
    for host, (image, directory, refs) in hosts.items():
        for name in names:
            tool, data, mode, args = ROWS[name]
            ref = refs[tool]
            row = {"host": host, "name": name, "image": image, "reference": ref,
                   "mode": mode, "input": data, "args": ["-d", "-c"] if mode == "decode" else args}
            if mode == "decode":
                row["encoder_args"] = args
            print(host, name, flush=True)
            if ref is None:
                row["status"] = "unavailable"
            else:
                rng = random.Random(f"470/{name}")
                order = "".join(rng.choice("OR") for _ in range(opts.rounds))
                binary = directory / tool
                row["binary_sha256"] = digest(binary)
                try:
                    row.update(measure(image, cache / data, binary, ref, mode, args, order))
                    row["status"] = "verified"
                except (subprocess.CalledProcessError, ValueError) as exc:
                    print(f"{name}: {exc}", file=sys.stderr)
                    row["status"] = "error"
                    failed = True
            rows.append(row)
            report["updated"] = time.time()
            (opts.out / "results.json").write_text(json.dumps(report, indent=2) + "\n")
            (opts.out / "table.md").write_text(markdown(rows))
    print(markdown(rows))
    return int(failed or not any("bar" in r for r in rows))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cache", type=Path, default=CACHE)
    actions = parser.add_subparsers(required=True, dest="action")
    actions.add_parser("list")
    prep = actions.add_parser("corpus")
    prep.add_argument("--kernel", type=Path)
    bench = actions.add_parser("run")
    bench.add_argument("--host", choices=["linux", "macos", "both"], default="both")
    bench.add_argument("--rows", nargs="+", choices=ROWS)
    bench.add_argument("--rounds", type=int, default=15)
    bench.add_argument("--out", type=Path, required=True)
    opts = parser.parse_args()
    if opts.action == "list":
        print("\n".join(ROWS))
        return
    cache = opts.cache.resolve()
    if cache.is_relative_to(ROOT):
        parser.error("choose a cache outside the checkout")
    if os.nice(0) < 15:
        os.nice(15 - os.nice(0))
    os.environ["RAYON_NUM_THREADS"] = "8"
    if getattr(opts, "kernel", None):
        opts.kernel = opts.kernel.resolve()
    if opts.action == "run":
        opts.out = opts.out.resolve()
    os.chdir(ROOT)
    if opts.action == "corpus":
        return corpus(cache, opts.kernel)
    if sys.platform != "darwin":
        parser.error("start the sitting on macOS")
    return run(opts, cache)


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        sys.exit(f"speedbench: {error}")
