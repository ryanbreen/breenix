# bzip2 fixtures

Capture with `bcapture --linux --cross-decode bzip2 userland/bzip2/suite`.
Use the image ID in `golden/ORACLE`. The aliases use `bcapture --linux`
on their own suites. The manual refusal flips the randomisation bit
(the high bit at byte offset 14) in a reference stream for `abc\n`.

The three level inputs are identical. They combine seeded words from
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
