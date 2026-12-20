# The formats that `file` knows

`file` gets its answers from the library `userland/crates/bu-magic`. Each rule
there was written from the published specification below and names it in a
comment. We did not read the database of patterns that comes with the reference
`file` command, in source or compiled form, or the output of the options that
print it.

The wording of the answers follows the reference `file`, version 5.46, run as a
black box on sample files that were built from these specifications. Anything
that is not in this table is `data`, or it is text.

| Format | Specification | Source file |
| --- | --- | --- |
| ELF | System V Application Binary Interface, "Object Files" and "Program Loading and Dynamic Linking". The note types are in the Linux Standard Base. The flags of Arm, Power, and RISC-V files are in each processor's ABI supplement. | `elf.rs` |
| PE images and COFF objects | Microsoft, "PE Format" | `pe.rs` |
| Mach-O, and universal binaries | Apple, "OS X ABI Mach-O File Format Reference", and Apple's loader documentation | `macho.rs` |
| PNG | RFC 2083 | `image.rs` |
| JPEG | ITU-T T.81 Annex B, JFIF 1.02, and CIPA DC-008 (Exif) | `image.rs` |
| GIF | CompuServe, GIF87a and GIF89a | `image.rs` |
| PDF | ISO 32000-1 | `pdf.rs` |
| ZIP | PKWARE, APPNOTE 6.3.10 | `pack.rs` |
| gzip | RFC 1952 | `pack.rs` |
| bzip2 | Joe Tsai, "BZIP2: Format Specification" (2016-03-17) | `pack.rs` |
| xz | "The .xz File Format", version 1.2.1 | `pack.rs` |
| Zstandard | RFC 8878 | `pack.rs` |
| tar | POSIX `pax`, "ustar Interchange Format", and the GNU tar manual, "Basic Tar Format" | `pack.rs` |
| cpio | POSIX `pax`, "cpio Interchange Format", and cpio(5) | `pack.rs` |
| `#!` scripts | execve(2), "Interpreter scripts", and env(1) | `script.rs` |
| ASCII | ECMA-6, with the controls of ECMA-48 | `text.rs` |
| UTF-8 | RFC 3629 | `text.rs` |
| UTF-16 with a byte order mark | RFC 2781 | `text.rs` |
| 8-bit text | ISO/IEC 8859-1. Other 8-bit text is "Non-ISO extended-ASCII". | `text.rs` |

An empty file is `empty`, and a file of one byte is too short to tell.

## Order

The tar checksum is checked first. The formats with a signature follow, in the
order of the code in `lib.rs`. A COFF object has no signature, so it comes after
them, and its section names have to be readable. Scripts and text come last.

## Add a format

Write the rule from a published specification, and name the document and section
in a comment. Build a sample from the same specification, add it to a fixture in
`userland/file/suite`, and capture the reference's answer with bcapture. Then add
a row above and an entry to FORMATS in `userland/man/pages/man1/file.1`.
