#!/usr/bin/env python3
"""Round trips between our lzop and the reference, over a seeded corpus.

    round-trip.py IMAGE HOST_LZOP [LINUX_LZOP] [--count N] [--seed N]

IMAGE is the ID of an image with the reference lzop. HOST_LZOP is our command
for this machine, and LINUX_LZOP is a static build of it that runs in IMAGE.
Each build decodes every stream that the reference wrote, and the reference
decodes every stream that each build wrote. All builds must write equal bytes.
"""
import argparse
import os
import random
import subprocess
import sys
import tempfile

WORDS = b"the quick brown fox jumps over a lazy dog while 0123456789 bytes pass by".split()
EDGES = [0, 1, 2, 3, 4, 5, 8, 17, 18, 19, 237, 238, 239, 240, 255, 256, 273, 274, 2048, 2049,
         3072, 3073, 16383, 16384, 16385, 49151, 49152, 262143, 262144, 262145, 524288]
LEVELS = ["-1", "-2", "-3", "-4", "-5", "-6", "-7", "-8", "-9"]
EXTRAS = [[], ["-F"], ["-CC"], ["--crc32"], ["-CC", "--crc32"], ["--filter=1"],
          ["--filter=4"], ["--filter=16", "--crc32"]]
# The reference writes stored blocks under these options that it then refuses
# (C8), so only our streams are tried with them.
OURS = ["-CC", "--filter=1"]


def text(r, n):
    out = bytearray()
    while len(out) < n:
        out += r.choice(WORDS) + b" "
    return bytes(out[:n])


def repeats(r, n):
    """Fresh bytes mixed with copies at chosen distances and lengths."""
    out = bytearray(r.randbytes(min(n, 8)))
    while len(out) < n:
        if r.random() < 0.4:
            out += r.randbytes(r.choice([1, 2, 3, 4, 15, 18, 19, 238, 239, 600]))
            continue
        limit = r.choice([8, 64, 1024, 2048, 2049, 3072, 16384, 16385, 49151, 49152, 70000])
        distance = r.choice([limit, r.randint(1, limit)])
        distance = min(distance, len(out))
        length = r.choice([2, 3, 4, 8, 9, 10, 33, 34, 264, 265, 289, 290, r.randint(2, 3000)])
        for _ in range(length):
            out.append(out[-distance])
    return bytes(out[:n])


def corpus(count, seed):
    """The first entries cover each edge size. The rest have random sizes."""
    r = random.Random(seed)
    kinds = [text, repeats, lambda r, n: r.randbytes(n), lambda r, n: bytes([r.randrange(256)]) * n,
             lambda r, n: b"".join((i * 3).to_bytes(4, "little") for i in range(n // 4 + 1))[:n]]
    for i in range(count):
        size = EDGES[i] if i < len(EDGES) else int(2 ** r.uniform(0, 19.5))
        kind = kinds[(i + i // len(EDGES)) % len(kinds)]
        yield kind(r, size), [LEVELS[i % 9], *EXTRAS[(i // 9 + i) % len(EXTRAS)]]


def script(path, jobs, tool, encoded, decoded):
    """Write a shell script that encodes every entry and decodes `decoded`."""
    lines = ["cd \"$(dirname \"$0\")\" || exit 1", f"T={tool}", "bad=0",
             "fail() { echo \"$1\"; bad=1; }"]
    for i, flags in enumerate(jobs):
        if encoded:
            lines.append(f"\"$T\" {' '.join(flags)} -c {i}.raw > {i}.{encoded} || fail 'encode {i}'")
        if encoded and encoded != "ref":
            lines.append(f"\"$T\" {flags[0]} {' '.join(OURS)} -c {i}.raw > {i}.{encoded}-sums "
                         f"|| fail 'encode {i} with sums'")
        for kind in decoded:
            lines.append(f"\"$T\" -t -q {i}.{kind} || fail 'test {i}.{kind}'")
            lines.append(f"\"$T\" -dc {i}.{kind} | cmp - {i}.raw || fail 'decode {i}.{kind}'")
    with open(path, "w") as f:
        f.write("\n".join(lines) + "\nexit $bad\n")


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawTextHelpFormatter)
    p.add_argument("image")
    p.add_argument("host")
    p.add_argument("linux", nargs="?")
    p.add_argument("--count", type=int, default=200)
    p.add_argument("--seed", type=int, default=20261219)
    p.add_argument("--keep", help="write the corpus and the streams to this new directory")
    a = p.parse_args()
    with tempfile.TemporaryDirectory() as temp:
        d = a.keep or temp
        if a.keep:
            os.mkdir(d)
        jobs, plain = [], 0
        for i, (data, flags) in enumerate(corpus(a.count, a.seed)):
            with open(f"{d}/{i}.raw", "wb") as f:
                f.write(data)
            jobs.append(flags)
            plain += len(data)
        docker = ["docker", "run", "--rm", "--network=none", "-v", f"{os.path.realpath(d)}:/w"]
        if a.linux:
            docker += ["-v", f"{os.path.realpath(a.linux)}:/ours:ro"]
        docker += [a.image, "sh"]
        ours = ["host"] + (["linux"] if a.linux else [])
        script(f"{d}/1.sh", jobs, "lzop", "ref", ["ref"])
        script(f"{d}/2.sh", jobs, f"'{os.path.realpath(a.host)}'", "host", ["ref", "host"])
        script(f"{d}/3.sh", jobs, "/ours", "linux", ["ref", "linux"])
        script(f"{d}/4.sh", jobs, "lzop", None, ours + [f"{k}-sums" for k in ours])
        steps = [docker + ["/w/1.sh"], ["sh", f"{d}/2.sh"]]
        steps += [docker + ["/w/3.sh"]] if a.linux else []
        steps += [docker + ["/w/4.sh"]]
        for step in steps:
            if subprocess.run(step).returncode:
                sys.exit(f"FAILED: {step[-1]}")
        sizes = {}
        for kind in ["ref", *ours]:
            streams = [open(f"{d}/{i}.{kind}", "rb").read() for i in range(a.count)]
            sizes[kind] = sum(map(len, streams))
            if kind == "linux" and any(
                    s != open(f"{d}/{i}.host", "rb").read() for i, s in enumerate(streams)):
                sys.exit("FAILED: the two builds wrote different streams")
    print(f"{a.count} entries, {plain} plain bytes, seed {a.seed}")
    for kind in ours:
        print(f"{kind}: decoded {a.count} of {a.count} reference streams, and the reference "
              f"decoded {a.count} of {a.count} from {kind}, and as many with {' '.join(OURS)}")
    print("stream bytes: " + ", ".join(f"{k} {v}" for k, v in sizes.items()))


if __name__ == "__main__":
    main()
