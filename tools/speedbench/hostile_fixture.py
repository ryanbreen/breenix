"""A few kilobytes of every corpus input, enough for each row to do visible work."""
import base64
import hashlib
import io
import os
import tarfile

STAMP = 1_600_000_000


def pack(path, files, root, links=()):
    with tarfile.open(path, "w", format=tarfile.USTAR_FORMAT) as archive:
        def add(name, kind, mode, data=b"", link=""):
            entry = tarfile.TarInfo(name)
            entry.mtime, entry.type, entry.mode = STAMP, kind, mode
            entry.linkname, entry.size = link, len(data)
            entry.uid, entry.gid = os.getuid(), os.getgid()
            archive.addfile(entry, io.BytesIO(data))

        entries = {d: (tarfile.DIRTYPE, 0o755) for d in {root, *(f.rsplit("/", 1)[0] for f in files)}}
        entries.update({f: (tarfile.REGTYPE, 0o664, data) for f, data in files.items()})
        entries.update({f: (tarfile.SYMTYPE, 0o777, b"", target) for f, target in links})
        # A directory's entries follow it directly, so tar restores its time last.
        for name, entry in sorted(entries.items()):
            add(name, *entry)


def build(dest):
    def write(name, data):
        (dest / name).write_bytes(data)

    def names(name, entries):
        write(name, b"".join(os.fsencode(e) + b"\0" for e in entries))

    source = (b"unsafe  value = 2026;\nerror: zzz re\nfn step(&mut self) { plain }\n"
              + b"x" * 90 + b"\nUNSAFE safe\n") * 4
    write("source", source)
    write("pair", source.replace(b"plain", b"Plain", 1))
    write("patterns", b"value\nstep\n")
    for name in ("busybox", "kernel", "random", "hex", "dna", "decimal", "raw", "big"):
        write(name, hashlib.sha256(name.encode()).hexdigest().encode() * 40 + b"\n")
    write("encoded", base64.encodebytes((dest / "raw").read_bytes()))
    write("tiny", b"tiny file\n")
    write("utf8", "aé 語 🙂\nAЯ b\n".encode() * 9)
    write("log", b'c%d - - [10/Oct/2000:13:55:01 +0000] "GET /a HTTP/1.1" 200 7 - "r"\n' % 5 * 120)
    write("csv", b"2,1.50,2020-01-02,red,n,t\n1,2.50,2020-01-01,blue,n,t\n")
    write("words", b"pear\nfig\npear\napple\n")
    write("words.sorted", b"apple\nfig\npear\npear\n")
    write("nums", b"10\n-2\n9\n")
    write("dates", b"2020-01-02\n2020-03-04\n")
    write("left", b"01,a\n02,b\n")
    write("right", b"01,c\n02,d\n")

    tree = {f"tree/d{i % 3}/f{i}.rs": b"let value = %d;\n" % i * (1 + 300 * i) for i in range(12)}
    # Decomposed, because the native tar rewrites a composed name.
    tree["tree/d1/cafe\u0301 x.rs"] = b"value\n"
    links = [("tree/d0/link", "f0.rs")]
    pack(dest / "tree.tar", tree, "tree", links)
    edited = {"tree.b" + k[4:]: v + b"changed\n" * (k.endswith("f3.rs")) for k, v in tree.items()}
    pack(dest / "tree.b.tar", edited, "tree.b", [("tree.b/d0/link", "f0.rs")])
    with tarfile.open(dest / "tree.tar.gz", "w:gz", format=tarfile.USTAR_FORMAT) as out, \
            tarfile.open(dest / "tree.tar") as entries:
        for entry in entries:
            out.addfile(entry, entries.extractfile(entry) if entry.isreg() else None)
    for name in ("wide", "medium"):
        pack(dest / f"{name}.tar", {f"{name}/f{i:03d}": b"" for i in range(30)}, name)
    for name in ("paths", "largest", "first", "fork"):
        names(name, tree)
    names("nested", [f"dst/{i}/a/b" for i in range(5)])
    names("new", [f"dst/{i}" for i in range(5)])
    write("checks", b"".join(hashlib.sha256(v).hexdigest().encode() + b"  " + os.fsencode(k) + b"\n"
                             for k, v in tree.items()))
