# bu-xz

The library reads and writes streams through Read and Write. Only index
listing needs Seek. Format::Auto writes XZ and recognizes XZ or legacy LZMA
on input. An archive caller supplies its own destination. No path comes
from a compressed stream.

## Sources

- [The .xz File Format 1.2.1, 2024-04-08](https://tukaani.org/xz/xz-file-format.txt),
  sections 1.2 through 6, defines the integers, framing, filter identifiers,
  Delta transform, and checks. CRC functions come from bu-crc and SHA-256
  from bu-hash. BCJ filters are rejected because the document does not
  specify their conversions.
- Igor Pavlov, [LZMA specification, draft dated 2015-06-14](https://www.7-zip.org/a/lzma-specification.7z),
  document lzma-specification.txt only. The file format, sliding window,
  probability trees, range decoder, symbol state machine, and termination
  rules determine the wire constants in model.rs and decoder.rs.
- [LZMA2 format, revision 1375472761](https://en.wikipedia.org/w/index.php?oldid=1375472761#LZMA2_format)
  describes packet sizes, controls, state resets, and dictionary resets.
- [xz(1), xz-utils 5.8](https://manpages.debian.org/trixie/xz-utils/xz.1.en.html)
  supplies the presets, alias defaults, block sizing, memory estimates,
  and file handling.

## Encoding choices

A pair table and chains of triples find candidates in the sliding window.
The parser prices alternative literals, distances, and repeat matches
using the current probabilities without updating them. It keeps the
cheapest path to each position in a bounded lookahead, stops at a long
match, and updates the model as it emits the chosen path. Search depths
and cutoffs are local tuning parameters. The arithmetic encoder defers
carries until the next byte is stable. Legacy output uses an unknown
size and an end marker. LZMA2 can store an incompressible packet verbatim.

For automatic threading, the worker count is bounded by available parallelism
and the budget divided by the preset cost plus three block buffers. A
single worker remains possible under the soft limit. Blocks are emitted
in input order with boundaries determined by the preset. The
default worker budget is 256 MiB. As in xz(1), decoding has no default
memory limit. A nonzero --memlimit sets both the decoder limit and the
worker budget, and zero restores their respective defaults. History
grows with output up to the dictionary size. The decoder compares a running
SHA-256 of block records with the index, avoiding a record array. Listing
and encoding cap index storage at 8 MiB.

## Reproducing the fixtures

Use bcapture --linux with the image recorded in the suites' ORACLE files.
The xz encoder inputs repeat a binary pattern including a NUL and an
invalid UTF-8 byte. The reference sizes in tests/streams.rs use that same
input with -c, the named format, and each listed preset. The decoder
fixtures use -c with checks disabled or CRC32, CRC64, or SHA256, --delta=dist=3
followed by --lzma2, -T2 --block-size=4096, --x86 --lzma2, or --format=lzma.
The small stream uses -0 and the first 30 bytes. The concatenation has
eight NUL bytes before an empty stream and four after it. The known-size
legacy case wraps the first compressed packet of crc64.in in a legacy
header using its properties and unpacked size, omitting the packet header
and terminator. The reference decoder accepts both legacy forms.

Capture the xz and lzma suites with --cross-decode xz and --cross-decode
lzma respectively. The other four names use ordinary Linux captures.
The manual BCJ errors use btest's normalized program slot. The output
tree cases check removal, retention, mode, content, and collision handling.
