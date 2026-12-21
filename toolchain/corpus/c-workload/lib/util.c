#include "work.h"

#include <stdlib.h>

uint64_t work_mix(uint64_t h, uint64_t v) {
    h ^= v + 0x9e3779b97f4a7c15u + (h << 6) + (h >> 2);
    h ^= h >> 31;
    h *= 0xbf58476d1ce4e5b9u;
    h ^= h >> 29;
    return h;
}

void die(int status, const char *message, const char *detail) {
    if (detail)
        fprintf(stderr, "cwork: %s: %s\n", message, detail);
    else
        fprintf(stderr, "cwork: %s\n", message);
    exit(status);
}

void *xmalloc(size_t size) {
    void *ptr = malloc(size ? size : 1);
    if (!ptr)
        die(2, "out of memory", NULL);
    return ptr;
}

void *xrealloc(void *ptr, size_t size) {
    void *grown = realloc(ptr, size ? size : 1);
    if (!grown)
        die(2, "out of memory", NULL);
    return grown;
}
