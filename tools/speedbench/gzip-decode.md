# Where gzip decode spends time on ARM64

The first section describes the present decoder. The sections after it are
the profile of the decoder it replaced, at `dfd886f7f6da`.

## The token loop

[`inflate.rs`](../../userland/crates/bu-flate/src/inflate.rs) decodes
tokens in one function, `tokens`. It runs while the input span
has 24 spare bytes and the output buffer has room for a whole pass, so the
passes need no further input calls or flushes. A second, bit-at-a-time
decoder handles the ends of spans and the last tokens before a work limit.
It stops at the final code. Both are safe code.

For dynamic blocks, the decoder scans the 2,048 first-table entries
to join adjacent codes if the longest literal or length code exceeds
11 bits. For shorter codes it also scans when the declared distance
alphabet reaches beyond 8 KiB and at most 40 distinct literal bytes
have codes. Even a rare byte counts. Wrapping Base32 at 76 columns
adds LF as a 33rd literal. The scan joins only pairs whose actual
widths fit in one lookup. This also catches long streams of hex
digits, DNA letters, and decimal numbers missed in #4116.

Distance is a hint about the history available to the encoder. It
can overestimate the size of a block that refers to an earlier block,
or underestimate one that uses only nearby matches. DEFLATE gives no
token count up front. The choice affects table setup and lookup speed.
The decoder still checks each match against the current member's
history. Fixed codes use a shared table without a join scan.

The table gives each part's effect on macOS as a ratio of processor cycles,
from 15 interleaved pairs of in-process decodes with a 95% bootstrap
interval. Above 1, the decoder is slower without the part. Both sides
decoded the macOS reference's level 6 streams in memory.

| Part | Alternative | Text | Kernel |
|---|---|---:|---:|
| Copy matches in 32-byte chunks | 16-byte chunks | 1.077 [1.065, 1.089] | 1.028 [1.018, 1.031] |
| Join a literal with the literal or length after it in one 11-bit lookup | One symbol per entry | 1.060 [1.046, 1.066] | 0.990 [0.986, 0.998] |
| Up to three lookups per refill | One | 1.036 [1.027, 1.043] | 1.037 [1.023, 1.049] |
| Look up the next entry before refilling | After | 1.063 [1.047, 1.070] | 1.046 [1.038, 1.050] |
| Look up the distance before refilling | After | 1.077 [1.069, 1.083] | 1.074 [1.067, 1.079] |

The last two rows invert the ratios measured when each part was added.
The third was measured before them. Two alternatives lost. Consuming the
first entry without a branch took 1.061 [1.056, 1.074] of the cycles on
text and did not separate on the kernel. A 12-bit first table took
0.984 [0.975, 0.991] on text and 1.008 [1.006, 1.011] on the kernel, at
twice the size.

## The earlier profile

The two macOS misses in #4043 warrant a look at the reference times.
On the text input, our decoder took about 21 ms on either platform.
The local reference took 17 ms on macOS and 53 ms in the Linux container.
The same-stream measurements below found no extra macOS cost in writes
or CRC-32. Inflate accounts for most of the native samples.

## Command timing

These are the 2026-12-18 control results at `dfd886f7f6da`, whose tar
input was a third-party archive the corpus no longer has. Run the
[paired harness](README.md) on `gzip-d.tar`, `gzip-d.kernel`, and
`gzip-d.random` with 15 pairs. Each platform's reference encodes
its own level 6 stream. Both decoders read that stream and write to
regular files. The harness checks the decoded bytes against the input.

The time columns give separate wall medians. The ratio column gives
the median of the within-pair ratios with a 95% bootstrap interval
from 10,000 draws. The target for #4043 is an upper endpoint of 1.20
or less per input.

| Platform | Input | Ours (ms) | Reference (ms) | Paired ratio [95%] |
|---|---|---:|---:|---:|
| Linux | Text | 21.68 | 53.01 | 0.409 [0.406, 0.411] |
| Linux | Kernel | 34.85 | 72.13 | 0.480 [0.467, 0.494] |
| Linux | Random | 10.96 | 54.75 | 0.205 [0.198, 0.218] |
| macOS | Text | 21.14 | 17.25 | 1.201 [1.182, 1.256] |
| macOS | Kernel | 26.70 | 21.27 | 1.220 [1.200, 1.283] |
| macOS | Random | 7.60 | 7.68 | 0.997 [0.882, 1.073] |

## Same-stream profile

To separate platform effects from differences in the encoded streams,
encode the three inputs once with our native `gzip -6 -c`. Feed the
same bytes to both release builds with `-dc` and regular-file output.
Record user and system time with Bash. In a separate diagnostic build,
time the write and the following checksum update in
[`Checked::write`](../../userland/crates/bu-flate/src/framing.rs).
Count the bytes accepted by each write and compare output with the
release build. These single observations include instrumentation
overhead in the last two columns. Use the paired harness for decisions.

| Platform | Input | User (ms) | System (ms) | Writes | Last write (bytes) | Writes (ms) | CRC update (ms) |
|---|---|---:|---:|---:|---:|---:|---:|
| Linux | Text | 17 | 7 | 99 | 47,104 | 3.46 | 1.97 |
| Linux | Kernel | 22 | 7 | 110 | 63,728 | 3.28 | 4.45 |
| Linux | Random | 4 | 6 | 128 | 131,072 | 4.93 | 2.94 |
| macOS | Text | 15 | 4 | 99 | 47,104 | 1.53 | 0.47 |
| macOS | Kernel | 20 | 4 | 110 | 63,728 | 1.61 | 0.49 |
| macOS | Random | 2 | 5 | 128 | 131,072 | 1.54 | 0.56 |

The command uses a 64 KiB input buffer. Inflate batches four 32 KiB
windows per write. The writes before the last accepted 131,072 bytes
apiece through the command's byte counter and direct stdout writer.
Both platforms selected the accelerated CRC-32 path.

On macOS, `sample` at 1 ms intervals over repeated file arguments
placed the following functions at the top of the stack. The pinned
Linux image lacked `perf`. The samples cannot separate individual
inlined operations within inflate.

| Function | Text | Kernel |
|---|---:|---:|
| Inflate, including the inlined token loop | 577 | 551 |
| Write | 81 | 102 |
| Huffman table construction | 29 | 48 |
| CRC-32 folding | 22 | 22 |

## Two rejected changes

Both trials targeted the dependency between successive Huffman lookups.
The first combined each code and its extra bits into one shift while
extracting the suffix separately. The second precomputed the combined
width in the low five bits of a 16-bit table entry. It used the high
three bits to distinguish match suffix lengths, literals, and the end
code. Short reads still needed the individual code length.

| Platform | Input | Combined shift [95%] | Precomputed width [95%] |
|---|---|---:|---:|
| Linux | Text | 0.457 [0.435, 0.469] | 0.430 [0.425, 0.442] |
| Linux | Kernel | 0.508 [0.494, 0.514] | 0.480 [0.471, 0.504] |
| macOS | Text | 1.336 [1.316, 1.355] | 1.345 [1.283, 1.394] |
| macOS | Kernel | 1.329 [1.267, 1.350] | 1.290 [1.201, 1.363] |

Compared with the control, both trials increased the paired text ratio
on both platforms with disjoint intervals. The kernel intervals overlapped
at full precision. The first macOS text trial also illustrates why the
distinction between the two measurements matters. Our wall median fell
from 21.14 to 20.68 ms while the reference fell from 17.25 to 15.53 ms.
Neither experiment earned a change to that decoder.
