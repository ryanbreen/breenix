// Make one terminal call of a shell fail. FAIL names the call, or "ignore"
// for a tcsetattr(3) that reports success and changes nothing.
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
    if (fails("get")) {
        errno = EIO;
        return -1;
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

// dyld(1): a library of DYLD_INSERT_LIBRARIES replaces the second function of
// each pair with the first, except in its own calls.
__attribute__((used, section("__DATA,__interpose"))) static const struct {
    const void *ours, *theirs;
} pairs[] = {
    {(const void *)get_modes, (const void *)tcgetattr},
    {(const void *)set_modes, (const void *)tcsetattr},
    {(const void *)is_terminal, (const void *)isatty},
};
