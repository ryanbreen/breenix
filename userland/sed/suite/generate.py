"""Rebuild case inputs only. Capture separately with bcapture --debian."""
import json
from pathlib import Path
from random import Random

root = Path(__file__).parent
cases = []
for folder in ("inputs", "fixtures", "golden"):
    (root / folder).mkdir(exist_ok=True)


def case(name, *args, stdin=None):
    row = dict(id=name, argv=args, source="gnu", fixture="data")
    if stdin is not None:
        (root / "inputs" / (name + ".in")).write_bytes(stdin)
    cases.append(row)


files = {"a": "alpha 11\nBeta 22\nalpha 3\nlast", "b": "xy\nzz\n",
         "script": "1,2y/ae/AE/\n$p\n", "aux": "X\nY\n"}
entries = [dict(kind="file", path=k, text=v, mode="0640") for k, v in files.items()]
entries.append(dict(kind="symlink", path="link", target="a"))
for name, raw in [("latin", b"\xe9 x\n"), ("next", b"x\xff\nx\xe2\x82"),
                  ("raw-script", b"s/\xff/\xfe/g;y/x/\xff/\n")]:
    entries.append(dict(kind="file", path=name, hex=raw.hex()))
(root / "fixtures/data.json").write_text(json.dumps(dict(entries=entries), indent=2) + "\n")
case("scripts", "--silent", "--file=script", "-e", "1,+1p", "a")
case("range", "-sn", r"0,/beta/I{=;p;};3,~2F", "a", "b")
case("stride", "-n", r"0~3!p;\%XY%I=", "a", "b")
case("captures", "-E", r"s/([a-z]+) ([0-9]+)/\U\1\E:\2:\u&/Ig", "a")
case("multiline", "-rn", r"N;/^B/Ms/^([a-z])/\u\1/gimp;P;D", "a")
case("text", "1i before\n2,3c\\\nnew\\\nline\n$a after", "a")
case("branch", ":again;s/a/A/;tagain;Tdone;d;:done;p", "a")
case("hold", "-n", "1h;2H;3{x;G;p;};4{g;P;}", "a")
case("null", "-zu", "N;s/\\x00/-/;p;z", stdin=b"a\0b\0c")
case("list", "-nl6", "l;l 0", stdin=b"12345\t\\\x01\n")
case("quit", "n;=;q7", "a")
case("silent-quit", "1a later\nQ3", "a")
case("read", "1r aux\nR b", "a")
case("write", "-n", "N;W /dev/stdout\ns/a/A/gw /dev/stdout", "a")
case("shell", "-n", "1e echo explicit\n2s/.*/echo evaluated/ep", "a")
case("debug", "--debug", "s/x/X/g", "b")
case("sandbox", "--sandbox", "s/a/b/w output", "a")
case("posix", "--posix", "z", "a")
case("backup", "-i.bak", "s/a/A/g", "a", "a.bak")
case("star", "--in-place=old-*", "--follow-symlinks", "w /dev/stdout\ns/x/X/", "link", "old-a")
case("inplace", "-i", "s/a/A/gw /dev/stdout", "a", "a")
case("stdin", "--expression=p", "-n", "/dev/stdin", stdin=b"raw")
rng = Random(417)
for i in range(16):
    script = ";".join(rng.choice(["", "2,3", "1~2", "/a/!", "2,+1", "$"]) +
                      rng.choice(["p", "d", "y/ab/BA/", "s/[a-z]/<&>/2g",
                                  "s/^/pre/", "h", "G", "x", "=", "s/a*/_/g"])
                      for _ in range(4))
    case(f"fuzz-{i:02}", script, "a", "b")
case("condition", "-n", "s/a/A/;Tno;tend;:no;p;b;:end;=", "a")
case("case-state", "-E", r"s/(a)?(l)/\u\1\2-\L&\E-\lZ/g", "a")
case("reuse", "-n", r"/a\(l\)/s//\1/p", "a")
case("blocked-read", "--sandbox", "1r aux", "a")
case("blocked-shell", "--sandbox", "e echo unsafe", "a")
case("trace", "--debug", "-n", "1{h;s/xy/X/;p;};2x", "b")
case("mode", "-i.bak", "1e stat -c %a a\nw /dev/stdout", "a", "b")
case("permissions", "-i", "1s/.*/stat -c %a a/ew /dev/stdout", "a", "b")
case("bytes-edit", "s/x/y/", "latin", "next")
case("bytes-second", "-n", "2p", stdin=b"\xe9 x\nsecond\n")
case("bytes-inplace", "-i.bak", "s/x/y/gw /dev/stdout", "latin", "next")
case("bytes-list", "-n", "h;s/./_/g;G;l", stdin=b"\xff\n\xe9 x\n\xc3\xa9\xe2\x82")
case("bytes-script", "-f", "raw-script", stdin=b"x\xff\n")
case("bytes-capture", "-E", r"s/([^z]+)/<\1>/g", stdin=b"\xe9 x\n\xff\na\xe2\x82")
(root / "manifest.json").write_text(json.dumps(
    dict(format=1, program="sed", binary="sed", cases=cases), indent=2) + "\n")
