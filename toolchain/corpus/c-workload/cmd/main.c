/* cwork's entry point: the command is argv[0]'s last component, or the first
 * argument when the program runs under its own name. */
#include "work.h"

#include <string.h>

static const struct {
    const char *name;
    int (*run)(int, char **);
} COMMANDS[] = {
    { "base64", cmd_base64 },
    { "calc", cmd_calc },
    { "list", cmd_list },
    { "selftest", cmd_selftest },
    { "sha256sum", cmd_sha256sum },
    { "sort", cmd_sort },
    { "wc", cmd_wc },
};

int cmd_list(int argc, char **argv) {
    (void)argv;
    if (argc != 1)
        die(1, "list takes no arguments", NULL);
    for (size_t i = 0; i < sizeof COMMANDS / sizeof COMMANDS[0]; i++)
        printf("%s\n", COMMANDS[i].name);
    return fflush(stdout) == 0 ? 0 : 1;
}

int main(int argc, char **argv) {
    const char *name = argc > 0 ? argv[0] : "cwork";
    const char *slash = strrchr(name, '/');
    if (slash)
        name = slash + 1;
    if (strcmp(name, "cwork") == 0 || strcmp(name, "cwork.elf") == 0) {
        if (argc < 2)
            die(1, "usage: cwork COMMAND [ARGUMENT]...", NULL);
        argc--;
        argv++;
        name = argv[0];
    }
    for (size_t i = 0; i < sizeof COMMANDS / sizeof COMMANDS[0]; i++)
        if (strcmp(name, COMMANDS[i].name) == 0)
            return COMMANDS[i].run(argc, argv);
    die(1, "unknown command", name);
    return 1;
}
