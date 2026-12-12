"""The GPU Core's source as the checks that slice it expect: `gpu/mod.rs`
followed by its child modules `retire.rs` and `progress.rs`, which hold Core's
retirement and sync-progress methods. The children declare those methods
`pub(super)` so mod.rs can call them; inside `impl Core` in mod.rs they were
private, so the visibility is dropped here and a slice reads as it did there."""
from pathlib import Path

GPU = Path(__file__).resolve().parents[1] / "kernel/src/gpu"
CHILDREN = ("retire.rs", "progress.rs")


def gpu_core_source():
    text = (GPU / "mod.rs").read_text()
    for child in CHILDREN:
        text += "\n" + (GPU / child).read_text().replace("    pub(super) fn ", "    fn ")
    return text


def progress_module(prelude=""):
    """`mod progress` holding the production `cpu_read_excludes`, the free
    function `submit_stream` calls. `prelude` names a harness's stand-ins for
    the types it takes (`Rows`, `Res`)."""
    source = (GPU / "progress.rs").read_text()
    start = source.index("pub(super) fn cpu_read_excludes(")
    end = source.index("\n}\n", start) + len("\n}\n")
    return "mod progress {\n    use super::*;\n" + prelude + "\n" + source[start:end] + "}\n"
