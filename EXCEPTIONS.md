# Permissions added to Breenix's license

Copyright (C) 2015-2026 Ryan Breen

Breenix is licensed under the GNU General Public License, version 2 only
([LICENSE](LICENSE)). The permissions below add to it, so that a program for Breenix
may have any license.

## 1. System calls

The first sentence of the note that Linux publishes with its license, unchanged. The
SPDX License List has the note as
[Linux-syscall-note](https://spdx.org/licenses/Linux-syscall-note.html).

> NOTE! This copyright does *not* cover user programs that use kernel services by normal
> system calls - this is merely considered normal use of the kernel, and does *not* fall
> under the heading of "derived work".

Here, "the kernel" is Breenix's.

## 2. Linking with the libraries that programs use

The Macros and Inline Functions Exception, unchanged. The SPDX License List has it as
[mif-exception](https://spdx.org/licenses/mif-exception.html) and says that older versions
of GCC typically used it with version 2 of the GPL.

> As a special exception, you may use this file as part of a free software library without
> restriction. Specifically, if other files instantiate templates or use macros or inline
> functions from this file, or you compile this file and link it with other files to
> produce an executable, this file does not by itself cause the resulting executable to be
> covered by the GNU General Public License. This exception does not however invalidate any
> other reasons why the executable file might be covered by the GNU General Public License.

"This file" is each of Breenix's own files in these places:

| Part | Where |
| --- | --- |
| System call library | `libs/libbreenix` |
| C library, with its headers and start files | `libs/libbreenix-libc`, `toolchain/include` |
| Runtime parts, the dynamic loader, and the linker script | `toolchain/brt`, `libs/bunwind`, `libs/ld-breenix`, `userspace/programs/linker.ld` |
| Interface definitions | `libs/input-abi`, `libs/breengel-abi`, `libs/gpu-abi`, `libs/ufs-abi` |
| GUI libraries | `libs/breengel`, `libs/libbui`, `libs/libgfx`, `libs/libgfx-pixel`, `libs/libfont`, `libs/libimg`, `libs/libicon`, `libs/libclipboard`, `libs/bgl`, `libs/libpixcheck` |

For these files, "templates" and "inline functions" include Rust's generic functions and
any function that a compiler copies into its caller, linking may use a library that was
compiled earlier, such as the SDK's, and an "executable" may be a shared library. Their
manifests say `GPL-2.0-only WITH mif-exception`.

Third-party parts of these libraries keep their own terms, which
[THIRD_PARTY_NOTICES](THIRD_PARTY_NOTICES) lists.

## 3. SDK templates

The files in `sdk/templates` are under CC0 1.0
([text](testdata/breengel/inflate/LICENSE-CC0.txt)), not the GPL, so a project that
starts from one has no terms from Breenix.
