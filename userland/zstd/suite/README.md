# Zstandard cases

This describes the suites of zstd, unzstd, zstdcat, and zstdmt. The GNU rows come from
`bcapture --linux` with the image and zstd package in `golden/ORACLE`; the first and
the last also need `--cross-decode zstd`.

The interface follows
[zstd(1)](https://manpages.debian.org/trixie/zstd/zstd.1.en.html), and the frames
[RFC 8878](https://www.rfc-editor.org/rfc/rfc8878). Encoders may choose different
bytes for the same input. Rows with `cross_decode` therefore record our own frame
after the reference has restored it, and rows that list a compressed file in `tree`
use inputs so small that both encoders write the same bytes.

The dictionary and the frames made with it (`dictionary.json`) come from the
reference in the same image. The other fixture frames hold raw blocks.

zstd writes many diagnostics without the `zstd: ` prefix, and starts others with
`zstd: ` for every name it is called by. The goldens keep both forms.

`remove-after-failure` here, and `checksum` in unzstd's suite, prove that `--rm`
leaves an input whole when its conversion fails.

`unknown-size` and `gzip-size` show that `--stream-size=0` means an unknown size, and
that formats other than zstd ignore the option.

`tests/command.rs`, `tests/about.rs` of the other three commands, and the tests of
`bu-zstd` hold what a capture cannot: our own help and version text, listings that name
the version, patches of large files, holes in restored files, and every compression
level.

`tests/command.rs` also holds the refusals that the reference lacks, since it loses
data or leaves the chosen directory there:

- an input that fails while several join with `-o` leaves an older output as it was;
- no output replaces an input, even a skipped one, a dictionary, or an earlier output
  of the run. That file fails, and the files before it stay converted;
- `--rm` keeps an input whose output goes to a device, one that changed after it was
  read, and, also with `-d`, the dictionary;
- no output takes the name of its own temporary file, in any spelling;
- `--output-dir-mirror` follows no link below its directory, and no output directory
  leads to a device through a link;
- `-T`, `-B`, and `-M` need their number attached. The reference reads `-T 2` as `-T0`
  and a file named `2`.

We leave out dictionary training (`--train` and its companions, `--maxdict`, and
`--dictID`), the benchmark (`-b`, `-e`, `-i`, and `-S`), and `--trace`. The
reference's build rejects `--mmap` and `--no-mmap`.
