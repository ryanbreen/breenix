"""Seeded command inputs. Only the fixture builder writes the cache."""
import base64
from collections import Counter
import io
import os
import random
import re
import subprocess
import tarfile

MIB = 1 << 20
STAMP = 1_600_000_000


def write_names(dest, name, entries):
    (dest / name).write_bytes(b"".join(os.fsencode(p) + b"\0" for p in entries))


def trees(dest, rng, container):
    # Stage a single stream across the mount, even for the very wide directory.
    staging = dest / "fixture.tar"
    paths = []
    sizes = {}
    with tarfile.open(staging, "w", format=tarfile.USTAR_FORMAT) as archive:
        def add(name, data=b"", link=None):
            entry = tarfile.TarInfo(name)
            entry.mtime = STAMP
            if name.endswith("/"):
                entry.type, entry.mode = tarfile.DIRTYPE, 0o755
            elif link:
                entry.type, entry.linkname, entry.mode = tarfile.SYMTYPE, link, 0o777
            else:
                entry.size, entry.mode = len(data), 0o664
            archive.addfile(entry, io.BytesIO(data))

        dirs = ["tree"]
        add("tree/")
        for i in range(2000):
            parent = "tree" if i % 5 == 0 else dirs[-1]
            dirs.append(f"{parent}/d{i}")
            add(dirs[-1] + "/")
        for i in range(20_000):
            suffix = " café" if i % 317 == 0 else ""
            name = f"{dirs[i % 2000 + 1]}/f{i}{suffix}.rs"
            paths.append(name)
            size = min(4 * MIB, int(rng.lognormvariate(7.625, 1.51)))
            sizes[name] = size
            line = f"let value = {i}; // command fixture\n".encode()
            add(name, (line * (size // len(line) + 1))[:size])
            if i < 200:
                add(f"{dirs[i + 1]}/link{i}", link=name.split("/")[-1])
        for directory, count in [("wide", 100_000), ("medium", 2000)]:
            add(directory + "/")
            for i in range(count):
                add(f"{directory}/f{i:06d}")

    write_names(dest, "paths", paths)
    (dest / "paths.lf").write_text("".join(p + "\n" for p in paths))
    write_names(dest, "largest", sorted(paths, key=sizes.get, reverse=True)[:2000])
    write_names(dest, "first", paths[:2000])
    write_names(dest, "fork", paths[:5000])
    write_names(dest, "edits", rng.sample(paths, 200))
    write_names(dest, "nested", [f"dst/{i}/a/b" for i in range(5000)])
    write_names(dest, "new", [f"dst/{i}" for i in range(20_000)])
    # The image owns the final archives, file modes, checksums, and compression.
    with (dest / "prepared.tar").open("wb") as output:
        subprocess.run([*container, "/bin/bash", "/worker/fixtures.sh"], stdout=output, check=True)
    with tarfile.open(dest / "prepared.tar") as generated:
        for name in ("tree.tar", "tree.b.tar", "tree.tar.gz", "wide.tar", "medium.tar", "checks"):
            with generated.extractfile(name) as file:
                (dest / name).write_bytes(file.read())
    staging.unlink()
    (dest / "prepared.tar").unlink()


def generate(dest, container):
    rng = random.Random(534)
    source = (dest / "source").read_bytes()
    tokens = sorted(set(re.findall(rb"[a-zA-Z_][a-zA-Z_0-9]+", source)))
    (dest / "patterns").write_bytes(b"".join(p + b"\n" for p in rng.sample(tokens, 1000)))
    weights = [1 / i for i in range(1, len(tokens) + 1)]
    words = rng.choices(tokens, weights=weights, k=2_000_000)
    (dest / "words").write_bytes(b"\n".join(words) + b"\n")
    with (dest / "words.sorted").open("wb") as sorted_words:
        for word, count in sorted(Counter(words).items()):
            sorted_words.write((word + b"\n") * count)
    del words

    # Change a single byte on each selected line. This also gives cmp -l
    # differences throughout the file without shifting the remaining offsets.
    lines = source.split(b"\n")
    eligible = [i for i, line in enumerate(lines) if line.strip()]
    for i in rng.sample(eligible, len(lines) // 100):
        lines[i] = (b"X" if lines[i][:1] != b"X" else b"Y") + lines[i][1:]
    (dest / "pair").write_bytes(b"\n".join(lines))

    paths = rng.choices(range(1, 50_001), weights=[1 / i for i in range(1, 50_001)], k=500_000)
    with (dest / "log").open("wb") as log:
        for path in paths:
            log.write(b"client%06d - - [10/Oct/2000:13:55:%02d +0000] \"%s /articles/%d HTTP/1.1\" %d %d - \"reader/1.0\"\n"
                      % (rng.randrange(100000), rng.randrange(60), rng.choice([b"GET", b"POST"]),
                         path, rng.choice([200, 200, 304, 404]), rng.randrange(10000)))

    with (dest / "csv").open("wb") as csv, (dest / "dates").open("wb") as dates, \
            (dest / "left").open("wb") as left, (dest / "right").open("wb") as right:
        for i in range(1_000_000):
            day = b"2020-%02d-%02d" % (rng.randint(1, 12), rng.randint(1, 28))
            if i < 200_000:
                dates.write(day + b"\n")
            category = rng.choice([b"red", b"blue", b"gold", b"green"])
            csv.write(b"%d,%d.%02d,%s,%s,name%d,short text\n" %
                      (i, rng.randrange(1000), rng.randrange(100), day, category, rng.randrange(10000)))
            left.write(b"%06d,%s\n" % (i, day))
            right.write(b"%06d,%s\n" % (i, category))
    with (dest / "nums").open("wb") as nums:
        for _ in range(2_000_000):
            nums.write(b"%d\n" % rng.randrange(-10**7, 10**7))

    alphabet = "aAbBcC éèêñåαβγЯБЖ語字界🙂🌱\n"
    with (dest / "utf8").open("wb") as utf:
        while utf.tell() < 16 * MIB:
            utf.write("".join(rng.choices(alphabet, k=4096)).encode())
    with (dest / "big").open("wb") as big:
        for _ in range(256):
            big.write(rng.randbytes(MIB))
    with (dest / "big").open("rb") as big:
        raw = big.read(64 * MIB)
    (dest / "raw").write_bytes(raw)
    (dest / "encoded").write_bytes(base64.encodebytes(raw))
    (dest / "tiny").write_bytes(b"tiny file\n")
    trees(dest, rng, container)
