// Make one call of a shell fail. FAIL is "set", or the error of a tcgetattr(3)
// that fails, or "ignore" for a tcsetattr(3) that reports success and changes
// nothing. With "taken", another reader gets the first byte of the input just
// before the shell's first read(2). With "late", a byte comes just after the
// deadline. With "taken-late", both happen.
#include <errno.h>
#include <poll.h>
#include <signal.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/time.h>
#include <termios.h>
#include <unistd.h>

static int fails(const char *call)
{
    const char *name = getenv("FAIL");
    return name && !strcmp(name, call);
}

static int get_modes(int fd, struct termios *modes)
{
    static const struct {
        const char *name;
        int number;
    } errors[] = {{"EIO", EIO}, {"ENODEV", ENODEV}, {"ENOTTY", ENOTTY}};
    for (int i = 0; i < 3; i++) {
        if (fails(errors[i].name)) {
            errno = errors[i].number;
            return -1;
        }
    }
    return tcgetattr(fd, modes);
}

static int set_modes(int fd, int action, const struct termios *modes)
{
    if (fails("ignore"))
        return 0;
    if (fails("set")) {
        errno = EIO;
        return -1;
    }
    return tcsetattr(fd, action, modes);
}

static int is_terminal(int fd)
{
    struct termios modes;
    return get_modes(fd, &modes) == 0;
}

// The test lends us the pipe writer on fd 2. Deliver B just after the
// wait expires, before the shell can inspect the clock again.
static int sent;
static void late_byte(void)
{
    if (write(2, "B", 1) != 1)
        abort();
    sent = 1;
}

static int wait_input(struct pollfd *fds, nfds_t n, int ms)
{
    // Breenix procfs reports no POLLIN at EOF.
    if (fails("proc") && n && fds[0].fd == 0) {
        struct stat file;
        if (!fstat(0, &file) && lseek(0, 0, SEEK_CUR) == file.st_size) {
            fds[0].revents = 0;
            return 0;
        }
    }
    int result = poll(fds, n, ms);
    // The time ended, or the shell's alarm came first.
    int expired = result == 0 || (result < 0 && errno == EINTR);
    if (!sent && fails("late") && n && fds[0].fd == 0 && ms > 0 && expired) {
        late_byte();
        // Return real readiness, as when the writer ran before we woke.
        return poll(fds, n, 0);
    }
    return result;
}

// Let the shell's alarm run in the gap between its last look at the clock and
// kernel entry.
static void await_alarm(void)
{
    sigset_t alarm, old;
    struct itimerval timer;
    sigemptyset(&alarm);
    sigaddset(&alarm, SIGALRM);
    if (sigprocmask(SIG_BLOCK, &alarm, &old) || getitimer(ITIMER_REAL, &timer) ||
        !timerisset(&timer.it_value))
        abort();
    sigsuspend(&old);
    sigprocmask(SIG_SETMASK, &old, NULL);
}

static ssize_t read_input(int fd, void *buffer, size_t count)
{
    static int taken;
    struct stat file;
    char byte;
    // Standard input is the only pipe that the shell reads, perhaps through a
    // copy of the descriptor.
    if (fstat(fd, &file) || !S_ISFIFO(file.st_mode))
        return read(fd, buffer, count);
    if (fails("trap")) {
        static int bytes;
        ssize_t n = read(fd, buffer, count);
        if (n == 1 && ++bytes == 2)
            raise(SIGUSR1);
        return n;
    }
    int late = fails("taken-late");
    if ((late || fails("taken")) && !taken++ && read(fd, &byte, 1) != 1)
        abort();
    if ((late || fails("late")) && !sent) {
        await_alarm();
        late_byte();
    }
    return read(fd, buffer, count);
}

// dyld(1): a library of DYLD_INSERT_LIBRARIES replaces the second function of
// each pair with the first, except in its own calls.
__attribute__((used, section("__DATA,__interpose"))) static const struct {
    const void *ours, *theirs;
} pairs[] = {
    {(const void *)get_modes, (const void *)tcgetattr},
    {(const void *)set_modes, (const void *)tcsetattr},
    {(const void *)is_terminal, (const void *)isatty},
    {(const void *)read_input, (const void *)read},
    {(const void *)wait_input, (const void *)poll},
};
