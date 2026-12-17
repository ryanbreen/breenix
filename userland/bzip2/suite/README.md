# bzip2 fixtures

Capture with `bcapture --linux --cross-decode bzip2 userland/bzip2/suite`.
Use the image ID in `golden/ORACLE`. Use the same decoder for both alias
suites, which exercise compression with `-z` or `--compress`.
The manual refusal flips the randomisation bit
(the high bit at byte offset 14) in a reference stream for `abc\n`.

The level-1, level-6, and level-9 inputs are identical. They combine seeded words from
the btest README, binary data, and a periodic tail. For the reference
size comparison, capture a temporary copy of the three level rows with
`cross_decode` omitted using `bcapture --linux`. With bzip2 1.0.8-6,
output sizes are 64,618 bytes at level 1 and 61,447 bytes at levels 6
and 9. The crate's streams test limits the excess to 1%. The checked-in
output bytes are the Breenix streams accepted by the reference decoder.
The reference level 1 stream is also the compact decoder input.

The members fixture joins two reference outputs at different levels.
The second member carries NUL, non-UTF-8 bytes, and long runs. The fuzz
rows mutate this member, including the origin field at offset 15.
Each case allows 1,000,000 steps and 32 MiB of address space.

The edge fixture follows Tsai §§2.2.1 and 2.2.3. A single run of 259
copies of A has the first-stage representation 41 41 41 41 ff in hex.
Its last column is ff 41 41 41 41, with origin 0. Both tables assign
two bits per symbol. The selectors both choose table 0. Only the first
is needed for the five codes 2, 2, RUNA, RUNA, and EOB. The reference
decoder supplies the golden expansion.

## Full options

The bzip2 1.0.8 manual §§2.3–2.5 defines the options and environment.
With the pinned bzip2 1.0.8-6, `--fast -8c` emits a level 1 header,
so short options precede long ones in the parser. The encoder rows cover
9/9 header digits, including the level 2 limit from `--best -sc`.
The verbose captures retain spaces after the input name. Repeated
`-v` reports blocks as they finish. Higher encoder detail describes
the tables and origin chosen by this encoder.

The bzcat plain-file case uses a seekable input. With the same bytes on
the capture pipe the reference returned success with empty output. The
host pipe test requires the unmodified bytes specified for `-f` in §2.4.
The bunzip2 force case replaces a symlink and checks the old target too.

The manual `bzcat` case `force-empty` applies §2.4 to a zero-byte file.
With `bzcat -f a.log empty.log c.log`, the pinned bzip2 1.0.8-6 printed
only `first`, reported truncation, and exited 2. Breenix copies zero bytes
and continues to `c.log`. A middle file containing only `B`, `BZ`, or `BZh`
still counts as a truncated header, as it does on the reference.
