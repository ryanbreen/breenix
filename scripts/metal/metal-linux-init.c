/* RAM-only platform census init; emits bytes rather than driver observations.
 * Each fact is "FILE name size sha256", "BEGIN name", base64 lines of at most
 * 76 characters, and "END name" (docs/metal/README.md, "Linux platform census").
 * SHA-256 follows FIPS 180-4 and base64 follows RFC 4648. */
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/klog.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <termios.h>
#include <unistd.h>

struct buf {
    unsigned char *data;
    size_t len, cap;
};

static int failed;
static struct buf inventory;

static void put(struct buf *b, const void *data, size_t len)
{
    if (b->len + len > b->cap) {
        size_t cap = b->cap ? b->cap : 4096;
        while (cap < b->len + len)
            cap *= 2;
        unsigned char *grown = realloc(b->data, cap);
        if (!grown) {
            printf("census-out-of-memory\n");
            fflush(stdout);
            for (;;)
                pause();
        }
        b->data = grown;
        b->cap = cap;
    }
    memcpy(b->data + b->len, data, len);
    b->len += len;
}

static const uint32_t K[64] = {
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
};

static uint32_t rotr(uint32_t x, unsigned n) { return (x >> n) | (x << (32 - n)); }

static void sha256_block(uint32_t h[8], const unsigned char *p)
{
    uint32_t w[64];
    for (int i = 0; i < 16; i++)
        w[i] = (uint32_t)p[4 * i] << 24 | (uint32_t)p[4 * i + 1] << 16 |
               (uint32_t)p[4 * i + 2] << 8 | p[4 * i + 3];
    for (int i = 16; i < 64; i++) {
        uint32_t s0 = rotr(w[i - 15], 7) ^ rotr(w[i - 15], 18) ^ (w[i - 15] >> 3);
        uint32_t s1 = rotr(w[i - 2], 17) ^ rotr(w[i - 2], 19) ^ (w[i - 2] >> 10);
        w[i] = w[i - 16] + s0 + w[i - 7] + s1;
    }
    uint32_t a = h[0], b = h[1], c = h[2], d = h[3], e = h[4], f = h[5], g = h[6], k = h[7];
    for (int i = 0; i < 64; i++) {
        uint32_t t1 = k + (rotr(e, 6) ^ rotr(e, 11) ^ rotr(e, 25)) + ((e & f) ^ (~e & g)) + K[i] + w[i];
        uint32_t t2 = (rotr(a, 2) ^ rotr(a, 13) ^ rotr(a, 22)) + ((a & b) ^ (a & c) ^ (b & c));
        k = g; g = f; f = e; e = d + t1; d = c; c = b; b = a; a = t1 + t2;
    }
    h[0] += a; h[1] += b; h[2] += c; h[3] += d; h[4] += e; h[5] += f; h[6] += g; h[7] += k;
}

static void sha256_hex(const unsigned char *data, size_t len, char out[65])
{
    uint32_t h[8] = {0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
                     0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19};
    size_t whole = len - len % 64;
    for (size_t i = 0; i < whole; i += 64)
        sha256_block(h, data + i);
    unsigned char tail[128] = {0};
    size_t rest = len - whole;
    memcpy(tail, data + whole, rest);
    tail[rest] = 0x80;
    size_t blocks = rest + 9 > 64 ? 2 : 1;
    uint64_t bits = (uint64_t)len * 8;
    for (int i = 0; i < 8; i++)
        tail[blocks * 64 - 1 - i] = (unsigned char)(bits >> (8 * i));
    for (size_t i = 0; i < blocks; i++)
        sha256_block(h, tail + 64 * i);
    for (int i = 0; i < 8; i++)
        sprintf(out + 8 * i, "%08x", h[i]);
}

static void base64_lines(const unsigned char *data, size_t len)
{
    static const char alphabet[] =
        "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    char line[77];
    size_t used = 0;
    for (size_t i = 0; i < len; i += 3) {
        uint32_t v = (uint32_t)data[i] << 16;
        if (i + 1 < len)
            v |= (uint32_t)data[i + 1] << 8;
        if (i + 2 < len)
            v |= data[i + 2];
        line[used++] = alphabet[v >> 18 & 63];
        line[used++] = alphabet[v >> 12 & 63];
        line[used++] = i + 1 < len ? alphabet[v >> 6 & 63] : '=';
        line[used++] = i + 2 < len ? alphabet[v & 63] : '=';
        if (used == 76) {
            line[used] = 0;
            printf("%s\n", line);
            used = 0;
        }
    }
    if (used) {
        line[used] = 0;
        printf("%s\n", line);
    }
}

/* Emit one fact. A source that cannot be read fails the census and emits nothing. */
static void emit_bytes(const char *name, const unsigned char *data, size_t len)
{
    char hash[65], row[512];
    sha256_hex(data, len, hash);
    int n = snprintf(row, sizeof row, "%s %zu %s\n", name, len, hash);
    put(&inventory, row, (size_t)n);
    printf("FILE %s %zu %s\nBEGIN %s\n", name, len, hash, name);
    base64_lines(data, len);
    printf("END %s\n", name);
    fflush(stdout);
}

static int read_all(int fd, struct buf *out)
{
    unsigned char chunk[4096];
    for (;;) {
        ssize_t n = read(fd, chunk, sizeof chunk);
        if (n == 0)
            return 0;
        if (n < 0) {
            if (errno == EINTR)
                continue;
            return -1;
        }
        put(out, chunk, (size_t)n);
    }
}

static void emit(const char *name, const char *path)
{
    struct buf value = {0};
    int fd = open(path, O_RDONLY | O_CLOEXEC);
    if (fd < 0 || read_all(fd, &value) != 0) {
        failed = 1;
    } else {
        emit_bytes(name, value.data ? value.data : (const unsigned char *)"", value.len);
    }
    if (fd >= 0)
        close(fd);
    free(value.data);
}

static int by_bytes(const void *a, const void *b)
{
    return strcmp(*(char *const *)a, *(char *const *)b);
}

struct names {
    char **items;
    size_t len, cap;
};

static void add_name(struct names *names, const char *path)
{
    if (names->len == names->cap) {
        names->cap = names->cap ? names->cap * 2 : 64;
        names->items = realloc(names->items, names->cap * sizeof *names->items);
        if (!names->items) {
            printf("census-out-of-memory\n");
            fflush(stdout);
            for (;;)
                pause();
        }
    }
    names->items[names->len++] = strdup(path);
}

/* Regular files below dir, at any depth. */
static void walk_files(const char *dir, struct names *names)
{
    DIR *d = opendir(dir);
    if (!d) {
        failed = 1;
        return;
    }
    struct dirent *entry;
    while ((entry = readdir(d))) {
        if (!strcmp(entry->d_name, ".") || !strcmp(entry->d_name, ".."))
            continue;
        char path[4096];
        snprintf(path, sizeof path, "%s/%s", dir, entry->d_name);
        struct stat st;
        if (lstat(path, &st) != 0)
            continue;
        if (S_ISDIR(st.st_mode))
            walk_files(path, names);
        else if (S_ISREG(st.st_mode))
            add_name(names, path);
    }
    closedir(d);
}

/* The entries of dir that are directories, following links, in byte order. */
static void subdirs(const char *dir, struct names *names)
{
    DIR *d = opendir(dir);
    if (!d)
        return;
    struct dirent *entry;
    while ((entry = readdir(d))) {
        if (entry->d_name[0] == '.')
            continue;
        char path[4096];
        snprintf(path, sizeof path, "%s/%s", dir, entry->d_name);
        struct stat st;
        if (stat(path, &st) == 0 && S_ISDIR(st.st_mode))
            add_name(names, path);
    }
    closedir(d);
    if (names->len)
        qsort(names->items, names->len, sizeof *names->items, by_bytes);
}

static const char *base(const char *path)
{
    const char *slash = strrchr(path, '/');
    return slash ? slash + 1 : path;
}

static void emit_cpuid(void)
{
    int fds[2];
    if (pipe(fds) != 0) {
        failed = 1;
        return;
    }
    pid_t child = fork();
    if (child == 0) {
        dup2(fds[1], 1);
        close(fds[0]);
        close(fds[1]);
        execl("/bin/cpuid", "cpuid", (char *)NULL);
        _exit(127);
    }
    close(fds[1]);
    struct buf out = {0};
    int status = 0;
    int read_failed = child < 0 || read_all(fds[0], &out) != 0;
    close(fds[0]);
    int helper_failed = child <= 0 || waitpid(child, &status, 0) != child ||
                        !WIFEXITED(status) || WEXITSTATUS(status) != 0;
    /* A helper that fails still has its output emitted for diagnosis; the census fails. */
    if (helper_failed)
        printf("cpuid-helper-failed\n");
    if (read_failed || helper_failed)
        failed = 1;
    if (!read_failed)
        emit_bytes("cpu/cpuid", out.data ? out.data : (const unsigned char *)"", out.len);
    free(out.data);
}

/* The kernel log without each line's "<level>" prefix (syslog(2), SYSLOG_ACTION_READ_ALL). */
static void kernel_log(struct buf *log)
{
    int size = klogctl(10, NULL, 0);
    if (size <= 0) {
        failed = 1;
        return;
    }
    char *raw = malloc((size_t)size);
    int len = raw ? klogctl(3, raw, size) : -1;
    if (len < 0) {
        failed = 1;
        free(raw);
        return;
    }
    int start = 1;
    for (int i = 0; i < len; i++) {
        if (start && raw[i] == '<') {
            int j = i + 1;
            while (j < len && raw[j] >= '0' && raw[j] <= '9')
                j++;
            if (j < len && j > i + 1 && raw[j] == '>') {
                i = j;
                start = 0;
                continue;
            }
        }
        put(log, &raw[i], 1);
        start = raw[i] == '\n';
    }
    free(raw);
}

static int contains_folded(const char *line, size_t len, const char *word)
{
    size_t wlen = strlen(word);
    for (size_t i = 0; i + wlen <= len; i++) {
        size_t j = 0;
        while (j < wlen) {
            char c = line[i + j];
            if (c >= 'A' && c <= 'Z')
                c = (char)(c - 'A' + 'a');
            if (c != word[j])
                break;
            j++;
        }
        if (j == wlen)
            return 1;
    }
    return 0;
}

/* The log lines naming ACPI, APIC, CPU, tsc or hpet in any case. */
static void platform_lines(const struct buf *log, struct buf *out)
{
    static const char *const words[] = {"acpi", "apic", "cpu", "tsc", "hpet"};
    size_t at = 0;
    while (at < log->len) {
        const char *line = (const char *)log->data + at;
        const char *nl = memchr(line, '\n', log->len - at);
        size_t len = nl ? (size_t)(nl - line) : log->len - at;
        for (size_t w = 0; w < sizeof words / sizeof words[0]; w++) {
            if (contains_folded(line, len, words[w])) {
                put(out, line, len);
                put(out, "\n", 1);
                break;
            }
        }
        at += len + (nl ? 1 : 0);
    }
}

static void console(void)
{
    int fd = open("/dev/ttyS0", O_RDWR | O_NOCTTY);
    if (fd < 0)
        return;
    dup2(fd, 0);
    dup2(fd, 1);
    dup2(fd, 2);
    if (fd > 2)
        close(fd);
    struct termios tio;
    if (tcgetattr(0, &tio) == 0) {
        cfmakeraw(&tio);
        cfsetispeed(&tio, B115200);
        cfsetospeed(&tio, B115200);
        tcsetattr(0, TCSANOW, &tio);
    }
}

int main(void)
{
    mount("devtmpfs", "/dev", "devtmpfs", 0, NULL);
    console();
    mount("proc", "/proc", "proc", 0, NULL);
    mount("sysfs", "/sys", "sysfs", 0, NULL);
    printf("metal-linux-start\n");
    fflush(stdout);

    const char *tables = "/sys/firmware/acpi/tables";
    struct names acpi = {0};
    walk_files(tables, &acpi);
    if (acpi.len)
        qsort(acpi.items, acpi.len, sizeof *acpi.items, by_bytes);
    for (size_t i = 0; i < acpi.len; i++) {
        char name[4096];
        snprintf(name, sizeof name, "acpi/%s", acpi.items[i] + strlen(tables) + 1);
        emit(name, acpi.items[i]);
    }

    struct names memmap = {0};
    subdirs("/sys/firmware/memmap", &memmap);
    static const char *const memmap_fields[] = {"start", "end", "type"};
    for (size_t i = 0; i < memmap.len; i++) {
        for (size_t f = 0; f < 3; f++) {
            char name[4096], path[4096];
            snprintf(name, sizeof name, "memmap/%s/%s", base(memmap.items[i]), memmap_fields[f]);
            snprintf(path, sizeof path, "%s/%s", memmap.items[i], memmap_fields[f]);
            emit(name, path);
        }
    }

    struct names pci = {0};
    subdirs("/sys/bus/pci/devices", &pci);
    static const char *const pci_fields[] = {"config", "vendor", "device", "class",
                                              "revision", "irq", "resource"};
    for (size_t i = 0; i < pci.len; i++) {
        for (size_t f = 0; f < sizeof pci_fields / sizeof pci_fields[0]; f++) {
            char name[4096], path[4096];
            snprintf(name, sizeof name, "pci/%s/%s", base(pci.items[i]), pci_fields[f]);
            snprintf(path, sizeof path, "%s/%s", pci.items[i], pci_fields[f]);
            emit(name, path);
        }
        /* A bound storage, network or USB-controller driver fails the census. */
        char path[4096], class[32] = {0};
        snprintf(path, sizeof path, "%s/class", pci.items[i]);
        int fd = open(path, O_RDONLY);
        if (fd >= 0) {
            ssize_t n = read(fd, class, sizeof class - 1);
            close(fd);
            if (n > 0 && (!strncmp(class, "0x01", 4) || !strncmp(class, "0x02", 4) ||
                          !strncmp(class, "0x0c03", 6))) {
                struct stat st;
                snprintf(path, sizeof path, "%s/driver", pci.items[i]);
                if (lstat(path, &st) == 0 && S_ISLNK(st.st_mode)) {
                    printf("unexpected-device-driver\n");
                    failed = 1;
                }
            }
        }
    }

    emit_cpuid();
    emit("proc/cpuinfo", "/proc/cpuinfo");
    emit("proc/iomem", "/proc/iomem");
    emit("proc/interrupts", "/proc/interrupts");
    emit("proc/cmdline", "/proc/cmdline");
    struct buf log = {0}, platform = {0};
    kernel_log(&log);
    emit_bytes("kernel/dmesg", log.data ? log.data : (const unsigned char *)"", log.len);
    platform_lines(&log, &platform);
    emit_bytes("kernel/platform-log", platform.data ? platform.data : (const unsigned char *)"",
               platform.len);
    /* Emitting the manifest appends its own row to the inventory, so emit a copy. */
    struct buf manifest = {0};
    put(&manifest, inventory.data ? inventory.data : (const unsigned char *)"", inventory.len);
    emit_bytes("census/manifest", manifest.data ? manifest.data : (const unsigned char *)"",
               manifest.len);
    printf("metal-linux-files-done\n");
    printf(failed ? "metal-linux-failed\n" : "metal-linux-ok\n");
    fflush(stdout);
    for (;;)
        sleep(60);
}
