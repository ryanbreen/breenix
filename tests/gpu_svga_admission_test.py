"""Run the production SVGA request builder and core admission on host-backed DMA."""

import json
from pathlib import Path
import re
import subprocess
import tempfile

from gpu_core_source import gpu_core_source


ROOT = Path(__file__).resolve().parents[1]
GPU = ROOT / "kernel/src/gpu"
HOST = ROOT / "tools/gpu-host-tests"


def method(file, signature):
    source = gpu_core_source() if file == "mod.rs" else (GPU / file).read_text()
    start = source.index(signature)
    end = source.index("\n    }", start) + len("\n    }")
    return source[start:end]


def test_svga_submission_admission():
    fixture = HOST / "tests/svga_reset.rs"
    source = re.sub(
        r'#\[path = "([^"]+)"\]',
        lambda match: f'#[path = {json.dumps(str((fixture.parent / match[1]).resolve()))}]',
        fixture.read_text(),
    )
    adapter = (GPU / "dev.rs").read_text()
    start = adapter.index("pub fn submit_svga(")
    submit = adapter[start:adapter.index("\n}", start) + len("\n}")]
    source += r'''
use gpu::virgl::Tag;
use gpu_abi::errno::{EIO, ENOMEM};
use rows::Rows;
use std::collections::VecDeque;

mod syscall {
    pub mod errno {
        pub use gpu_abi::errno::{EIO, ENOMEM};
    }
}

use dev::{submit_svga, Request};
mod dev {
    use super::*;

    #[allow(dead_code)]
    pub enum Request { Svga(svga::Request), Other }
    impl Request {
        pub fn is_upload(&self) -> bool { matches!(self, Self::Svga(req) if req.is_upload()) }
        pub fn fence(&self) -> Option<u64> {
            match self { Self::Svga(req) => req.fence, Self::Other => None }
        }
        // REQUEST_METHODS
    }
    // SUBMIT
}

#[allow(dead_code)]
struct SyncReq {
    upload: Option<(u32, u64)>, created: Option<u32>, ctx: u32, sent_ns: Option<u64>,
    holds: Vec<u32>, reading: Vec<u32>, failed: bool, why: u32, warm: Option<u64>,
}
struct Resource { epoch: u64, lost: bool, holds: usize }
#[derive(Default)]
struct Core {
    epoch: u64,
    resources: Rows<u32, Resource>,
    backlog: VecDeque<(u64, Request)>,
    retirement_slots: usize,
    syncs: Rows<u64, SyncReq>,
    done: Rows<u64, Option<()>>,
}
impl Core {
    fn can_queue(&self, _: &Request) -> bool { true }
    // CORE_METHODS
}

#[test]
fn svga_submission_refusal_preserves_queue() {
    // Both cases exercise queue_sync and Request::prepare. In the second case
    // only the handoff from the encoder to the request is under heap pressure.
    for refuse_heap in [false, true] {
        svga::reset_test::with_submission_chunk(|chunk, _| {
            let mut core = Core::default();
            REFUSE_HEAP.set(refuse_heap);
            let request = submit_svga(Tag::Background, 1, Some(1), chunk);
            REFUSE_HEAP.set(false);
            gpu::dma::REFUSE_DMA.set(true);
            let result = core.queue_sync(1, request.expect("live DX context"), 1, &[], &[], None);
            gpu::dma::REFUSE_DMA.set(false);
            assert_eq!(result, Err(ENOMEM));
            assert!(core.backlog.is_empty());
            assert!(core.syncs.is_empty());
            assert!(core.done.is_empty());
            false
        });
    }
    svga::reset_test::with_submission_chunk(|chunk, device| {
        let mut core = Core::default();
        let request = submit_svga(Tag::Background, 1, Some(1), chunk).unwrap();
        assert_eq!(core.queue_sync(1, request, 1, &[], &[], None), Ok(()));
        assert_eq!(core.backlog.len(), 1);
        assert!(core.syncs.contains_key(&1));
        assert!(core.done.contains_key(&1));
        let Some((_, Request::Svga(request))) = core.backlog.pop_front() else {
            panic!("expected one admitted SVGA request");
        };
        assert!(device.send(request).is_ok());
        assert_eq!(device.outstanding(), 1);
        true
    });
}
'''
    source = source.replace("    // REQUEST_METHODS", "\n".join(
        method("dev.rs", f"    pub(super) fn {name}(") for name in ("prepare", "admit")
    )).replace("    // CORE_METHODS", "\n".join(
        method("mod.rs", f"    fn {name}(") for name in ("reserve_backlog", "queue_sync")
    )).replace("    // SUBMIT", submit)

    target = ROOT / "target"
    target.mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="svga-admission-", dir=target) as scratch:
        scratch = Path(scratch)
        manifest = scratch / "Cargo.toml"
        manifest.write_text(f'''
[package]
name = "svga-admission-fixture"
version = "0.0.0"
edition = "2021"
[workspace]
[dependencies]
gpu-abi = {{ path = {json.dumps(str(ROOT / 'libs/gpu-abi'))}, features = ["alloc"] }}
spin = "0.9"
[[test]]
name = "admission"
path = "admission.rs"
[lints.rust]
unexpected_cfgs = {{ level = "warn", check-cfg = ['cfg(target_os, values("breenix"))', 'cfg(feature, values("testing", "gt710_core_probe", "gt710_clock_probe"))'] }}
''')
        (scratch / "admission.rs").write_text(source)
        subprocess.run(
            ["cargo", "test", "--offline", "--manifest-path", str(manifest), "--test", "admission",
             "svga_submission_refusal_preserves_queue", "--", "--exact", "--nocapture"],
            cwd=ROOT, check=True,
        )


if __name__ == "__main__":
    test_svga_submission_admission()
