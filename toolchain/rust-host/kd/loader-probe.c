/* Destructors at exit, and the loader while a constructor runs. The expected
 * order is that of Debian 13's C library, where this program and loader-dso.c
 * were built and run unchanged. There dlsym and dlopen wait for the constructor.
 * Exit does so in both. */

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

static atomic_int inside, returned, release, timed_out, leave, late;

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
__attribute__((destructor)) static void program_ended(void) { kd_note("P"); }
static void at_exit(void) {
    kd_note("a");
    atomic_store(&release, 1);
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

/* The same, where another thread is in the constructor when this one exits. */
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

static int check_order(char *program, char *mode, const char *expected) {
    int ends[2];
    if (pipe(ends) != 0)
        return 20;
    pid_t child = fork();
    if (child < 0)
        return 21;
    if (child == 0) {
        char *const arguments[] = {program, mode, NULL};
        char *const environment[] = {NULL};
        if (dup2(ends[1], 1) != 1 || close(ends[0]) != 0 || close(ends[1]) != 0)
            _exit(82);
        execve(program, arguments, environment);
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

/* A constructor that waits for another thread must not stop that thread's
 * lookups and opens. Its object stays hidden until it returns. A child of fork
 * must not find the loader held by a thread that it does not have, nor get the
 * object that this thread was starting. */
static int check_lock(void) {
    void *program = dlopen(NULL, RTLD_NOW);
    pthread_t thread;
    void *handle = NULL;
    if (pthread_create(&thread, NULL, open_object, &handle) != 0)
        return 30;
    while (!atomic_load(&inside) && !atomic_load(&returned))
        wait_a_millisecond();
    if (!atomic_load(&inside))
        return 38;
    /* An unwind starts with this. */
    int objects = 0;
    dl_iterate_phdr(count_object, &objects);
    if (objects < 4 || program == NULL || dlsym(program, "kd_note") == NULL)
        return 31;
    if (dlopen("libkd-linked.so", RTLD_NOW) == NULL)
        return 39;
    if (dlsym(program, "kd_opened_ready") != NULL)
        return 40;
    if (atomic_load(&timed_out))
        return 32;
    pid_t child = fork();
    if (child < 0)
        return 33;
    if (child == 0) {
        alarm(4);
        if (dlsym(program, "kd_note") == NULL)
            _exit(84);
        if (dlopen(OPENED, RTLD_NOW | RTLD_GLOBAL) != NULL)
            _exit(86);
        if (dlsym(program, "kd_opened_ready") != NULL)
            _exit(88);
        _exit(dlopen("libkd-linked.so", RTLD_NOW) == NULL ? 85 : 0);
    }
    int status;
    while (waitpid(child, &status, 0) < 0)
        if (errno != EINTR)
            return 34;
    if (!WIFEXITED(status))
        return 35;
    if (WEXITSTATUS(status) != 0)
        return WEXITSTATUS(status);
    atomic_store(&release, 1);
    if (pthread_join(thread, NULL) != 0 || handle == NULL)
        return 36;
    int (*ready)(void) = (int (*)(void))dlsym(program, "kd_opened_ready");
    if (ready == NULL || !ready())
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
    if (strcmp(argv[1], "lock") == 0)
        return check_lock();
    if (strcmp(argv[1], "exit") != 0)
        return 3;
    int result = check_order(argv[0], "run", "dpmoaPd2d1o2o1");
    if (result == 0)
        result = check_order(argv[0], "leave", "dpmoaPd2d1o2o1");
    return result ? result : check_order(argv[0], "late", "dpmoa+Pd2d1o2o1");
}
