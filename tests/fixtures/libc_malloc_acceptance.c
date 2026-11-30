/* ARM64 QEMU allocator acceptance. Build with scripts/breenix-cc --arch aarch64 -O2. */
#include <errno.h>
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

enum { THREADS = 4, BLOCKS = 48, ROUNDS = 32 };
struct block { unsigned char *ptr; size_t size; size_t align; unsigned char byte; };
static struct block blocks[THREADS][BLOCKS];
static pthread_barrier_t barrier;
extern size_t __breenix_malloc_release_cached(void);

static void require(int valid) {
    if (!valid) abort();
}

static void check(unsigned char *ptr, size_t size, unsigned char byte) {
    for (size_t i = 0; i < size; ++i) require(ptr[i] == byte);
}

static void *worker(void *argument) {
    const size_t sizes[] = {16, 31, 64, 255, 4096, 9001, 32768, 65537};
    size_t thread = (uintptr_t)argument;
    for (size_t round = 0; round < ROUNDS; ++round) {
        for (size_t i = 0; i < BLOCKS; ++i) {
            size_t size = sizes[(i + round) % (sizeof sizes / sizeof sizes[0])];
            size_t alignment = 16;
            unsigned char *p = NULL;
            switch (i % 5) {
                case 0: p = malloc(size); break;
                case 1:
                    p = calloc(size, 1);
                    require(p != NULL);
                    check(p, size, 0);
                    break;
                case 2: {
                    p = malloc(size);
                    require(p != NULL);
                    memset(p, 0x5a, size);
                    p = realloc(p, size + 64);
                    require(p != NULL);
                    check(p, size, 0x5a);
                    size += 64;
                    break;
                }
                case 3: {
                    alignment = 256;
                    void *out = NULL;
                    require(posix_memalign(&out, alignment, size) == 0);
                    p = out;
                    break;
                }
                default:
                    alignment = 4096;
                    size = (size + alignment - 1) & ~(alignment - 1);
                    p = aligned_alloc(alignment, size);
                    break;
            }
            require(p != NULL && (uintptr_t)p % alignment == 0);
            unsigned char byte = (unsigned char)(thread * BLOCKS + i + round);
            memset(p, byte, size);
            blocks[thread][i] = (struct block){p, size, alignment, byte};
        }
        pthread_barrier_wait(&barrier);
        for (size_t i = 0; i < BLOCKS; ++i) {
            struct block b = blocks[(thread + 1) % THREADS][i];
            require((uintptr_t)b.ptr % b.align == 0);
            check(b.ptr, b.size, b.byte);
            free(b.ptr);
        }
        pthread_barrier_wait(&barrier);
    }
    return NULL;
}

int main(void) {
    pthread_t threads[THREADS];
    require(pthread_barrier_init(&barrier, NULL, THREADS) == 0);
    for (size_t i = 0; i < THREADS; ++i)
        require(pthread_create(&threads[i], NULL, worker, (void *)i) == 0);
    for (size_t i = 0; i < THREADS; ++i)
        require(pthread_join(threads[i], NULL) == 0);
    require(pthread_barrier_destroy(&barrier) == 0);
    /* An opaque size alone still lets Clang elide the builtin malloc call. */
    volatile size_t overflow = SIZE_MAX;
    void *(*volatile allocate)(size_t) = malloc;
    errno = 0;
    require(allocate(overflow) == NULL && errno == ENOMEM);
    size_t released = __breenix_malloc_release_cached();
    require(released > 0);
    printf("F9 PASS: %u cross-thread blocks, alignment and contents, ENOMEM, %zu spans reclaimed after join\n",
           THREADS * BLOCKS * ROUNDS, released);
    return 0;
}
