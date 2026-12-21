/* sort [-n] [-r] [-u]: sort standard input's lines by byte value, or by leading
 * decimal number with -n (ties by byte value), reversed with -r, and with -u
 * printing one line of each run that compares equal.
 * wc: print the lines, words and bytes of standard input.
 * calc EXPRESSION: print the value of an integer expression. */
#include "work.h"

#include <stdlib.h>
#include <string.h>

static int reverse;
static int numeric;

static long long leading(const char *s) {
    while (*s == ' ' || *s == '\t')
        s++;
    return strtoll(s, NULL, 10);
}

static int compare(const char *a, const char *b) {
    int r = 0;
    if (numeric) {
        long long x = leading(a), y = leading(b);
        r = (x > y) - (x < y);
    }
    if (r == 0)
        r = strcmp(a, b);
    return reverse ? -r : r;
}

/* Equality for -u: the key alone, as sort -u compares. */
static int same(const char *a, const char *b) {
    return numeric ? leading(a) == leading(b) : strcmp(a, b) == 0;
}

int cmd_sort(int argc, char **argv) {
    int unique = 0;
    reverse = numeric = 0;
    for (int i = 1; i < argc; i++) {
        if (strcmp(argv[i], "-n") == 0)
            numeric = 1;
        else if (strcmp(argv[i], "-r") == 0)
            reverse = 1;
        else if (strcmp(argv[i], "-u") == 0)
            unique = 1;
        else
            die(1, "usage: sort [-n] [-r] [-u]", NULL);
    }
    struct lines lines = { 0 };
    lines_read(&lines, stdin);
    msort_strings(lines.items, lines.count, compare);
    for (size_t i = 0; i < lines.count; i++)
        if (!unique || i == 0 || !same(lines.items[i - 1], lines.items[i]))
            printf("%s\n", lines.items[i]);
    lines_free(&lines);
    return fflush(stdout) == 0 ? 0 : 1;
}

int cmd_wc(int argc, char **argv) {
    (void)argv;
    if (argc != 1)
        die(1, "usage: wc", NULL);
    unsigned long long lines = 0, words = 0, bytes = 0;
    int in_word = 0, c;
    while ((c = getchar()) != EOF) {
        bytes++;
        if (c == '\n')
            lines++;
        int blank = c == ' ' || (c >= '\t' && c <= '\r');
        if (!blank && !in_word)
            words++;
        in_word = !blank;
    }
    printf("%llu %llu %llu\n", lines, words, bytes);
    return fflush(stdout) == 0 ? 0 : 1;
}

int cmd_calc(int argc, char **argv) {
    if (argc != 2)
        die(1, "usage: calc EXPRESSION", NULL);
    long long value;
    const char *message;
    if (calc_eval(argv[1], &value, &message) != 0)
        die(1, message, argv[1]);
    printf("%lld\n", value);
    return fflush(stdout) == 0 ? 0 : 1;
}
