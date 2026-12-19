"""Run the pinned image and publish one shell acid row per generated seed."""
import hashlib
import json
from pathlib import Path
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "scripts"))
from release_records import save_acid, tally_acid


def suite(run):
    skipped = set(run["skipped_seeds"])
    failing = {seed for seeds in run["cases"].values() for seed in seeds}
    differences = run["differences"]
    if (len(skipped) != run["skipped"] or len(failing) != run["failing"]
            or skipped & failing or not set(run["timed_out_seeds"]) <= failing
            or set(differences) != {str(seed) for seed in skipped | failing}
            or any(not 0 <= seed < run["run"] for seed in skipped | failing)):
        raise ValueError("inconsistent fuzz results")
    rows = {}
    for seed in range(run["run"]):
        if seed in skipped:
            row = {"result": "unspecified", "section": "XCU 2", "differs": differences[str(seed)]}
        elif seed in failing:
            row = {"result": "fail", "differs": differences[str(seed)]}
        else:
            row = {"result": "pass"}
        rows[f"seed-{seed}"] = row
    return {"cases": rows, **tally_acid(rows)}


def main(image, binary, driver, *args):
    # Snapshot provenance before reductions can create new case files.
    commit = subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip()
    dirty = subprocess.check_output(["git", "status", "--porcelain", "--", "userland", "libs",
                                     "tests/shell-acid/fuzz", "scripts/release_records.py"])
    digest = hashlib.sha256(Path(binary).read_bytes()).hexdigest()
    command = ["docker", "run", "--rm", "--init", "--pull=never", "--network=none",
               "--read-only", "--cap-drop=ALL", "--tmpfs", "/tmp:rw,noexec,nosuid,nodev",
               "--workdir", "/tmp", "-v", f"{binary}:/psh:ro", "-v", f"{driver}:/fuzz:ro",
               "-v", f"{ROOT}/tests/shell-acid/fuzz:/cases:rw", image,
               "/usr/bin/nice", "-n", "15", "/fuzz", *args]
    result = subprocess.run(command, stdout=subprocess.PIPE)
    sys.stdout.buffer.write(result.stdout)
    if result.returncode not in (0, 1) or not result.stdout:
        return result.returncode or 2
    run = json.loads(result.stdout)
    if bool(result.returncode) != bool(run["failing"]):
        raise ValueError("fuzz exit status disagrees with the summary")
    record = {"format": 1, "host": "linux", "arch": "aarch64", "shell": "psh",
              "commit": commit, "image": image, "binary": digest, "suites": {"fuzz": suite(run)}}
    if dirty:
        print("no record: the checkout has changes", file=sys.stderr)
    else:
        print(f"record: {save_acid(record).relative_to(ROOT)}", file=sys.stderr)
    return result.returncode


if __name__ == "__main__":
    sys.exit(main(*sys.argv[1:]))
