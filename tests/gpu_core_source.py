"""The GPU Core's source as the checks that slice it expect: `gpu/mod.rs`
followed by its child modules `retire.rs` and `progress.rs`, which hold Core's
retirement and synchronous request methods. The children declare those methods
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
