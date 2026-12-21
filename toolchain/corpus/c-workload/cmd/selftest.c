/* selftest [SEED]: run every generated module and print its result, then the
 * chain of all of them. The default seed is 1. */
#include "work.h"

#include <stdlib.h>

int cmd_selftest(int argc, char **argv) {
    uint64_t seed = 1;
    if (argc > 2)
        die(1, "usage: selftest [SEED]", NULL);
    if (argc == 2) {
        char *end;
        seed = strtoull(argv[1], &end, 0);
        if (*argv[1] == 0 || *end != 0)
            die(1, "invalid seed", argv[1]);
    }
    uint64_t all = seed;
    for (unsigned i = 0; i < mod_count; i++) {
        uint64_t v = mod_table[i].run(seed + i);
        printf("%s %016llx\n", mod_table[i].name, (unsigned long long)v);
        all = work_mix(all, v);
    }
    printf("all %u %016llx\n", mod_count, (unsigned long long)all);
    return fflush(stdout) == 0 ? 0 : 1;
}
