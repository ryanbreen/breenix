# The lzop file format, from experiments

These notes describe what `userland/crates/bu-lzo` reads and writes. They come
from runs of one binary as a black box: lzop 1.04-2+b1, as the capture image
installs it. No description of the format or of LZO, and no source code for
either, was opened for them. The binary's own help and error text was seen.

Each rule names the experiment that settled it. `E1` to `E13` are functions of
`userland/crates/bu-lzo/reference.py`, which checks them again:

    python3 userland/crates/bu-lzo/reference.py IMAGE_ID

Two kinds of input answer most questions. The first has each of the 65,536 pairs
of byte values once, so a copy from a wrong distance shows in the output. The
second is a container built by hand around a stream that the encoder would not
write. The decoder's status and output then say whether a rule holds.

"Accepted" means that the reference decoded such a container to the right bytes
on standard output. Where an experiment tried some values of a field and not
the whole range, the table says so. The notes do not say what the original
authors meant by a field, or what other releases do.

## The stream

A block is a list of instructions over bytes. An instruction either writes
literals, which follow it in the stream, or copies earlier output. Distances
count back from the next byte to write, and 1 is the last byte written.

**S1. The first byte.** A first byte of 18 or more means that `byte - 17`
literals follow, so 1 to 238 of them. A lower first byte is an instruction as
in S3 to S6, in state 0. (E1, E4)

**S2. Extended numbers.** Where a field below has the value 0, the number goes
on in further bytes. A byte of 0 adds 255, and the first other byte adds itself
and ends the number. Both add to the base that the instruction gives.
(E2, E4)

**S3. Copies within 2,048 bytes.** Two bytes, `op` from 0x40 to 0xff and `b`.

| Part | Value |
| --- | --- |
| Length | `(op >> 5) + 1`, so 3 to 8 |
| Distance | `1 + (op >> 2 & 7) + (b << 3)`, so 1 to 2,048 |
| Trailing literals | `op & 3` |

A copy can overlap its own output. With distance 1 it repeats one byte.
(E1, E2, E4)

**S4. Copies within 16,384 bytes.** `op` from 0x20 to 0x3f, then the rest of
an extended length, if any, then a little-endian 16-bit `word`.

| Part | Value |
| --- | --- |
| Length | `(op & 31) + 2`, or extended from 33 if `op & 31` is 0 |
| Distance | `1 + (word >> 2)`, so 1 to 16,384 |
| Trailing literals | `word & 3` |

(E2, E4)

**S5. Copies within 49,151 bytes.** `op` from 0x10 to 0x1f, in the layout of S4.

| Part | Value |
| --- | --- |
| Length | `(op & 7) + 2`, or extended from 9 if `op & 7` is 0 |
| Distance | `16384 + ((op & 8) << 11) + (word >> 2)`, so 16,385 to 49,151 |
| Trailing literals | `word & 3` |

(E2, E4)

**S6. Low instructions and the state.** The state is the number of literals
that came right before the instruction. It is 0 to 3 after a copy with that
many trailing literals, and 4 after a run of four or more. S1 sets it to the
number of its literals, or to 4 if there are more. The state decides what an
`op` below 0x10 means. (E2, E4)

| State | Meaning | Length | Distance |
| --- | --- | --- | --- |
| 0 | Literals | `op + 3`, or extended from 18 if `op` is 0 | |
| 1 to 3 | Copy, with a second byte `b` | 2 | `1 + (op >> 2) + (b << 2)` |
| 4 | Copy, with a second byte `b` | 3 | `2049 + (op >> 2) + (b << 2)` |

Both copies have `op & 3` trailing literals.

**S7. The end.** An `op` from 0x10 to 0x17 whose distance comes out as exactly
16,384 ends the block. Its length can have any value and either form, and the
low two bits of its word do not count. The encoder writes `11 00 00`. The end
has to be the last instruction of the packed bytes, and the output then has to
have the size that the container gives. The reference refuses a block that
breaks either condition. (E3)

It also refuses a distance that reaches before the start of the block. (E4)

The method byte of the container (C2) does not change these rules. (E5)

## The container

Integers are big-endian.

**C1. The magic bytes** are `89 4c 5a 4f 00 0d 0a 1a 0a`. (E6)

**C2. The header** follows. (E6, E10, E12)

| Bytes | Field | Written | Accepted |
| --- | --- | --- | --- |
| 2 | Version of the writer | 0x1040 | 0x0900 and up, from 11 values |
| 2 | Version of the library | 0x20a0 | 11 of 11 values |
| 2 | Version that a reader needs | See below | 0x0900 to 0x1040, from 11 values |
| 1 | Method | 1, 2, or 3 | 1, 2, or 3 |
| 1 | Level | 1, 5, 7, 8, or 9 | 0 to 9 |
| 4 | Flags (C3) | | |
| 4 | Filter amount, only with flag bit 11 (C8) | 1 to 16 | 0, 1, and 16, but not 17 |
| 4 | File mode, with its type bits | | 6 of 6 values |
| 4 | Modification time, low half | | 7 of 7 times |
| 4 | Modification time, high half | | in both halves |
| 1 | Length of the name | | 0 to 255, from 7 names |
| n | Name | | 7 of 7 names |
| 4 | Header checksum (C4) | | |

The 11 versions lie on both sides of each bound. The modes include 0, other file
types, and 0xffffffff. The times include 0 and both ends of each half. The
names include an empty one, `../x`, `/a`, and two names that hold a NUL byte. How the
reference uses these fields when it creates a file is not a rule of the format.

The version needed is 0x0940, or 0x0950 with a filter, or 0x1001 with flag bit
12 or 13. Option `-1` writes method 2 and level 1. Options `-2` to `-6` write
method 1 and level 5. Options `-7` to `-9` write method 3 and their own number.

A writer version from 0x0900 to 0x093f stands for an older layout. It has no
version needed, no level, and no high half of the time.

**C3. Flags.** E6 flips each bit to see whether the reference accepts it. The
meanings come from E7, E8, E10, and E12. E12 tells bits 2, 3, and 10 apart by
eight pairs of input and output.

| Bit | Meaning |
| --- | --- |
| 0 | Adler-32 sum of the plain bytes of each block |
| 1 | Adler-32 sum of the packed bytes |
| 2 | The input was standard input |
| 3 | The output was standard output |
| 6 | An extra field follows the header (C5) |
| 8 | CRC-32 sum of the plain bytes |
| 9 | CRC-32 sum of the packed bytes |
| 10 | One of several named inputs in one output, a file or standard output |
| 11 | Filter (C8) |
| 12 | The header checksum is a CRC-32 |
| 13 | The name is a path |

The reference ignores bits 4, 5, 7, and 20 to 31, and refuses bits 14 to 19. It
writes 3 into the top eight bits. Bit 1 without bit 0, or bit 9 without bit 8,
makes it abort on an assertion (E6). Ours reports a corrupted header.

**C4. The header checksum** covers everything between the magic bytes and
itself. It is an Adler-32 sum, or a CRC-32 sum with flag bit 12. (E6, E7)

**C5. The extra field** has a length, that many bytes, and a sum of both, of
the same kind as the header checksum. (E7)

**C6. A block** has its plain size, its packed size, its sums, and its data.
The sums are those that the flags ask for, in this order: Adler-32 plain, CRC-32
plain, Adler-32 packed, and CRC-32 packed. (E8)

The encoder writes 262,144 plain bytes in each block except the last. The
decoder refuses a larger plain size, a packed size of 0, and a packed size above
the plain size. A block is independent of those before it. (E9)

**C7. A stored block** has equal sizes, and its data is the plain bytes. It has
no sums of packed bytes, whatever the flags say. (E8, E9)

**C8. The filter** with amount `n` replaces each byte of a block by its
difference from the byte `n` places before it, modulo 256. The first `n` bytes
of each block stay as they are. Compression comes after the filter, and the
sums of plain bytes cover the block before it. (E10)

The reference refuses a stored block with both a filter and a flag for sums of
packed bytes. No sums of the plain or the stored bytes made it pass, and the
reference refuses such a block from its own encoder too. So our encoder drops
the sums of packed bytes when a filter is on. (E10)

**C9. The end mark** is a plain size of 0. After it, the magic bytes start
another member. The file can also stop there, or go on with bytes of value 0. The
reference warns about other bytes and exits with 2. (E11)

## Restored names

This is behavior of the command and not a rule of the format. A container holds
a member with the stored name `f`, and the directory has an `f` already. E13
runs the reference with `-dN` and `-x`, with and without `-f`.

| Existing `f` | Without `-f` | With `-f` |
| --- | --- | --- |
| A file | Refused | The file gets the data |
| A link to a file | Refused | The link stays, and the file gets the data |
| A link to a missing name | Refused | The link stays, and the file is created |
| A link to `/dev/null` | Refused | The link stays, and the device takes the data |
| A character device | Refused | The device takes the data, and gets the stored permissions |
| A FIFO | Refused | The reader gets the data |
| A directory, or a link to one | Refused | Refused |

A refusal exits with 1 and leaves `f` as it was. Ours does the same in each row,
with three differences. It leaves the permissions of a device alone, because a
compressed file should not change those of `/dev/null`. The data reaches a
file, link target, device, or FIFO only after the whole input has passed. And if
`f` is one of the input files, or a link to one, ours refuses it despite `-f`.

## What ours does differently

Our streams decode with the reference, but they are not the reference's bytes.
`userland/lzop/round-trip.py` checks both directions over a seeded corpus.

The search for copies is our own: positions with equal hashes form chains, and
the level sets how far to follow them. Levels 7 to 9 also try the next position
before they settle on a copy. The encoder has no code for the two-byte copy of S6.
