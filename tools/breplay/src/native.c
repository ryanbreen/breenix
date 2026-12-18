// macOS only. Use the SDK compiler's public POSIX types and symbolic
// constants in place of copying or guessing native layouts in Rust.
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdlib.h>
#include <sys/sysctl.h>
#include <sys/ioctl.h>
#include <sys/resource.h>
#include <sys/wait.h>
#include <sys/stat.h>
#include <termios.h>
#include <unistd.h>
#include <util.h>

int invalid_name(int error) { return error == EILSEQ; }

// getpriority(2) may return a valid -1. See priority_from_the_launcher.
int inherited_priority(int *value) {
    errno = 0;
    *value = getpriority(PRIO_PROCESS, 0);
    return *value == -1 && errno != 0 ? -1 : 0;
}

// getrlimit(2), setrlimit(2). Never raise a stricter inherited limit.
static int cap(int resource, rlim_t value) {
    struct rlimit pair;
    if (getrlimit(resource, &pair) < 0) return -1;
    if (pair.rlim_cur > value) pair.rlim_cur = value;
    if (pair.rlim_max > value) pair.rlim_max = value;
    return setrlimit(resource, &pair);
}

static int processes(int selector, int id, struct kinfo_proc **list) {
    int mib[] = {CTL_KERN, KERN_PROC, selector, id};
    size_t bytes = 0;
    if (sysctl(mib, 4, NULL, &bytes, NULL, 0) < 0) return -1;
    if (!bytes) return 0;
    *list = malloc(bytes);
    if (!*list) return -1;
    if (sysctl(mib, 4, *list, &bytes, NULL, 0) < 0) {
        int saved = errno;
        free(*list);
        errno = saved;
        return -1;
    }
    return (int)(bytes / sizeof(struct kinfo_proc));
}

// macOS setrlimit(2) counts the user's processes across sessions for
// RLIMIT_NPROC. Allow 256 slots above the sysctl(3) KERN_PROC_UID sample
// for the case and concurrent spawns in other sessions (DEV-464(2)(a)).
int process_limit(void) {
    struct kinfo_proc *list = NULL;
    int count = processes(KERN_PROC_UID, (int)getuid(), &list);
    if (count < 0) return -1;
    free(list);
    return count + 256;
}

int prepare_child(int controlling, int limit, unsigned long long memory) {
    if (setsid() < 0 || cap(RLIMIT_CPU, 2) < 0 ||
        cap(RLIMIT_FSIZE, 16 << 20) < 0 || cap(RLIMIT_NPROC, limit) < 0)
        return -1;
    // Some macOS hosts reject RLIMIT_AS with EINVAL.
    if (cap(RLIMIT_AS, memory) < 0 && errno != EINVAL) return -1;
    return controlling ? ioctl(STDOUT_FILENO, TIOCSCTTY, 0) : 0;
}

int make_nonblocking(int fd) {
    int flags = fcntl(fd, F_GETFL);
    return flags < 0 ? -1 : fcntl(fd, F_SETFL, flags | O_NONBLOCK);
}

// sysctl(3): 1 if no member can run again, 0 if one can, and -1 on error.
// ps(1) describes P_WEXIT as "working on exiting". Such a process runs no
// more of its program and cannot fork, but it is not a zombie yet.
int group_exited(int pid) {
    struct kinfo_proc *list = NULL;
    int count = processes(KERN_PROC_PGRP, pid, &list);
    if (count < 0) return -1;
    int exited = 1;
    for (int i = 0; i < count; ++i) {
        const struct extern_proc *p = &list[i].kp_proc;
        if (p->p_stat != SZOMB && !(p->p_flag & P_WEXIT)) exited = 0;
    }
    free(list);
    return exited;
}

// Darwin kill(2) returns EPERM when a group has no member left to signal:
// each is a zombie or exiting (zombie_group_cleanup, exiting_group_cleanup),
// or the last was reaped and the group is not released yet. In a probe for
// #4054 the two timed empty groups lasted 2 and 7 ms under fork load.
// A live member would have received the signal, so EPERM with one present
// is still an error.
int terminate_group(int pid) {
    if (kill(-pid, SIGKILL) == 0 || errno == ESRCH) return 0;
    if (errno != EPERM) return -1;
    int exited = group_exited(pid);
    if (exited < 0) return -2;
    if (exited) return 0;
    errno = EPERM;
    return -1;
}

// waitid(2): leave a zombie in the group for zombie_group_cleanup.
int observe_exit(int pid) {
    siginfo_t info;
    return waitid(P_PID, pid, &info, WEXITED | WNOWAIT);
}

// openpty(3), termios(4), and tty(4). Wire order and values come from
// btest/terminal.rs initial() and the Breenix stty settings format.
static const int slots[] = {VINTR, VQUIT, VERASE, VKILL, VEOF, VTIME, VMIN,
    -1, VSTART, VSTOP, VSUSP, VEOL, VREPRINT, VDISCARD, VWERASE, VLNEXT, VEOL2};
static const unsigned char initial[] = {3,28,127,21,4,0,1,0,17,19,26,0,18,15,23,22,0};

int terminal_pair(int *master, int *slave, int raw) {
    struct winsize size = {.ws_row=24, .ws_col=80};
    struct termios t = {0};
    if (cfsetspeed(&t, B38400) < 0) return -1;
    t.c_iflag = ICRNL | IXON;
    t.c_oflag = OPOST | ONLCR;
    t.c_cflag = CS8 | CREAD;
    t.c_lflag = ISIG | ICANON | ECHO | ECHOE | ECHOK | ECHOCTL | ECHOKE | IEXTEN;
    for (int i=0; i<NCCS; i++) t.c_cc[i] = _POSIX_VDISABLE;
    for (size_t i=0; i<sizeof initial; i++) {
        if (slots[i] >= 0) t.c_cc[slots[i]] = i == 11 || i == 16 ? _POSIX_VDISABLE : initial[i];
    }
    if (raw) cfmakeraw(&t);
    if (openpty(master, slave, NULL, &t, &size) < 0) return -1;
    if (fcntl(*master, F_SETFD, FD_CLOEXEC) < 0 || fcntl(*slave, F_SETFD, FD_CLOEXEC) < 0) {
        close(*master);
        close(*slave);
        return -1;
    }
    return 0;
}

int resize_pty(int fd, unsigned short rows, unsigned short cols) {
    struct winsize w = {.ws_row=rows, .ws_col=cols};
    return ioctl(fd, TIOCSWINSZ, &w);
}

// Translate measured attributes, including changes made by the command.
// Reject attributes without a representation in this subset.
#define MAP(field, flag, value) ((t.field & (flag)) ? (value) : 0)
int settings(int fd, unsigned *v) {
    struct termios t;
    struct winsize w;
    if (tcgetattr(fd, &t) < 0 || ioctl(fd, TIOCGWINSZ, &w) < 0) return -1;
    if (t.c_cflag & ~(CSIZE|CREAD|CLOCAL|HUPCL|CSTOPB|PARENB|PARODD) ||
        t.c_iflag & ~(IGNBRK|BRKINT|IGNPAR|PARMRK|INPCK|ISTRIP|INLCR|IGNCR|ICRNL|IXON|IXANY|IXOFF|IMAXBEL|IUTF8) ||
        t.c_oflag & ~(OPOST|ONLCR|OCRNL|ONOCR|ONLRET|OXTABS|TABDLY|CRDLY) ||
        t.c_lflag & ~(ISIG|ICANON|ECHO|ECHOE|ECHOK|ECHONL|NOFLSH|TOSTOP|ECHOCTL|ECHOPRT|ECHOKE|IEXTEN)) {
        goto unsupported;
    }
    // termios(4), stty(1), and cfgetospeed(3). replay_native_settings
    // checks these fields against stty on fresh PTYs. The destination
    // values are the bu-sys Linux terminal_flags and baud_rates records.
    unsigned speed, size, tabs, cr;
    if (cfgetispeed(&t) != cfgetospeed(&t)) goto unsupported;
    switch (cfgetospeed(&t)) {
        case B0: speed = 0; break;
        case B9600: speed = 13; break;
        case B38400: speed = 15; break;
        default: goto unsupported;
    }
    switch (t.c_cflag & CSIZE) {
        case CS5: size = 0; break;
        case CS6: size = 0x10; break;
        case CS7: size = 0x20; break;
        case CS8: size = 0x30; break;
        default: goto unsupported;
    }
    // Expansion is separate from delay. A mixture has no wire value.
    switch (t.c_oflag & (OXTABS|TABDLY)) {
        case 0: tabs = 0; break;
        case TAB1: tabs = 0x800; break;
        case TAB2: tabs = 0x1000; break;
        case OXTABS: tabs = 0x1800; break;
        default: goto unsupported;
    }
    switch (t.c_oflag & CRDLY) {
        case CR0: cr = 0; break;
        case CR1: cr = 0x200; break;
        case CR2: cr = 0x400; break;
        case CR3: cr = 0x600; break;
        default: goto unsupported;
    }
    v[0]=w.ws_row;
    v[1]=w.ws_col;
    v[2]=MAP(c_iflag,IGNBRK,1)|MAP(c_iflag,BRKINT,2)|MAP(c_iflag,IGNPAR,4)|
        MAP(c_iflag,PARMRK,8)|MAP(c_iflag,INPCK,16)|MAP(c_iflag,ISTRIP,32)|
        MAP(c_iflag,INLCR,64)|MAP(c_iflag,IGNCR,128)|MAP(c_iflag,ICRNL,256)|
        MAP(c_iflag,IXON,1024)|MAP(c_iflag,IXANY,2048)|MAP(c_iflag,IXOFF,4096)|
        MAP(c_iflag,IMAXBEL,8192)|MAP(c_iflag,IUTF8,16384);
    v[3]=tabs|cr|MAP(c_oflag,OPOST,1)|MAP(c_oflag,ONLCR,4)|MAP(c_oflag,OCRNL,8)|
        MAP(c_oflag,ONOCR,16)|MAP(c_oflag,ONLRET,32);
    v[4]=size|speed|MAP(c_cflag,CREAD,128)|MAP(c_cflag,CSTOPB,64)|MAP(c_cflag,PARENB,256)|
        MAP(c_cflag,PARODD,512)|MAP(c_cflag,HUPCL,1024)|MAP(c_cflag,CLOCAL,2048);
    v[5]=MAP(c_lflag,ISIG,1)|MAP(c_lflag,ICANON,2)|MAP(c_lflag,ECHO,8)|
        MAP(c_lflag,ECHOE,16)|MAP(c_lflag,ECHOK,32)|MAP(c_lflag,ECHONL,64)|
        MAP(c_lflag,NOFLSH,128)|MAP(c_lflag,TOSTOP,256)|MAP(c_lflag,ECHOCTL,512)|
        MAP(c_lflag,ECHOPRT,1024)|MAP(c_lflag,ECHOKE,2048)|MAP(c_lflag,IEXTEN,32768);
    for (size_t i=0; i<sizeof initial; i++) {
        unsigned c=slots[i]<0 ? 0 : t.c_cc[slots[i]];
        v[i+7] = (i!=5 && i!=6 && c==_POSIX_VDISABLE) ? 0 : c;
    }
    return 0;
unsupported:
    errno = ENOTSUP;
    return -2; // Unrepresentable state, distinct from a failed read.
}
