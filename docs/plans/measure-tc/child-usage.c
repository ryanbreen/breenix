/* Measurement launcher. The Linux crossover keeps the Breenix ELF files
 * unchanged by translating the interpreter's auxv entry and the thread-start
 * variant of clone. Ordinary compiler syscalls pass through untraced. */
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
#include <linux/filter.h>
#include <linux/seccomp.h>
#include <sys/prctl.h>
#include <sys/ptrace.h>
#include <sys/syscall.h>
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
enum { SP = 31, PC = 32, REGISTER_COUNT = 34, BREENIX_CLONE_THREAD = 0x10000 };
typedef uintptr_t Registers[REGISTER_COUNT];

static void trap_thread_start(void)
{
    /* ARM64 little-endian: args[0]'s low word holds clone's flags. */
    struct sock_filter instructions[] = {
        BPF_STMT(BPF_LD | BPF_W | BPF_ABS, offsetof(struct seccomp_data, nr)),
        BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, SYS_clone, 0, 3),
        BPF_STMT(BPF_LD | BPF_W | BPF_ABS, offsetof(struct seccomp_data, args[0])),
        BPF_JUMP(BPF_JMP | BPF_JSET | BPF_K, BREENIX_CLONE_THREAD, 0, 1),
        BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_TRACE),
        BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_ALLOW),
    };
    struct sock_fprog program = {
        .len = sizeof instructions / sizeof instructions[0],
        .filter = instructions,
    };
    if (prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) < 0 ||
        prctl(PR_SET_SECCOMP, SECCOMP_MODE_FILTER, &program) < 0)
        fail("clone trace filter");
}

static int registers(pid_t pid, int request, Registers regs)
{
    struct iovec state = {regs, sizeof(Registers)};
    return ptrace(request, pid, (void *)NT_PRSTATUS, &state) == 0 &&
        state.iov_len == sizeof(Registers);
}

static int read_word(pid_t pid, uintptr_t address, uintptr_t *out)
{
    errno = 0;
    *out = (uintptr_t)ptrace(PTRACE_PEEKDATA, pid, (void *)address, NULL);
    return errno == 0;
}

static int supply_load_bias(pid_t pid)
{
    Registers regs;
    if (!registers(pid, PTRACE_GETREGSET, regs))
        return 0;

    uintptr_t argc, word;
    const size_t width = sizeof word;
    if (!read_word(pid, regs[SP], &argc) || argc > 65536)
        return 0;
    uintptr_t cursor = regs[SP] + (argc + 2) * width;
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

struct thread_start {
    pid_t tid;
    int started;
    uintptr_t entry;
    uintptr_t argument;
    uintptr_t pending_entry;
    uintptr_t pending_argument;
};

enum { THREADS = 128 };

static struct thread_start *thread_slot(struct thread_start slots[THREADS], pid_t tid)
{
    struct thread_start *free_slot = NULL;
    for (size_t i = 0; i < THREADS; ++i) {
        if (slots[i].tid == tid)
            return &slots[i];
        if (!free_slot && slots[i].tid == 0)
            free_slot = &slots[i];
    }
    if (!free_slot) {
        fputs("measure-tc: too many simultaneous compiler threads\n", stderr);
        exit(125);
    }
    free_slot->tid = tid;
    return free_slot;
}

static void resume(pid_t tid, int sig)
{
    if (ptrace(PTRACE_CONT, tid, NULL, (void *)(intptr_t)sig) < 0 && errno != ESRCH)
        fail("PTRACE_CONT");
}

static void start_thread(struct thread_start *child)
{
    if (child->started != 1 || !child->entry)
        return;
    Registers regs;
    if (!registers(child->tid, PTRACE_GETREGSET, regs))
        fail("get clone child registers");
    regs[0] = child->argument;
    regs[30] = 0;
    regs[PC] = child->entry;
    if (!registers(child->tid, PTRACE_SETREGSET, regs))
        fail("set clone child registers");
    child->started = 2;
    resume(child->tid, 0);
}

static int trace_run(pid_t root, struct rusage *usage, unsigned *translated)
{
    struct thread_start slots[THREADS] = {{0}};
    thread_slot(slots, root)->started = 2;
    if (ptrace(PTRACE_SETOPTIONS, root, NULL,
               (void *)(PTRACE_O_TRACECLONE | PTRACE_O_TRACESECCOMP | PTRACE_O_EXITKILL)) < 0)
        fail("PTRACE_SETOPTIONS");
    if (!supply_load_bias(root)) {
        fputs("measure-tc: cannot supply interpreter load bias\n", stderr);
        exit(125);
    }
    resume(root, 0);

    for (;;) {
        int status;
        struct rusage sample;
        pid_t tid = wait4(-1, &status, __WALL, &sample);
        if (tid < 0 && errno == EINTR)
            continue;
        if (tid < 0)
            fail("wait for compiler trace event");
        struct thread_start *thread = thread_slot(slots, tid);
        if (!WIFSTOPPED(status)) {
            if (tid == root) {
                *usage = sample;
                return status;
            }
            *thread = (struct thread_start){0};
            continue;
        }
        switch ((unsigned)status >> 16) {
        case PTRACE_EVENT_SECCOMP: {
            Registers regs;
            if (!registers(tid, PTRACE_GETREGSET, regs))
                fail("get clone arguments");
            thread->pending_entry = regs[2];
            thread->pending_argument = regs[3];
            /* Linux ARM64 takes parent_tid, tls, child_tid in x2..x4.
             * Breenix takes entry, argument, child_tid, tls in x2..x5. */
            regs[2] = 0;
            regs[3] = regs[5];
            if (!registers(tid, PTRACE_SETREGSET, regs))
                fail("set clone arguments");
            resume(tid, 0);
            break;
        }
        case PTRACE_EVENT_CLONE: {
            unsigned long new_tid;
            if (ptrace(PTRACE_GETEVENTMSG, tid, NULL, &new_tid) < 0)
                fail("PTRACE_GETEVENTMSG");
            if (!thread->pending_entry) {
                fputs("measure-tc: clone without a recorded entry\n", stderr);
                exit(125);
            }
            struct thread_start *child = thread_slot(slots, (pid_t)new_tid);
            child->entry = thread->pending_entry;
            child->argument = thread->pending_argument;
            thread->pending_entry = 0;
            ++*translated;
            start_thread(child);
            resume(tid, 0);
            break;
        }
        default:
            if (WSTOPSIG(status) == SIGSTOP && thread->started == 0) {
                thread->started = 1;
                start_thread(thread);
            } else {
                if (WSTOPSIG(status) == SIGSEGV || WSTOPSIG(status) == SIGBUS) {
                    Registers regs;
                    if (registers(tid, PTRACE_GETREGSET, regs))
                        fprintf(stderr, "measure-tc: compiler signal %d at %#lx after %u thread starts\n",
                                WSTOPSIG(status), (unsigned long)regs[PC], *translated);
                }
                resume(tid, WSTOPSIG(status));
            }
        }
    }
}
#endif

static long long micros(struct timeval value)
{
    return (long long)value.tv_sec * 1000000 + value.tv_usec;
}

static int child_usage(struct rusage *usage)
{
#if defined(__breenix__)
    /* The production kernel exposes getrusage, including in images whose
     * static libc was built without the hosted LLVM exports. */
    register long result __asm__("x0") = RUSAGE_CHILDREN;
    register struct rusage *out __asm__("x1") = usage;
    register long number __asm__("x8") = 165;
    __asm__ volatile("svc #0" : "+r"(result) : "r"(out), "r"(number) : "memory");
    if (result < 0) {
        errno = (int)-result;
        return -1;
    }
    return 0;
#else
    return getrusage(RUSAGE_CHILDREN, usage);
#endif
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
        if (trace) {
            if (ptrace(PTRACE_TRACEME, 0, NULL, NULL) < 0)
                fail("PTRACE_TRACEME");
            trap_thread_start();
        }
#endif
        execv(command[0], command);
        fail("execv");
    }

    int status = wait_for(child);
    struct rusage usage;
    int have_usage = 0;
    unsigned translated = 0;
#if defined(__linux__)
    if (trace && WIFSTOPPED(status) && WSTOPSIG(status) == SIGTRAP) {
        status = trace_run(child, &usage, &translated);
        have_usage = 1;
    }
#endif
    if (echo_usage || log) {
        if (!have_usage && child_usage(&usage) < 0)
            fail("getrusage");
        char line[128];
        int length = snprintf(line, sizeof line, "MEASURE_TC %lld %lld %ld %ld %u\n",
                              micros(usage.ru_utime), micros(usage.ru_stime),
                              usage.ru_minflt, usage.ru_majflt, translated);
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
