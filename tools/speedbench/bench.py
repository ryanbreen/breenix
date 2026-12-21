#!/usr/bin/env python3
"""Compare the release commands with the bcapture Linux and native macOS tools."""
import argparse
import hashlib
import io
import json
import math
import os
from pathlib import Path
import random
import shutil
from statistics import median
import subprocess
import sys
import tarfile
import tempfile
import time

import container_run
import corpus_v3
from workloads import Row, add_commands

WORKER = Path(__file__).resolve().with_name("row.sh")
ROOT = WORKER.parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
import host_safety

# v4: the tar input replaced the BusyBox source tree, so v3 caches no longer match.
CACHE = Path.home() / "Library/Caches/breenix/speedbench/v4"
KERNEL = ROOT / "target/aarch64-breenix-kernel/release/kernel-aarch64"
MIB = 1 << 20
# The speed bar for one input: the upper end of the paired ratio's interval.
BAR = 1.20
GAP = 1.10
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
    f"{name}.{data}": Row(name.split("-")[0], data, (*args, "-c"), "codec", "roundtrip",
                         threads="single" if name.endswith("-T1") else "default",
                         decode=name.endswith("-d"))
    for name, args in CODECS.items() for data in ("tar", "kernel", "random")
}
ROWS.update({f"gzip-d.{data}": Row("gzip", data, ("-6", "-c"), "codec", "roundtrip", decode=True)
             for data in ("hex", "dna", "decimal")})
ROWS.update({f"grep-{name}": Row("grep", "source", tuple(args), "filter") for name, args in GREP.items()})
ROWS["grep-fold.utf8"] = Row("grep", "source", tuple(GREP["fold"]), "filter", locale="C.UTF-8")
add_commands(ROWS)
ALL_ROWS = ROWS
ROWS = {name: spec for name, spec in ALL_ROWS.items() if spec.threads == "default"}


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def source_tar():
    """A ustar stream of the tracked userland Rust sources, with fixed metadata."""
    files = subprocess.check_output(["git", "ls-files", "-z", "--", "userland/*.rs"], cwd=ROOT)
    stream = io.BytesIO()
    with tarfile.open(fileobj=stream, mode="w", format=tarfile.USTAR_FORMAT) as archive:
        for name in sorted(files.rstrip(b"\0").split(b"\0")):
            path = ROOT / os.fsdecode(name)
            if path.is_symlink():
                continue
            data = path.read_bytes()
            info = tarfile.TarInfo(os.fsdecode(name))
            info.size, info.mode, info.mtime = len(data), 0o644, 0
            archive.addfile(info, io.BytesIO(data))
    data = stream.getvalue()
    if len(data) < 4 * MIB:
        raise ValueError("expected at least 4 MiB of tracked userland source")
    return data


def corpus(cache, kernel):
    image, _ = linux_image()
    cache.parent.mkdir(parents=True, exist_ok=True)
    container_run.preflight(image, cache.parent)
    if cache.exists():
        raise ValueError("choose a new corpus directory")
    if kernel is None:
        subprocess.run(["cargo", "build", "--offline", "--release", "-j", "8",
                        "--target", "aarch64-breenix-kernel.json", "-Zbuild-std=core,alloc",
                        "-Zbuild-std-features=compiler-builtins-mem", "-p", "kernel",
                        "--bin", "kernel-aarch64", "--target-dir", ROOT / "target"], check=True)
        kernel = KERNEL
    if kernel.read_bytes()[:4] != b"\x7fELF":
        raise ValueError("expected a release kernel ELF")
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
        # Treat the tar as an opaque byte stream.
        (dest / "tar").write_bytes(source_tar())
        shutil.copyfile(kernel, dest / "kernel")
        corpus_v3.generate(dest, container_run.command(image, dest))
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


def extend(result):
    low, high = result["ci"]
    return len(result["samples"]) == 15 and any(low < x < high for x in (GAP, BAR))


def middle(values):
    values = sorted(values)
    return (values[(len(values) - 1) // 2] + values[len(values) // 2]) // 2


def summary(samples, ours, ref):
    # Scale the ratios of whole microseconds to one even denominator. The
    # medians, the interval, and both decisions then stay exact integers.
    unit = 2 * math.lcm(*(p["ref"]["wall_us"] for p in samples))
    ratios = [p["ours"]["wall_us"] * (unit // p["ref"]["wall_us"]) for p in samples]
    rng = random.Random(466)
    draws = sorted(middle(rng.choices(ratios, k=len(ratios))) for _ in range(10000))
    center, low, high = middle(ratios), draws[250], draws[9749]
    cpu = [p["ours"]["cpu_ms"] / p["ref"]["cpu_ms"] for p in samples if p["ref"]["cpu_ms"]]
    return {
        "ratio": center / unit, "ci": [low / unit, high / unit],
        "size_ratio": ours / ref if ref else None,
        "cpu_ratio": median(cpu) if len(cpu) == len(samples) else None,
        "gap": 10 * center > 11 * unit and low > unit,
        "ours_bytes": ours, "ref_bytes": ref,
        "bar": "pass" if 5 * high <= 6 * unit and 100 * ours <= 101 * ref else "miss",
        **{f"{side}_{key}": median(p[side][key] for p in samples)
           for side in ("ours", "ref") for key in ("wall_us", "cpu_ms")},
        "samples": samples,
    }


def parse(output, order, smoke=False):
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
            # Bash prints user and system seconds with three decimals.
            cpu = sum(int(next(values).replace(".", "")) for _ in range(2))
            wall = int(next(values))
            if wall <= 0:
                raise ValueError("nonpositive wall time")
            pair[side] = {"wall_us": wall, "cpu_ms": cpu}
        pairs.append(pair)
    if smoke:
        return {"pairs": len(pairs), "ours_bytes": int(ours), "ref_bytes": int(ref)}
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
    image, target = host_safety.linux_image()
    label = subprocess.check_output(["docker", "image", "inspect", "--format",
                                     '{{index .Config.Labels "speedbench.diagnostic"}}', image],
                                    text=True).strip()
    if label == "true":
        raise ValueError("diagnostic image cannot serve as the reference")
    return image, target


def worker(image, cache, binary, reference, spec, order):
    settings = {"SB_DATA": spec.data, "SB_VERIFY": spec.verify, "SB_LIST": spec.names,
                "SB_LOCALE": spec.locale, "SB_SETUP": spec.setup, "SB_STATUS": str(spec.status),
                "SB_DECODE": str(int(spec.decode))}
    with tempfile.TemporaryDirectory() as tmp:
        if image:
            cmd = [*container_run.command(image, cache, binary, settings),
                   "/bin/bash", "/worker/row.sh", "/inputs", f"/ours/{binary.name}"]
        else:
            cmd = ["bash", WORKER, cache, binary]
        return subprocess.run([*cmd, reference, spec.mode, order, *spec.args],
                              cwd=tmp, env={**os.environ, **settings}, capture_output=True)


def measure(image, cache, binary, reference, spec, order, smoke):
    result = worker(image, cache, binary, reference, spec, order)
    if result.returncode:
        reason = result.stderr.decode(errors="replace").strip()
        raise ValueError(f"worker exit {result.returncode}: {reason[-600:]}")
    return parse(result.stdout.decode(), order, smoke)


def ranking(rows):
    groups = {}
    for row in rows:
        if not row.get("scored") or not row.get("gap"):
            continue
        group = groups.setdefault(row["owner"], {"owner": row["owner"], "score": 0,
                                                "release_miss": False, "rows": []})
        group["score"] += (4 - row["tier"]) * math.log(row["ci"][0])
        group["release_miss"] |= row["bar"] == "miss"
        group["rows"].append([row["host"], row["name"]])
    return sorted(groups.values(), key=lambda g: (not g["release_miss"], -g["score"], g["owner"]))


def markdown(rows):
    lines = ["| Host | Row | Locale | Verifier | Pairs | Result |", "|---|---|---|---|---:|---|"]
    for row in rows:
        result = row.get("bar", row["status"])
        lines.append(f"| {row['host']} | {row['name']} | {row['locale']} | {row['verifier']} | "
                     f"{row.get('pairs', len(row.get('samples', [])))} | {result} |")
    return "\n".join(lines) + "\n"


def native_reference(tool):
    brew = "/opt/homebrew/bin:/usr/local/bin"
    gnu = shutil.which("g" + tool, path=brew)
    if gnu or tool == "awk":
        return gnu, True
    return shutil.which(tool, path="/usr/bin:/bin:" + brew), False


def check_inputs(cache, hashes, names):
    required = set()
    for name in names:
        spec = ALL_ROWS[name]
        if spec.names:
            required.add(spec.names)
        for key in spec.data.split():
            required.add(key + ".tar" if key in ("tree", "tree.b", "wide", "medium") else key)
    for key in sorted(required):
        if key not in hashes or digest(cache / key) != hashes[key]:
            raise ValueError(f"missing or changed corpus input: {key}")


def run(opts, cache):
    names = opts.rows or list(ALL_ROWS)
    if opts.smoke:
        opts.rounds = 3
    if len(set(names)) != len(names) or opts.rounds < 1:
        raise ValueError("select distinct rows and a positive round count")
    hashes = json.loads((cache / "sha256.json").read_text())
    check_inputs(cache, hashes, names)
    tools = {ALL_ROWS[name].tool for name in names}
    hosts = {}
    versions = []
    if opts.host != "macos":
        image, target = linux_image()
        versions = container_run.preflight(image, cache)
        refs = {tool: ("/usr/bin/gawk" if tool == "awk" else f"/usr/bin/{tool}", True)
                for tool in tools}
        load_gate()
        hosts["linux"] = (image, build(target, tools, False), refs)
    if opts.host != "linux":
        refs = {tool: native_reference(tool) for tool in tools}
        present = {tool for tool in refs if refs[tool][0]}
        load_gate()
        native = build(host_safety.native_target(), present, True) if present else None
        hosts["macos"] = (None, native, refs)

    rows = []
    report = {"head": subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip(),
              "load": load_gate(), "started": time.time(), "sha256": hashes, "versions": versions,
              "rounds": opts.rounds, "smoke": opts.smoke, "rows": rows}
    opts.out.mkdir(parents=True)
    failed = False
    for host, (image, directory, refs) in hosts.items():
        for name in names:
            spec = ALL_ROWS[name]
            ref, eligible = refs[spec.tool]
            scored = eligible and spec.threads == "default" and not opts.smoke
            row = {"host": host, "name": name, "image": image, "reference": ref,
                   "mode": spec.mode, "input": spec.data, "args": ["-d", "-c"] if spec.decode else spec.args,
                   "verifier": spec.verify, "locale": spec.locale, "threads": spec.threads,
                   "argument_list": spec.names, "tier": spec.tier, "owner": spec.owner,
                   "load": load_gate(), "scored": scored}
            if spec.decode:
                row["encoder_args"] = spec.args
            print(host, name, flush=True)
            if not ref or (not image and spec.setup in ("cross", "ps", "df")):
                row["status"] = "unavailable"
                failed |= opts.smoke
            else:
                rng = random.Random(f"470/{name}")
                order = "".join(rng.choice("OR") for _ in range(opts.rounds))
                binary = directory / spec.tool
                row["binary_sha256"] = digest(binary)
                try:
                    result = measure(image, cache, binary, ref, spec, order, opts.smoke)
                    if scored and extend(result):
                        row["extension_load"] = load_gate()
                        more = measure(image, cache, binary, ref, spec,
                                       "".join(rng.choice("OR") for _ in range(16)), False)
                        if any(result[k] != more[k] for k in ("ours_bytes", "ref_bytes")):
                            raise ValueError("output sizes changed across batches")
                        result = summary(result["samples"] + more["samples"],
                                         result["ours_bytes"], result["ref_bytes"])
                    if not scored:
                        result.pop("bar", None)
                        result.pop("gap", None)
                    row.update(result, status="verified")
                except (subprocess.CalledProcessError, ValueError) as exc:
                    print(f"{name}: {exc}", file=sys.stderr)
                    row["status"] = "error"
                    failed = True
            rows.append(row)
            report["updated"] = time.time()
            if not opts.smoke:
                report["ranking"] = ranking(rows)
            (opts.out / "results.json").write_text(json.dumps(report, indent=2) + "\n")
            (opts.out / "table.md").write_text(markdown(rows))
    return int(failed or not any(r["status"] == "verified" for r in rows))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cache", type=Path, default=CACHE)
    actions = parser.add_subparsers(required=True, dest="action")
    actions.add_parser("list")
    prep = actions.add_parser("corpus")
    prep.add_argument("--kernel", type=Path)
    bench = actions.add_parser("run")
    bench.add_argument("--host", choices=["linux", "macos", "both"], default="both")
    bench.add_argument("--rows", nargs="+", choices=ALL_ROWS)
    bench.add_argument("--rounds", type=int, default=15)
    bench.add_argument("--smoke", action="store_true", help="verify three pairs without scoring")
    bench.add_argument("--out", type=Path, required=True)
    opts = parser.parse_args()
    if opts.action == "list":
        print("\n".join(ALL_ROWS))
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
