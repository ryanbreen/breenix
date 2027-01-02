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

The Classpath exception, version 2.0, unchanged. The SPDX License List has it as
[Classpath-exception-2.0](https://spdx.org/licenses/Classpath-exception-2.0.html).

> Linking this library statically or dynamically with other modules is making a combined
> work based on this library. Thus, the terms and conditions of the GNU General Public
> License cover the whole combination.
>
> As a special exception, the copyright holders of this library give you permission to
> link this library with independent modules to produce an executable, regardless of the
> license terms of these independent modules, and to copy and distribute the resulting
> executable under terms of your choice, provided that you also meet, for each linked
> independent module, the terms and conditions of the license of that module. An
> independent module is a module which is not derived from or based on this library. If
> you modify this library, you may extend this exception to your version of the library,
> but you are not obligated to do so. If you do not wish to do so, delete this exception
> statement from your version.

"This library" is each of these parts of Breenix, alone or together:

| Part | Where |
| --- | --- |
| System call library | `libs/libbreenix` |
| C library, with its headers and start files | `libs/libbreenix-libc`, `toolchain/include` |
| Runtime parts and the linker script | `toolchain/brt`, `libs/bunwind`, `userspace/programs/linker.ld` |
| Interface definitions | `libs/input-abi`, `libs/breengel-abi`, `libs/gpu-abi`, `libs/ufs-abi` |
| Look of windows | `libs/bwm-look` |

So a program that links them may have any license, such as Apache-2.0 alone or a
proprietary one, and may be given to others under terms of its author's choice.

The copyright holder of these parts adds, for them alone:

- "Link" includes what a compiler copies from these parts into a module: Rust's generic
  functions, templates, macros, inline functions, and the definitions in headers. A module
  is not derived from or based on this library only because it has such copies or uses the
  library's interfaces.
- The library may have been compiled earlier, as the SDK's is, and an "executable" may be
  a shared library.

The libraries that draw need no exception. They are [BreenGL](https://github.com/ryanbreen/breengel)'s, whose
license is MIT OR Apache-2.0:

| Part | Where |
| --- | --- |
| BreenGL | `libs/breengel`, `libs/libbui`, `libs/libgfx`, `libs/libgfx-pixel`, `libs/libfont`, `libs/libshape`, `libs/libimg`, `libs/libicon`, `libs/libclipboard`, `libs/bgl`, `libs/libpixcheck`, `libs/libjson`, `libs/console-font`, `libs/system` |

The manifests of the parts with the exception say `GPL-2.0-only WITH Classpath-exception-2.0`. The one source file of
`libs/bwm-look`, `userspace/programs/src/bwm/look.rs`, is the window manager's too, and is part
of the library. The rest of the window manager is not. Nothing else of Breenix's
has this permission. Two things near these parts do not have it:

- The dynamic loader, `libs/ld-breenix`. It is a program of its own, in its own file, and
  is not linked into other programs.
- The harness of Breenix's test suites, `libs/libbreenix/suite`, with the files in
  `libs/libbreenix/src` that only it compiles, and the tests and examples of each library.

Third-party parts of these libraries keep their own terms, which
[THIRD_PARTY_NOTICES](THIRD_PARTY_NOTICES) lists.

## 3. SDK templates

The files in `sdk/templates` are under CC0 1.0
([text](testdata/breengel/inflate/LICENSE-CC0.txt)), not the GPL, so a project that
starts from one has no terms from Breenix.
