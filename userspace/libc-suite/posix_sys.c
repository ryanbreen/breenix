/*
 * libc suite, posix-sys category: processes, descriptors, files, regular expressions,
 * <ctype.h>, <libgen.h>, broken-down time, and the padding of %f fields, as POSIX.1-2024
 * and ISO C specify them. Each case
 * works in the scratch directory the suite runs it in.
 */
#define _POSIX_C_SOURCE 202405L
#define _DEFAULT_SOURCE
#include "case.h"

#include <ctype.h>
#include <errno.h>
#include <fcntl.h>
#include <libgen.h>
#include <poll.h>
#include <pthread.h>
#include <regex.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/select.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

/* The installed name of this program, found through PATH by pipe-fork-exec. */
#define SELF "libc-posix-sys_test"

/* Read until end of file into buf (NUL-terminated); the length or -1. */
static long read_all(int fd, char *buf, size_t cap) {
    size_t n = 0;
    for (;;) {
        if (n + 1 >= cap)
            return -1;
        ssize_t got = read(fd, buf + n, cap - 1 - n);
        if (got < 0) {
            if (errno == EINTR)
                continue;
            return -1;
        }
        if (got == 0)
            break;
        n += (size_t)got;
    }
    buf[n] = 0;
    return (long)n;
}

static const char *pipe_fork_exec(void) {
    char *const argv[] = { SELF, "libgen-paths", "1", NULL };
    CHECK(setenv("PATH", "/nonexistent-libc-dir", 1) == 0, "setenv(PATH) failed");
    errno = 0;
    EXPECT_RET_ERRNO("execvp of a name on no PATH directory", execvp("no-such-program-libc", argv), -1, ENOENT);
    int p[2];
    CHECK(pipe(p) == 0, "could not make a pipe");
    pid_t pid = fork();
    CHECK(pid >= 0, "fork failed");
    if (pid == 0) {
        close(p[0]);
        if (dup2(p[1], 1) != 1)
            _exit(3);
        close(p[1]);
        if (setenv("PATH", "/nonexistent-libc-dir:/usr/libexec/breenix", 1) != 0)
            _exit(4);
        execvp(SELF, argv);
        _exit(127);
    }
    close(p[1]);
    char buf[64];
    long n = read_all(p[0], buf, sizeof buf);
    close(p[0]);
    int status;
    EXPECT_INT("waitpid of the exec'd child", waitpid(pid, &status, 0), pid);
    CHECK(WIFEXITED(status), "the exec'd child did not exit normally");
    EXPECT_INT("exit status of the exec'd child (127: execvp failed)", WEXITSTATUS(status), 0);
    CHECK(n >= 0, "reading the pipe failed");
    EXPECT_STR("what the exec'd program wrote through the pipe", buf, "PASS\n");
    return PASS;
}

static const char *wait_status(void) {
    int status;
    pid_t pid = fork();
    CHECK(pid >= 0, "fork failed");
    if (pid == 0)
        _exit(3);
    EXPECT_INT("waitpid", waitpid(pid, &status, 0), pid);
    CHECK(WIFEXITED(status) && !WIFSIGNALED(status), "_exit(3) did not report a normal exit");
    EXPECT_INT("WEXITSTATUS after _exit(3)", WEXITSTATUS(status), 3);

    pid = fork();
    CHECK(pid >= 0, "fork failed");
    if (pid == 0) {
        kill(getpid(), SIGKILL);
        _exit(0);
    }
    EXPECT_INT("waitpid", waitpid(pid, &status, 0), pid);
    CHECK(WIFSIGNALED(status) && !WIFEXITED(status), "a child killed by SIGKILL did not report a signal");
    EXPECT_INT("WTERMSIG after SIGKILL", WTERMSIG(status), SIGKILL);

    int p[2];
    CHECK(pipe(p) == 0, "could not make a pipe");
    pid = fork();
    CHECK(pid >= 0, "fork failed");
    if (pid == 0) {
        char c;
        close(p[1]);
        _exit(read(p[0], &c, 1) == 0 ? 5 : 6);
    }
    close(p[0]);
    EXPECT_INT("waitpid WNOHANG of a running child", waitpid(pid, &status, WNOHANG), 0);
    close(p[1]);
    EXPECT_INT("waitpid", waitpid(pid, &status, 0), pid);
    CHECK(WIFEXITED(status), "the reading child did not exit normally");
    EXPECT_INT("exit status of the child that read end of file (6: it read data)", WEXITSTATUS(status), 5);
    errno = 0;
    EXPECT_RET_ERRNO("waitpid with no children left", waitpid(-1, &status, 0), -1, ECHILD);
    return PASS;
}

static const char *open_append_trunc(void) {
    char buf[32];
    int fd = open("f", O_WRONLY | O_CREAT | O_TRUNC, 0644);
    CHECK(fd >= 0, "open O_CREAT|O_TRUNC failed");
    EXPECT_INT("write", write(fd, "x\n", 2), 2);
    close(fd);
    fd = open("f", O_WRONLY | O_APPEND);
    CHECK(fd >= 0, "open O_APPEND failed");
    EXPECT_INT("lseek to the start", lseek(fd, 0, SEEK_SET), 0);
    EXPECT_INT("write", write(fd, "y\n", 2), 2);
    close(fd);
    EXPECT_INT("file length", h_read_file("f", buf, sizeof buf), 4);
    EXPECT_STR("contents after an O_APPEND write following lseek to 0", buf, "x\ny\n");
    errno = 0;
    EXPECT_RET_ERRNO("open O_CREAT|O_EXCL of an existing file", open("f", O_WRONLY | O_CREAT | O_EXCL, 0644), -1, EEXIST);
    fd = open("f", O_WRONLY | O_TRUNC);
    CHECK(fd >= 0, "open O_TRUNC failed");
    struct stat st;
    CHECK(fstat(fd, &st) == 0, "fstat failed");
    close(fd);
    EXPECT_INT("st_size after O_TRUNC", st.st_size, 0);
    return PASS;
}

static const char *dup2_stdin(void) {
    char buf[16];
    CHECK(h_put_file("in", "in\n") == 0, "could not create the file");
    int fd = open("in", O_RDONLY);
    CHECK(fd > 2, "open failed");
    CHECK(fcntl(fd, F_SETFD, FD_CLOEXEC) == 0, "fcntl F_SETFD failed");
    int saved = dup(0);
    CHECK(saved >= 0, "dup(0) failed");
    EXPECT_INT("dup2 onto descriptor 0", dup2(fd, 0), 0);
    EXPECT_INT("FD_CLOEXEC of the descriptor dup2 made", fcntl(0, F_GETFD) & FD_CLOEXEC, 0);
    EXPECT_INT("FD_CLOEXEC of the original descriptor", fcntl(fd, F_GETFD) & FD_CLOEXEC, FD_CLOEXEC);
    long n = read_all(0, buf, sizeof buf);
    dup2(saved, 0);
    close(saved);
    EXPECT_INT("bytes read through descriptor 0", n, 3);
    EXPECT_STR("read through descriptor 0", buf, "in\n");
    EXPECT_INT("dup2 of a descriptor onto itself", dup2(fd, fd), fd);
    close(fd);
    errno = 0;
    EXPECT_RET_ERRNO("dup2 of a closed descriptor", dup2(fd, 0), -1, EBADF);
    return PASS;
}

static unsigned char pattern(size_t i) {
    return (unsigned char)((i * 7u + (i >> 8)) & 0xff);
}

static const char *read_write_copy(void) {
    enum { SIZE = 70001 };
    static unsigned char out[SIZE], in[SIZE + 1];
    for (size_t i = 0; i < SIZE; i++)
        out[i] = pattern(i);
    int fd = open("a", O_WRONLY | O_CREAT | O_TRUNC, 0644);
    CHECK(fd >= 0, "open a failed");
    for (size_t off = 0; off < SIZE; off += 10000) {
        size_t len = SIZE - off < 10000 ? SIZE - off : 10000;
        EXPECT_INT("write of a 10000-byte piece", write(fd, out + off, len), len);
    }
    close(fd);
    int src = open("a", O_RDONLY), dst = open("b", O_WRONLY | O_CREAT | O_TRUNC, 0644);
    CHECK(src >= 0 && dst >= 0, "open for the copy failed");
    unsigned char buf[4096];
    ssize_t got;
    while ((got = read(src, buf, sizeof buf)) > 0)
        EXPECT_INT("write of the copied block", write(dst, buf, (size_t)got), got);
    EXPECT_INT("read at end of file", got, 0);
    close(src);
    close(dst);
    fd = open("b", O_RDONLY);
    CHECK(fd >= 0, "open b failed");
    size_t n = 0;
    while ((got = read(fd, in + n, SIZE + 1 - n)) > 0)
        n += (size_t)got;
    struct stat st;
    CHECK(fstat(fd, &st) == 0, "fstat failed");
    close(fd);
    EXPECT_INT("bytes in the copy", n, SIZE);
    EXPECT_INT("st_size of the copy", st.st_size, SIZE);
    for (size_t i = 0; i < SIZE; i++)
        if (in[i] != out[i])
            return fail_uint("first differing byte offset", i, SIZE);
    return PASS;
}

static const char *stat_mode_size(void) {
    struct stat st;
    umask(022);
    int fd = open("f", O_WRONLY | O_CREAT | O_TRUNC, 0666);
    CHECK(fd >= 0, "open failed");
    EXPECT_INT("write", write(fd, "hello", 5), 5);
    close(fd);
    CHECK(stat("f", &st) == 0, "stat f failed");
    CHECK(S_ISREG(st.st_mode), "S_ISREG of a regular file");
    EXPECT_INT("permission bits of a 0666 file under umask 022", st.st_mode & 07777, 0644);
    EXPECT_INT("st_size", st.st_size, 5);
    EXPECT_INT("st_nlink", st.st_nlink, 1);
    CHECK(mkdir("d", 0777) == 0, "mkdir failed");
    CHECK(stat("d", &st) == 0, "stat d failed");
    CHECK(S_ISDIR(st.st_mode), "S_ISDIR of a directory");
    EXPECT_INT("permission bits of a 0777 directory under umask 022", st.st_mode & 07777, 0755);
    CHECK(link("f", "g") == 0, "link failed");
    CHECK(stat("f", &st) == 0, "stat f failed");
    EXPECT_INT("st_nlink after link", st.st_nlink, 2);
    CHECK(symlink("f", "l") == 0, "symlink failed");
    CHECK(lstat("l", &st) == 0, "lstat failed");
    CHECK(S_ISLNK(st.st_mode), "lstat of a symbolic link does not report S_ISLNK");
    EXPECT_INT("lstat st_size of a link to \"f\"", st.st_size, 1);
    CHECK(stat("l", &st) == 0, "stat through the link failed");
    CHECK(S_ISREG(st.st_mode), "stat through a symbolic link does not follow it");
    EXPECT_INT("st_size through the link", st.st_size, 5);
    return PASS;
}

static const char *rename_replaces(void) {
    char buf[16];
    CHECK(h_put_file("a", "new\n") == 0 && h_put_file("b", "old\n") == 0, "could not create the files");
    EXPECT_INT("rename over an existing file", rename("a", "b"), 0);
    EXPECT_INT("length of the target", h_read_file("b", buf, sizeof buf), 4);
    EXPECT_STR("target after rename", buf, "new\n");
    errno = 0;
    EXPECT_RET_ERRNO("open of the old name", open("a", O_RDONLY), -1, ENOENT);
    EXPECT_INT("rename of a file onto itself", rename("b", "b"), 0);
    EXPECT_INT("length after renaming onto itself", h_read_file("b", buf, sizeof buf), 4);
    errno = 0;
    EXPECT_RET_ERRNO("rename of a missing file", rename("missing", "c"), -1, ENOENT);
    CHECK(mkdir("d", 0755) == 0 && mkdir("e", 0755) == 0 && h_put_file("e/x", "x") == 0, "could not make the directories");
    errno = 0;
    int r = rename("d", "e");
    int e = errno;
    CHECK(r == -1, "rename of a directory onto a non-empty directory succeeded");
    if (e != ENOTEMPTY && e != EEXIST)
        return fail_errno("rename onto a non-empty directory", e, ENOTEMPTY);
    EXPECT_INT("rename of a directory onto a missing name", rename("d", "f"), 0);
    struct stat st;
    CHECK(stat("f", &st) == 0 && S_ISDIR(st.st_mode), "the renamed directory is not at its new name");
    return PASS;
}

/* rename changes a file's name, not the file: the new name has the same file and bytes. */
static const char *rename_absent_target(void) {
    char buf[32];
    struct stat before, after;
    CHECK(h_put_file("src", "kept contents\n") == 0, "could not create the file");
    CHECK(stat("src", &before) == 0, "stat of the source failed");
    errno = 0;
    EXPECT_RET_ERRNO("stat of the absent destination", stat("dst", &after), -1, ENOENT);
    EXPECT_INT("rename to an absent destination", rename("src", "dst"), 0);
    EXPECT_INT("length at the new name", h_read_file("dst", buf, sizeof buf), 14);
    EXPECT_STR("contents at the new name", buf, "kept contents\n");
    CHECK(stat("dst", &after) == 0 && S_ISREG(after.st_mode), "the new name is not a regular file");
    CHECK(after.st_ino == before.st_ino && after.st_dev == before.st_dev,
          "the new name is another file than the one renamed");
    EXPECT_INT("link count at the new name", after.st_nlink, 1);
    errno = 0;
    EXPECT_RET_ERRNO("open of the old name", open("src", O_RDONLY), -1, ENOENT);
    return PASS;
}

/* Field width, precision and the 0 flag of the f conversion (ISO C 7.23.6.1). */
static const char *printf_float_pad(void) {
    static const struct {
        const char *format;
        double value;
        const char *text;
    } cases[] = {
        { "%05.1f", 3.14159, "003.1" },
        { "%5.2f", 3.14159, " 3.14" },
        { "%05.1f", -3.14159, "-03.1" },
        { "%-6.2f|", 3.14159, "3.14  |" },
        { "%05.1f", 123.456, "123.5" },
    };
    char buf[64];
    FILE *f = fopen("out", "w");
    CHECK(f != NULL, "fopen for writing failed");
    for (size_t i = 0; i < sizeof cases / sizeof cases[0]; i++) {
        int n = snprintf(buf, sizeof buf, cases[i].format, cases[i].value);
        EXPECT_INT("snprintf length", n, h_strlen(cases[i].text));
        EXPECT_STR("snprintf", buf, cases[i].text);
        CHECK(fprintf(f, cases[i].format, cases[i].value) == n, "fprintf wrote another length");
        CHECK(fputc('\n', f) == '\n', "fputc failed");
    }
    CHECK(fclose(f) == 0, "fclose failed");
    EXPECT_INT("length of what fprintf wrote", h_read_file("out", buf, sizeof buf), 32);
    EXPECT_STR("what fprintf wrote", buf, "003.1\n 3.14\n-03.1\n3.14  |\n123.5\n");
    return PASS;
}

static const char *unlink_rmdir(void) {
    char buf[8];
    CHECK(h_put_file("a", "keep") == 0, "could not create the file");
    int fd = open("a", O_RDONLY);
    CHECK(fd >= 0, "open failed");
    EXPECT_INT("unlink of an open file", unlink("a"), 0);
    errno = 0;
    EXPECT_RET_ERRNO("open after unlink", open("a", O_RDONLY), -1, ENOENT);
    EXPECT_INT("read through the descriptor after unlink", read(fd, buf, sizeof buf), 4);
    EXPECT_MEM("bytes read after unlink", buf, "keep", 4);
    close(fd);
    errno = 0;
    EXPECT_RET_ERRNO("unlink of a missing file", unlink("a"), -1, ENOENT);
    CHECK(mkdir("d", 0755) == 0 && h_put_file("d/x", "x") == 0, "could not make the directory");
    errno = 0;
    int r = rmdir("d");
    int e = errno;
    CHECK(r == -1, "rmdir of a non-empty directory succeeded");
    if (e != ENOTEMPTY && e != EEXIST)
        return fail_errno("rmdir of a non-empty directory", e, ENOTEMPTY);
    EXPECT_INT("unlink d/x", unlink("d/x"), 0);
    EXPECT_INT("rmdir of the emptied directory", rmdir("d"), 0);
    errno = 0;
    EXPECT_RET_ERRNO("rmdir of the removed directory", rmdir("d"), -1, ENOENT);
    return PASS;
}

/* The calls beside stat and sync that take a flag, a descriptor, or an ID refuse a bad one. */
static const char *refusals(void) {
    struct stat st;
    int p[2], fd = open("f", O_RDWR | O_CREAT, 0600);
    CHECK(fd >= 0 && pipe(p) == 0, "could not open a file and a pipe");
    EXPECT_INT("fstatat with AT_EMPTY_PATH", fstatat(fd, "", &st, AT_EMPTY_PATH), 0);
    errno = 0;
    EXPECT_RET_ERRNO("fstatat with an unknown flag", fstatat(AT_FDCWD, "f", &st, 0x40000000), -1, EINVAL);
    EXPECT_INT("syncfs of a file", syncfs(fd), 0);
    EXPECT_INT("syncfs of a pipe", syncfs(p[0]), 0);
    close(fd);
    errno = 0;
    EXPECT_RET_ERRNO("syncfs of a closed descriptor", syncfs(fd), -1, EBADF);
    errno = 0;
    EXPECT_RET_ERRNO("seteuid of -1", seteuid((uid_t)-1), -1, EINVAL);
    errno = 0;
    EXPECT_RET_ERRNO("setegid of -1", setegid((gid_t)-1), -1, EINVAL);
    EXPECT_INT("seteuid of the effective user", seteuid(geteuid()), 0);
    return PASS;
}

static const char *mkdir_errors(void) {
    struct stat st;
    EXPECT_INT("mkdir x", mkdir("x", 0755), 0);
    EXPECT_INT("mkdir x/y", mkdir("x/y", 0755), 0);
    EXPECT_INT("mkdir x/y/z", mkdir("x/y/z", 0755), 0);
    CHECK(stat("x/y/z", &st) == 0 && S_ISDIR(st.st_mode), "x/y/z is not a directory");
    errno = 0;
    EXPECT_RET_ERRNO("mkdir of an existing directory", mkdir("x", 0755), -1, EEXIST);
    errno = 0;
    EXPECT_RET_ERRNO("mkdir under a missing parent", mkdir("m/n", 0755), -1, ENOENT);
    CHECK(h_put_file("f", "x") == 0, "could not create the file");
    errno = 0;
    EXPECT_RET_ERRNO("mkdir of an existing file's name", mkdir("f", 0755), -1, EEXIST);
    errno = 0;
    EXPECT_RET_ERRNO("mkdir under a regular file", mkdir("f/z", 0755), -1, ENOTDIR);
    return PASS;
}

static const char *mkstemp_unique(void) {
    char first[] = "tmpXXXXXX", second[] = "tmpXXXXXX", bad[] = "tmpXXXXX";
    int a = mkstemp(first);
    CHECK(a >= 0, "mkstemp failed");
    int b = mkstemp(second);
    CHECK(b >= 0, "the second mkstemp failed");
    CHECK(first[0] == 't' && first[1] == 'm' && first[2] == 'p', "mkstemp changed the template's prefix");
    CHECK(!h_streq(first + 3, "XXXXXX") && !h_streq(second + 3, "XXXXXX"), "mkstemp left the template's XXXXXX in place");
    CHECK(h_strlen(first) == 9 && h_strlen(second) == 9, "mkstemp changed the template's length");
    CHECK(!h_streq(first, second), "two mkstemp calls returned the same name");
    struct stat st;
    CHECK(stat(first, &st) == 0, "the name mkstemp returned does not exist");
    CHECK(S_ISREG(st.st_mode), "mkstemp did not create a regular file");
    EXPECT_INT("mkstemp file permission bits", st.st_mode & 0777, 0600);
    EXPECT_INT("write to the mkstemp descriptor", write(a, "t", 1), 1);
    CHECK(fstat(a, &st) == 0, "fstat failed");
    EXPECT_INT("size after writing to the descriptor", st.st_size, 1);
    close(a);
    close(b);
    errno = 0;
    EXPECT_RET_ERRNO("mkstemp of a template with five X", mkstemp(bad), -1, EINVAL);
    return PASS;
}

static const char *fchmod_futimens(void) {
    struct stat st;
    int fd = open("f", O_WRONLY | O_CREAT | O_TRUNC, 0600);
    CHECK(fd >= 0, "open failed");
    EXPECT_INT("fchmod 0640", fchmod(fd, 0640), 0);
    CHECK(stat("f", &st) == 0, "stat failed");
    EXPECT_INT("permission bits after fchmod", st.st_mode & 07777, 0640);
    EXPECT_INT("chmod 0604", chmod("f", 0604), 0);
    CHECK(fstat(fd, &st) == 0, "fstat failed");
    EXPECT_INT("permission bits after chmod", st.st_mode & 07777, 0604);
    struct timespec times[2] = { { 1000000000, 0 }, { 1234567890, 0 } };
    EXPECT_INT("futimens", futimens(fd, times), 0);
    CHECK(stat("f", &st) == 0, "stat failed");
    EXPECT_INT("st_atime after futimens", st.st_atim.tv_sec, 1000000000);
    EXPECT_INT("st_mtime after futimens", st.st_mtim.tv_sec, 1234567890);
    struct timespec omit[2] = { { 0, UTIME_OMIT }, { 1500000000, 0 } };
    EXPECT_INT("utimensat with UTIME_OMIT for the access time", utimensat(AT_FDCWD, "f", omit, 0), 0);
    CHECK(stat("f", &st) == 0, "stat failed");
    EXPECT_INT("st_atime kept by UTIME_OMIT", st.st_atim.tv_sec, 1000000000);
    EXPECT_INT("st_mtime after utimensat", st.st_mtim.tv_sec, 1500000000);
    time_t before = time(NULL);
    EXPECT_INT("utimensat with NULL times", utimensat(AT_FDCWD, "f", NULL, 0), 0);
    CHECK(stat("f", &st) == 0, "stat failed");
    CHECK(st.st_mtim.tv_sec >= before, "utimensat(NULL) did not set the modification time to now");
    close(fd);
    return PASS;
}

static const char *regex_bre(void) {
    regex_t re;
    regmatch_t m[3];
    EXPECT_INT("regcomp of a BRE with a subexpression", regcomp(&re, "\\(ab*\\)c", 0), 0);
    EXPECT_INT("re_nsub", re.re_nsub, 1);
    EXPECT_INT("regexec", regexec(&re, "xabbbc y", 3, m, 0), 0);
    EXPECT_INT("match start", m[0].rm_so, 1);
    EXPECT_INT("match end", m[0].rm_eo, 6);
    EXPECT_INT("subexpression start", m[1].rm_so, 1);
    EXPECT_INT("subexpression end", m[1].rm_eo, 5);
    EXPECT_INT("unused subexpression start", m[2].rm_so, -1);
    EXPECT_INT("regexec of a non-matching string", regexec(&re, "zzz", 0, NULL, 0), REG_NOMATCH);
    regfree(&re);
    EXPECT_INT("regcomp of a BRE with +", regcomp(&re, "a+b", REG_NOSUB), 0);
    EXPECT_INT("BRE + matches itself", regexec(&re, "xa+b", 0, NULL, 0), 0);
    EXPECT_INT("BRE + is not a repetition", regexec(&re, "aab", 0, NULL, 0), REG_NOMATCH);
    regfree(&re);
    EXPECT_INT("regcomp of a back-reference", regcomp(&re, "^\\(a*\\)b\\1$", REG_NOSUB), 0);
    EXPECT_INT("back-reference matches", regexec(&re, "aabaa", 0, NULL, 0), 0);
    EXPECT_INT("back-reference mismatch", regexec(&re, "aaba", 0, NULL, 0), REG_NOMATCH);
    regfree(&re);
    EXPECT_INT("regcomp REG_ICASE", regcomp(&re, "^hello", REG_ICASE | REG_NOSUB), 0);
    EXPECT_INT("REG_ICASE match", regexec(&re, "HeLLo world", 0, NULL, 0), 0);
    regfree(&re);
    EXPECT_INT("regcomp of an anchored BRE", regcomp(&re, "^foo", REG_NOSUB), 0);
    EXPECT_INT("REG_NOTBOL keeps ^ from matching", regexec(&re, "foo", 0, NULL, REG_NOTBOL), REG_NOMATCH);
    regfree(&re);
    return PASS;
}

static const char *regex_ere(void) {
    regex_t re;
    regmatch_t m[2];
    EXPECT_INT("regcomp a+b", regcomp(&re, "a+b", REG_EXTENDED), 0);
    EXPECT_INT("regexec a+b", regexec(&re, "xaab", 1, m, 0), 0);
    EXPECT_INT("leftmost match start", m[0].rm_so, 1);
    EXPECT_INT("leftmost match end", m[0].rm_eo, 4);
    EXPECT_INT("a+b against b", regexec(&re, "b", 0, NULL, 0), REG_NOMATCH);
    regfree(&re);
    EXPECT_INT("regcomp of an alternation", regcomp(&re, "^(x|yz)+$", REG_EXTENDED), 0);
    EXPECT_INT("alternation repeated", regexec(&re, "xyzx", 2, m, 0), 0);
    EXPECT_INT("last iteration start", m[1].rm_so, 3);
    EXPECT_INT("last iteration end", m[1].rm_eo, 4);
    EXPECT_INT("alternation mismatch", regexec(&re, "xy", 0, NULL, 0), REG_NOMATCH);
    regfree(&re);
    EXPECT_INT("regcomp of an interval", regcomp(&re, "^[[:digit:]]{2,3}$", REG_EXTENDED | REG_NOSUB), 0);
    EXPECT_INT("two digits", regexec(&re, "42", 0, NULL, 0), 0);
    EXPECT_INT("four digits", regexec(&re, "4242", 0, NULL, 0), REG_NOMATCH);
    EXPECT_INT("one digit", regexec(&re, "4", 0, NULL, 0), REG_NOMATCH);
    regfree(&re);
    EXPECT_INT("regcomp of the longest alternative", regcomp(&re, "a|ab|abc", REG_EXTENDED), 0);
    EXPECT_INT("regexec", regexec(&re, "abcd", 1, m, 0), 0);
    EXPECT_INT("leftmost-longest match end", m[0].rm_eo, 3);
    regfree(&re);
    int err = regcomp(&re, "a(", REG_EXTENDED);
    CHECK(err != 0, "regcomp of an unmatched ( succeeded");
    /* regerror returns the size the whole message needs and stores as much as fits, terminated. */
    char text[128], small[4];
    size_t need = regerror(err, &re, text, sizeof text);
    CHECK(need > 1, "regerror returned no message size");
    EXPECT_INT("regerror message length", (long)h_strlen(text), (long)((need < sizeof text ? need : sizeof text) - 1));
    EXPECT_INT("regerror size with a small buffer", (long)regerror(err, &re, small, sizeof small), (long)need);
    EXPECT_INT("regerror truncated length", (long)h_strlen(small), (long)((need < sizeof small ? need : sizeof small) - 1));
    return PASS;
}

static const char *ctype_c_locale(void) {
    for (int c = 0; c < 256; c++) {
        int space = c == ' ' || (c >= '\t' && c <= '\r');
        int upper = c >= 'A' && c <= 'Z', lower = c >= 'a' && c <= 'z', digit = c >= '0' && c <= '9';
        int xdigit = digit || (c >= 'A' && c <= 'F') || (c >= 'a' && c <= 'f');
        int print = c >= 0x20 && c < 0x7f, cntrl = c < 0x20 || c == 0x7f;
        int punct = print && c != ' ' && !upper && !lower && !digit;
        if (!!isspace(c) != space) return fail_int("isspace of byte", c, space);
        if (!!isupper(c) != upper) return fail_int("isupper of byte", c, upper);
        if (!!islower(c) != lower) return fail_int("islower of byte", c, lower);
        if (!!isalpha(c) != (upper || lower)) return fail_int("isalpha of byte", c, upper || lower);
        if (!!isdigit(c) != digit) return fail_int("isdigit of byte", c, digit);
        if (!!isxdigit(c) != xdigit) return fail_int("isxdigit of byte", c, xdigit);
        if (!!isalnum(c) != (upper || lower || digit)) return fail_int("isalnum of byte", c, upper || lower || digit);
        if (!!isprint(c) != print) return fail_int("isprint of byte", c, print);
        if (!!isgraph(c) != (print && c != ' ')) return fail_int("isgraph of byte", c, print && c != ' ');
        if (!!iscntrl(c) != cntrl) return fail_int("iscntrl of byte", c, cntrl);
        if (!!ispunct(c) != punct) return fail_int("ispunct of byte", c, punct);
        if (!!isblank(c) != (c == ' ' || c == '\t')) return fail_int("isblank of byte", c, c == ' ' || c == '\t');
        if (toupper(c) != (lower ? c - 32 : c)) return fail_int("toupper of byte", c, lower ? c - 32 : c);
        if (tolower(c) != (upper ? c + 32 : c)) return fail_int("tolower of byte", c, upper ? c + 32 : c);
    }
    CHECK(!isspace(EOF) && !isupper(EOF) && !islower(EOF) && !isalpha(EOF) && !isdigit(EOF) &&
          !isxdigit(EOF) && !isalnum(EOF) && !isprint(EOF) && !isgraph(EOF) && !iscntrl(EOF) &&
          !ispunct(EOF) && !isblank(EOF), "a class holds EOF");
    EXPECT_INT("toupper(EOF)", toupper(EOF), EOF);
    EXPECT_INT("tolower(EOF)", tolower(EOF), EOF);
    return PASS;
}

static const char *libgen_paths(void) {
    static const char *const cases[][3] = {
        /* path, basename, dirname */
        { "/usr/lib", "lib", "/usr" },
        { "/usr/", "usr", "/" },
        { "usr", "usr", "." },
        { "/", "/", "/" },
        { "///", "/", "/" },
        { "a/b//", "b", "a" },
        { "", ".", "." },
        { "..", "..", "." },
        { "/a/b/c.txt", "c.txt", "/a/b" },
    };
    for (size_t i = 0; i < sizeof cases / sizeof cases[0]; i++) {
        char a[32], b[32];
        size_t n = h_strlen(cases[i][0]);
        for (size_t j = 0; j <= n; j++)
            a[j] = b[j] = cases[i][0][j];
        EXPECT_STR(cases[i][0], basename(a), cases[i][1]);
        EXPECT_STR(cases[i][0], dirname(b), cases[i][2]);
    }
    EXPECT_STR("basename(NULL)", basename(NULL), ".");
    EXPECT_STR("dirname(NULL)", dirname(NULL), ".");
    return PASS;
}

static const char *gmtime_strftime(void) {
    static const struct { time_t t; const char *text; int wday, yday; } cases[] = {
        { 0, "1970-01-01 00:00:00 Thu Jan 001", 4, 0 },
        { 951782400, "2000-02-29 00:00:00 Tue Feb 060", 2, 59 },
        { -86400, "1969-12-31 00:00:00 Wed Dec 365", 3, 364 },
        { 1234567890, "2009-02-13 23:31:30 Fri Feb 044", 5, 43 },
    };
    char buf[64];
    for (size_t i = 0; i < sizeof cases / sizeof cases[0]; i++) {
        struct tm tm;
        CHECK(gmtime_r(&cases[i].t, &tm) == &tm, "gmtime_r failed");
        EXPECT_INT("tm_wday", tm.tm_wday, cases[i].wday);
        EXPECT_INT("tm_yday", tm.tm_yday, cases[i].yday);
        size_t n = strftime(buf, sizeof buf, "%Y-%m-%d %H:%M:%S %a %b %j", &tm);
        EXPECT_INT("strftime length", n, h_strlen(cases[i].text));
        EXPECT_STR("strftime", buf, cases[i].text);
    }
    time_t zero = 0;
    struct tm *tm = gmtime(&zero);
    CHECK(tm != NULL, "gmtime failed");
    EXPECT_INT("tm_year of the epoch", tm->tm_year, 70);
    EXPECT_INT("strftime into a buffer too small", strftime(buf, 5, "%Y-%m-%d", tm), 0);
    return PASS;
}

static void *run_forever(void *unused) {
    (void)unused;
    system("echo $$ > pid; while :; do sleep 1; done");
    return NULL;
}

/* A thread that waits in system can be canceled: its shell ends, and the signals are back. */
static const char *system_canceled(void) {
    char text[16];
    pthread_t thread;
    void *result;
    struct sigaction now;
    struct timespec pause = { 0, 10000000 };
    pid_t shell = 0;
    CHECK(pthread_create(&thread, NULL, run_forever, NULL) == 0, "pthread_create failed");
    for (int i = 0; i < 500 && shell == 0; i++) {
        nanosleep(&pause, NULL);
        if (h_read_file("pid", text, sizeof text) > 1)
            shell = atoi(text);
    }
    CHECK(shell > 0, "the command of the thread did not start");
    CHECK(pthread_cancel(thread) == 0 && pthread_join(thread, &result) == 0, "could not cancel and join the thread");
    CHECK(result == PTHREAD_CANCELED, "the thread in system was not canceled");
    errno = 0;
    EXPECT_RET_ERRNO("kill of the canceled command's shell", kill(shell, 0), -1, ESRCH);
    CHECK(sigaction(SIGINT, NULL, &now) == 0 && now.sa_handler == SIG_DFL, "a canceled system left SIGINT ignored");
    return PASS;
}

static const char *system_status(void) {
    struct sigaction ignored = { .sa_handler = SIG_IGN }, now;
    CHECK(system(NULL) != 0, "system(NULL) says that there is no command interpreter");
    int status = system("exit 3");
    CHECK(status != -1 && WIFEXITED(status), "system(\"exit 3\") did not report a normal exit");
    EXPECT_INT("exit status of system(\"exit 3\")", WEXITSTATUS(status), 3);
    status = system("kill -KILL $$");
    CHECK(status != -1 && WIFSIGNALED(status), "system of a shell that kills itself did not report a signal");
    EXPECT_INT("signal of system(\"kill -KILL $$\")", WTERMSIG(status), SIGKILL);
    /* The caller ignores SIGINT while it waits, and the command does not. */
    EXPECT_INT("system of a shell that interrupts its parent and itself",
               WTERMSIG(system("kill -INT $PPID; kill -INT $$")), SIGINT);
    CHECK(sigaction(SIGINT, NULL, &now) == 0 && now.sa_handler == SIG_DFL, "system left another action for SIGINT");
    CHECK(sigaction(SIGINT, &ignored, NULL) == 0, "sigaction failed");
    EXPECT_INT("system with SIGINT ignored by the caller", system("kill -INT $$; exit 4"), 4 << 8);
    CHECK(signal(SIGINT, SIG_DFL) == SIG_IGN, "system left another action for the ignored SIGINT");
    return system_canceled();
}

static const char *fexecve_descriptor(void) {
    char *argv[] = { "sh", "-c", "exit $N", NULL }, *envp[] = { "N=7", NULL };
    /* The interpreter of a script opens it again by the descriptor's name, so that one stays open. */
    static const struct { const char *what, *path; int flags; } files[] = {
        { "O_RDONLY", "/bin/sh", O_RDONLY | O_CLOEXEC }, { "O_EXEC", "/bin/sh", O_EXEC | O_CLOEXEC },
        { "O_EXEC, a script", "script", O_EXEC },
    };
    int status, fd = -1;
    CHECK(h_put_file("script", "#!/bin/sh\nexit $N\n") == 0 && chmod("script", 0755) == 0, "could not write the script");
    for (int i = 0; i < 3; i++) {
        fd = open(files[i].path, files[i].flags);
        CHECK(fd >= 0, "could not open the program");
        pid_t pid = fork();
        CHECK(pid >= 0, "fork failed");
        if (pid == 0) {
            fexecve(fd, argv, envp);
            _exit(100 + errno % 100);
        }
        EXPECT_INT("waitpid", waitpid(pid, &status, 0), pid);
        CHECK(WIFEXITED(status), "the program run by fexecve did not exit normally");
        /* 100 or more: fexecve failed with that errno. */
        EXPECT_INT(files[i].what, WEXITSTATUS(status), 7);
        close(fd);
    }
    errno = 0;
    EXPECT_RET_ERRNO("fexecve of a closed descriptor", fexecve(fd, argv, envp), -1, EBADF);
    return PASS;
}

static volatile sig_atomic_t usr1_count;

static void count_usr1(int sig) {
    (void)sig;
    usr1_count++;
}

/* A blocked, pending signal ends the wait whose mask lets it through, and only that one. */
static const char *pselect_ppoll_mask(void) {
    struct sigaction action = { .sa_handler = count_usr1 };
    struct timespec none = { 0, 0 }, second = { 1, 0 };
    sigset_t usr1, open_mask;
    int p[2];
    CHECK(pipe(p) == 0 && write(p[1], "x", 1) == 1, "could not fill a pipe");
    CHECK(sigaction(SIGUSR1, &action, NULL) == 0, "sigaction failed");
    sigemptyset(&usr1);
    sigaddset(&usr1, SIGUSR1);
    CHECK(sigprocmask(SIG_BLOCK, &usr1, &open_mask) == 0, "sigprocmask failed");
    fd_set set;
    for (int i = 0; i < 2; i++) {
        struct pollfd item = { .fd = p[0], .events = POLLIN };
        FD_ZERO(&set);
        FD_SET(p[0], &set);
        kill(getpid(), SIGUSR1);
        EXPECT_INT("ready descriptors with no mask", i ? ppoll(&item, 1, &none, NULL)
                   : pselect(p[0] + 1, &set, NULL, NULL, &none, NULL), 1);
        EXPECT_INT("signals handled with SIGUSR1 blocked", usr1_count, i);
        errno = 0;
        EXPECT_RET_ERRNO("wait whose mask lets SIGUSR1 through", i ? ppoll(NULL, 0, &second, &open_mask)
                         : pselect(0, NULL, NULL, NULL, &second, &open_mask), -1, EINTR);
        EXPECT_INT("signals handled after the wait", usr1_count, i + 1);
    }
    EXPECT_INT("tv_sec that the calls left", second.tv_sec, 1);
    return PASS;
}

static const char *lockf_processes(void) {
    int status, fd = open("locked", O_RDWR | O_CREAT, 0600);
    CHECK(fd >= 0 && write(fd, "0123456789", 10) == 10, "could not write the file");
    CHECK(lseek(fd, 4, SEEK_SET) == 4, "lseek failed");
    EXPECT_INT("lockf F_TLOCK of 2 bytes from offset 4", lockf(fd, F_TLOCK, 2), 0);
    EXPECT_INT("lockf F_TEST of one's own lock", lockf(fd, F_TEST, 2), 0);
    for (int unlocked = 0; unlocked < 2; unlocked++) {
        pid_t pid = fork();
        CHECK(pid >= 0, "fork failed");
        if (pid == 0) {
            int test = lockf(fd, F_TEST, 1) == -1 && (errno == EACCES || errno == EAGAIN);
            int lock = lockf(fd, F_TLOCK, 1) == -1 && (errno == EACCES || errno == EAGAIN);
            int before = lockf(fd, F_TEST, -4) == 0;
            _exit(test | lock << 1 | before << 2);
        }
        EXPECT_INT("waitpid", waitpid(pid, &status, 0), pid);
        EXPECT_INT("what another process saw (1: F_TEST refused, 2: F_TLOCK refused, 4: the bytes before are free)",
                   WEXITSTATUS(status), unlocked ? 4 : 7);
        EXPECT_INT("lockf F_ULOCK", lockf(fd, F_ULOCK, 2), 0);
    }
    errno = 0;
    EXPECT_RET_ERRNO("lockf with an unknown function", lockf(fd, 9, 0), -1, EINVAL);
    return PASS;
}

const struct libc_case libc_cases[] = {
    { "pipe-fork-exec", pipe_fork_exec },
    { "wait-status", wait_status },
    { "open-append-trunc", open_append_trunc },
    { "dup2-stdin", dup2_stdin },
    { "read-write-copy", read_write_copy },
    { "stat-mode-size", stat_mode_size },
    { "rename-replaces", rename_replaces },
    { "rename-absent-target", rename_absent_target },
    { "printf-float-pad", printf_float_pad },
    { "unlink-rmdir", unlink_rmdir },
    { "mkdir-errors", mkdir_errors },
    { "mkstemp-unique", mkstemp_unique },
    { "fchmod-futimens", fchmod_futimens },
    { "regex-bre", regex_bre },
    { "regex-ere", regex_ere },
    { "ctype-c-locale", ctype_c_locale },
    { "libgen-paths", libgen_paths },
    { "gmtime-strftime", gmtime_strftime },
    { "system-status", system_status },
    { "fexecve-descriptor", fexecve_descriptor },
    { "pselect-ppoll-mask", pselect_ppoll_mask },
    { "lockf-processes", lockf_processes },
    { "refusals", refusals },
    { 0, 0 },
};
