#include "work.h"

#include <stdlib.h>
#include <string.h>

static void push(struct lines *lines, char *line) {
    if (lines->count == lines->capacity) {
        lines->capacity = lines->capacity ? lines->capacity * 2 : 16;
        lines->items = xrealloc(lines->items, lines->capacity * sizeof *lines->items);
    }
    lines->items[lines->count++] = line;
}

void lines_read(struct lines *lines, FILE *stream) {
    size_t cap = 64, len = 0;
    char *buf = xmalloc(cap);
    int c;
    while ((c = getc(stream)) != EOF) {
        if (c == '\n') {
            buf[len] = 0;
            push(lines, buf);
            cap = 64;
            len = 0;
            buf = xmalloc(cap);
            continue;
        }
        if (len + 1 >= cap)
            buf = xrealloc(buf, cap *= 2);
        buf[len++] = (char)c;
    }
    if (len > 0) {
        buf[len] = 0;
        push(lines, buf);
    } else {
        free(buf);
    }
}

void lines_free(struct lines *lines) {
    for (size_t i = 0; i < lines->count; i++)
        free(lines->items[i]);
    free(lines->items);
    memset(lines, 0, sizeof *lines);
}
