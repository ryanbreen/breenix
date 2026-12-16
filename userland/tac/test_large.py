"""Run with the path to a release build of tac on the host."""
import resource
import subprocess
import sys
import tempfile
from pathlib import Path


with tempfile.TemporaryDirectory() as directory:
    source = Path(directory) / "records"
    block = b"abcdefgh" * (1024 * 128)
    assert len(block) == 1024 * 1024
    with source.open("wb") as data:
        for _ in range(200):
            data.write(block)
    with tempfile.TemporaryFile() as output:
        result = subprocess.run([sys.argv[1], "-r", "-s", "[0-9]+", source],
                                stdout=output)
        peak = resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss
        if sys.platform != "darwin":
            peak *= 1024
        print(f"exit={result.returncode} bytes={output.tell()} peak RSS={peak}")
        result.check_returncode()
        assert peak < 64 * 1024 * 1024
        output.seek(0)
        for _ in range(200):
            assert output.read(len(block)) == block
        assert not output.read(1)

    # One separator spans two backward reads and a forward refill.
    separator = b"X" + b"a" * 140000 + b"Y"
    source.write_bytes(b"left" + separator + b"right")
    assert subprocess.check_output(
        [sys.argv[1], "-r", "-s", "Xa+Y", source]
    ) == b"rightleft" + separator
