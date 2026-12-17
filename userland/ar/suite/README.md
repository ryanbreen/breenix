# ar fixtures

The Linux image and binutils version are recorded in `golden/ORACLE`.
The `default`, `thin`, and `older` trees also pin the three input archives.
To capture the files as bytes, the same image ran a fixture script through
`bcapture --linux` with the files in `files.json` and the following commands.
The script copied each resulting archive to standard output for hex encoding.

    ar rcs lib.a a long-member-name.bin b
    ar rcsT thin.a a long-member-name.bin b
    ar rcU old.a a long-member-name.bin b

The ELF input was assembled with Clang for aarch64-unknown-none-elf.
It defines a global and a weak symbol and leaves one reference unresolved.

    .text
    .globl entry
    entry:
      .quad ext
    .weak other
    other:
      .quad 0

The BSD name and duplicate inputs use the header fields from ar(5).
The malformed length and unsafe paths are hand-built. Both escape cases
attempt to write the same sibling file outside the extraction directory.
The two unsupported facilities have command-specific diagnostics.
