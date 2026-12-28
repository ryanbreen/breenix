/* Destructors at exit, and the loader while a constructor runs. This program and
 * loader-dso.c pass unchanged with Debian 13's C library, whose dladdr waits for
 * the constructor too. */

#include <dlfcn.h>
#include <errno.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stddef.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define OPENED "/usr/libexec/breenix/dynamic/libkd-opened.so"

/* LSB Core 5.0, Generic Part. The callback does not read the record. */
struct dl_phdr_info;
extern int dl_iterate_phdr(int (*callback)(struct dl_phdr_info *, size_t, void *), void *data);
#ifdef __breenix__
/* POSIX.1-2024. The header does not declare it yet. */
extern int dladdr(const void *address, Dl_info_t *info);
#endif

static atomic_int inside, returned, found, release, timed_out, leave, late, join;
static void *program;

static void wait_a_millisecond(void) {
    nanosleep(&(struct timespec){0, 1000000}, NULL);
}

void kd_note(const char *text) {
    if (write(1, text, strlen(text)) < 0)
        _exit(90);
}

/* 'd' is the linked object, and 'o' the one that dlopen brings in. */
void kd_started(char name) {
    const char text[] = {name, 0};
    kd_note(text);
    if (name == 'd' && getenv("KD_EARLY") != NULL)
        exit(0);
    if (name != 'o')
        return;
    if (atomic_load(&leave))
        exit(0);
    atomic_store(&inside, 1);
    for (int wait = 0; !atomic_load(&release); ++wait) {
        if (wait == 5000) {
            atomic_store(&timed_out, 1);
            return;
        }
        wait_a_millisecond();
    }
    if (atomic_load(&late)) {
        /* An exit that did not wait would be over by now. */
        for (int wait = 0; wait < 50; ++wait)
            wait_a_millisecond();
        kd_note("+");
    }
}

__attribute__((constructor)) static void program_started(void) { kd_note("p"); }
static void at_exit(void) {
    kd_note("a");
    atomic_store(&release, 1);
}

/* A plug-in's worker, which uses the loader before it ends. It keeps the object
 * open, because dlclose would end that at once on Debian. */
static void *use_loader(void *unused) {
    void *opened = dlopen(OPENED, RTLD_NOW), *linked = dlopen("libkd-linked.so", RTLD_NOW);
    if (opened == NULL || dlsym(opened, "kd_opened_ready") == NULL || linked == NULL || dlclose(linked) != 0)
        _exit(88);
    return unused;
}

__attribute__((destructor)) static void program_ended(void) {
    kd_note("P");
    if (!atomic_load(&join))
        return;
    pthread_t thread;
    alarm(4);
    if (pthread_create(&thread, NULL, use_loader, NULL) != 0 || pthread_join(thread, NULL) != 0)
        _exit(89);
    kd_note("j");
}

/* The child's side: load the object, and end through exit. */
static int run_order(int from_constructor) {
    kd_note("m");
    atomic_store(&release, 1);
    atomic_store(&leave, from_constructor);
    if (atexit(at_exit) != 0)
        return 80;
    void *handle = dlopen(OPENED, RTLD_NOW);
    return handle == NULL ? 81 : 0;
}

static void *open_object(void *result) {
    *(void **)result = dlopen(OPENED, RTLD_NOW | RTLD_GLOBAL);
    atomic_store(&returned, 1);
    return NULL;
}

/* A destructor joins a thread that opens the object, which does not end then. */
static int run_join(void) {
    kd_note("m");
    atomic_store(&join, 1);
    return atexit(at_exit) != 0 ? 80 : 0;
}

/* As run_order, where another thread is in the constructor when this one exits. */
static int run_late(void) {
    static void *handle;
    pthread_t thread;
    kd_note("m");
    atomic_store(&late, 1);
    if (atexit(at_exit) != 0)
        return 80;
    if (pthread_create(&thread, NULL, open_object, &handle) != 0)
        return 87;
    while (!atomic_load(&inside))
        wait_a_millisecond();
    return 0;
}

static int check_order(char *path, char *mode, const char *expected) {
    int ends[2];
    if (pipe(ends) != 0)
        return 20;
    pid_t child = fork();
    if (child < 0)
        return 21;
    if (child == 0) {
        char *const arguments[] = {path, mode, NULL};
        char *const environment[] = {strcmp(mode, "early") == 0 ? "KD_EARLY=1" : NULL, NULL};
        if (dup2(ends[1], 1) != 1 || close(ends[0]) != 0 || close(ends[1]) != 0)
            _exit(82);
        execve(path, arguments, environment);
        _exit(83);
    }
    close(ends[1]);
    char seen[64] = {0};
    size_t length = 0;
    while (length < sizeof seen - 1) {
        ssize_t got = read(ends[0], seen + length, sizeof seen - 1 - length);
        if (got < 0 && errno == EINTR)
            continue;
        if (got <= 0)
            break;
        length += (size_t)got;
    }
    int status;
    while (waitpid(child, &status, 0) < 0)
        if (errno != EINTR)
            return 22;
    if (strcmp(seen, expected) != 0) {
        kd_note("order: ");
        kd_note(seen);
        kd_note(", expected: ");
        kd_note(expected);
        kd_note("\n");
        return 23;
    }
    return WIFEXITED(status) ? WEXITSTATUS(status) : 24;
}

static int count_object(struct dl_phdr_info *info, size_t size, void *count) {
    (void)info;
    (void)size;
    ++*(int *)count;
    return 0;
}

/* Whether the object is whole when another thread's lookup finds it. */
static void *look_up(void *whole) {
    int (*ready)(void) = (int (*)(void))dlsym(program, "kd_opened_ready");
    *(int *)whole = ready != NULL && ready();
    atomic_store(&found, 1);
    return NULL;
}

/* While another thread is in a constructor, this one can unwind, and a lookup
 * waits. A child of fork finds the loader free, and gets the object as it is. */
static int check_lock(void) {
    pthread_t opener, finder;
    void *handle = NULL;
    int whole = 0;
    program = dlopen(NULL, RTLD_NOW);
    if (program == NULL || pthread_create(&opener, NULL, open_object, &handle) != 0)
        return 30;
    while (!atomic_load(&inside) && !atomic_load(&returned))
        wait_a_millisecond();
    /* An unwind starts with this. */
    int objects = 0;
    dl_iterate_phdr(count_object, &objects);
    if (objects < 4)
        return 31;
#ifdef __breenix__
    Dl_info_t info;
    if (dladdr((const void *)&inside, &info) == 0)
        return 32;
#endif
    if (atomic_load(&returned))
        return 38;
    if (pthread_create(&finder, NULL, look_up, &whole) != 0)
        return 39;
    pid_t child = fork();
    if (child < 0)
        return 33;
    if (child == 0) {
        alarm(4);
        if (dlsym(program, "kd_note") == NULL)
            _exit(84);
        if (dlopen("libkd-linked.so", RTLD_NOW) == NULL)
            _exit(85);
        _exit(dlopen(OPENED, RTLD_NOW) == NULL ? 86 : 0);
    }
    int status;
    while (waitpid(child, &status, 0) < 0)
        if (errno != EINTR)
            return 34;
    if (!WIFEXITED(status))
        return 35;
    if (WEXITSTATUS(status) != 0)
        return WEXITSTATUS(status);
    for (int wait = 0; wait < 50; ++wait)
        wait_a_millisecond();
    if (atomic_load(&found))
        return 40;
    atomic_store(&release, 1);
    if (pthread_join(opener, NULL) != 0 || pthread_join(finder, NULL) != 0 || handle == NULL)
        return 36;
    if (!whole)
        return 41;
    return atomic_load(&timed_out) ? 37 : 0;
}

int main(int argc, char **argv) {
    if (argc != 2)
        return 2;
    if (strcmp(argv[1], "run") == 0 || strcmp(argv[1], "leave") == 0)
        return run_order(argv[1][0] == 'l');
    if (strcmp(argv[1], "late") == 0)
        return run_late();
    if (strcmp(argv[1], "join") == 0)
        return run_join();
    if (strcmp(argv[1], "lock") == 0)
        return check_lock();
    if (strcmp(argv[1], "exit") != 0)
        return 3;
    static const char *const cases[][2] = {
        {"run", "dpmoaPd2d1o2o1"},
        {"leave", "dpmoaPd2d1o2o1"},
        {"late", "dpmoa+Pd2d1o2o1"},
        {"join", "dpmaPojd2d1"},
        /* Nothing ends when a linked object exits before the program has started. */
        {"early", "d"},
    };
    int result = 0;
    for (size_t at = 0; result == 0 && at < sizeof cases / sizeof *cases; ++at)
        result = check_order(argv[0], (char *)cases[at][0], cases[at][1]);
    return result;
}
