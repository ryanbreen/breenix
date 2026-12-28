#!/usr/bin/env python3
"""Report one dump of Breenix's ARM64 profiling instrument (kernel/src/profile.rs).

  bprof_report.py DUMP --kernel KERNEL_ELF [--elf PATH ...] [--guest GUEST=HOST ...] [--out REPORT.md] [--json OUT.json]

DUMP is what `bprof dump` or `bprof run` wrote in the guest. KERNEL_ELF is the
profiled kernel the dump came from, and each --elf is a userland ELF, or a
directory searched for ELFs, from the same build. An EL0 sample's image is the
mapping its process had at its PC at the sample's time (`image_of`); a sample
taken while a munmap, mprotect, fixed mmap or execve was changing the mapping at
its PC is reported as "mapping changing" rather than guessed. Its host ELF is found by
the guest path (--guest GUEST=HOST, for files uploaded under another name), else
by the guest path's file name when one host ELF has that name. The report gives:

- the split of CPU time into user, kernel-syscall (by syscall), kernel-fault (by
  kind), other kernel work, kernel threads, interrupts and idle;
- the top 40 kernel and top 20 user functions by samples;
- each syscall's count and mean time from entry to exit, and the fault and
  block-I/O tables.

How the split is made: the window is its CPUs' online time (stop - start, times
each CPU that took sampler interrupts). Idle and interrupt time are the kernel's
CNTVCT accounting. The rest, each CPU's busy time outside interrupt handlers, is
divided among that CPU's non-idle sampler interrupts: the samples it kept and
those its full ring dropped. The dropped share is reported as unattributed and
the split as partial. A kept sample at EL0 is user time; at EL1 it is the kernel
context its thread was in (a syscall, a fault), else a kernel thread's, else
other kernel work (scheduling, exception entry and return). Samples cannot land
where IRQs are masked: the timer is taken where they are unmasked. A sample taken
at the user PC the CPU had just returned to (flagged by the kernel) fired during
the masked entry or exit path, and is charged to the syscall, fault or IRQ the
thread returned from.

Symbols come from llvm-symbolizer (PATH, Homebrew's llvm, or rustup's
llvm-tools), else from each ELF's own symbol table. The installed programs have none.
Build the ones to look at again with their names, at the same commits, which leaves the code
as it is, and give the directory that the build puts them in:

  BREENIX_USERSPACE_RUSTFLAGS=-Cstrip=none userspace/programs/build.sh --arch aarch64 -p NAME
  bprof_report.py ... --elf userspace/programs/target/aarch64-breenix/release
"""
import argparse
from bisect import bisect_right
from collections import Counter, defaultdict
import hashlib
import json
import os
from pathlib import Path
import posixpath
import re
import shutil
import struct
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[2]
MAGIC = b"BXPROF1\0"
FAULT_KINDS = ("anonymous zero-fill", "file-backed from cache", "file-backed needing I/O",
               "copy-on-write", "other")
# A sample's fault context before the resolution names the kind (profile.rs).
FAULT_PENDING = 5
BLOCK_KINDS = ("read", "write", "flush")
CPU_FIELDS = ("samples", "dropped", "idle_samples", "ticks", "irq_time", "idle_time",
              "context_switches", "irqs")
CTX_SYSCALL = 1 << 16
CTX_FAULT = 2 << 16
FLAG_EL1 = 1
FLAG_KTHREAD = 2
# An EL0 sample at the PC the CPU had just returned to: the timer fired during the
# kernel's IRQ-masked entry or exit path; `ctx` is the work it returned from.
FLAG_MASKED_RETURN = 4
MASKED = "[entry/exit path, IRQs masked]"
# Version 3 adds the named work counters after the block table, version 4 the
# futex entries, version 5 the whole-call trace (`kernel/src/profile/calltrace.rs`).
DUMP_VERSIONS = (2, 3, 4, 5)
FUTEX_OPS = {0: "WAIT", 1: "WAKE", 3: "REQUEUE", 4: "CMP_REQUEUE", 6: "LOCK_PI",
             7: "UNLOCK_PI", 8: "TRYLOCK_PI", 9: "WAIT_BITSET", 10: "WAKE_BITSET"}
FUTEX_WRAPPERS = {"syscall", "__breenix_cancel_entry"}
FUTEX_QUEUED = 1
FUTEX_COMPLETED = 2
# Image record flags above the protection bits (kernel/src/profile/images.rs).
IMAGE_ENDED = 1 << 30
IMAGE_KEPT = 1 << 31
# `image_of` for a sample inside a change's window at its PC.
CHANGING = "changing"
PAGE = 4096


class DumpError(ValueError):
    pass


def parse_dump(data):
    """The dump as a dict (layout: `dump_into` in kernel/src/profile.rs)."""
    if data[:8] != MAGIC:
        raise DumpError("not a Breenix profile dump (bad magic)")
    at = 8

    def take(fmt):
        nonlocal at
        size = struct.calcsize(fmt)
        if at + size > len(data):
            raise DumpError(f"dump truncated at byte {at}")
        values = struct.unpack_from(fmt, data, at)
        at += size
        return values

    version, cpus = take("<II")
    if version not in DUMP_VERSIONS:
        raise DumpError(f"dump version {version} is not one of {DUMP_VERSIONS}")
    frequency, sample_hz, start, stop = take("<QQQQ")
    (syscall_slots, fault_kinds, ring_samples, sample_bytes, n_images, n_names, name_bytes,
     cpu_fields) = take("<8I")
    images_dropped, names_dropped = take("<QQ")
    if sample_bytes != 32:
        raise DumpError(f"sample size {sample_bytes} is not 32")
    cpu_rows = []
    for _ in range(cpus):
        values = take(f"<{cpu_fields}Q")
        cpu_rows.append(dict(zip(CPU_FIELDS, values)))
    syscalls = {}
    for number in range(syscall_slots):
        count, done, time, longest = take("<QQQQ")
        if count or done:
            syscalls[number] = {"count": count, "done": done, "time": time, "max": longest}
    faults = []
    for kind in range(fault_kinds):
        count, time = take("<QQ")
        faults.append({"kind": FAULT_KINDS[kind] if kind < len(FAULT_KINDS) else f"kind {kind}",
                       "count": count, "time": time})
    block = []
    for kind in BLOCK_KINDS:
        count, size, time = take("<QQQ")
        block.append({"kind": kind, "count": count, "bytes": size, "time": time})
    work = []
    if version >= 3:
        slots, work_name_bytes = take("<II")
        for _ in range(slots):
            (raw,) = take(f"<{work_name_bytes}s")
            count, time = take("<QQ")
            work.append({"name": raw.split(b"\0", 1)[0].decode(errors="replace"),
                         "count": count, "time": time})
    images = []
    for _ in range(n_images):
        ts, begin, pid, prot, start_va, end_va, pgoff, mount, ino = take("<QQIIQQQQQ")
        images.append({"ts": ts, "begin": begin, "pid": pid, "prot": prot, "start": start_va,
                       "end": end_va, "pgoff": pgoff, "mount": mount, "ino": ino})
    names = {}
    for _ in range(n_names):
        mount, ino, length, _pad = take("<QQII")
        (raw,) = take(f"<{name_bytes}s")
        names[(mount, ino)] = raw[:length].decode(errors="replace")
    samples = []
    for cpu, row in enumerate(cpu_rows):
        for _ in range(row["samples"]):
            pc, ts, pid, tid, ctx, flags = take("<QQIIII")
            samples.append({"cpu": cpu, "pc": pc, "ts": ts, "pid": pid, "tid": tid,
                            "ctx": ctx, "flags": flags})
    futex = None
    if version >= 4:
        kept, dropped = take("<QQ")
        events = []
        for _ in range(kept):
            ts, pc, lr, result, pid, op, flags, _reserved = take("<QQQqIIII")
            events.append({"ts": ts, "pc": pc, "lr": lr, "result": result,
                           "pid": pid, "op": op, "flags": flags})
        futex = {"events": events, "dropped": dropped}
    calls = None
    if version >= 5:
        kept, dropped = take("<QQ")
        records = []
        for _ in range(kept):
            ts, value, tid, pid, point, cpu, number = take("<QQIIHHI")
            records.append({"ts": ts, "value": value, "tid": tid, "pid": pid, "point": point,
                            "cpu": cpu, "number": number})
        calls = {"records": records, "dropped": dropped}
    if at != len(data):
        raise DumpError(f"{len(data) - at} bytes after the last record")
    return {"frequency": frequency, "sample_hz": sample_hz, "start": start, "stop": stop,
            "cpus": cpu_rows, "syscalls": syscalls, "faults": faults, "block": block, "work": work,
            "images": images, "names": names, "samples": samples, "futex": futex, "calls": calls,
            "images_dropped": images_dropped, "names_dropped": names_dropped,
            "ring_samples": ring_samples}


def syscall_names(source=ROOT / "kernel/src/syscall/mod.rs"):
    """ARM64 syscall numbers to names, read from the kernel's own table: the aarch64
    `SyscallNumber::from_u64` arms and the `*_SYSCALL_NUMBER` constants, and the
    profiler's control syscall from `SYSCALL` in the same tree's profile/mod.rs."""
    names = {}
    try:
        text = Path(source).read_text()
    except OSError:
        return names
    marker = text.find('#[cfg(target_arch = "aarch64")]\n    pub fn from_u64')
    if marker >= 0:
        body = text[marker:text.find("_ => None", marker)]
        for number, name in re.findall(r"(\d+)\s*=>\s*Some\(Self::(\w+)\)", body):
            names.setdefault(int(number), snake(name))
    for name, number in re.findall(r"const (\w+)_SYSCALL_NUMBER: u64 = (\d+);", text):
        names.setdefault(int(number), name.lower())
    try:
        profile = (Path(source).parent.parent / "profile/mod.rs").read_text()
    except OSError:
        profile = ""
    match = re.search(r"pub const SYSCALL: u64 = (\d+);", profile)
    if match:
        names.setdefault(int(match.group(1)), "profile")
    return names


def snake(name):
    return re.sub(r"(?<!^)(?=[A-Z])", "_", name).lower()


# ---------------------------------------------------------------- ELF

class Elf:
    """An ELF64 little-endian file's PT_LOADs and function symbols."""

    def __init__(self, path):
        self.path = Path(path)
        data = self.path.read_bytes()
        if data[:4] != b"\x7fELF" or data[4] != 2 or data[5] != 1:
            raise ValueError(f"{path} is not an ELF64 little-endian file")
        (e_type, _machine, _version, _entry, phoff, shoff, _flags, _ehsize, phentsize, phnum,
         shentsize, shnum, shstrndx) = struct.unpack_from("<HHIQQQIHHHHHH", data, 16)
        self.kind = e_type
        self.loads = []
        for index in range(phnum):
            p_type, _p_flags, offset, vaddr, _paddr, filesz, memsz, _align = struct.unpack_from(
                "<IIQQQQQQ", data, phoff + index * phentsize)
            if p_type == 1:
                self.loads.append((offset, vaddr, filesz, memsz))
        self.symbols = []
        sections = [struct.unpack_from("<IIQQQQIIQQ", data, shoff + index * shentsize)
                    for index in range(shnum)]
        for section in sections:
            sh_type, sh_offset, sh_size, sh_link, sh_entsize = (
                section[1], section[4], section[5], section[6], section[9])
            if sh_type not in (2, 11) or sh_entsize != 24:
                continue
            strings = sections[sh_link]
            str_offset = strings[4]
            for at in range(sh_offset, sh_offset + sh_size, 24):
                st_name, st_info, _other, st_shndx, st_value, st_size = struct.unpack_from(
                    "<IBBHQQ", data, at)
                if st_info & 0xF != 2 or st_shndx == 0 or st_value == 0:
                    continue
                end = data.index(b"\0", str_offset + st_name)
                self.symbols.append((st_value, st_size,
                                     data[str_offset + st_name:end].decode(errors="replace")))
        self.symbols.sort()
        self.starts = [symbol[0] for symbol in self.symbols]
        del data

    def vaddr_of_offset(self, offset):
        """The link-time address of file byte `offset`, by the PT_LOAD holding it."""
        for p_offset, vaddr, filesz, memsz in self.loads:
            if p_offset <= offset < p_offset + max(filesz, memsz):
                return vaddr + offset - p_offset
        return None

    def symbol(self, address):
        index = bisect_right(self.starts, address) - 1
        if index < 0:
            return None
        start, size, name = self.symbols[index]
        if size and address >= start + size:
            return None
        return name


def find_symbolizer():
    candidates = [shutil.which("llvm-symbolizer"), "/opt/homebrew/opt/llvm/bin/llvm-symbolizer",
                  "/usr/local/opt/llvm/bin/llvm-symbolizer"]
    sysroot = Path.home() / ".rustup/toolchains"
    if sysroot.is_dir():
        candidates += sorted(str(path) for path in sysroot.glob("*/lib/rustlib/*/bin/llvm-symbolizer"))
    return next((path for path in candidates if path and os.access(path, os.X_OK)), None)


class Symbolizer:
    """Function names for addresses of one ELF, cached; llvm-symbolizer when present."""

    def __init__(self, tool=None):
        self.tool = tool
        self.elves = {}
        self.cache = {}

    def elf(self, path):
        if path not in self.elves:
            try:
                self.elves[path] = Elf(path)
            except (OSError, ValueError, struct.error):
                self.elves[path] = None
        return self.elves[path]

    def resolve(self, path, addresses):
        """Fill the cache for `addresses` (link-time) of the ELF at `path`."""
        wanted = sorted({a for a in addresses if (path, a) not in self.cache})
        if not wanted:
            return
        names = {}
        if self.tool:
            names = self.llvm(path, wanted)
        elf = self.elf(path)
        for address in wanted:
            name = names.get(address)
            if not name or name == "??":
                name = (elf.symbol(address) if elf else None) or f"0x{address:x}"
            self.cache[(path, address)] = name

    def llvm(self, path, addresses):
        argv = [self.tool, f"--obj={path}", "--functions=linkage", "--demangle", "--no-inlines",
                "--output-style=LLVM"]
        try:
            result = subprocess.run(argv, input="\n".join(f"0x{a:x}" for a in addresses) + "\n",
                                    capture_output=True, text=True, timeout=600)
        except (OSError, subprocess.TimeoutExpired):
            return {}
        blocks = [block.splitlines() for block in result.stdout.strip("\n").split("\n\n")]
        if len(blocks) != len(addresses):
            return {}
        return {address: (block[0] if block else "??") for address, block in zip(addresses, blocks)}

    def name(self, path, address):
        return self.cache.get((path, address), f"0x{address:x}")


def sha256_of(path):
    digest = hashlib.sha256()
    with Path(path).open("rb") as handle:
        for block in iter(lambda: handle.read(1 << 20), b""):
            digest.update(block)
    return digest.hexdigest()


def _content_key(path):
    data = path.read_bytes()
    return len(data), hashlib.sha256(data).digest()


class ElfIndex:
    """Host ELFs for guest paths. A guest path in `guests` (the rig's uploads, which
    it renames) maps to its host file. Any other guest path is matched by file name
    against the ELFs in the given files and directories, only when that name has
    one ELF there (identical copies count once): two different ELFs with one name
    leave it unresolved (`is_ambiguous`)."""

    def __init__(self, paths=(), guests=None):
        self.guests = {posixpath.normpath(str(guest)): Path(host) for guest, host in (guests or {}).items()}
        self.by_name = defaultdict(list)
        for path in map(Path, paths):
            candidates = [path] if path.is_file() else sorted(path.iterdir()) if path.is_dir() else []
            for candidate in candidates:
                if not candidate.is_file():
                    continue
                try:
                    with candidate.open("rb") as handle:
                        if handle.read(4) != b"\x7fELF":
                            continue
                except OSError:
                    continue
                self.by_name[candidate.name].append(candidate)
        self.unique = {}
        for name, candidates in self.by_name.items():
            if len(candidates) == 1:
                self.unique[name] = candidates[0]
                continue
            try:
                distinct = {_content_key(candidate): candidate for candidate in candidates}
            except OSError:
                continue
            if len(distinct) == 1:
                self.unique[name] = candidates[0]

    def find(self, guest):
        host = self.guests.get(posixpath.normpath(guest))
        if host is not None:
            return host
        return self.unique.get(Path(guest).name)

    def is_ambiguous(self, guest):
        """Whether `guest` went unresolved because different ELFs share its name."""
        name = Path(guest).name
        return self.find(guest) is None and name in self.by_name


def index_elves(paths, guests=None):
    """An `ElfIndex` of the ELFs in `paths` (files, or the files directly in
    directories), with `guests` mapping guest paths to host files first."""
    return ElfIndex(paths, guests)


# ---------------------------------------------------------------- analysis

def image_of(sample, by_pid):
    """The mapping an EL0 sample's PC was in (kernel/src/profile/images.rs).

    A record either says the mapping was in place at `ts` (exit, exit_group and
    stop, which comes after the last sample), or is a change's window: in place at
    `begin`, read before a munmap, mprotect, fixed mmap or execve, and gone by
    `ts`, read after it (unknown when the change had not finished at stop). A
    record the change left in place (KEPT) is ignored.

    A sample inside a change's window at its PC is CHANGING: the old mapping or
    its replacement may have run. Otherwise the mapping in place at the sample is
    the first one seen in place at or after it (`begin` of a change, `ts` of an
    in-place record): a mapping in place at the sample stays until a change
    removes it, and that change's window begins after the sample. None when no
    record covers the PC after the sample."""
    best, best_seen = None, None
    t, pc = sample["ts"], sample["pc"]
    for image in by_pid.get(sample["pid"], ()):
        if image["prot"] & IMAGE_KEPT or not image["start"] <= pc < image["end"]:
            continue
        if image["prot"] & IMAGE_ENDED:
            if image["begin"] <= t <= image["ts"]:
                return CHANGING
            seen = image["begin"]
        else:
            seen = image["ts"]
        if seen >= t and (best is None or seen < best_seen):
            best, best_seen = image, seen
    return best


def category(sample, syscall_name):
    masked = sample["flags"] & FLAG_MASKED_RETURN
    if not sample["flags"] & FLAG_EL1 and not masked:
        return "user"
    ctx = sample["ctx"]
    if masked and ctx & 0xFFFF0000 not in (CTX_SYSCALL, CTX_FAULT):
        return "kernel-other"
    if ctx & 0xFFFF0000 == CTX_SYSCALL:
        return f"kernel-syscall {syscall_name(ctx & 0xFFFF)}"
    if ctx & 0xFFFF0000 == CTX_FAULT:
        kind = ctx & 0xFFFF
        if kind == FAULT_PENDING:
            return "kernel-fault (sampled before its end; kinds: fault table)"
        return f"kernel-fault {FAULT_KINDS[kind] if kind < len(FAULT_KINDS) else kind}"
    if sample["flags"] & FLAG_KTHREAD:
        return "kernel-thread"
    return "kernel-other"


def user_location(sample, by_pid, guest_names, elves, symbolizer, used_elves, ambiguous):
    """Return (guest image, host ELF, address or unresolved location)."""
    pc = sample["pc"]
    image = image_of(sample, by_pid)
    if image is CHANGING:
        return f"[pid {sample['pid']}, mapping changing]", None, f"0x{pc:x}"
    if image is None:
        return f"[pid {sample['pid']}, no image]", None, f"0x{pc:x}"
    guest = guest_names.get((image["mount"], image["ino"]),
                            f"[inode {image['ino']} on mount {image['mount']}]")
    host = elves.find(guest)
    if host is not None and guest not in used_elves:
        used_elves[guest] = sha256_of(host)
    if host is None and elves.is_ambiguous(guest):
        ambiguous.add(Path(guest).name)
    if image["pgoff"] == 2**64 - 1 or host is None or symbolizer is None:
        return guest, None, f"+0x{pc - image['start']:x}"
    elf = symbolizer.elf(str(host))
    offset = image["pgoff"] * PAGE + pc - image["start"]
    address = elf.vaddr_of_offset(offset) if elf else None
    if address is None:
        return guest, None, f"file+0x{offset:x}"
    return guest, str(host), address


def resolve_locations(locations, symbolizer):
    addresses = defaultdict(set)
    for _, host, address in locations:
        if host is not None:
            addresses[host].add(address)
    for host, pcs in addresses.items():
        symbolizer.resolve(host, sorted(pcs))


def location_name(location, symbolizer):
    guest, host, address = location
    if host is None:
        return guest, address
    name = symbolizer.name(host, address)
    return guest, f"elf+0x{address:x}" if name == "??" else name


def futex_outcome(event, op):
    if op in ("WAIT", "WAIT_BITSET") and event["flags"] & FUTEX_QUEUED:
        return "contended"
    if not event["flags"] & FUTEX_COMPLETED:
        return "pending"
    result = event["result"]
    if op in ("WAIT", "WAIT_BITSET") and result in (-11, -110):  # EAGAIN, ETIMEDOUT
        return "uncontended"
    if op in ("WAKE", "WAKE_BITSET") and result >= 0:
        return "contended" if result else "uncontended"
    return "other"


def analyse_futex(trace, locate, symbolizer):
    if trace is None:
        return None
    events = trace["events"]
    sites = [locate(event) for event in events]
    resolve_locations(set(sites), symbolizer)
    callers = [location_name(site, symbolizer) for site in sites]
    # LR is the caller's return PC for these wrappers. For any other SVC
    # site, a nested call could have overwritten LR, so use the SVC itself.
    returns = {index: locate({**events[index], "pc": events[index]["lr"]})
               for index, (image, name) in enumerate(callers)
               if Path(image).name == "libc.so" and name in FUTEX_WRAPPERS
               and events[index]["lr"]}
    resolve_locations(set(returns.values()), symbolizer)
    for index, location in returns.items():
        caller = location_name(location, symbolizer)
        if location[1] is not None and not caller[1].startswith(("elf+0x", "0x")):
            callers[index] = caller

    totals = Counter()
    caller_ops = defaultdict(lambda: defaultdict(Counter))
    for event, caller in zip(events, callers):
        cmd = event["op"] & ~(128 | 256)  # PRIVATE and CLOCK_REALTIME
        op = FUTEX_OPS.get(cmd, f"OP_{cmd}")
        totals[caller] += 1
        caller_ops[caller][op][futex_outcome(event, op)] += 1
    return {"kept": len(events), "dropped": trace["dropped"],
            "callers": [{"image": image, "caller": name, "count": count,
                         "ops": dict(caller_ops[(image, name)])}
                        for (image, name), count in totals.most_common()]}


def analyse(dump, kernel=None, elves=None, symbolizer=None, names=None):
    names = names if names is not None else syscall_names()
    frequency = dump["frequency"] or 1

    def syscall_name(number):
        return names.get(number, f"sys_{number}")

    def seconds(ticks):
        return ticks / frequency

    online = [cpu for cpu in dump["cpus"] if cpu["ticks"]]
    window = seconds(max(dump["stop"] - dump["start"], 0))
    total = window * len(online)
    idle = sum(seconds(cpu["idle_time"]) for cpu in dump["cpus"])
    irq = sum(seconds(cpu["irq_time"]) for cpu in dump["cpus"])
    samples = dump["samples"]
    stored = len(samples)
    split = defaultdict(float, {"idle": idle, "interrupts": irq})
    # Each CPU's busy time is divided among the non-idle sampler interrupts it
    # took: the samples it kept, and those its full ring dropped. The dropped
    # share stays unattributed rather than following the kept samples' mix.
    by_cpu = defaultdict(list)
    for sample in samples:
        by_cpu[sample["cpu"]].append(sample)
    unattributed_full = unattributed_none = 0.0
    for index, cpu in enumerate(dump["cpus"]):
        if not cpu["ticks"]:
            continue
        busy = max(window - seconds(cpu["idle_time"]) - seconds(cpu["irq_time"]), 0.0)
        parts = len(by_cpu[index]) + cpu["dropped"]
        if not parts:
            unattributed_none += busy
            continue
        for sample in by_cpu[index]:
            split[category(sample, syscall_name)] += busy / parts
        unattributed_full += busy * cpu["dropped"] / parts
    if unattributed_full:
        split["unattributed (samples dropped, ring full)"] = unattributed_full
    if unattributed_none:
        split["unattributed (busy CPU, no samples)"] = unattributed_none
    split = dict(split)
    partial = [{"cpu": index, "kept": len(by_cpu[index]), "dropped": cpu["dropped"],
                "sampled_until_s": seconds(max(s["ts"] for s in by_cpu[index]) - dump["start"])
                if by_cpu[index] else 0.0}
               for index, cpu in enumerate(dump["cpus"]) if cpu["ticks"] and cpu["dropped"]]

    # Kernel functions.
    kernel_pcs = Counter(sample["pc"] for sample in samples if sample["flags"] & FLAG_EL1)
    kernel_functions = Counter()
    if kernel and symbolizer:
        symbolizer.resolve(str(kernel), kernel_pcs)
        for pc, count in kernel_pcs.items():
            kernel_functions[symbolizer.name(str(kernel), pc)] += count
    else:
        for pc, count in kernel_pcs.items():
            kernel_functions[f"0x{pc:x}"] += count
    masked = sum(1 for sample in samples if sample["flags"] & FLAG_MASKED_RETURN)
    if masked:
        kernel_functions[MASKED] += masked

    # User functions, through each pid's snapshotted executable mappings.
    by_pid = defaultdict(list)
    for image in dump["images"]:
        by_pid[image["pid"]].append(image)
    elves = elves if elves is not None else ElfIndex()
    user_functions = Counter()
    user_images = Counter()
    ambiguous = set()
    # The SHA-256 of each host ELF a guest path resolved to, so a later
    # re-analysis can tell whether it reads the same files.
    used_elves = {}

    def locate(sample):
        return user_location(sample, by_pid, dump["names"], elves, symbolizer, used_elves, ambiguous)

    locations = Counter(locate(sample) for sample in samples
                        if not sample["flags"] & (FLAG_EL1 | FLAG_MASKED_RETURN))
    resolve_locations(locations, symbolizer)
    for location, count in locations.items():
        guest, name = location_name(location, symbolizer)
        user_functions[(guest, name)] += count
        user_images[guest] += count
    futex = analyse_futex(dump.get("futex"), locate, symbolizer)

    syscall_rows = []
    syscall_samples = Counter()
    for sample in samples:
        if (sample["flags"] & (FLAG_EL1 | FLAG_MASKED_RETURN)
                and sample["ctx"] & 0xFFFF0000 == CTX_SYSCALL):
            syscall_samples[sample["ctx"] & 0xFFFF] += 1
    for number, row in dump["syscalls"].items():
        label = "other (>= 1023)" if number == 1023 else syscall_name(number)
        syscall_rows.append({
            "number": number, "name": label, "count": row["count"], "done": row["done"],
            "total_s": seconds(row["time"]),
            "mean_us": seconds(row["time"]) / row["done"] * 1e6 if row["done"] else None,
            "max_us": seconds(row["max"]) * 1e6,
            "cpu_s": split.get(f"kernel-syscall {label}", 0.0),
            "samples": syscall_samples.get(number, 0)})
    syscall_rows.sort(key=lambda row: (-row["total_s"], -row["count"]))

    return {
        "window_s": window, "cpus": len(online), "cpu_s": total,
        "sample_hz": dump["sample_hz"], "samples": stored,
        "dropped": sum(cpu["dropped"] for cpu in dump["cpus"]),
        "idle_samples": sum(cpu["idle_samples"] for cpu in dump["cpus"]),
        "ticks": sum(cpu["ticks"] for cpu in dump["cpus"]),
        "context_switches": sum(cpu["context_switches"] for cpu in dump["cpus"]),
        "irqs": sum(cpu["irqs"] for cpu in dump["cpus"]),
        "split": split,
        "partial": partial,
        "ambiguous_elves": sorted(ambiguous),
        "nameless_elves": sorted({Path(guest).name for guest in used_elves if symbolizer
                                  and (elf := symbolizer.elf(str(elves.find(guest)))) and not elf.symbols}),
        "kernel_functions": kernel_functions.most_common(40),
        "kernel_samples": sum(kernel_pcs.values()) + masked,
        "masked_samples": masked,
        "user_functions": [(image, name, count) for (image, name), count
                           in user_functions.most_common(20)],
        "user_samples": sum(user_functions.values()),
        "user_images": user_images.most_common(),
        "syscalls": syscall_rows, "futex": futex,
        "faults": [{**row, "total_s": seconds(row["time"]),
                    "mean_us": seconds(row["time"]) / row["count"] * 1e6 if row["count"] else None}
                   for row in dump["faults"]],
        "block": [{**row, "total_s": seconds(row["time"])} for row in dump["block"]],
        "work": [{**row, "total_s": seconds(row["time"]),
                  "mean_us": seconds(row["time"]) / row["count"] * 1e6 if row["count"] else None}
                 for row in dump.get("work", [])],
        "elves": used_elves,
        "images": len(dump["images"]), "images_dropped": dump["images_dropped"],
        "names_dropped": dump["names_dropped"],
    }


# ---------------------------------------------------------------- report

def share(value, total):
    return f"{100 * value / total:.1f}%" if total else "-"


def time_split_groups(split):
    """The split folded to its top level, with syscalls and faults kept apart."""
    groups = Counter()
    for name, value in split.items():
        groups[name.split(" ", 1)[0]] += value
    return groups


def render(name, report):
    lines = [f"## {name}", ""]
    lines.append(f"Window {report['window_s']:.3f} s on {report['cpus']} CPUs "
                 f"({report['cpu_s']:.3f} CPU-s); {report['samples']} samples stored at "
                 f"{report['sample_hz']} Hz, {report['dropped']} dropped, "
                 f"{report['idle_samples']} idle; {report['context_switches']} context switches, "
                 f"{report['irqs']} IRQs.")
    if report.get("masked_samples"):
        lines += ["", f"{report['masked_samples']} samples fired while the kernel's entry or exit "
                      "path ran with IRQs masked and were taken at the first user instruction after "
                      f"the return; they are charged to the work returned from, and listed as "
                      f"`{MASKED}` among the kernel functions."]
    lines += ["", "### CPU time split", ""]
    if report.get("partial"):
        cpus = "; ".join(f"CPU {row['cpu']} kept {row['kept']} and dropped {row['dropped']}, "
                         f"its last kept sample {row['sampled_until_s']:.3f} s in"
                         for row in report["partial"])
        lines += [f"This split is partial: a sample ring filled ({cpus}). The dropped "
                  "samples' share of each such CPU's busy time is unattributed, not divided "
                  "by the kept samples' mix.", ""]
    lines += ["| part | CPU-s | share |", "|---|---:|---:|"]
    total = report["cpu_s"]
    groups = time_split_groups(report["split"])
    for part in ("user", "kernel-syscall", "kernel-fault", "kernel-other", "kernel-thread",
                 "unattributed", "interrupts", "idle"):
        if part == "unattributed" and not groups.get(part):
            continue
        lines.append(f"| {part} | {groups.get(part, 0.0):.3f} | {share(groups.get(part, 0.0), total)} |")
    detail = sorted(((n, v) for n, v in report["split"].items()
                     if n.startswith(("kernel-syscall ", "kernel-fault "))), key=lambda x: -x[1])
    if detail:
        lines += ["", "Kernel time by syscall and fault kind (sampled):", "",
                  "| context | CPU-s | share |", "|---|---:|---:|"]
        for context, value in detail[:25]:
            lines.append(f"| {context} | {value:.3f} | {share(value, total)} |")
    lines += ["", "### Top kernel functions", "",
              "| # | function | samples | of kernel |", "|---:|---|---:|---:|"]
    for rank, (function, count) in enumerate(report["kernel_functions"], 1):
        lines.append(f"| {rank} | `{function[:110]}` | {count} | {share(count, report['kernel_samples'])} |")
    lines += ["", "### Top user functions", "",
              "| # | image | function | samples | of user |", "|---:|---|---|---:|---:|"]
    for rank, (image, function, count) in enumerate(report["user_functions"], 1):
        lines.append(f"| {rank} | `{Path(image).name}` | `{function[:100]}` | {count} | "
                     f"{share(count, report['user_samples'])} |")
    if report["user_images"]:
        lines += ["", "User samples by image: " + ", ".join(
            f"{Path(image).name} {count}" for image, count in report["user_images"][:8]) + "."]
    if report.get("ambiguous_elves"):
        lines += ["", "Left unresolved because different host ELFs share the name: " +
                  ", ".join(report["ambiguous_elves"]) + "."]
    if report.get("nameless_elves"):
        lines += ["", "These ELFs have no function names: " + ", ".join(report["nameless_elves"]) +
                  ". Build them again with `BREENIX_USERSPACE_RUSTFLAGS=-Cstrip=none "
                  "userspace/programs/build.sh --arch aarch64 -p NAME`, and give "
                  "`--elf userspace/programs/target/aarch64-breenix/release`."]
    lines += ["", "### Syscalls", "",
              "| syscall | nr | count | completed | total ms (entry to exit) | mean µs | max µs | sampled CPU ms |",
              "|---|---:|---:|---:|---:|---:|---:|---:|"]
    for row in report["syscalls"][:30]:
        mean = f"{row['mean_us']:.3g}" if row["mean_us"] is not None else "-"
        lines.append(f"| {row['name']} | {row['number']} | {row['count']} | {row['done']} | "
                     f"{row['total_s'] * 1e3:.2f} | {mean} | {row['max_us']:.0f} | {row['cpu_s'] * 1e3:.2f} |")
    if (futex := report.get("futex")) is not None:
        total = futex["kept"] + futex["dropped"]
        lines += ["", "### Futex callers", "",
                  f"{futex['kept']} entries kept, {futex['dropped']} dropped. "
                  "A contended wait entered the queue, and a contended wake found a waiter.", "",
                  "| image | caller | op | calls | share | contended | uncontended | other | pending |",
                  "|---|---|---|---:|---:|---:|---:|---:|---:|"]
        for row in futex["callers"][:20]:
            for op, counts in sorted(row["ops"].items()):
                count = sum(counts.values())
                lines.append(f"| `{Path(row['image']).name}` | `{row['caller']}` | {op} | "
                             f"{count} | {share(count, total)} | {counts.get('contended', 0)} | "
                             f"{counts.get('uncontended', 0)} | {counts.get('other', 0)} | "
                             f"{counts.get('pending', 0)} |")
    lines += ["", "### Page faults", "", "| kind | count | total ms | mean µs |", "|---|---:|---:|---:|"]
    for row in report["faults"]:
        mean = f"{row['mean_us']:.3g}" if row["mean_us"] is not None else "-"
        lines.append(f"| {row['kind']} | {row['count']} | {row['total_s'] * 1e3:.2f} | {mean} |")
    lines += ["", "### Block I/O", "", "| kind | requests | MiB | wait ms |", "|---|---:|---:|---:|"]
    for row in report["block"]:
        lines.append(f"| {row['kind']} | {row['count']} | {row['bytes'] / 1048576:.1f} | "
                     f"{row['total_s'] * 1e3:.2f} |")
    if report.get("work"):
        lines += ["", "### Work counters", "",
                  "Stage times exclude the counters' own bookkeeping; a count-only row has no time.", "",
                  "| counter | count | total ms | mean µs |", "|---|---:|---:|---:|"]
        for row in report["work"]:
            mean = f"{row['mean_us']:.3g}" if row["mean_us"] is not None and row["time"] else "-"
            lines.append(f"| {row['name']} | {row['count']} | {row['total_s'] * 1e3:.3f} | {mean} |")
    if report["images_dropped"] or report["names_dropped"]:
        lines += ["", f"Image table dropped {report['images_dropped']} mappings and "
                      f"{report['names_dropped']} names."]
    return "\n".join(lines) + "\n"


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("dump", type=Path)
    parser.add_argument("--kernel", type=Path, required=True)
    parser.add_argument("--elf", action="append", default=[], help="userland ELF or directory")
    parser.add_argument("--guest", action="append", default=[], metavar="GUEST=HOST",
                        help="the host ELF of a guest path uploaded under another name")
    parser.add_argument("--name", help="report heading (default: the dump's file name)")
    parser.add_argument("--out", type=Path)
    parser.add_argument("--json", type=Path)
    args = parser.parse_args(argv)
    dump = parse_dump(args.dump.read_bytes())
    symbolizer = Symbolizer(find_symbolizer())
    guests = dict(item.split("=", 1) for item in args.guest)
    report = analyse(dump, args.kernel, index_elves(args.elf, guests), symbolizer)
    text = render(args.name or args.dump.stem, report)
    if args.out:
        args.out.write_text(text)
    else:
        sys.stdout.write(text)
    if args.json:
        args.json.write_text(json.dumps(report, indent=1) + "\n")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
