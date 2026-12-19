The Linux capture uses tmpfs. Its ZERO_RANGE refusal is preserved in
`../tmpfs`. The BreenFS case instead requires success, 24 sectors, and
the SHA-256 of 1024 zero bytes followed by 11264 copies of byte 0x58.
The supervisor checks sector counts independently of the content hashes.
For dig it also checks the first hole with SEEK_HOLE.

The mixed case puts X and Y at the ends of the 12 KiB zero fixture.
Digging the entire range must preserve both bytes and free only the middle block.
