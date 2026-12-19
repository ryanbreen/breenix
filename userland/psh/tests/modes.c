// Make one call of a shell fail. FAIL is "set", or the error of a tcgetattr(3)
// that fails, or "ignore" for a tcsetattr(3) that reports success and changes
// nothing. With "taken", another reader gets the first byte of the input just
// before the shell's first read(2).
#include <errno.h>
#include <stdlib.h>
#include <string.h>
#include <termios.h>
#include <unistd.h>

static int fails(const char *call)
{
    const char *name = getenv("FAIL");
    return name && !strcmp(name, call);
}

static int get_modes(int fd, struct termios *modes)
{
    static const struct {
        const char *name;
        int number;
    } errors[] = {{"EIO", EIO}, {"ENODEV", ENODEV}, {"ENOTTY", ENOTTY}};
    for (int i = 0; i < 3; i++) {
        if (fails(errors[i].name)) {
            errno = errors[i].number;
            return -1;
        }
    }
    return tcgetattr(fd, modes);
}

static int set_modes(int fd, int action, const struct termios *modes)
{
    if (fails("ignore"))
        return 0;
    if (fails("set")) {
        errno = EIO;
        return -1;
    }
    return tcsetattr(fd, action, modes);
}

static int is_terminal(int fd)
{
    struct termios modes;
    return get_modes(fd, &modes) == 0;
}

static ssize_t read_input(int fd, void *buffer, size_t count)
{
    static int taken;
    char byte;
    if (fd == 0 && fails("taken") && !taken++ && read(fd, &byte, 1) != 1)
        abort();
    return read(fd, buffer, count);
}

// dyld(1): a library of DYLD_INSERT_LIBRARIES replaces the second function of
// each pair with the first, except in its own calls.
__attribute__((used, section("__DATA,__interpose"))) static const struct {
    const void *ours, *theirs;
} pairs[] = {
    {(const void *)get_modes, (const void *)tcgetattr},
    {(const void *)set_modes, (const void *)tcsetattr},
    {(const void *)is_terminal, (const void *)isatty},
    {(const void *)read_input, (const void *)read},
};
