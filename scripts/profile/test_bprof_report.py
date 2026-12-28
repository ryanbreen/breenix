#!/usr/bin/env python3
"""Host test of bprof_report.py's dump parsing and attribution.

It writes a dump in the layout kernel/src/profile.rs documents (`dump_into`) and a
small ELF, then checks the parsed tables, the time split, the user image and
function a sample resolves to, and that a truncated dump is refused.
"""
from pathlib import Path
import struct
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parent))
import bprof_report  # noqa: E402

FREQ = 1_000_000
CPUS = 2
SLOTS = 1024
KINDS = 5
NAME_BYTES = 200


def make_dump(samples, images, names, syscalls, faults, block, cpus, start, stop,
              work=None, futex=None, futex_dropped=0, calls=None):
    """A v2 dump, v3 with `work` counters, v4 with `futex` records or v5 with
    whole-call trace records (`calls`: ts, value, tid, pid, point, cpu, number)."""
    out = bytearray(b"BXPROF1\0")
    if calls is not None and futex is None:
        futex = []
    version = 5 if calls is not None else 4 if futex is not None else 3 if work is not None else 2
    out += struct.pack("<II", version, CPUS)
    out += struct.pack("<QQQQ", FREQ, 4000, start, stop)
    out += struct.pack("<8I", SLOTS, KINDS, 1 << 16, 32, len(images), len(names), NAME_BYTES, 12)
    out += struct.pack("<QQ", 0, 0)
    for cpu in range(CPUS):
        fields = list(cpus[cpu]) + [0] * (12 - len(cpus[cpu]))
        fields[0] = sum(1 for sample in samples if sample[0] == cpu)
        out += struct.pack("<12Q", *fields)
    for number in range(SLOTS):
        out += struct.pack("<QQQQ", *syscalls.get(number, (0, 0, 0, 0)))
    for kind in range(KINDS):
        out += struct.pack("<QQ", *faults.get(kind, (0, 0)))
    for kind in range(3):
        out += struct.pack("<QQQ", *block.get(kind, (0, 0, 0)))
    if version >= 3:
        work = work or []
        out += struct.pack("<II", len(work), 24)
        for name, count, time in work:
            out += name.encode().ljust(24, b"\0") + struct.pack("<QQ", count, time)
    for image in images:
        out += struct.pack("<QQIIQQQQQ", *image)
    for mount, ino, path in names:
        out += struct.pack("<QQII", mount, ino, len(path), 0) + path.ljust(NAME_BYTES, b"\0")
    for cpu in range(CPUS):
        for sample in samples:
            if sample[0] == cpu:
                out += struct.pack("<QQIIII", *sample[1:])
    if futex is not None:
        out += struct.pack("<QQ", len(futex), futex_dropped)
        for event in futex:
            out += struct.pack("<QQQqIIII", *event, 0)
    if calls is not None:
        out += struct.pack("<QQ", len(calls), 0)
        for record in calls:
            out += struct.pack("<QQIIHHI", *record)
    return bytes(out)


ENDED = 1 << 30
KEPT = 1 << 31


def live(ts, pid, start, end, pgoff, mount, ino, prot=5):
    """An image record: the mapping was in place at `ts`."""
    return (ts, ts, pid, prot, start, end, pgoff, mount, ino)


def ended(begin, ts, pid, start, end, pgoff, mount, ino, prot=5):
    """An image record of a change: the mapping was in place at `begin` and gone by
    `ts` (2**64 - 1 when the change had not finished at stop)."""
    return (ts, begin, pid, prot | ENDED, start, end, pgoff, mount, ino)


def make_elf(path, vaddr, offset, functions):
    """An ELF64 with one PT_LOAD (file `offset` at `vaddr`) and `functions`
    [(address, size, name)] in .symtab."""
    strtab = b"\0" + b"".join(name.encode() + b"\0" for _, _, name in functions)
    symtab = bytearray(24)
    at = 1
    for address, size, name in functions:
        symtab += struct.pack("<IBBHQQ", at, 0x12, 0, 1, address, size)
        at += len(name) + 1
    shstrtab = b"\0.text\0.symtab\0.strtab\0.shstrtab\0"
    text = b"\0" * 0x2000
    layout = 64 + 56
    text_off = offset
    symtab_off = text_off + len(text)
    strtab_off = symtab_off + len(symtab)
    shstr_off = strtab_off + len(strtab)
    shoff = (shstr_off + len(shstrtab) + 7) & ~7
    header = bytearray(b"\x7fELF" + bytes([2, 1, 1]) + bytes(9))
    header += struct.pack("<HHIQQQIHHHHHH", 3, 183, 1, 0, 64, shoff, 0, 64, 56, 1, 64, 5, 4)
    phdr = struct.pack("<IIQQQQQQ", 1, 5, text_off, vaddr, vaddr, len(text), len(text), 0x1000)
    body = bytearray(header + phdr)
    body += bytes(text_off - layout)
    body += text + symtab + strtab + shstrtab
    body += bytes(shoff - len(body))
    sections = [
        (0, 0, 0, 0, 0, 0, 0, 0, 0, 0),
        (1, 1, 6, vaddr, text_off, len(text), 0, 0, 16, 0),
        (7, 2, 0, 0, symtab_off, len(symtab), 3, 1, 8, 24),
        (15, 3, 0, 0, strtab_off, len(strtab), 0, 0, 1, 0),
        (23, 3, 0, 0, shstr_off, len(shstrtab), 0, 0, 1, 0),
    ]
    for section in sections:
        body += struct.pack("<IIQQQQIIQQ", *section)
    Path(path).write_bytes(bytes(body))


class ReportTest(unittest.TestCase):
    def test_futex_callers_and_queue_outcomes(self):
        with tempfile.TemporaryDirectory() as temp:
            directory = Path(temp)
            make_elf(directory / "libc.so", 0x200000, 0x1000,
                     [(0x200000, 0x100, "syscall"), (0x200100, 0x100, "mutex_unlock")])
            make_elf(directory / "cargo", 0x400000, 0x1000, [(0x400000, 0x100, "park")])
            images = [live(90, 7, 0x10000, 0x12000, 1, 1, 42),
                      live(90, 7, 0x20000, 0x22000, 1, 1, 43)]
            names = [(1, 42, b"/lib/libc.so"), (1, 43, b"/bin/cargo")]
            # The same caller waits with an already-changed word, queues
            # then times out, and stays queued through stop. The unlock's
            # LR is an unrelated address and only the SVC site is used.
            events = [(80, 0x10004, 0x20008, -11, 7, 128, 2),
                      (81, 0x10004, 0x20008, -110, 7, 256 | 9, 3),
                      (82, 0x10004, 0x20008, 0, 7, 0, 1),
                      (83, 0x10104, 0x20008, 1, 7, 1, 2),
                      (84, 0x10104, 0, 0, 7, 1, 2),
                      (85, 0x10104, 0, -14, 7, 1, 2),
                      (86, 0x10104, 0, 0, 7, 1, 0)]
            data = make_dump([], images, names, {98: (8, 5, 0, 0)}, {}, {}, [[], []], 70, 90,
                             futex=events, futex_dropped=1)
            report = bprof_report.analyse(bprof_report.parse_dump(data),
                                          elves=bprof_report.index_elves([directory]),
                                          symbolizer=bprof_report.Symbolizer(None))
            self.assertEqual(report["futex"], {"kept": 7, "dropped": 1, "callers": [
                {"image": "/lib/libc.so", "caller": "mutex_unlock", "count": 4,
                 "ops": {"WAKE": {"contended": 1, "uncontended": 1, "other": 1, "pending": 1}}},
                {"image": "/bin/cargo", "caller": "park", "count": 3,
                 "ops": {"WAIT": {"uncontended": 1, "contended": 1},
                         "WAIT_BITSET": {"contended": 1}}},
            ]})
            self.assertEqual(report["elves"].keys(), {"/lib/libc.so", "/bin/cargo"})
            with self.assertRaises(bprof_report.DumpError):
                bprof_report.parse_dump(data[:-1])

    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.dir = Path(self.temp.name)
        # tool: text at file offset 0x1000, linked at 0x400000.
        make_elf(self.dir / "tool", 0x400000, 0x1000,
                 [(0x400000, 0x100, "tool_main"), (0x400100, 0x200, "tool_loop")])
        start, stop = 1_000_000, 3_000_000  # two seconds
        # pid 7 maps tool's page 1 (file offset 0x1000) at 0x10000; snapshot at its exit.
        images = [live(2_900_000, 7, 0x10000, 0x12000, 1, 1, 42)]
        names = [(1, 42, b"/usr/bin/tool")]
        ctx_read = (1 << 16) | 63
        ctx_fault = (2 << 16) | 0
        samples = [
            # cpu, pc, ts, pid, tid, ctx, flags
            (0, 0x10150, 1_500_000, 7, 9, 0, 0),           # user, tool_loop
            (0, 0x10150, 1_600_000, 7, 9, 0, 0),           # user, tool_loop
            (0, 0x10010, 1_700_000, 7, 9, 0, 0),           # user, tool_main
            (1, 0xffff0000_00001000, 1_800_000, 7, 9, ctx_read, 1),   # read
            (1, 0xffff0000_00002000, 1_900_000, 7, 9, ctx_fault, 1),  # anon fault
            (1, 0xffff0000_00003000, 2_000_000, 0, 2, 0, 3),          # kthread
            (1, 0x99999, 2_950_000, 8, 10, 0, 0),          # user, pid with no image
            (0, 0x10154, 1_750_000, 7, 9, ctx_read, 4),    # masked return from read
        ]
        cpus = [
            # samples, dropped, idle_samples, ticks, irq_time, idle_time, csw, irqs
            (0, 0, 10, 100, 100_000, 400_000, 5, 50),
            (0, 0, 20, 100, 100_000, 400_000, 7, 60),
        ]
        # The profiled kernel: one function at each EL1 sample's PC.
        self.kernel = self.dir / "kernel-aarch64"
        make_elf(self.kernel, 0xffff0000_00001000, 0x1000,
                 [(0xffff0000_00001000, 0x100, "sys_read"),
                  (0xffff0000_00002000, 0x100, "anon_fault"),
                  (0xffff0000_00003000, 0x100, "kthread_loop")])
        syscalls = {63: (10, 10, 50_000, 9_000), 93: (1, 0, 0, 0)}
        faults = {0: (4, 8_000), 3: (2, 2_000)}
        block = {0: (3, 12288, 30_000)}
        self.dump_args = (samples, images, names, syscalls, faults, block, cpus, start, stop)
        self.dump_bytes = make_dump(*self.dump_args)
        self.names = {63: "read", 93: "exit"}

    def tearDown(self):
        self.temp.cleanup()

    def test_parse_and_attribute(self):
        dump = bprof_report.parse_dump(self.dump_bytes)
        self.assertEqual(len(dump["samples"]), 8)
        self.assertEqual(dump["names"][(1, 42)], "/usr/bin/tool")
        self.assertEqual(dump["syscalls"][63]["count"], 10)
        self.assertEqual(dump["faults"][3]["count"], 2)

        symbolizer = bprof_report.Symbolizer(tool=None)
        elves = bprof_report.index_elves([self.dir])
        report = bprof_report.analyse(dump, kernel=self.kernel, elves=elves, symbolizer=symbolizer,
                                      names=self.names)
        # 2 s on 2 CPUs; idle 0.8 s and IRQs 0.2 s; 3 s busy shared by 8 samples.
        # The masked-return sample is read's kernel time, not user time.
        self.assertAlmostEqual(report["cpu_s"], 4.0)
        groups = bprof_report.time_split_groups(report["split"])
        self.assertAlmostEqual(groups["idle"], 0.8)
        self.assertAlmostEqual(groups["interrupts"], 0.2)
        self.assertAlmostEqual(groups["user"], 3.0 * 4 / 8)
        self.assertAlmostEqual(report["split"]["kernel-syscall read"], 3.0 * 2 / 8)
        self.assertAlmostEqual(report["split"]["kernel-fault anonymous zero-fill"], 3.0 / 8)
        self.assertAlmostEqual(groups["kernel-thread"], 3.0 / 8)
        self.assertEqual(report["masked_samples"], 1)
        self.assertIn((bprof_report.MASKED, 1), report["kernel_functions"])
        for function in ("sys_read", "anon_fault", "kthread_loop"):
            self.assertIn((function, 1), report["kernel_functions"])
        functions = {(image, name): count for image, name, count in report["user_functions"]}
        self.assertEqual(functions[("/usr/bin/tool", "tool_loop")], 2)
        self.assertEqual(functions[("/usr/bin/tool", "tool_main")], 1)
        self.assertEqual(functions[("[pid 8, no image]", "0x99999")], 1)
        read = next(row for row in report["syscalls"] if row["number"] == 63)
        self.assertAlmostEqual(read["mean_us"], 5000.0)
        self.assertEqual(read["samples"], 2)
        self.assertEqual(report["dropped"], 0)
        self.assertEqual(report["context_switches"], 12)
        text = bprof_report.render("case", report)
        self.assertIn("| read | 63 | 10 | 10 |", text)
        self.assertNotIn("partial", text)

    def test_version_3_work_counters(self):
        dump = bprof_report.parse_dump(self.dump_bytes)
        self.assertEqual(dump["work"], [])
        work = [("cow.copy", 4, FREQ // 1000), ("cow.from-file-cache", 3, 0)]
        dump = bprof_report.parse_dump(make_dump(*self.dump_args, work=work))
        self.assertEqual(dump["work"], [{"name": "cow.copy", "count": 4, "time": FREQ // 1000},
                                        {"name": "cow.from-file-cache", "count": 3, "time": 0}])
        self.assertEqual(len(dump["samples"]), 8)
        report = bprof_report.analyse(dump, kernel=self.kernel, elves=bprof_report.index_elves([self.dir]),
                                      symbolizer=bprof_report.Symbolizer(tool=None), names=self.names)
        text = bprof_report.render("case", report)
        self.assertIn("| cow.copy | 4 | 1.000 | 250 |", text)
        self.assertIn("| cow.from-file-cache | 3 | 0.000 | - |", text)

    def test_a_program_without_names_says_how_to_build_it_with_them(self):
        def text():
            return bprof_report.render("case", bprof_report.analyse(
                bprof_report.parse_dump(self.dump_bytes), kernel=self.kernel, names=self.names,
                elves=bprof_report.index_elves([self.dir]), symbolizer=bprof_report.Symbolizer(tool=None)))
        self.assertNotIn("no function names", text())
        make_elf(self.dir / "tool", 0x400000, 0x1000, [])
        self.assertIn("These ELFs have no function names: tool. Build them again with "
                      "`BREENIX_USERSPACE_RUSTFLAGS=-Cstrip=none ", text())

    def test_truncated_dump_refused(self):
        with self.assertRaises(bprof_report.DumpError):
            bprof_report.parse_dump(self.dump_bytes[:-5])
        with self.assertRaises(bprof_report.DumpError):
            bprof_report.parse_dump(b"NOTPROF!" + self.dump_bytes[8:])

    def test_full_ring_leaves_the_unsampled_part_unattributed(self):
        # CPU 0 was busy for the whole 2 s window. Its ring kept 4 kernel samples
        # (read) and dropped the next 12, so only a quarter of its busy time is
        # known to be read's; the rest must not be extrapolated from those 4.
        ctx_read = (1 << 16) | 63
        samples = [(0, 0xffff0000_00001000, 1_000_100 + n, 7, 9, ctx_read, 1) for n in range(4)]
        cpus = [(0, 12, 0, 16, 0, 0, 0, 0), (0, 0, 0, 0, 0, 0, 0, 0)]
        dump = bprof_report.parse_dump(make_dump(samples, [], [], {}, {}, {}, cpus,
                                                 1_000_000, 3_000_000))
        report = bprof_report.analyse(dump, names=self.names)
        groups = bprof_report.time_split_groups(report["split"])
        self.assertAlmostEqual(report["cpu_s"], 2.0)
        self.assertAlmostEqual(report["split"]["kernel-syscall read"], 2.0 * 4 / 16)
        self.assertAlmostEqual(groups["unattributed"], 2.0 * 12 / 16)
        self.assertIn("partial", bprof_report.render("case", report))

    def test_image_is_the_mapping_live_at_the_sample(self):
        # A library pid 7 unmapped at 2.0 s, and tool, recorded at its exit at 2.9 s.
        # A sample in tool at 1.5 s belongs to tool, though the library's record
        # is the first after it; a sample after the last record has no image.
        images = [ended(1_990_000, 2_000_000, 7, 0x20000, 0x21000, 0, 1, 50),
                  live(2_900_000, 7, 0x10000, 0x12000, 1, 1, 42)]
        names = [(1, 42, b"/usr/bin/tool"), (1, 50, b"/usr/lib/libx.so")]
        samples = [(0, 0x10150, 1_500_000, 7, 9, 0, 0), (0, 0x10010, 2_950_000, 7, 9, 0, 0)]
        cpus = [(0, 0, 0, 2, 0, 0, 0, 0), (0, 0, 0, 0, 0, 0, 0, 0)]
        dump = bprof_report.parse_dump(make_dump(samples, images, names, {}, {}, {}, cpus,
                                                 1_000_000, 3_000_000))
        report = bprof_report.analyse(dump, elves=bprof_report.index_elves([self.dir]),
                                      symbolizer=bprof_report.Symbolizer(tool=None), names=self.names)
        functions = {(image, name): count for image, name, count in report["user_functions"]}
        self.assertEqual(functions.get(("/usr/bin/tool", "tool_loop")), 1)
        self.assertEqual(functions.get(("[pid 7, no image]", "0x10010")), 1)

    def user_functions(self, images, samples):
        names = [(1, 42, b"/usr/bin/tool"), (1, 50, b"/usr/lib/libx.so"), (1, 60, b"/usr/lib/liby.so")]
        cpus = [(0, 0, 0, len(samples), 0, 0, 0, 0), (0, 0, 0, 0, 0, 0, 0, 0)]
        dump = bprof_report.parse_dump(make_dump(samples, images, names, {}, {}, {}, cpus,
                                                 1_000_000, 3_000_000))
        report = bprof_report.analyse(dump, elves=bprof_report.index_elves([self.dir]),
                                      symbolizer=bprof_report.Symbolizer(tool=None), names=self.names)
        return {(image, name): count for image, name, count in report["user_functions"]}

    def test_a_sample_while_its_mapping_is_replaced_is_not_guessed(self):
        # Review of #3397: a munmap or fixed mmap replaced tool's text at 0x10000
        # with libx between 1.9 s (the read before the change) and 2.1 s (the read
        # after it). A sample at 2.0 s may be either, and is reported as such; one
        # at 1.5 s is tool's and one at 2.5 s is libx's, recorded at stop. A change
        # that left liby in place (KEPT) is no evidence about the address.
        images = [ended(1_900_000, 2_100_000, 7, 0x10000, 0x12000, 1, 1, 42),
                  ended(1_550_000, 1_580_000, 7, 0x10000, 0x12000, 0, 1, 60, prot=5 | KEPT),
                  live(2_900_000, 7, 0x10000, 0x12000, 0, 1, 50)]
        samples = [(0, 0x10150, 1_500_000, 7, 9, 0, 0), (0, 0x10150, 2_000_000, 7, 9, 0, 0),
                   (0, 0x10150, 2_500_000, 7, 9, 0, 0)]
        functions = self.user_functions(images, samples)
        self.assertEqual(functions.get(("/usr/bin/tool", "tool_loop")), 1)
        self.assertEqual(functions.get(("[pid 7, mapping changing]", "0x10150")), 1)
        self.assertEqual(functions.get(("/usr/lib/libx.so", "+0x150")), 1)
        self.assertEqual(sum(functions.values()), 3)

    def test_the_mapping_in_place_is_the_first_one_seen_after_the_sample(self):
        # Two threads' changes at one address: tool's removal ran from 2.0 s to
        # 2.6 s, and libx, mapped there after it, was removed from 2.2 s to 2.4 s.
        # At 1.5 s tool was in place: tool was seen at 2.0 s, and libx was not
        # seen before 2.2 s, though libx's record ends first.
        images = [ended(2_000_000, 2_600_000, 7, 0x10000, 0x12000, 1, 1, 42),
                  ended(2_200_000, 2_400_000, 7, 0x10000, 0x12000, 0, 1, 50)]
        samples = [(0, 0x10150, 1_500_000, 7, 9, 0, 0)]
        functions = self.user_functions(images, samples)
        self.assertEqual(functions, {("/usr/bin/tool", "tool_loop"): 1})

    def test_elves_are_found_by_guest_path(self):
        # Two different host ELFs share the name "tool": a guest "/usr/bin/tool" is
        # left unresolved rather than matched to either. The rig names the -Oz
        # bbench, uploaded as bbench-oz, by its guest path.
        other = self.dir / "other"
        other.mkdir()
        make_elf(other / "tool", 0x400000, 0x1000, [(0x400100, 0x200, "other_loop")])
        variant = self.dir / "oz"
        variant.mkdir()
        make_elf(variant / "bbench", 0x400000, 0x1000, [(0x400100, 0x200, "bench_loop")])
        guest_oz = "/etc/breenix/test-ssh/home/bbench/bin/bbench-oz"
        images = [live(2_900_000, 7, 0x10000, 0x12000, 1, 1, 42),
                  live(2_900_000, 8, 0x30000, 0x32000, 1, 1, 60)]
        names = [(1, 42, b"/usr/bin/tool"), (1, 60, guest_oz.encode())]
        samples = [(0, 0x10150, 1_500_000, 7, 9, 0, 0), (1, 0x30150, 1_500_000, 8, 10, 0, 0)]
        cpus = [(0, 0, 0, 1, 0, 0, 0, 0), (0, 0, 0, 1, 0, 0, 0, 0)]
        dump = bprof_report.parse_dump(make_dump(samples, images, names, {}, {}, {}, cpus,
                                                 1_000_000, 3_000_000))
        elves = bprof_report.index_elves([self.dir, other], guests={guest_oz: variant / "bbench"})
        report = bprof_report.analyse(dump, elves=elves, symbolizer=bprof_report.Symbolizer(tool=None),
                                      names=self.names)
        functions = {(image, name): count for image, name, count in report["user_functions"]}
        self.assertEqual(functions.get((guest_oz, "bench_loop")), 1)
        self.assertEqual(functions.get(("/usr/bin/tool", "+0x150")), 1)
        self.assertNotIn(("/usr/bin/tool", "tool_loop"), functions)
        self.assertNotIn(("/usr/bin/tool", "other_loop"), functions)

    def test_profile_syscall_name_comes_from_the_kernel_source(self):
        tree = self.dir / "tree/kernel/src"
        (tree / "syscall").mkdir(parents=True)
        (tree / "syscall/mod.rs").write_text(
            '    #[cfg(target_arch = "aarch64")]\n    pub fn from_u64(value: u64) -> Option<Self> {\n'
            "        match value {\n            63 => Some(Self::Read),\n            _ => None,\n"
            "        }\n    }\n")
        names = bprof_report.syscall_names(tree / "syscall/mod.rs")
        self.assertEqual(names.get(63), "read")
        self.assertNotIn(520, names, "a kernel without the profiler names syscall 520")
        (tree / "profile").mkdir()
        (tree / "profile/mod.rs").write_text("pub const SYSCALL: u64 = 520;\n")
        self.assertEqual(bprof_report.syscall_names(tree / "syscall/mod.rs").get(520), "profile")
        self.assertEqual(bprof_report.syscall_names().get(520), "profile")


if __name__ == "__main__":
    unittest.main()
