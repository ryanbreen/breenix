"""Stopped output of a virtual terminal: compile the kernel's own functions over terminals in memory."""
from pathlib import Path
import subprocess
import tempfile

from arm_serial_tty_test import item

ROOT = Path(__file__).resolve().parents[1]

DRIVER = [
    "fn input_flow(", "pub(super) fn transmission_stopped(", "pub fn set_output_stopped(", "fn publish_serial_flow(",
    "fn wake_writers(", "pub(crate) fn end_output(", "fn echo_char(", "fn to_echo_sinks(", "fn drain_echo(",
    "pub(crate) fn wait_for_output(", "pub(crate) fn write_opened(", "pub(super) fn write_redirected(",
    "fn write_bytes(",
]


def build():
    kernel = ROOT / "kernel/src"
    source = (ROOT / "tests/fixtures/terminal_output.rs").read_text()
    source = source.replace("@kernel", str(kernel))
    driver = (kernel / "tty/driver.rs").read_text()
    ioctl = (kernel / "tty/vt_ioctl.rs").read_text()
    vt = (kernel / "console/vt.rs").read_text()
    route = vt[vt.index("pub(crate) struct Redirect<"):vt.index("/// How long a `VT_PROCESS`")]
    for name, text in {
        "device": "\n".join(item(driver, signature) for signature in DRIVER),
        "lines": item(driver, "fn expand_line(") + item(driver, "fn for_each_line_segment("),
        "route": route,
        "target": item(ioctl, "enum Target {").replace("enum", "#[derive(Clone)]\nenum", 1) + item(ioctl, "impl Target {"),
        "redirect": "static ROUTE_OWNER: AtomicUsize = AtomicUsize::new(0);\n" + item(ioctl, "pub(crate) fn description_closed(")
        + item(ioctl, "fn route_changed(") + item(ioctl, "pub(crate) fn redirect(") + item(ioctl, "pub(crate) fn redirected_write("),
        "write": "\n".join(item(ioctl, signature) for signature in [
            "pub(crate) fn write(", "fn route_of(", "pub(crate) fn output_ready(", "pub(crate) fn redirected_writers(",
        ]),
        "pair_ready": item((kernel / "tty/pty/pair.rs").read_text(), "pub fn output_ready("),
        "disallocate": item(ioctl, "VT_DISALLOCATE => {"),
        "terminal": item((kernel / "fs/devfs/mod.rs").read_text(), "pub fn terminal(&self)"),
        "input_queue": item((kernel / "ipc/stdin.rs").read_text(), "pub(crate) fn input_queue("),
    }.items():
        assert f"@{name}\n" in source, name
        source = source.replace(f"@{name}\n", text + "\n")
    return source


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as tmp:
        src = Path(tmp) / "terminal_output.rs"
        src.write_text(build())
        exe = src.with_suffix("")
        subprocess.run(["rustc", "--edition=2021", "--test", src, "-o", exe], check=True)
        # One at a time: a revocation is the whole kernel's.
        subprocess.run([exe, "output::", "--test-threads=1"], check=True)
