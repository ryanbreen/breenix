# objcopy fixtures

The Linux image and binutils version are recorded in `golden/ORACLE`. The
[README of objdump's suite](../../objdump/suite/README.md) says how the inputs were built.

No captured case holds these options:

- `--help`, `--version`, and `--info` print our own text. `tests/messages.rs` runs them.
- `--compress-debug-sections` gives other compressed bytes than the reference, for the
  same contents. `compressed_debugging_sections_expand_to_the_same_bytes` in `bu-elf`
  tests each type.
- `--binary-symbol-prefix` is not an option of the pinned reference.
  `binary_symbols_take_a_prefix` in `bu-elf` tests it.
- The flag `large` of `--set-section-flags` needs an x86-64 object, for which the
  pinned reference has no target. `large_is_a_section_flag_of_x86_64_alone` in `bu-elf`
  tests it.
- `--merge-notes` is accepted, but the notes are not merged.
- `--change-leading-char` and `--remove-leading-char` have no effect on ELF files.
- `--alt-machine-code` has no other codes for AArch64 in the reference.
- `--debugging` and the options for other formats are left out: `--file-alignment`,
  `--heap`, `--image-base`, `--section-alignment`, `--stack`, `--subsystem`, and
  `--long-section-names` for PE, `--srec-len` and `--srec-forceS3` for S-records,
  `--verilog-data-width` for Verilog, and `--writable-text`, `--readonly-text`,
  `--pure`, and `--impure` for a.out.

In `short.o`, for the `decompress-short` case, one `.zdebug` section holds `ZLIB` and half a
size, and the other holds plain text. `--add-section` made both. The reference renames them,
keeps their bytes, and exits 0.

The `failure` case updates a section that is not there, in place. Its tree is the
unchanged input. `tests/files.rs` tests what no captured case shows:

- An output that exists keeps its permissions. The reference opens it to every reader that
  the umask allows.
- `--dump-section` refuses a file that is the input or the output under another name.
- Raw input that starts like an ELF file is still raw.

`--interleave` refuses to write an ELF object with relocations. The reference crashed on
the one that we tried.
