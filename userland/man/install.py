"""Stage Breenix man(7) pages and their whatis index for an image."""
from pathlib import Path
import sys


def install(pages, destination):
    # Local authoring convention: one plain "name \- description" line
    # after .SH NAME. Reject mistakes here instead of shipping stale entries.
    entries = []
    for page in sorted(pages.glob("man*/*")):
        name, section = page.name.rsplit(".", 1)
        data = page.read_bytes()
        lines = data.splitlines()
        try:
            title = lines[lines.index(b".SH NAME") + 1]
        except (ValueError, IndexError):
            raise ValueError(f"{page}: missing NAME line") from None
        key, _, summary = title.partition(br" \- ")
        if (page.parent.name != "man" + section or key != name.encode()
                or not summary.strip() or b"\t" in title or b"\\" in summary):
            raise ValueError(f"{page}: expected plain NAME line for {name}({section})")
        output = destination / page.parent.name / page.name
        output.parent.mkdir(parents=True, exist_ok=True)
        output.write_bytes(data)
        entries.append(b"\t".join((key, section.encode(), summary)) + b"\n")
    if not entries:
        raise ValueError(f"{pages}: no manual pages")
    (destination / "whatis").write_bytes(b"".join(sorted(entries)))


if __name__ == "__main__":
    install(Path(__file__).with_name("pages"), Path(sys.argv[1]))
