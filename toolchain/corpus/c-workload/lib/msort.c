#include "work.h"

#include <stdlib.h>
#include <string.h>

static void merge(char **items, char **scratch, size_t mid, size_t count,
                  int (*compare)(const char *, const char *)) {
    size_t i = 0, j = mid, k = 0;
    while (i < mid && j < count)
        scratch[k++] = compare(items[j], items[i]) < 0 ? items[j++] : items[i++];
    while (i < mid)
        scratch[k++] = items[i++];
    while (j < count)
        scratch[k++] = items[j++];
    memcpy(items, scratch, count * sizeof *items);
}

static void sort(char **items, char **scratch, size_t count, int (*compare)(const char *, const char *)) {
    if (count < 2)
        return;
    size_t mid = count / 2;
    sort(items, scratch, mid, compare);
    sort(items + mid, scratch, count - mid, compare);
    merge(items, scratch, mid, count, compare);
}

void msort_strings(char **items, size_t count, int (*compare)(const char *, const char *)) {
    char **scratch = xmalloc(count * sizeof *scratch);
    sort(items, scratch, count, compare);
    free(scratch);
}
