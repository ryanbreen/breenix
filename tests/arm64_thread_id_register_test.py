"""M2 round 2 (DEV-178(1)): on ARM64 the kernel writes each thread's ID into
TPIDRRO_EL0, which EL0 can read and cannot write, so libc's thread cache can
tell its owner from a raw clone that shares the owner's thread pointer.

The register writes are system-register instructions inside the scheduler's
dispatch functions, which cannot run on the host, so this check reads the
kernel source:

- one helper writes TPIDRRO_EL0, in the same instruction sequence that writes
  TPIDR_EL0, the thread pointer of the thread being put on the CPU, and no
  other code in the kernel writes either register, but for `write_tls`, which
  sets the running thread's own thread pointer. A thread therefore keeps
  the ID installed with it until another thread is installed: a signal
  delivery or a signal return returns to the same thread and changes
  neither register;
- each place that puts a thread on a CPU passes that thread's ID with its
  thread pointer: the thread's `own_number()`, which gettid returns, where
  the dispatch holds the thread, and the `thread_number` of the thread's
  ret-dispatch record where it holds that. These are a context switch's two
  restores, a first entry to user mode (a new thread from clone or fork, or a
  program's first thread), and the ret-based dispatch on the IRQ and inline
  schedule paths;
- an exec by a thread that did not begin its process gives it the process's
  ID, and writes that beside the thread pointer the thread has.
"""
from pathlib import Path
import re
import unittest

ROOT = Path(__file__).resolve().parents[1]
KERNEL = ROOT / 'kernel/src'
CONTEXT_SWITCH = 'kernel/src/arch_impl/aarch64/context_switch.rs'
HELPER = 'fn install_thread_registers('
# Sets the running thread's own pointer; the next switch stores it with the thread.
OWN_POINTER = ('kernel/src/arch_impl/aarch64/context.rs', 'pub fn write_tls(')
# Functions that put a thread on a CPU, and the arguments each must pass.
FROM_THREAD = ('thread.context.tpidr_el0', 'thread.own_number()')
FROM_DISPATCH_RECORD = ('tpidr_el0', 'thread_number')
INSTALLERS = {
    'fn restore_kernel_context_inline(': FROM_THREAD,
    'fn restore_userspace_context_inline(': FROM_THREAD,
    'fn setup_first_entry_inline(': FROM_THREAD,
    'pub extern "C" fn check_need_resched_and_switch_arm64(': FROM_DISPATCH_RECORD,
    'extern "C" fn inline_schedule_trampoline(': FROM_DISPATCH_RECORD,
}
RENUMBER = 'pub(crate) fn renumber_current_thread('
WRITE = re.compile(r'\bmsr\s+(tpidr_el0|tpidrro_el0)\b', re.I)


def code_only(text):
    return re.sub(r'//[^\n]*', '', text)


def item(source, signature):
    """The item that starts at `signature`, through its closing brace at the
    signature's indentation; None when the tree has no such item."""
    if signature not in source:
        return None
    start = source.index(signature)
    line_start = source.rindex('\n', 0, start) + 1
    indent = source[line_start:start]
    indent = indent[:len(indent) - len(indent.lstrip())]
    end = '\n' + indent + '}'
    return source[start:source.index(end, start) + len(end)]


def kernel_sources():
    for path in sorted(KERNEL.rglob('*')):
        if path.is_file() and path.suffix in ('.rs', '.S', '.s', '.asm'):
            yield path, path.read_text(errors='replace')


class ThreadIdRegister(unittest.TestCase):
    def setUp(self):
        self.context_switch = code_only((ROOT / CONTEXT_SWITCH).read_text())

    def test_one_helper_writes_the_thread_pointer_and_the_thread_id_together(self):
        helper = item(self.context_switch, HELPER)
        self.assertIsNotNone(helper, f'{CONTEXT_SWITCH} has no {HELPER.strip("(")}')
        self.assertRegex(helper, r'\(\s*tpidr_el0:\s*u64,\s*thread_id:\s*u64,?\s*\)')
        writes = [m.group(1).lower() for m in WRITE.finditer(helper)]
        self.assertEqual(writes, ['tpidr_el0', 'tpidrro_el0'], helper)
        self.assertRegex(helper, r'"msr tpidr_el0, \{tls\}"')
        self.assertRegex(helper, r'"msr tpidrro_el0, \{id\}"')
        self.assertRegex(helper, r'\btls\s*=\s*in\(reg\)\s*tpidr_el0\b')
        self.assertRegex(helper, r'\bid\s*=\s*in\(reg\)\s*thread_id\b')

    def test_no_other_kernel_code_writes_either_register(self):
        helper = item(self.context_switch, HELPER) or ''
        stray = []
        for path, text in kernel_sources():
            text = code_only(text)
            if path == ROOT / CONTEXT_SWITCH:
                text = text.replace(helper, '')
            if path == ROOT / OWN_POINTER[0]:
                text = text.replace(item(text, OWN_POINTER[1]) or '', '')
            for match in WRITE.finditer(text):
                line = text.count('\n', 0, match.start()) + 1
                stray.append(f'{path.relative_to(ROOT)}:{line}: {match.group(0)}')
        self.assertEqual(stray, [], 'writes outside install_thread_registers')

    def test_each_dispatch_installs_the_id_of_the_thread_it_installs(self):
        for signature, (tls, thread_id) in INSTALLERS.items():
            with self.subTest(function=signature):
                body = item(self.context_switch, signature)
                self.assertIsNotNone(body, f'{signature} is missing from {CONTEXT_SWITCH}')
                calls = re.findall(r'install_thread_registers\(\s*([^,()]+(?:\(\))?)\s*,'
                                   r'\s*([^,()]+(?:\(\))?)\s*,?\s*\)', body)
                self.assertTrue(calls, f'{signature} installs no thread registers')
                for call in calls:
                    self.assertEqual(tuple(part.strip() for part in call), (tls, thread_id))
                if thread_id == 'thread_number':
                    # Both come from the record looked up for new_id.
                    self.assertRegex(body, r'inline_ret_dispatch_info_if_ready\(\s*sched,\s*new_id\s*\)')
                    self.assertRegex(body, r'RetDispatchInfo\s*\{[^}]*\btpidr_el0,\s*thread_number,[^}]*\}\)'
                                           r'\s*=\s*ret_dispatch_info')
        record = item(self.context_switch, 'fn take_inline_ret_dispatch_info(')
        self.assertRegex(record, r'\bthread_number:\s*thread\.own_number\(\),')

    def test_an_exec_that_renumbers_its_thread_writes_the_new_id(self):
        renumber = item(self.context_switch, RENUMBER)
        self.assertRegex(renumber, r'install_thread_registers\(read_tpidr_el0\(\), number\);')
        scheduler = code_only((KERNEL / 'task/scheduler.rs').read_text())
        adopt = item(scheduler, 'pub fn adopt_exec_owner(')
        # A dispatch in between installs the row's number, so that comes first.
        self.assertLess(adopt.index('thread.owner_pid = Some(pid)'), adopt.index('renumber_current_thread(super::thread::current_number().unwrap_or(pid))'))

    def test_every_call_names_one_thread(self):
        """A call outside the listed dispatch functions must also pass a
        thread's own pointer and ID. The pattern that finds those calls must
        find the listed dispatches' calls too, so a tree with no calls, or a
        pattern that misses them, fails rather than passing with nothing to
        inspect."""
        helper = item(self.context_switch, HELPER) or ''
        everywhere = self.context_switch.replace(helper, '')
        text = everywhere
        for signature in (*INSTALLERS, RENUMBER):
            text = text.replace(item(self.context_switch, signature) or '', '')
        for path, source in kernel_sources():
            if path != ROOT / CONTEXT_SWITCH:
                text += code_only(source)
        call = re.compile(r'install_thread_registers\(([^;]*)\);')
        self.assertGreaterEqual(len(call.findall(everywhere)), len(INSTALLERS),
                                'the call pattern finds fewer calls than there are dispatches')
        for call in call.findall(text):
            parts = tuple(part.strip() for part in call.split(','))
            self.assertRegex(parts[0], r'^(\w+)\.context\.tpidr_el0$', call)
            owner = parts[0].split('.', 1)[0]
            self.assertEqual(parts[1], f'{owner}.own_number()', call)


if __name__ == '__main__':
    unittest.main()
