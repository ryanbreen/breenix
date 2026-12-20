/* sha256sum [FILE]...: print each file's SHA-256 (standard input for none or -),
 * then two spaces and the name. base64 [-d]: encode or decode standard input. */
#include "work.h"

#include <stdlib.h>
#include <string.h>

static int digest(const char *name) {
    FILE *stream = strcmp(name, "-") == 0 ? stdin : fopen(name, "rb");
    if (!stream) {
        fprintf(stderr, "cwork: sha256sum: cannot open %s\n", name);
        return 1;
    }
    struct sha256 ctx;
    unsigned char buf[4096], out[32];
    size_t n;
    sha256_init(&ctx);
    while ((n = fread(buf, 1, sizeof buf, stream)) > 0)
        sha256_update(&ctx, buf, n);
    int failed = ferror(stream);
    if (stream != stdin)
        fclose(stream);
    if (failed) {
        fprintf(stderr, "cwork: sha256sum: cannot read %s\n", name);
        return 1;
    }
    sha256_final(&ctx, out);
    for (int i = 0; i < 32; i++)
        printf("%02x", out[i]);
    printf("  %s\n", name);
    return 0;
}

int cmd_sha256sum(int argc, char **argv) {
    int status = 0;
    if (argc < 2)
        status = digest("-");
    for (int i = 1; i < argc; i++)
        status |= digest(argv[i]);
    return fflush(stdout) == 0 ? status : 1;
}

/* Read all of standard input. */
static unsigned char *slurp(size_t *size) {
    size_t cap = 4096, n = 0, got;
    unsigned char *buf = xmalloc(cap);
    while ((got = fread(buf + n, 1, cap - n, stdin)) > 0) {
        n += got;
        if (n == cap)
            buf = xrealloc(buf, cap *= 2);
    }
    if (ferror(stdin))
        die(1, "base64: cannot read standard input", NULL);
    *size = n;
    return buf;
}

int cmd_base64(int argc, char **argv) {
    int decode = argc == 2 && strcmp(argv[1], "-d") == 0;
    if (argc > 2 || (argc == 2 && !decode))
        die(1, "usage: base64 [-d]", NULL);
    size_t size;
    unsigned char *input = slurp(&size);
    if (decode) {
        char *text = xmalloc(size + 1);
        size_t len = 0;
        for (size_t i = 0; i < size; i++)
            if (input[i] != '\n')
                text[len++] = (char)input[i];
        unsigned char *out = xmalloc(len / 4 * 3 + 1);
        long n = base64_decode(text, len, out);
        if (n < 0)
            die(1, "base64: invalid input", NULL);
        fwrite(out, 1, (size_t)n, stdout);
        free(out);
        free(text);
    } else {
        char *out = xmalloc((size + 2) / 3 * 4 + 1);
        size_t n = base64_encode(input, size, out);
        for (size_t i = 0; i < n; i += 76) {
            fwrite(out + i, 1, n - i < 76 ? n - i : 76, stdout);
            putchar('\n');
        }
        free(out);
    }
    free(input);
    return fflush(stdout) == 0 ? 0 : 1;
}
