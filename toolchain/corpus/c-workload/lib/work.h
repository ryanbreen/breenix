/*
 * cwork: Breenix's own C workload for the toolchain suite's on-box build.
 *
 * A multi-call program: a support library (lib/), a set of commands (cmd/), and
 * modules the generator (gen/gen.c) writes from a fixed seed. Everything here is
 * written for Breenix from ISO C, POSIX and the published algorithm specifications
 * (FIPS 180-4 for SHA-256, RFC 4648 for base64).
 */
#ifndef CWORK_WORK_H
#define CWORK_WORK_H

#include <stddef.h>
#include <stdint.h>
#include <stdio.h>

/* Fold v into the running hash h; the self-test's digest is a chain of these. */
uint64_t work_mix(uint64_t h, uint64_t v);

/* Allocation that ends the program with status 2 when memory runs out. */
void *xmalloc(size_t size);
void *xrealloc(void *ptr, size_t size);
/* Print "cwork: <message>" on standard error and exit with `status`. */
void die(int status, const char *message, const char *detail);

/* SHA-256 (FIPS 180-4). */
struct sha256 {
    uint32_t state[8];
    uint64_t length;
    unsigned char block[64];
    size_t used;
};
void sha256_init(struct sha256 *ctx);
void sha256_update(struct sha256 *ctx, const void *data, size_t size);
void sha256_final(struct sha256 *ctx, unsigned char digest[32]);

/* Base64 (RFC 4648 section 4). encode writes 4 * ceil(size / 3) bytes; decode
 * returns the decoded length or -1 for input that is not canonical base64. */
size_t base64_encode(const unsigned char *data, size_t size, char *out);
long base64_decode(const char *text, size_t size, unsigned char *out);

/* A growable array of lines read from a stream, each without its newline. */
struct lines {
    char **items;
    size_t count;
    size_t capacity;
};
void lines_read(struct lines *lines, FILE *stream);
void lines_free(struct lines *lines);

/* Stable merge sort of string pointers. */
void msort_strings(char **items, size_t count, int (*compare)(const char *, const char *));

/* Evaluate an integer expression of + - * / % ( ) and unary minus; 0 on success,
 * or -1 with *error naming the problem. */
int calc_eval(const char *text, long long *value, const char **error);

/* The module table the generator writes (gen/table.c). */
struct mod_entry {
    const char *name;
    uint64_t (*run)(uint64_t seed);
};
extern const struct mod_entry mod_table[];
extern const unsigned mod_count;

/* Commands: argv[0] is the command name. Each returns the exit status. */
int cmd_base64(int argc, char **argv);
int cmd_calc(int argc, char **argv);
int cmd_list(int argc, char **argv);
int cmd_selftest(int argc, char **argv);
int cmd_sha256sum(int argc, char **argv);
int cmd_sort(int argc, char **argv);
int cmd_wc(int argc, char **argv);

#endif
