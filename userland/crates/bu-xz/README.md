# bu-xz

The library reads and writes streams through Read and Write. Only index
listing needs Seek. Format::Auto writes XZ and recognizes XZ, legacy LZMA, or lzip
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

- The lzip 1.25 manual, section 5, *File format*, defines the six-byte
  member header, dictionary exponent and sixteenths, default LZMA
  properties, CRC32, and little-endian data and member sizes. The xz(1)
  lzip section describes the earlier version without a member size.
- xz(1), *Custom compressor filter chains*, supplies property limits,
  match finder widths, search controls, and Delta distances. Its
  *Robot mode* tables define record fields and version numbers. The
  robot-details fixture supplies the fixed decoder overhead for listings.
  Search depths, parser horizons, buffer sizes, and worker caps are local
  engineering choices.

## Encoding choices

A pair table and a hash chain or binary tree find candidates in the
sliding window. Presets 4 through 9 use a tree when the first input
buffer exceeds the 64 KiB stored packet limit. Short inputs
and lower presets use a chain with one link per position. Explicit finder
settings override that choice. Tree insertion partitions older suffixes
around the new root and records improving match lengths during the walk.
The default level 6 tree hashes five bytes and keeps separate hints for
three-byte and four-byte prefixes. These two tables use 4 MiB together.
The encoder checks the hinted distance and compares the input bytes
before using a match. Stored packets seed the tree without updating
these hints. Other automatic trees use three-byte keys.
Tables and tree edges hold the low 32 bits of a position, so a slide leaves
them alone. An entry or edge exactly 4 GiB old reads as distance 0, which
is rejected. Lookups run in batches of up to 32 positions, and loading each
batch's table entries and tree roots together overlaps their cache misses.

The suffixes left between the two bounds of a tree walk share at least the
shorter of their prefixes with the new one, so each comparison starts there
(Manber and Myers, *Suffix arrays*, SIAM J. Comput. 22(5), 1993). Suffixes
indexed just before a refill are ordered by the bytes known at the time, so
that bound only steers the walk. A candidate is compared again from its
first byte before the parser sees it.

Positions slide by multiples of 16 to retain the four context bits.
Delta filters each have their own history. The encoder computes XZ checks
before filtering, and the decoder checks after reversing the chain.
The parser prices alternative literals, distances, and repeat matches
using the current probabilities without updating them. It keeps the
cheapest path to each position in a bounded lookahead, stops at a long
match, and updates the model as it emits the chosen path. With automatic
tree selection it lets matches starting inside the lookahead finish
beyond it. The model is frozen while a segment is priced, so length, slot,
and distance prices come from tables filled once per segment. A path step
keeps a price, a token, and a length, and the state follows from the
previous step when the search arrives there.

With the five-byte tree, the parser rounds logarithmic costs to 1/64 bit.
It can price a match, one differing byte, and a repeat at the same
distance together. This keeps a useful distance available even when
a cheaper prefix would displace it. It can also resume the previous
distance after a literal. When a match continues, the parser skips
splitting it into a match and an immediate repeat if it already has
a path to the end of that run. Search depths
and cutoffs are local tuning parameters. The arithmetic encoder defers
carries until the next byte is stable. Legacy output uses an unknown
size and an end marker. LZMA2 can store an incompressible packet verbatim.
For full 64 KiB packets the automatic tree path checks literal-context
frequencies, repeated words, and sampled dictionary matches. When these
suggest little compression, it stores the packet without a trial encode
and indexes one suffix in four for later matches. This heuristic can
miss savings on data that appears random.

For automatic threading, the worker count is bounded by available parallelism
and the budget divided by the preset cost plus three block buffers. A
single worker remains possible under the soft limit. Blocks are emitted
in input order with boundaries determined by the preset. The
default soft worker budget is 256 MiB. Explicit limits can reduce the
worker count, switch to streaming, or shrink the dictionary. Parallel
decoding batches sized blocks within both budgets, with fixed output
slices and ordered writes. Unsized blocks and step-metered runs decode
serially. As in xz(1), decoding has no default hard limit. History
grows with output up to the dictionary size plus one 64 KiB write. That
margin keeps the bytes awaiting a write, and the copies that run past a
match, out of reach of a distance. A dictionary reset writes the pending
bytes and reuses the history from its start. The decoder compares a running
SHA-256 of block records with the index, avoiding a record array. Listing
and encoding cap index storage at 8 MiB.

decoder/burst.rs decodes tokens from the middle of a packet. It tests
once per token for 32 bytes of input, room for the longest match, the
declared size, and the step limit, then keeps the range coder in local
state. Tree decisions select their results, and the decisions that choose
a token's kind branch. The checked loop in decoder.rs handles the edges
and gives the same output, errors, and step counts.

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

The full-list fixtures use the same pinned image. Capture as-lzma.in with
lzip -c for a member, concatenate it twice for member.in, and change the
final member-size byte to one for lzip-bad.in. The raw inputs come from
encode-6.in using the raw-one and raw-two filter arguments with -c.
For ignore.in and skip-check.in, flip the low bit of byte 52 or 60
respectively in flip.in (zero-based). Only the latter lies inside the
payload checksum. The no-sparse tree uses 64 KiB of zeros compressed
with xz -c. The force tree reuses the destination-link collision fixture.
