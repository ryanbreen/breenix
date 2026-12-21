/*
 * gen OUTPUT COUNT: write cwork's generated modules into the directory OUTPUT.
 *
 * Module NNN (m000.c to m<COUNT-1>.c) holds KERNELS static functions, each one
 * of the shapes below with constants drawn from a generator seeded by the
 * module's number, and mod_NNN, which chains them with work_mix. The output is
 * the same bytes on every host: the build compiles this program with the
 * compiler under test first, then compiles what it writes.
 *
 * Every shape keeps to C whose result the language defines: unsigned
 * arithmetic wraps, shifts stay below the width, signed division has nonzero
 * operands in range, and floating-point values stay exactly representable,
 * so any conforming compiler gives the same digests.
 *
 * Also written: mods.h (the prototypes), table.c (mod_table), and groups.mk
 * (MODS_1 to MODS_4, the modules split into four build groups).
 */
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define KERNELS 12
#define SHAPES 13

static uint64_t state;

static uint32_t next(void) {
    state = state * 6364136223846793005u + 1442695040888963407u;
    return (uint32_t)(state >> 33);
}

/* A value in [lo, hi]. */
static unsigned pick(unsigned lo, unsigned hi) {
    return lo + next() % (hi - lo + 1);
}

/*
 * ISO C leaves the order of function arguments and of an operator's operands
 * unspecified, so each draw from the generator below is its own statement.
 */
static unsigned long long wide(void) {
    unsigned long long hi = next();
    return hi << 32 | next();
}

static FILE *create(const char *dir, const char *name) {
    char path[4096];
    if ((size_t)snprintf(path, sizeof path, "%s/%s", dir, name) >= sizeof path) {
        fprintf(stderr, "gen: path too long: %s/%s\n", dir, name);
        exit(1);
    }
    FILE *f = fopen(path, "w");
    if (!f) {
        fprintf(stderr, "gen: cannot create %s\n", path);
        exit(1);
    }
    return f;
}

static void finish(FILE *f, const char *name) {
    int failed = ferror(f);
    if (fclose(f) != 0 || failed) {
        fprintf(stderr, "gen: cannot write %s\n", name);
        exit(1);
    }
}

/* Shape 0: 32-bit multiply, add and rotate rounds. */
static void arith(FILE *f, unsigned m, unsigned k) {
    unsigned r = pick(1, 31);
    unsigned a = next(), b = next(), n = pick(8, 64), mul = next() | 1, shift = pick(1, 31);
    fprintf(f,
        "static uint64_t k%03u_%u(uint64_t x) {\n"
        "    uint32_t a = (uint32_t)x ^ %uu, b = %uu;\n"
        "    for (unsigned i = 0; i < %uu; i++) {\n"
        "        a = a * %uu + (b >> %u);\n"
        "        b ^= a << %u | a >> %u;\n"
        "    }\n"
        "    return (uint64_t)a << 32 | b;\n"
        "}\n\n",
        m, k, a, b, n, mul, shift, r, 32 - r);
}

/* Shape 1: a switch with GNU case ranges and a fallthrough. */
static void cases(FILE *f, unsigned m, unsigned k) {
    unsigned long long acc = wide();
    unsigned n = pick(8, 48), mul = next(), s1 = pick(1, 40), s2 = pick(1, 40);
    fprintf(f,
        "static uint64_t k%03u_%u(uint64_t x) {\n"
        "    uint64_t acc = %lluu;\n"
        "    for (unsigned i = 0; i < %uu; i++) {\n"
        "        switch ((x + i) %% 16) {\n"
        "        case 0 ... 3:\n"
        "            acc += (uint64_t)i * %uu;\n"
        "            break;\n"
        "        case 4:\n"
        "            acc ^= x >> %u;\n"
        "            /* fall through */\n"
        "        case 5:\n"
        "            acc = acc * 3 + 1;\n"
        "            break;\n"
        "        case 6 ... 9:\n"
        "            acc -= (uint64_t)i << %u;\n"
        "            break;\n"
        "        default:\n"
        "            acc ^= acc << 7 ^ acc >> 9;\n"
        "            break;\n"
        "        }\n"
        "    }\n"
        "    return acc;\n"
        "}\n\n",
        m, k, acc, n, mul, s1, s2);
}

/* Shape 2: dispatch through a table of function pointers. */
static void pointers(FILE *f, unsigned m, unsigned k) {
    unsigned long long mul = wide() | 1;
    unsigned shift = pick(1, 63);
    unsigned long long add = wide();
    unsigned n = pick(8, 40), sel = pick(0, 61);
    fprintf(f,
        "static uint64_t k%03u_%u_a(uint64_t v) { return v * %lluu + 1; }\n"
        "static uint64_t k%03u_%u_b(uint64_t v) { return v ^ v >> %u; }\n"
        "static uint64_t k%03u_%u_c(uint64_t v) { return v + %lluu; }\n"
        "static uint64_t k%03u_%u(uint64_t x) {\n"
        "    static uint64_t (*const ops[4])(uint64_t) = { k%03u_%u_a, k%03u_%u_b, k%03u_%u_c, k%03u_%u_b };\n"
        "    for (unsigned i = 0; i < %uu; i++)\n"
        "        x = ops[x >> %u & 3](x);\n"
        "    return x;\n"
        "}\n\n",
        m, k, mul, m, k, shift, m, k, add, m, k, m, k, m, k, m, k, m, k, n, sel);
}

/* Shape 3: unsigned and signed bit-fields, read back through a union. */
static void bitfields(FILE *f, unsigned m, unsigned k) {
    unsigned lo = pick(3, 12), mid = pick(3, 12), hi = pick(3, 8), n = pick(8, 40);
    fprintf(f,
        "struct bf%03u_%u {\n"
        "    unsigned lo : %u;\n"
        "    unsigned mid : %u;\n"
        "    unsigned hi : %u;\n"
        "    signed s : 6;\n"
        "};\n"
        "static uint64_t k%03u_%u(uint64_t x) {\n"
        "    struct bf%03u_%u b = { 0, 0, 0, 0 };\n"
        "    uint64_t acc = 0;\n"
        "    for (unsigned i = 0; i < %uu; i++) {\n"
        "        b.lo = (unsigned)(x + i);\n"
        "        b.mid += i * 3u;\n"
        "        b.hi ^= (unsigned)(x >> i %% 32);\n"
        "        b.s = (int)(i %% 31) - 15;\n"
        "        acc = acc * 31 + b.lo + ((uint64_t)b.mid << 12) + ((uint64_t)b.hi << 24) + (uint64_t)(b.s + 16);\n"
        "    }\n"
        "    union { uint64_t u; unsigned char c[8]; } w = { .u = acc };\n"
        "    uint64_t r = 0;\n"
        "    for (int i = 0; i < 8; i++)\n"
        "        r = r * 257 + w.c[i];\n"
        "    return r;\n"
        "}\n\n",
        m, k, lo, mid, hi, m, k, m, k, n);
}

/* Shape 4: formatting with the C library's snprintf, strlen and strchr. */
static void strings(FILE *f, unsigned m, unsigned k) {
    unsigned alpha = next() % 1000, gamma = next() % 1000, mod = pick(1000, 1000000);
    fprintf(f,
        "static uint64_t k%03u_%u(uint64_t x) {\n"
        "    static const char *const names[4] = { \"alpha%u\", \"beta\", \"gamma%u\", \"delta\" };\n"
        "    char buf[96];\n"
        "    int n = snprintf(buf, sizeof buf, \"%%s-%%u-%%x-%%lld:%%05d\", names[x %% 4],\n"
        "                     (unsigned)(x %% %uu), (unsigned)(x >> 40), (long long)(x %% 1000) - 500, (int)(x %% 997));\n"
        "    uint64_t h = (uint64_t)n;\n"
        "    for (int i = 0; i < n; i++)\n"
        "        h = h * 131 + (unsigned char)buf[i];\n"
        "    return h + strlen(buf) * 7 + (uint64_t)(strchr(buf, '-') - buf);\n"
        "}\n\n",
        m, k, alpha, gamma, mod);
}

/* Shape 5: recursion with a data-dependent depth. */
static void recursion(FILE *f, unsigned m, unsigned k) {
    unsigned long long mul = wide() | 1;
    unsigned depth = pick(4, 30);
    fprintf(f,
        "static uint64_t k%03u_%u_r(unsigned n, uint64_t a) {\n"
        "    return n == 0 ? a : k%03u_%u_r(n - 1, a * %lluu + n) ^ (n & 1 ? a >> 3 : a << 1);\n"
        "}\n"
        "static uint64_t k%03u_%u(uint64_t x) {\n"
        "    return k%03u_%u_r(%uu + (unsigned)(x %% 7), x);\n"
        "}\n\n",
        m, k, m, k, mul, m, k, m, k, depth);
}

/* Shape 6: floating point whose every value is exactly representable. */
static void floating(FILE *f, unsigned m, unsigned k) {
    unsigned n = pick(4, 30), mul = next() | 1;
    fprintf(f,
        "static uint64_t k%03u_%u(uint64_t x) {\n"
        "    double sum = 0.0, best = -1.0, halves = 0.0;\n"
        "    for (unsigned i = 0; i < %uu; i++) {\n"
        "        double v = (double)(x >> i & 255) * 0.5 + 0.25;\n"
        "        sum += v;\n"
        "        if (v > best)\n"
        "            best = v;\n"
        "        halves = halves * 0.5 + v;\n"
        "    }\n"
        "    int64_t neg = (int64_t)-sum;\n"
        "    return (uint64_t)(sum * 4.0) * %uu + (uint64_t)(best * 4.0) + (uint64_t)(halves * 4294967296.0) + (uint64_t)neg;\n"
        "}\n\n",
        m, k, n, mul);
}

/* Shape 7: 64-bit unsigned and signed division and remainder. */
static void division(FILE *f, unsigned m, unsigned k) {
    unsigned long long d = next();
    unsigned n = pick(4, 24);
    unsigned long long add = wide();
    int q = (int)pick(2, 97), r = (int)pick(2, 97);
    fprintf(f,
        "static uint64_t k%03u_%u(uint64_t x) {\n"
        "    uint64_t acc = x | 1, d = %lluu | 1;\n"
        "    for (unsigned i = 0; i < %uu; i++) {\n"
        "        uint64_t q = acc / d, r = acc %% d;\n"
        "        acc = (q ^ r << 17) + %lluu + i;\n"
        "        d = (d * 5 + i) | 1;\n"
        "        int64_t s = (int64_t)(acc %% 1000) - 500;\n"
        "        acc += (uint64_t)(s / %d) + (uint64_t)(s %% %d);\n"
        "    }\n"
        "    return acc;\n"
        "}\n\n",
        m, k, d, n, add, q, r);
}

/* Shape 8: a variadic function reading two argument types. */
static void variadic(FILE *f, unsigned m, unsigned k) {
    unsigned s = next(), last = next();
    unsigned long long first = wide();
    unsigned second = next();
    fprintf(f,
        "static uint64_t k%03u_%u_v(unsigned n, ...) {\n"
        "    va_list ap;\n"
        "    uint64_t s = %uu;\n"
        "    va_start(ap, n);\n"
        "    for (unsigned i = 0; i < n; i++) {\n"
        "        if (i & 1)\n"
        "            s += va_arg(ap, unsigned);\n"
        "        else\n"
        "            s ^= va_arg(ap, uint64_t) * 3;\n"
        "    }\n"
        "    va_end(ap);\n"
        "    return s;\n"
        "}\n"
        "static uint64_t k%03u_%u(uint64_t x) {\n"
        "    return k%03u_%u_v(4, x, (unsigned)x, x >> 7, %uu) + k%03u_%u_v(2, (uint64_t)%lluu, %uu);\n"
        "}\n\n",
        m, k, s, m, k, m, k, last, m, k, first, second);
}

/* Shape 9: qsort over compound literals with distinct keys. */
static void sorting(FILE *f, unsigned m, unsigned k) {
    unsigned n = pick(8, 40), mul = next() | 1, tag = next() & 0xffff;
    fprintf(f,
        "struct it%03u_%u { uint32_t key; uint16_t tag; };\n"
        "static int k%03u_%u_cmp(const void *a, const void *b) {\n"
        "    const struct it%03u_%u *p = a, *q = b;\n"
        "    return (p->key > q->key) - (p->key < q->key);\n"
        "}\n"
        "static uint64_t k%03u_%u(uint64_t x) {\n"
        "    struct it%03u_%u v[%u];\n"
        "    for (unsigned i = 0; i < %uu; i++)\n"
        "        v[i] = (struct it%03u_%u){ .key = i * %uu + (uint32_t)x, .tag = (uint16_t)(i ^ %uu) };\n"
        "    qsort(v, %uu, sizeof v[0], k%03u_%u_cmp);\n"
        "    uint64_t h = 0;\n"
        "    for (unsigned i = 0; i < %uu; i++)\n"
        "        h = h * 1000003 + v[i].key + v[i].tag;\n"
        "    return h;\n"
        "}\n\n",
        m, k, m, k, m, k, m, k, m, k, n, n, m, k, mul, tag, n, m, k, n);
}

/* Shape 10: a state machine written with goto. */
static void machine(FILE *f, unsigned m, unsigned k) {
    unsigned n = pick(16, 80), shift = pick(0, 20);
    fprintf(f,
        "static uint64_t k%03u_%u(uint64_t x) {\n"
        "    uint64_t acc = 0;\n"
        "    unsigned n = 0;\n"
        "    x = (x & 0xffffffu) | 1;\n"
        "start:\n"
        "    acc += x & 15;\n"
        "    if (++n > %uu)\n"
        "        goto done;\n"
        "    if (x & 1)\n"
        "        goto odd;\n"
        "    x >>= 1;\n"
        "    goto start;\n"
        "odd:\n"
        "    x = x * 3 + 1;\n"
        "    acc ^= x << %u;\n"
        "    goto start;\n"
        "done:\n"
        "    return acc;\n"
        "}\n\n",
        m, k, n, shift);
}

/* Shape 11: GNU statement expressions and typeof. */
static void statements(FILE *f, unsigned m, unsigned k) {
    unsigned n = pick(8, 40);
    unsigned long long mul = wide();
    fprintf(f,
        "#define K%03u_%u_MAX(a, b) ({ typeof(a) a_ = (a); typeof(b) b_ = (b); a_ > b_ ? a_ : b_; })\n"
        "static uint64_t k%03u_%u(uint64_t x) {\n"
        "    uint64_t acc = 0;\n"
        "    for (unsigned i = 0; i < %uu; i++)\n"
        "        acc += K%03u_%u_MAX(x >> i, (uint64_t)i * %lluu) ^ ({ uint64_t t = acc; t * 5; });\n"
        "    return acc;\n"
        "}\n"
        "#undef K%03u_%u_MAX\n\n",
        m, k, m, k, n, m, k, mul, m, k);
}

/* Shape 12: two-dimensional arrays with memset, overlapping memmove and memcpy. */
static void arrays(FILE *f, unsigned m, unsigned k) {
    unsigned add = next() & 0xff, to = pick(1, 15), len = pick(16, 64);
    fprintf(f,
        "static uint64_t k%03u_%u(uint64_t x) {\n"
        "    unsigned char g[8][16];\n"
        "    memset(g, (int)(x & 0x7f), sizeof g);\n"
        "    for (unsigned i = 0; i < 8; i++)\n"
        "        for (unsigned j = 0; j < 16; j++)\n"
        "            g[i][j] ^= (unsigned char)(i * 16 + j + x + %uu);\n"
        "    memmove((unsigned char *)g + %u, g, %u);\n"
        "    memcpy(g[7], g[1], 16);\n"
        "    uint64_t h = 0;\n"
        "    for (unsigned i = 0; i < 8; i++)\n"
        "        for (unsigned j = 0; j < 16; j++)\n"
        "            h = h * 33 + g[i][j];\n"
        "    return h;\n"
        "}\n\n",
        m, k, add, to, len);
}

static void (*const SHAPE[SHAPES])(FILE *, unsigned, unsigned) = {
    arith, cases, pointers, bitfields, strings, recursion, floating,
    division, variadic, sorting, machine, statements, arrays,
};

static void module(const char *dir, unsigned m) {
    char name[32];
    snprintf(name, sizeof name, "m%03u.c", m);
    FILE *f = create(dir, name);
    state = 0x5eed0000u + m;
    fprintf(f, "/* Generated by gen/gen.c for module %u. */\n", m);
    fprintf(f, "#include \"mods.h\"\n\n#include <stdarg.h>\n#include <stdlib.h>\n#include <string.h>\n\n");
    for (unsigned k = 0; k < KERNELS; k++)
        SHAPE[next() % SHAPES](f, m, k);
    fprintf(f, "uint64_t mod_%03u(uint64_t seed) {\n    uint64_t h = seed ^ %lluu;\n", m, wide());
    for (unsigned k = 0; k < KERNELS; k++)
        fprintf(f, "    h = work_mix(h, k%03u_%u(h));\n", m, k);
    fprintf(f, "    return h;\n}\n");
    finish(f, name);
}

int main(int argc, char **argv) {
    if (argc != 3) {
        fprintf(stderr, "usage: gen OUTPUT COUNT\n");
        return 1;
    }
    char *end;
    unsigned long count = strtoul(argv[2], &end, 10);
    if (*argv[2] == 0 || *end != 0 || count == 0 || count > 999) {
        fprintf(stderr, "gen: COUNT must be 1 to 999\n");
        return 1;
    }
    const char *dir = argv[1];
    FILE *f = create(dir, "mods.h");
    fprintf(f, "/* Generated by gen/gen.c. */\n#ifndef CWORK_MODS_H\n#define CWORK_MODS_H\n\n#include \"work.h\"\n\n");
    for (unsigned m = 0; m < count; m++)
        fprintf(f, "uint64_t mod_%03u(uint64_t seed);\n", m);
    fprintf(f, "\n#endif\n");
    finish(f, "mods.h");

    f = create(dir, "table.c");
    fprintf(f, "/* Generated by gen/gen.c. */\n#include \"mods.h\"\n\nconst struct mod_entry mod_table[] = {\n");
    for (unsigned m = 0; m < count; m++)
        fprintf(f, "    { \"m%03u\", mod_%03u },\n", m, m);
    fprintf(f, "};\n\nconst unsigned mod_count = %lu;\n", count);
    finish(f, "table.c");

    for (unsigned m = 0; m < count; m++)
        module(dir, m);

    f = create(dir, "groups.mk");
    fprintf(f, "# Generated by gen/gen.c: the modules in four build groups.\n");
    for (unsigned g = 0; g < 4; g++) {
        fprintf(f, "MODS_%u :=", g + 1);
        for (unsigned long m = g * count / 4; m < (g + 1) * count / 4; m++)
            fprintf(f, " m%03lu", m);
        fprintf(f, "\n");
    }
    finish(f, "groups.mk");
    return 0;
}
