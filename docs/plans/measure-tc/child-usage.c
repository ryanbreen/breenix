/* Measurement launcher. With --start-breenix on Linux, supply the single
 * private auxv entry expected by the unchanged Breenix interpreter. Detach
 * at the exec stop, before the interpreter or compiler runs. */
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/resource.h>
#include <sys/wait.h>
#include <unistd.h>

#if defined(__linux__)
#include <elf.h>
#include <sys/ptrace.h>
#include <sys/uio.h>
#endif

static void fail(const char *what)
{
    perror(what);
    exit(125);
}

static int wait_for(pid_t pid)
{
    int status;
    pid_t result;
    do {
        result = waitpid(pid, &status, 0);
    } while (result < 0 && errno == EINTR);
    if (result != pid)
        fail("waitpid");
    return status;
}

#if defined(__linux__)
static int read_word(pid_t pid, uintptr_t address, uintptr_t *out)
{
    errno = 0;
    *out = (uintptr_t)ptrace(PTRACE_PEEKDATA, pid, (void *)address, NULL);
    return errno == 0;
}

static int supply_load_bias(pid_t pid)
{
    /* AArch64 NT_PRSTATUS: x0..x30, sp, pc, pstate. */
    uintptr_t regs[34];
    struct iovec state = {regs, sizeof regs};
    if (ptrace(PTRACE_GETREGSET, pid, (void *)NT_PRSTATUS, &state) < 0 ||
        state.iov_len != sizeof regs)
        return 0;

    uintptr_t argc, word;
    const size_t width = sizeof word;
    if (!read_word(pid, regs[31], &argc) || argc > 65536)
        return 0;
    uintptr_t cursor = regs[31] + (argc + 2) * width;
    do {
        if (!read_word(pid, cursor, &word))
            return 0;
        cursor += width;
    } while (word != 0);

    uintptr_t slot = 0, phdr = 0, count = 0, stride = 0;
    for (;;) {
        uintptr_t tag, value;
        if (!read_word(pid, cursor, &tag) ||
            !read_word(pid, cursor + width, &value))
            return 0;
        switch (tag) {
        case AT_NULL: goto walk_headers;
        case AT_PHDR: phdr = value; break;
        case AT_PHNUM: count = value; break;
        case AT_PHENT: stride = value; break;
        /* Breenix's libc and interpreter do not use the Linux vDSO. */
        case AT_SYSINFO_EHDR: slot = cursor; break;
        }
        cursor += 2 * width;
    }

walk_headers:
    if (!slot || !phdr || !count || count > 128 || stride != sizeof(Elf64_Phdr))
        return 0;
    for (uintptr_t i = 0; i < count; ++i) {
        uintptr_t header = phdr + i * stride;
        uintptr_t type, vaddr;
        if (!read_word(pid, header, &type))
            return 0;
        if ((uint32_t)type != PT_PHDR)
            continue;
        if (!read_word(pid, header + offsetof(Elf64_Phdr, p_vaddr), &vaddr))
            return 0;
        return ptrace(PTRACE_POKEDATA, pid, (void *)slot, (void *)0x60000000) == 0 &&
            ptrace(PTRACE_POKEDATA, pid, (void *)(slot + width), (void *)(phdr - vaddr)) == 0;
    }
    return 0;
}
#endif

static long long micros(struct timeval value)
{
    return (long long)value.tv_sec * 1000000 + value.tv_usec;
}

int main(int argc, char **argv)
{
    if (argc == 2 && strcmp(argv[1], "--page-size") == 0) {
        long page = sysconf(_SC_PAGESIZE);
        if (page < 0)
            fail("sysconf");
        printf("%ld\n", page);
        return 0;
    }
    int echo_usage = argc > 1 && strcmp(argv[1], "--usage") == 0;
    int explicit_trace = argc > 1 && strcmp(argv[1], "--start-breenix") == 0;
    if (argc < 2 || ((echo_usage || explicit_trace) && argc < 3))
        return 125;
    int wrapper = !echo_usage && !explicit_trace;
    char **command = argv + (wrapper ? 1 : 2);
    int trace = explicit_trace || (wrapper && getenv("MEASURE_TC_TRACE"));
    const char *log = NULL;
    if (wrapper) {
        for (char **arg = command + 1; *arg; ++arg) {
            if (strcmp(*arg, "--emit") == 0 || strncmp(*arg, "--emit=", 7) == 0) {
                log = getenv("MEASURE_TC_RUSTC_LOG");
                break;
            }
        }
    }
#if !defined(__linux__)
    if (trace)
        return 125;
#endif

    pid_t child = fork();
    if (child < 0)
        fail("fork");
    if (child == 0) {
#if defined(__linux__)
        if (trace && ptrace(PTRACE_TRACEME, 0, NULL, NULL) < 0)
            fail("PTRACE_TRACEME");
#endif
        execv(command[0], command);
        fail("execv");
    }

    int status = wait_for(child);
#if defined(__linux__)
    if (trace && WIFSTOPPED(status) && WSTOPSIG(status) == SIGTRAP) {
        if (!supply_load_bias(child) || ptrace(PTRACE_DETACH, child, NULL, NULL) < 0) {
            fputs("measure-tc: cannot supply interpreter load bias
", stderr);
            kill(child, SIGKILL);
            wait_for(child);
            return 125;
        }
        status = wait_for(child);
    }
#endif
    if (echo_usage || log) {
        struct rusage usage;
        if (getrusage(RUSAGE_CHILDREN, &usage) < 0)
            fail("getrusage");
        char line[128];
        int length = snprintf(line, sizeof line, "MEASURE_TC %lld %lld %ld %ld\n",
                              micros(usage.ru_utime), micros(usage.ru_stime),
                              usage.ru_minflt, usage.ru_majflt);
        if (length < 0 || (size_t)length >= sizeof line)
            return 125;
        int fd = STDERR_FILENO;
        if (log) {
            fd = open(log, O_WRONLY | O_APPEND | O_CREAT, 0600);
            if (fd < 0)
                fail("open rustc usage log");
        }
        if (write(fd, line, (size_t)length) != length)
            fail("write usage");
        if (log && close(fd) != 0)
            fail("close rustc usage log");
    }
    if (WIFEXITED(status))
        return WEXITSTATUS(status);
    if (WIFSIGNALED(status))
        return 128 + WTERMSIG(status);
    return 125;
}
