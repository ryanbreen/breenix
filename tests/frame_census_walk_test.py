#!/usr/bin/env python3
"""The frames census takes no heap memory before its walk, and reads the kept spans' frames there.

`frame_census` (kernel/src/memory/frame_allocator.rs) counts each allocated frame by the
site that took it as it walks the frame metadata. Sweep 1 at e4a4b4f10: breengel's churn
read the span site (memory/large.rs:294) at 7114, 7626, 7114 and 7626 frames at its four
sample points, with MemFree 8 kB apart. Two things the reads did themselves moved it:

  - the census kept its 257 sites' counts in a `Vec<[usize; 3]>`, 6,168 bytes, a span
    block. Reserved before the walk, on a CPU whose arena had no room (a reading release
    had just given back its empty span), it mapped a span, and the walk counted that
    span's 512 frames as frames a block held;
  - the buffers the reads allocate after a release, the census's rows and text and the
    kmem report's, leave an empty span the arena keeps until the next release, which the
    next census counts the same way.

So the census keeps its counts on the stack, takes no heap memory between the start of
its work and the walk, and reads the frames of the arenas' kept empty spans
(`large::kept_span_frames`) just before the walk, before the blocks it allocates after it
can make a span kept or not, and reports them as `kept_span_frames`.

This test reads `frame_census` from the source. Red at e4a4b4f10: the counts were a
`Vec` reserved before the walk, and there was no kept-spans read.
"""
from pathlib import Path
import re
import sys
import unittest

ROOT = Path(__file__).resolve().parents[1]
SOURCE = (ROOT / "kernel/src/memory/frame_allocator.rs").read_text()

# What allocates on the kernel heap, as the census could write it.
ALLOCATING = [r"\bVec\b", r"\bvec!", r"\bBox\b", r"\bString\b", r"try_reserve", r"\.resize\(", r"\.push\(",
              r"\bformat!", r"\.to_string\(", r"\.to_vec\(", r"\.collect\b", r"\bwrite!", r"\bwriteln!",
              r"\.write_str\(", r"\bArc\b", r"\bRc\b"]


def body(source, marker):
    """The item that starts at `marker`, through its closing brace."""
    start = source.index(marker)
    brace = source.index("{", start)
    depth, pos = 1, brace + 1
    while depth:
        depth += (source[pos] == "{") - (source[pos] == "}")
        pos += 1
    return source[start:pos]


def code(text):
    """`text` without its line comments."""
    return "\n".join(line.split("//", 1)[0] for line in text.splitlines())


CENSUS = body(SOURCE, "pub fn frame_census(")


def before_walk():
    """The census's code from the end of its no-metadata return to the walk."""
    after_meta = CENSUS.index("frame_meta()")
    else_end = CENSUS.index("};", after_meta) + 2
    walk = CENSUS.index("meta.for_each(")
    return code(CENSUS[else_end:walk])


class FrameCensusWalk(unittest.TestCase):
    def test_nothing_before_the_walk_allocates(self):
        found = [pattern for pattern in ALLOCATING if re.search(pattern, before_walk())]
        self.assertEqual(found, [], "frame_census allocates before its walk: " + ", ".join(found))

    def test_the_kept_spans_are_read_before_the_walk(self):
        self.assertIn("kept_span_frames()", before_walk(),
                      "frame_census reads the kept spans' frames other than just before its walk")

    def test_the_kept_spans_are_reported(self):
        self.assertRegex(code(CENSUS), r"kept_span_frames \{\}", "frame_census reports no kept_span_frames row")


if __name__ == "__main__":
    sys.exit(unittest.main())
