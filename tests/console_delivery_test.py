"""Compile the actual delivery functions with host substitutes for their devices."""
from pathlib import Path
import subprocess
import tempfile

from arm_serial_tty_test import item

ROOT = Path(__file__).resolve().parents[1]


def build():
    kernel = ROOT / "kernel/src"
    source = (ROOT / "tests/fixtures/console_delivery.rs").read_text()
    source = source.replace("@kernel", str(kernel))
    for name, path, signature in [
        ("input", "tty/driver.rs", "fn input_char_source_nonblock("),
        ("admit", "ipc/stdin.rs", "pub(crate) fn admit("),
        ("redirect", "tty/vt_ioctl.rs", "pub(crate) fn redirected_write("),
        ("wire", "serial.rs", "fn wire_bytes("),
        ("transmit", "serial.rs", "fn transmit_byte("),
        ("serial", "serial.rs", "pub(crate) fn write_redirected("),
    ]:
        source = source.replace("@" + name, item((kernel / path).read_text(), signature))
    attrs = (ROOT / "libs/libbreenix/src/termios.rs").read_text()
    source = source.replace("@termios", attrs[attrs.index("pub mod lflag"):attrs.index("/// Linux TCGETS")])
    getty = (ROOT / "userland/crates/bu-login/src/getty.rs").read_text()
    start = getty.index("\n", getty.index("check(bu_sys::terminal_attributes("))
    return source.replace("@login", getty[start:getty.index("check(bu_sys::set_terminal_attributes(", start)])


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as tmp:
        src = Path(tmp) / "delivery.rs"
        src.write_text(build())
        exe = src.with_suffix("")
        subprocess.run(["rustc", "--edition=2021", "--test", src, "-o", exe], check=True)
        subprocess.run([exe, "delivery::"], check=True)
